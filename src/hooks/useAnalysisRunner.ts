import { useCallback, useEffect, useRef, useState } from "react";
import {
  captureAnalysisLocation,
  type AnalysisFocus,
} from "../analysisLocation";
import {
  analysisLayerNotes,
  explainAnalysisResult,
  restoreAnalysisSourceIds,
} from "../analysisResult";
import { getAnalysisToolMeta } from "../analysisToolMeta";
import { errorText, normalizeGeoFeatures } from "../components/AppPrimitives";
import { makeLayer } from "../domain/core";
import type { DocumentLayer, GeoFeature } from "../domain/types";
import type {
  ProcessingOutcome,
  ProcessingRequest,
} from "../ProcessingToolbox";

export interface AnalysisRunnerMessages {
  unknownTool?: string;
  missingLayer?: string;
  emptyInput?: string;
  invalidOutputName?: string;
  outputWarning: (toolLabel: string) => string;
  cancelledStatus?: (toolLabel: string) => string;
  failedStatus?: (toolLabel: string) => string;
}

export interface UseAnalysisRunnerOptions {
  getLayers: () => DocumentLayer[];
  activeLayerId?: string;
  selectedFeatureId?: string;
  toolboxOpen: boolean;
  editingLayerId?: string;
  validateBeforeRun?: () => void;
  execute: (
    request: ProcessingRequest,
    input: GeoFeature[],
    target: DocumentLayer | undefined,
    jobId: string,
    source: DocumentLayer,
  ) => Promise<unknown>;
  cancel: (jobId: string) => Promise<boolean | void>;
  onOutputLayer: (layer: DocumentLayer) => void;
  onBusyChange?: (busy: boolean, jobId: string | null) => void;
  onStatus: (message: string) => void;
  onError?: (message: string) => void;
  cancelOnUnmount?: boolean;
  messages: AnalysisRunnerMessages;
}

export function useAnalysisRunner(options: UseAnalysisRunnerOptions) {
  const [analysisFocus, setAnalysisFocus] = useState<AnalysisFocus>();
  const [running, setRunning] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const jobRef = useRef<string | null>(null);
  const mountedRef = useRef(true);
  const optionsRef = useRef(options);
  optionsRef.current = options;

  useEffect(() => {
    if (!options.toolboxOpen || options.editingLayerId) {
      setAnalysisFocus(undefined);
    }
  }, [options.toolboxOpen, options.editingLayerId]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (optionsRef.current.cancelOnUnmount && jobRef.current) {
        void optionsRef.current.cancel(jobRef.current);
      }
    };
  }, []);

  const run = useCallback(
    async (request: ProcessingRequest): Promise<ProcessingOutcome> => {
      const opts = optionsRef.current;
      opts.validateBeforeRun?.();

      const definition = getAnalysisToolMeta(request.operation);
      if (!definition) {
        throw new Error(
          opts.messages.unknownTool ??
            opts.messages.missingLayer ??
            "未知分析工具",
        );
      }

      const layers = opts.getLayers();
      const source = layers.find((layer) => layer.id === request.sourceId);
      const target = request.targetId
        ? layers.find((layer) => layer.id === request.targetId)
        : undefined;
      if (!source || (request.targetId && !target)) {
        throw new Error(
          opts.messages.missingLayer ?? "输入图层已移除，请重新选择",
        );
      }

      const input = request.selectedOnly
        ? source.id === opts.activeLayerId && opts.selectedFeatureId
          ? source.features.filter(
              (feature) => feature.id === opts.selectedFeatureId,
            )
          : []
        : source.features;
      if (!input.length) {
        throw new Error(
          opts.messages.emptyInput ?? "输入范围没有要素，请重新选择",
        );
      }

      const name = request.outputName.trim();
      if (!definition.report && (!name || name.length > 100)) {
        throw new Error(
          opts.messages.invalidOutputName ?? "结果图层名称须为 1–100 个字符",
        );
      }

      const jobId = crypto.randomUUID();
      jobRef.current = jobId;
      setRunning(true);
      opts.onBusyChange?.(true, jobId);
      const start = performance.now();
      opts.onStatus(`正在运行${definition.label}…`);

      try {
        const raw = await opts.execute(request, input, target, jobId, source);
        if (!mountedRef.current) throw new Error("分析已取消");
        if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
          throw new Error("分析结果结构无效");
        }
        const result = raw as Record<string, unknown>;
        const explanation = explainAnalysisResult(result, {
          ...request,
          inputCount: input.length,
          targetCount: target?.features.length,
        });

        if (
          result.type === "FeatureCollection" &&
          Array.isArray(result.features)
        ) {
          const restored = restoreAnalysisSourceIds(
            request.operation,
            result,
            input,
          );
          const features = normalizeGeoFeatures(restored.features);
          const layer = makeLayer(
            /\.geojson$/i.test(name) ? name : `${name}.geojson`,
            features,
            "geojson",
            {
              displayName: name,
              dirty: true,
              warnings: [
                ...analysisLayerNotes(explanation),
                opts.messages.outputWarning(definition.label),
              ],
            },
          );
          opts.onOutputLayer(layer);
          opts.onStatus(`${definition.label}完成：${features.length} 个结果要素`);
          return {
            explanation,
            featureCount: features.length,
            layerId: layer.id,
            layerName: name,
            durationMs: performance.now() - start,
          };
        }

        if (!definition.report) throw new Error("分析未返回矢量结果");
        opts.onStatus(`${definition.label}完成`);
        return {
          report: result,
          explanation,
          location:
            request.operation === "topology_check"
              ? captureAnalysisLocation(source, input)
              : undefined,
          durationMs: performance.now() - start,
        };
      } catch (reason) {
        const text = errorText(reason);
        const cancelled = text.includes("取消") || text.includes("CANCEL");
        opts.onStatus(
          cancelled
            ? (opts.messages.cancelledStatus?.(definition.label) ??
                `${definition.label}已取消`)
            : (opts.messages.failedStatus?.(definition.label) ??
                `${definition.label}失败`),
        );
        throw reason;
      } finally {
        jobRef.current = null;
        if (mountedRef.current) {
          setRunning(false);
          setCancelling(false);
        }
        opts.onBusyChange?.(false, null);
      }
    },
    [],
  );

  const cancelActive = useCallback(async (): Promise<boolean | undefined> => {
    const activeJobId = jobRef.current;
    if (!activeJobId) return undefined;
    setCancelling(true);
    try {
      const accepted = await optionsRef.current.cancel(activeJobId);
      if (accepted === false && mountedRef.current) {
        setCancelling(false);
      }
      return typeof accepted === "boolean" ? accepted : undefined;
    } catch (reason) {
      if (mountedRef.current) setCancelling(false);
      optionsRef.current.onError?.(errorText(reason));
      return undefined;
    }
  }, []);

  return {
    analysisFocus,
    setAnalysisFocus,
    running,
    cancelling,
    jobRef,
    run,
    cancelActive,
  };
}

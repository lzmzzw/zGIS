import { useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { api, desktop } from "../bridge";
import { errorText } from "../components/AppPrimitives";
import type { DocumentLayer, GeoFeature } from "../domain/types";
import { assertMcpWorkspaceBudget, McpBudgetError } from "../mcpWorkspaceBudget";

export function useMcpSync(
  layers: DocumentLayer[],
  activeId: string | undefined,
  recoveryReady: boolean,
  setError: Dispatch<SetStateAction<string>>,
) {
  const mcpSyncQueue = useRef<Promise<unknown>>(Promise.resolve());
  const mcpSyncBaseline = useRef<Map<
    string,
    { features: GeoFeature[]; name: string }
  > | null>(null);
  const [mcpSyncRetry, setMcpSyncRetry] = useState(0);
  const mcpSyncFailures = useRef(0);

  useEffect(() => {
    if (!desktop || !recoveryReady) return;
    let disposed = false;
    let retryTimer: ReturnType<typeof setTimeout> | undefined;
    mcpSyncQueue.current = mcpSyncQueue.current
      .catch(() => {})
      .then(async () => {
        // IPC 进行中只保留最新待同步状态；基线始终对应最后成功写入的版本。
        if (disposed) return;
        try {
          assertMcpWorkspaceBudget(
            layers.map((layer) => ({
              id: layer.id,
              name: layer.displayName ?? layer.name,
              features: layer.features,
            })),
          );
        } catch (reason) {
          if (reason instanceof McpBudgetError)
            await api.mcpSync([], activeId, { rejected: reason.reason });
          throw reason;
        }
        const previous = mcpSyncBaseline.current;
        const next = new Map(
          layers.map((layer) => [
            layer.id,
            { features: layer.features, name: layer.displayName ?? layer.name },
          ]),
        );
        const changed = layers.filter((layer) => {
          const before = previous?.get(layer.id);
          return (
            !before ||
            before.features !== layer.features ||
            before.name !== (layer.displayName ?? layer.name)
          );
        });
        await api.mcpSync(
          changed.map((layer) => ({
            id: layer.id,
            name: layer.displayName ?? layer.name,
            features: layer.features.map((feature) => ({
              type: "Feature",
              id: feature.id,
              geometry: feature.geometry,
              properties: feature.properties,
            })),
          })),
          activeId,
          {
            incremental: previous !== null,
            removedLayerIds: previous
              ? [...previous.keys()].filter((id) => !next.has(id))
              : [],
          },
        );
        // 即使这次 Effect 已被新状态清理，后端仍已接收这个版本。
        mcpSyncBaseline.current = next;
        mcpSyncFailures.current = 0;
        if (!disposed)
          setError((current) =>
            current.startsWith("空间分析图层同步失败：") ? "" : current,
          );
      })
      .catch((reason) => {
        if (!disposed) {
          setError(`空间分析图层同步失败：${errorText(reason)}`);
          const delay = Math.min(
            30_000,
            1000 * 2 ** Math.min(mcpSyncFailures.current++, 5),
          );
          retryTimer = setTimeout(() => {
            if (!disposed) setMcpSyncRetry((value) => value + 1);
          }, delay);
        }
      });
    return () => {
      disposed = true;
      clearTimeout(retryTimer);
    };
  }, [layers, activeId, recoveryReady, mcpSyncRetry]);
}

import { useCallback, useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { api, desktop, type WorkspaceLayerPatch } from "../bridge";
import { errorText } from "../components/AppPrimitives";
import type { DocumentLayer, GeoFeature } from "../domain/types";
import { assertMcpWorkspaceBudget, McpBudgetError } from "../mcpWorkspaceBudget";
import { diffLayerFeaturesForPatch, type FeaturePatchDiff } from "../recoveryWriter";

export { diffLayerFeaturesForPatch, type FeaturePatchDiff };

const MIN_PATCH_LAYER_FEATURES = 64;
const MAX_PATCH_FEATURE_DELTA = 256;

export interface McpSyncHandle {
  waitForSync: () => Promise<void>;
  isSynced: () => boolean;
}

export function useMcpSync(
  layers: DocumentLayer[],
  activeId: string | undefined,
  recoveryReady: boolean,
  setError: Dispatch<SetStateAction<string>>,
): McpSyncHandle {
  const mcpSyncQueue = useRef<Promise<unknown>>(Promise.resolve());
  const mcpSyncBaseline = useRef<Map<
    string,
    { features: GeoFeature[]; name: string }
  > | null>(null);
  const mcpSyncActiveId = useRef<string | undefined>(undefined);
  const mcpSyncHealthy = useRef(false);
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
          if (reason instanceof McpBudgetError) {
            mcpSyncBaseline.current = null;
            mcpSyncHealthy.current = false;
            await api.mcpSync([], activeId, { rejected: reason.reason });
          }
          throw reason;
        }
        const previous = mcpSyncBaseline.current;
        const previousActiveId = mcpSyncActiveId.current;
        const next = new Map(
          layers.map((layer) => [
            layer.id,
            { features: layer.features, name: layer.displayName ?? layer.name },
          ]),
        );
        const removedLayerIds = previous
          ? [...previous.keys()].filter((id) => !next.has(id))
          : [];
        const changed = layers.filter((layer) => {
          const before = previous?.get(layer.id);
          return (
            !before ||
            before.features !== layer.features ||
            before.name !== (layer.displayName ?? layer.name)
          );
        });

        let syncedViaPatch = false;
        if (previous !== null && removedLayerIds.length === 0) {
          if (changed.length === 0) {
            if (previousActiveId === activeId && mcpSyncHealthy.current) {
              syncedViaPatch = true;
            } else {
              try {
                syncedViaPatch = await api.mcpPatch("", {
                  kind: "setActive",
                  activeLayerId: activeId ?? null,
                });
              } catch {
                syncedViaPatch = false;
              }
            }
          } else if (changed.length === 1) {
            const layer = changed[0];
            const before = previous.get(layer.id);
            const nextName = layer.displayName ?? layer.name;
            if (before) {
              let patch: WorkspaceLayerPatch | null = null;
              if (before.features === layer.features && before.name !== nextName) {
                patch = { kind: "rename", name: nextName };
              } else if (
                before.name === nextName &&
                before.features !== layer.features &&
                Math.max(before.features.length, layer.features.length) >=
                  MIN_PATCH_LAYER_FEATURES
              ) {
                patch = diffLayerFeaturesForPatch(
                  before.features,
                  layer.features,
                  MAX_PATCH_FEATURE_DELTA,
                );
              }
              if (patch) {
                try {
                  let ok = await api.mcpPatch(layer.id, patch);
                  if (ok && previousActiveId !== activeId) {
                    ok = await api.mcpPatch("", {
                      kind: "setActive",
                      activeLayerId: activeId ?? null,
                    });
                  }
                  syncedViaPatch = ok;
                } catch {
                  syncedViaPatch = false;
                }
              }
            }
          }
        }

        if (!syncedViaPatch) {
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
              removedLayerIds,
            },
          );
        }
        // 即使这次 Effect 已被新状态清理，后端仍已接收这个版本。
        mcpSyncBaseline.current = next;
        mcpSyncActiveId.current = activeId;
        mcpSyncHealthy.current = true;
        mcpSyncFailures.current = 0;
        if (!disposed)
          setError((current) =>
            current.startsWith("空间分析图层同步失败：") ? "" : current,
          );
      })
      .catch((reason) => {
        mcpSyncHealthy.current = false;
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

  const waitForSync = useCallback(async () => {
    await mcpSyncQueue.current.catch(() => {});
  }, []);
  const isSynced = useCallback(() => mcpSyncHealthy.current, []);

  return { waitForSync, isSynced };
}

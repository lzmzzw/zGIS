import { smallText, type TextContent, type TextInput } from "./textContent";
import { normalizeWorkingFeature } from "./domain/core";
import type { DocumentLayer, GeoFeature } from "./domain/types";

export interface GeoJsonFeaturePayload {
  type: "Feature";
  id: string;
  geometry: GeoFeature["geometry"];
  properties: GeoFeature["properties"];
}

export type FeaturePatchDiff =
  | {
      kind: "updateFeatures";
      updates: Array<{ featureId: string; feature: GeoJsonFeaturePayload }>;
    }
  | {
      kind: "deleteFeatures";
      featureIds: string[];
    };

export interface WalEntry {
  rev: number;
  ts: number;
  op: unknown;
}

export type RecoveryWalOp =
  | {
      kind: "updateFeatures";
      layerId: string;
      updates: Array<{
        featureId: string;
        feature: GeoJsonFeaturePayload & { sourceFeatureId?: GeoFeature["sourceFeatureId"] };
      }>;
    }
  | {
      kind: "deleteFeatures";
      layerId: string;
      featureIds: string[];
    }
  | {
      kind: "rename";
      layerId: string;
      displayName: string | undefined;
    };

function toGeoJsonFeature(feature: GeoFeature): GeoJsonFeaturePayload {
  return {
    type: "Feature",
    id: feature.id,
    geometry: feature.geometry,
    properties: feature.properties,
  };
}

/**
 * O(N) pointer-comparison feature diff for incremental IPC patches & WAL appends.
 * Returns null if unchanged, reordered, mixed update+delete, or delta exceeds maxDelta.
 */
export function diffLayerFeaturesForPatch(
  prev: readonly GeoFeature[],
  next: readonly GeoFeature[],
  maxDelta = 256,
): FeaturePatchDiff | null {
  if (prev === next || maxDelta <= 0) return null;

  if (next.length >= prev.length) {
    if (next.length - prev.length > maxDelta) return null;
    const updates: Array<{ featureId: string; feature: GeoJsonFeaturePayload }> = [];
    for (let i = 0; i < prev.length; i++) {
      if (prev[i] === next[i]) continue;
      if (!next[i].id || prev[i].id !== next[i].id) return null;
      updates.push({ featureId: next[i].id, feature: toGeoJsonFeature(next[i]) });
      if (updates.length > maxDelta) return null;
    }
    for (let i = prev.length; i < next.length; i++) {
      if (!next[i].id) return null;
      updates.push({ featureId: next[i].id, feature: toGeoJsonFeature(next[i]) });
      if (updates.length > maxDelta) return null;
    }
    return updates.length > 0 ? { kind: "updateFeatures", updates } : null;
  }

  if (prev.length - next.length > maxDelta) return null;
  const featureIds: string[] = [];
  let i = 0;
  let j = 0;
  while (i < prev.length && j < next.length) {
    if (prev[i] === next[j]) {
      i++;
      j++;
    } else if (prev[i].id === next[j].id) {
      // Mixed modification + deletion cannot be represented as a single patch op.
      return null;
    } else {
      if (!prev[i].id) return null;
      featureIds.push(prev[i].id);
      if (featureIds.length > maxDelta) return null;
      i++;
    }
  }
  while (i < prev.length) {
    if (!prev[i].id) return null;
    featureIds.push(prev[i].id);
    if (featureIds.length > maxDelta) return null;
    i++;
  }
  if (j !== next.length) return null;
  return featureIds.length > 0 ? { kind: "deleteFeatures", featureIds } : null;
}

const FEATURE_EDIT_IGNORED_KEYS = new Set(["features", "dirty"]);
const RENAME_IGNORED_KEYS = new Set(["displayName"]);

function sameLayerMetadataExcept(
  before: DocumentLayer,
  after: DocumentLayer,
  ignoredKeys: ReadonlySet<string>,
): boolean {
  const a = before as unknown as Record<string, unknown>;
  const b = after as unknown as Record<string, unknown>;
  for (const key of Object.keys(a)) {
    if (!ignoredKeys.has(key) && a[key] !== b[key]) return false;
  }
  for (const key of Object.keys(b)) {
    if (!ignoredKeys.has(key) && a[key] !== b[key]) return false;
  }
  return true;
}

/**
 * Extracts a single small WAL op when exactly one layer changed via rename or <= maxDelta feature edits/deletes.
 */
export function diffLayersForRecoveryWal(
  prevLayers: readonly DocumentLayer[],
  nextLayers: readonly DocumentLayer[],
  maxDelta = 64,
): RecoveryWalOp | null {
  if (prevLayers === nextLayers || prevLayers.length !== nextLayers.length) return null;
  let changedIndex = -1;
  for (let i = 0; i < prevLayers.length; i++) {
    if (prevLayers[i].id !== nextLayers[i].id) return null;
    if (prevLayers[i] !== nextLayers[i]) {
      if (changedIndex !== -1) return null;
      changedIndex = i;
    }
  }
  if (changedIndex === -1) return null;
  const before = prevLayers[changedIndex];
  const after = nextLayers[changedIndex];

  if (
    before.features === after.features &&
    before.displayName !== after.displayName &&
    sameLayerMetadataExcept(before, after, RENAME_IGNORED_KEYS)
  ) {
    return {
      kind: "rename",
      layerId: after.id,
      displayName: after.displayName,
    };
  }

  if (
    before.features !== after.features &&
    after.dirty &&
    sameLayerMetadataExcept(before, after, FEATURE_EDIT_IGNORED_KEYS)
  ) {
    const patch = diffLayerFeaturesForPatch(before.features, after.features, maxDelta);
    if (!patch) return null;
    if (patch.kind === "deleteFeatures") {
      return { kind: "deleteFeatures", layerId: after.id, featureIds: patch.featureIds };
    }
    const sourceIds = new Map<string, GeoFeature["sourceFeatureId"]>();
    for (const u of patch.updates) {
      const found = after.features.find((f) => f.id === u.featureId);
      if (found?.sourceFeatureId !== undefined) sourceIds.set(u.featureId, found.sourceFeatureId);
    }
    return {
      kind: "updateFeatures",
      layerId: after.id,
      updates: patch.updates.map((u) => {
        const sourceFeatureId = sourceIds.get(u.featureId);
        return sourceFeatureId !== undefined
          ? { featureId: u.featureId, feature: { ...u.feature, sourceFeatureId } }
          : u;
      }),
    };
  }

  return null;
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);

/**
 * Replays append-only WAL entries newer than `snapshotRevision` cleanly and immutably.
 */
export function applyRecoveryWalEntries(
  layers: DocumentLayer[],
  entries: readonly WalEntry[],
  snapshotRevision: number,
  layerIdRemap?: ReadonlyMap<string, string>,
): DocumentLayer[] {
  const pending = entries.filter(
    (entry) =>
      entry &&
      typeof entry.rev === "number" &&
      Number.isSafeInteger(entry.rev) &&
      entry.rev > snapshotRevision,
  );
  if (pending.length === 0) return layers;

  let result: DocumentLayer[] | null = null;
  const currentLayers = () => result ?? layers;
  const ensureMutable = () => {
    if (!result) result = [...layers];
    return result;
  };

  for (const entry of pending) {
    const op = entry.op;
    if (!isRecord(op) || typeof op.kind !== "string" || typeof op.layerId !== "string") {
      continue;
    }
    const targetLayerId = layerIdRemap?.get(op.layerId) ?? op.layerId;
    const list = currentLayers();
    const layerIndex = list.findIndex((item) => item.id === targetLayerId);
    if (layerIndex === -1) continue;
    const layer = list[layerIndex];

    if (op.kind === "rename") {
      let nextDisplayName: string | undefined;
      if (op.displayName === undefined || op.displayName === null) {
        nextDisplayName = undefined;
      } else if (typeof op.displayName === "string") {
        const trimmed = op.displayName.trim();
        if (!trimmed || trimmed.length > 120) continue;
        nextDisplayName = trimmed === layer.name ? undefined : trimmed;
      } else {
        continue;
      }
      if (layer.displayName !== nextDisplayName) {
        ensureMutable()[layerIndex] = { ...layer, displayName: nextDisplayName };
      }
      continue;
    }

    if (op.kind === "deleteFeatures") {
      if (!Array.isArray(op.featureIds) || op.featureIds.length === 0) continue;
      const toDelete = new Set(
        op.featureIds.filter((id): id is string => typeof id === "string" && id.length > 0),
      );
      if (toDelete.size === 0) continue;
      const nextFeatures = layer.features.filter((feature) => !toDelete.has(feature.id));
      if (nextFeatures.length !== layer.features.length) {
        ensureMutable()[layerIndex] = {
          ...layer,
          features: nextFeatures,
          dirty: layer.sourceKind === "gdb" ? layer.dirty : true,
        };
      }
      continue;
    }

    if (op.kind === "updateFeatures") {
      if (!Array.isArray(op.updates) || op.updates.length === 0) continue;
      const parsedUpdates = new Map<string, GeoFeature>();
      const appendOrder: string[] = [];
      for (const rawItem of op.updates) {
        if (
          !isRecord(rawItem) ||
          typeof rawItem.featureId !== "string" ||
          !rawItem.featureId ||
          !isRecord(rawItem.feature) ||
          !("geometry" in rawItem.feature)
        ) {
          continue;
        }
        const rawProps = rawItem.feature.properties;
        if (rawProps !== null && !isRecord(rawProps)) continue;
        try {
          const normalized = normalizeWorkingFeature({
            id: rawItem.featureId,
            geometry: rawItem.feature.geometry as GeoFeature["geometry"],
            properties: (rawProps ?? {}) as Record<string, unknown>,
            ...(typeof rawItem.feature.sourceFeatureId === "string" ||
            typeof rawItem.feature.sourceFeatureId === "number"
              ? { sourceFeatureId: rawItem.feature.sourceFeatureId }
              : {}),
          });
          const feature: GeoFeature = {
            ...normalized,
            id: rawItem.featureId,
          };
          if (!parsedUpdates.has(rawItem.featureId)) appendOrder.push(rawItem.featureId);
          parsedUpdates.set(rawItem.featureId, feature);
        } catch {
          // Skip malformed feature payloads so a single corrupt WAL entry cannot block recovery.
        }
      }
      if (parsedUpdates.size === 0) continue;
      const matched = new Set<string>();
      const nextFeatures = layer.features.map((existing) => {
        const replacement = parsedUpdates.get(existing.id);
        if (!replacement) return existing;
        matched.add(existing.id);
        return replacement.sourceFeatureId === undefined && existing.sourceFeatureId !== undefined
          ? { ...replacement, sourceFeatureId: existing.sourceFeatureId }
          : replacement;
      });
      for (const id of appendOrder) {
        if (!matched.has(id)) {
          const appended = parsedUpdates.get(id);
          if (appended) nextFeatures.push(appended);
        }
      }
      ensureMutable()[layerIndex] = {
        ...layer,
        features: nextFeatures,
        dirty: layer.sourceKind === "gdb" ? layer.dirty : true,
      };
    }
  }

  return result ?? layers;
}

export function extractRecoveryRevisionFast(raw: string): number {
  const head = raw.slice(0, 160);
  const match = /^\s*\{\s*"version"\s*:\s*[23]\s*,\s*"recoveryRevision"\s*:\s*(\d+)\b/.exec(head);
  if (!match) return 0;
  const rev = Number(match[1]);
  return Number.isSafeInteger(rev) && rev > 0 ? rev : 0;
}

export function peekRecoveryRevision(content: TextContent): number | null {
  for (const first of content.chunks()) {
    const rev = extractRecoveryRevisionFast(first);
    return rev > 0 ? rev : null;
  }
  return null;
}

export function extractSnapshotMetadataForWal(
  raw: string,
  restoredLayers: readonly DocumentLayer[],
): { snapshotRevision: number; layerIdRemap?: Map<string, string> } {
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!isRecord(parsed)) {
      return { snapshotRevision: 0 };
    }
    const snapshotRevision =
      Number.isSafeInteger(parsed.recoveryRevision) && Number(parsed.recoveryRevision) > 0
        ? Number(parsed.recoveryRevision)
        : 0;
    let layerIdRemap: Map<string, string> | undefined;
    if (Array.isArray(parsed.layers) && parsed.layers.length === restoredLayers.length) {
      layerIdRemap = new Map<string, string>();
      for (let i = 0; i < parsed.layers.length; i++) {
        const rawLayer = parsed.layers[i];
        if (isRecord(rawLayer) && typeof rawLayer.id === "string" && rawLayer.id) {
          layerIdRemap.set(rawLayer.id, restoredLayers[i].id);
        }
      }
    }
    return { snapshotRevision, layerIdRemap };
  } catch {
    return { snapshotRevision: extractRecoveryRevisionFast(raw) };
  }
}

// 本地日志只覆盖小快照；大字符串不发送到 DOMStorage 的跨进程通道。
export const MAX_LOCAL_RECOVERY_CHARS = 2 * 1024 * 1024;
// 超过此要素数的快照直接走原生恢复，跳过注定超限的 localStorage 序列化。
export const MAX_LOCAL_RECOVERY_FEATURES = 2_000;
const journalCache = new WeakMap<TextContent, string | undefined>();
export function exceedsLocalRecoveryBudget(
  layers: ReadonlyArray<{ features: ReadonlyArray<unknown>; dbBaseline?: ReadonlyArray<unknown> }>,
): boolean {
  let total = 0;
  for (const layer of layers) {
    total += layer.features.length + (layer.dbBaseline?.length ?? 0);
    if (total > MAX_LOCAL_RECOVERY_FEATURES) return true;
  }
  return false;
}
export function recoveryJournalText(content: TextInput): string | undefined {
  if (typeof content === "string") return smallText(content, MAX_LOCAL_RECOVERY_CHARS);
  if (!journalCache.has(content)) journalCache.set(content, smallText(content, MAX_LOCAL_RECOVERY_CHARS));
  return journalCache.get(content);
}
export function writeRecoveryJournal(
  content: TextInput,
  storage?: Pick<Storage, "setItem">,
  layers?: ReadonlyArray<{ features: ReadonlyArray<unknown>; dbBaseline?: ReadonlyArray<unknown> }>,
): boolean {
  if (layers && exceedsLocalRecoveryBudget(layers)) {
    if (typeof content !== "string") journalCache.set(content, undefined);
    return false;
  }
  const value = recoveryJournalText(content);
  if (value === undefined) return false;
  try {
    (storage ?? localStorage).setItem("zgis.editRecovery", value);
    return true;
  } catch {
    return false;
  }
}

// Only unsent autosaves may coalesce. Explicit save/exit barriers retain order.
export function createRecoveryWriter<T = string>(write: (content: T) => Promise<unknown>) {
  type Entry = { content: T; barrier: boolean; resolve: ((content: T) => void)[]; reject: ((error: unknown) => void)[] };
  const queue: Entry[] = [];
  let running = false;
  async function drain() {
    if (running) return;
    running = true;
    try {
      while (queue.length) {
        const entry = queue.shift()!;
        try { await write(entry.content); entry.resolve.forEach(resolve => resolve(entry.content)); }
        catch (error) { entry.reject.forEach(reject => reject(error)); }
      }
    } finally { running = false; }
  }
  return (content: T, barrier = false): Promise<T> => new Promise((resolve, reject) => {
    const last = queue.at(-1);
    if (!barrier && last && !last.barrier) {
      last.content = content;
      last.resolve.push(resolve); last.reject.push(reject);
    } else queue.push({ content, barrier, resolve: [resolve], reject: [reject] });
    void drain();
  });
}

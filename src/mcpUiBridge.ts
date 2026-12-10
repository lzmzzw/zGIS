import type { DocumentLayer, GeoFeature, GraduatedStyle } from "./domain/types";
import type { LayerDisplayPatch } from "./LayerInspector";
import {
  createCategorizedStyle,
  createGraduatedStyle,
  createLayerLabels,
  displayFields,
  isDisplayNumber,
  normalizeLayerLabels,
} from "./layerDisplay";

export type McpUiToolName =
  | "set_layer_visibility"
  | "set_layer_style"
  | "zoom_to_layer"
  | "select_features"
  | "set_basemap"
  | "rename_layer"
  | "update_feature_attributes"
  | "delete_features"
  | "split_layer_to_memory";

export interface McpUiCommand {
  requestId: string;
  tool: McpUiToolName;
  level: "L1" | "L2";
  summary: string;
  payload: Record<string, unknown>;
}

export interface PendingL3Action {
  requestId: string;
  sessionId: string;
  tool: "export_layer" | "export_split_by_attribute";
  title: string;
  targetPath: string;
  format: string;
  summary: string;
  fileCount: number;
  estimatedBytes: number;
  overwriteWarning: boolean;
  createdAtMs: number;
  expiresAtMs: number;
}

export interface AiTimelineEntry {
  id: string;
  requestId: string;
  tool: McpUiToolName;
  level: "L1" | "L2";
  summary: string;
  timestampMs: number;
  undoable: boolean;
  undone: boolean;
}

export interface AgentContextLayerSummary {
  id: string;
  name: string;
  visible: boolean;
  featureCount: number;
  geometryType: string;
  fields: string[];
  dirty?: boolean;
}

export interface AgentContextSnapshot {
  activeLayer?: AgentContextLayerSummary;
  selectedFeatureIds: string[];
  viewportBbox?: [number, number, number, number];
  layers: AgentContextLayerSummary[];
}

export interface ViewportCommand {
  nonce: number;
  layerId?: string;
  bbox?: [number, number, number, number];
  featureIds?: string[];
}

export interface FeatureAttributeUpdate {
  featureId: string;
  set?: Record<string, unknown>;
  unset?: string[];
}

export interface FeatureAttributePatchRecord {
  featureId: string;
  previousProperties: Record<string, unknown>;
  existed: boolean;
}

export interface DeletedFeatureRecord {
  feature: GeoFeature;
  originalIndex?: number;
}

export interface ApplyAttributeUpdatesResult {
  features: GeoFeature[];
  fieldNames: string[];
  updatedCount: number;
  missingIds: string[];
  patchRecords: FeatureAttributePatchRecord[];
  addedFields: string[];
}

export interface ApplyFeatureDeletionsResult {
  features: GeoFeature[];
  deletedCount: number;
  missingIds: string[];
  deletedFeatures: DeletedFeatureRecord[];
}

const MAX_BATCH_FEATURES = 5000;
const MAX_FIELDS = 10_000;
const MAX_FIELD_NAME_LENGTH = 1024;
const FORBIDDEN_KEYS = new Set(["__proto__", "constructor", "prototype"]);
const STYLE_KEYS = new Set([
  "mode",
  "color",
  "fillColor",
  "strokeColor",
  "opacity",
  "fillOpacity",
  "strokeWidth",
  "pointRadius",
  "linePattern",
  "labels",
]);

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function parseHexColor(value: unknown, errorMessage: string): string {
  if (typeof value !== "string") throw new Error(errorMessage);
  const trimmed = value.trim();
  if (!/^#[\da-f]{6}$/i.test(trimmed)) throw new Error(errorMessage);
  return trimmed.toLowerCase();
}

function parseFiniteInRange(
  value: unknown,
  min: number,
  max: number,
  errorMessage: string,
): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value < min || value > max)
    throw new Error(errorMessage);
  return value;
}

export function extractLayerDisplayPatch(layer: DocumentLayer): LayerDisplayPatch {
  return structuredClone({
    color: layer.color,
    fillColor: layer.fillColor,
    strokeColor: layer.strokeColor,
    fillOpacity: layer.fillOpacity,
    pointRadius: layer.pointRadius,
    linePattern: layer.linePattern,
    opacity: layer.opacity,
    strokeWidth: layer.strokeWidth,
    categorizedStyle: layer.categorizedStyle,
    graduatedStyle: layer.graduatedStyle,
    labels: layer.labels,
  });
}

export function buildLayerStylePatch(
  layer: DocumentLayer,
  payload: Record<string, unknown>,
): LayerDisplayPatch {
  if (!isPlainObject(payload)) throw new Error("样式参数格式无效");
  const hasStyleKey = Object.keys(payload).some(
    (key) => STYLE_KEYS.has(key) && payload[key] !== undefined,
  );
  if (!hasStyleKey) throw new Error("请至少提供一项样式参数");

  const patch = extractLayerDisplayPatch(layer);
  const availableFields = new Set(displayFields(layer));

  if (payload.mode !== undefined) {
    if (
      payload.mode !== "single" &&
      payload.mode !== "categorized" &&
      payload.mode !== "graduated" &&
      payload.mode !== "clear"
    ) {
      throw new Error("样式模式无效，可选 single、categorized、graduated 或 clear");
    }

    if (payload.mode === "clear") {
      patch.fillColor = undefined;
      patch.strokeColor = undefined;
      patch.fillOpacity = undefined;
      patch.pointRadius = undefined;
      patch.linePattern = undefined;
      patch.opacity = 1;
      patch.strokeWidth = undefined;
      patch.categorizedStyle = undefined;
      patch.graduatedStyle = undefined;
      patch.labels = undefined;
    } else if (payload.mode === "single") {
      patch.categorizedStyle = undefined;
      patch.graduatedStyle = undefined;
    } else if (payload.mode === "categorized") {
      if (typeof payload.field !== "string" || !payload.field.trim())
        throw new Error("分类样式必须指定有效字段");
      const field = payload.field.trim();
      if (!availableFields.has(field))
        throw new Error(`字段“${field}”不存在于当前图层`);
      patch.categorizedStyle = createCategorizedStyle(layer, field);
      patch.graduatedStyle = undefined;
    } else if (payload.mode === "graduated") {
      if (typeof payload.field !== "string" || !payload.field.trim())
        throw new Error("分级样式必须指定有效字段");
      const field = payload.field.trim();
      if (!availableFields.has(field))
        throw new Error(`字段“${field}”不存在于当前图层`);

      let method: GraduatedStyle["method"] = "equal_interval";
      if (payload.method !== undefined) {
        if (
          payload.method !== "equal_interval" &&
          payload.method !== "quantile" &&
          payload.method !== "manual"
        ) {
          throw new Error("分级方法无效，可选 equal_interval、quantile 或 manual");
        }
        method = payload.method;
      }

      let classes = 5;
      if (payload.classes !== undefined) {
        if (
          typeof payload.classes !== "number" ||
          !Number.isInteger(payload.classes) ||
          payload.classes < 1 ||
          payload.classes > 32
        ) {
          throw new Error("分级数量须为 1 至 32 的整数");
        }
        classes = payload.classes;
      }

      let manualBreaks: number[] = [];
      if (payload.breaks !== undefined) {
        if (
          !Array.isArray(payload.breaks) ||
          payload.breaks.some((item) => !isDisplayNumber(item))
        ) {
          throw new Error("分级断点须为有限数值数组");
        }
        manualBreaks = payload.breaks as number[];
      }

      patch.graduatedStyle = createGraduatedStyle(
        layer,
        field,
        method,
        classes,
        manualBreaks,
      );
      patch.categorizedStyle = undefined;
    }
  }

  if (payload.color !== undefined) {
    patch.color = parseHexColor(
      payload.color,
      "颜色格式无效，请使用 #RRGGBB 十六进制颜色",
    );
  }
  if (payload.fillColor !== undefined) {
    patch.fillColor =
      payload.fillColor === null
        ? undefined
        : parseHexColor(
            payload.fillColor,
            "填充颜色格式无效，请使用 #RRGGBB 十六进制颜色",
          );
  }
  if (payload.strokeColor !== undefined) {
    patch.strokeColor =
      payload.strokeColor === null
        ? undefined
        : parseHexColor(
            payload.strokeColor,
            "描边颜色格式无效，请使用 #RRGGBB 十六进制颜色",
          );
  }
  if (payload.opacity !== undefined) {
    patch.opacity = parseFiniteInRange(
      payload.opacity,
      0,
      1,
      "图层透明度须为 0 至 1 之间的数值",
    );
  }
  if (payload.fillOpacity !== undefined) {
    patch.fillOpacity = parseFiniteInRange(
      payload.fillOpacity,
      0,
      1,
      "填充透明度须为 0 至 1 之间的数值",
    );
  }
  if (payload.strokeWidth !== undefined) {
    patch.strokeWidth = parseFiniteInRange(
      payload.strokeWidth,
      0.5,
      20,
      "线宽须为 0.5 至 20 之间的数值",
    );
  }
  if (payload.pointRadius !== undefined) {
    patch.pointRadius = parseFiniteInRange(
      payload.pointRadius,
      1,
      30,
      "点半径须为 1 至 30 之间的数值",
    );
  }
  if (payload.linePattern !== undefined) {
    if (
      payload.linePattern !== "solid" &&
      payload.linePattern !== "dashed" &&
      payload.linePattern !== "dotted"
    ) {
      throw new Error("线型无效，可选 solid、dashed 或 dotted");
    }
    patch.linePattern = payload.linePattern;
  }

  if (payload.labels !== undefined) {
    if (payload.labels === null) {
      patch.labels = undefined;
    } else if (!isPlainObject(payload.labels)) {
      throw new Error("标注配置格式无效");
    } else {
      const labelCfg = payload.labels;
      if (typeof labelCfg.enabled !== "boolean") {
        throw new Error("标注配置缺少有效的 enabled 布尔值");
      }
      if (!labelCfg.enabled) {
        patch.labels = undefined;
      } else {
        const rawField =
          labelCfg.field !== undefined ? labelCfg.field : patch.labels?.field;
        if (typeof rawField !== "string" || !rawField.trim()) {
          throw new Error("启用标注时必须指定有效字段");
        }
        const field = rawField.trim();
        if (!availableFields.has(field)) {
          throw new Error(`标注字段“${field}”不存在于当前图层`);
        }
        const baseLabels =
          patch.labels && patch.labels.field === field
            ? patch.labels
            : createLayerLabels(field);
        const candidate = {
          field,
          fontSize:
            labelCfg.fontSize !== undefined
              ? labelCfg.fontSize
              : baseLabels.fontSize,
          color:
            labelCfg.color !== undefined
              ? parseHexColor(
                  labelCfg.color,
                  "标注颜色格式无效，请使用 #RRGGBB 十六进制颜色",
                )
              : baseLabels.color,
          haloColor:
            labelCfg.haloColor !== undefined
              ? parseHexColor(
                  labelCfg.haloColor,
                  "标注描边颜色格式无效，请使用 #RRGGBB 十六进制颜色",
                )
              : baseLabels.haloColor,
          haloWidth:
            labelCfg.haloWidth !== undefined
              ? labelCfg.haloWidth
              : baseLabels.haloWidth,
        };
        const normalized = normalizeLayerLabels(candidate);
        if (!normalized) {
          throw new Error("标注参数无效，字号须为 8 至 32 的整数且描边宽度须为 0 至 6");
        }
        patch.labels = normalized;
      }
    }
  }

  return patch;
}

export function applyFeatureAttributeUpdates(
  layer: DocumentLayer,
  updates: FeatureAttributeUpdate[],
): ApplyAttributeUpdatesResult {
  if (!Array.isArray(updates) || updates.length === 0) {
    throw new Error("属性更新列表不能为空");
  }
  if (updates.length > MAX_BATCH_FEATURES) {
    throw new Error(`单次属性更新不能超过 ${MAX_BATCH_FEATURES} 条`);
  }

  const featureIndexById = new Map<string, number>();
  layer.features.forEach((feature, index) => {
    featureIndexById.set(feature.id, index);
  });

  const nextFeatures = [...layer.features];
  const updatedIds = new Set<string>();
  const patchById = new Map<string, FeatureAttributePatchRecord>();
  const missingIds: string[] = [];
  const missingSet = new Set<string>();
  const fieldNames = [...displayFields(layer)];
  const fieldSet = new Set(fieldNames);
  const addedFields: string[] = [];

  for (const item of updates) {
    if (!isPlainObject(item)) {
      throw new Error("属性更新项格式无效");
    }
    const { featureId, set, unset } = item;
    if (typeof featureId !== "string" || !featureId.trim()) {
      throw new Error("属性更新项缺少有效的 featureId");
    }
    if (set !== undefined) {
      if (!isPlainObject(set)) {
        throw new Error("属性更新的 set 必须是键值对象");
      }
      const proto = Object.getPrototypeOf(set);
      if (proto !== Object.prototype && proto !== null) {
        const forbidden = "__proto__";
        throw new Error(`字段名“${forbidden}”无效`);
      }
    }
    if (
      unset !== undefined &&
      (!Array.isArray(unset) ||
        unset.some((key) => typeof key !== "string" || !key.trim()))
    ) {
      throw new Error("属性更新的 unset 必须是非空字段名数组");
    }

    const setEntries = set ? Object.entries(set) : [];
    const unsetKeys = unset ?? [];
    if (setEntries.length === 0 && unsetKeys.length === 0) {
      throw new Error("每条属性更新至少需包含 set 或 unset 操作");
    }

    for (const [key] of setEntries) {
      if (
        !key ||
        key.length > MAX_FIELD_NAME_LENGTH ||
        FORBIDDEN_KEYS.has(key)
      ) {
        throw new Error(`字段名“${key}”无效`);
      }
    }
    for (const key of unsetKeys) {
      if (FORBIDDEN_KEYS.has(key)) {
        throw new Error(`字段名“${key}”无效`);
      }
    }

    const index = featureIndexById.get(featureId);
    if (index === undefined) {
      if (!missingSet.has(featureId)) {
        missingSet.add(featureId);
        missingIds.push(featureId);
      }
      continue;
    }

    if (!patchById.has(featureId)) {
      patchById.set(featureId, {
        featureId,
        previousProperties: structuredClone(layer.features[index].properties),
        existed: true,
      });
    }

    const current = nextFeatures[index];
    const nextProperties: Record<string, unknown> = { ...current.properties };
    for (const [key, value] of setEntries) {
      nextProperties[key] = value === undefined ? null : structuredClone(value);
      if (!fieldSet.has(key)) {
        if (fieldNames.length >= MAX_FIELDS) {
          throw new Error(`图层字段数量不能超过 ${MAX_FIELDS} 个`);
        }
        fieldSet.add(key);
        fieldNames.push(key);
        addedFields.push(key);
      }
    }
    for (const key of unsetKeys) {
      delete nextProperties[key];
    }

    nextFeatures[index] = {
      ...current,
      properties: nextProperties,
    };
    updatedIds.add(featureId);
  }

  return {
    features: nextFeatures,
    fieldNames,
    updatedCount: updatedIds.size,
    missingIds,
    patchRecords: [...patchById.values()],
    addedFields,
  };
}

export function revertFeatureAttributePatch(
  currentFeatures: GeoFeature[],
  currentFieldNames: string[] | undefined,
  patchRecords: FeatureAttributePatchRecord[],
  addedFields?: string[],
): { features: GeoFeature[]; fieldNames: string[] } {
  const patchById = new Map<string, FeatureAttributePatchRecord>();
  for (const record of patchRecords) {
    if (!patchById.has(record.featureId)) {
      patchById.set(record.featureId, record);
    }
  }

  const features = currentFeatures.map((feature) => {
    const patch = patchById.get(feature.id);
    if (!patch || !patch.existed) return feature;
    return {
      ...feature,
      properties: structuredClone(patch.previousProperties),
    };
  });

  const presentKeys = new Set<string>();
  for (const feature of features) {
    for (const key of Object.keys(feature.properties)) {
      presentKeys.add(key);
    }
  }

  const removableAdded = new Set(addedFields ?? []);
  const fieldNames: string[] = [];
  const seenFields = new Set<string>();
  for (const name of currentFieldNames ?? []) {
    if (seenFields.has(name)) continue;
    if (removableAdded.has(name) && !presentKeys.has(name)) continue;
    seenFields.add(name);
    fieldNames.push(name);
  }
  for (const key of presentKeys) {
    if (!seenFields.has(key)) {
      seenFields.add(key);
      fieldNames.push(key);
    }
  }

  return { features, fieldNames };
}

export function applyFeatureDeletions(
  layer: DocumentLayer,
  featureIds: string[],
): ApplyFeatureDeletionsResult {
  if (!Array.isArray(featureIds) || featureIds.length === 0) {
    throw new Error("待删除要素列表不能为空");
  }
  if (featureIds.length > MAX_BATCH_FEATURES) {
    throw new Error(`单次删除要素不能超过 ${MAX_BATCH_FEATURES} 个`);
  }

  const existingIds = new Set(layer.features.map((feature) => feature.id));
  const deleteSet = new Set<string>();
  const missingIds: string[] = [];
  const missingSet = new Set<string>();

  for (const id of featureIds) {
    if (typeof id !== "string" || !id.trim()) {
      throw new Error("待删除要素 ID 必须为非空字符串");
    }
    if (existingIds.has(id)) {
      deleteSet.add(id);
    } else if (!missingSet.has(id)) {
      missingSet.add(id);
      missingIds.push(id);
    }
  }

  const deletedFeatures: DeletedFeatureRecord[] = [];
  let features: GeoFeature[];
  if (deleteSet.size > 0) {
    features = [];
    layer.features.forEach((feature, index) => {
      if (deleteSet.has(feature.id)) {
        deletedFeatures.push({
          feature: structuredClone(feature),
          originalIndex: index,
        });
      } else {
        features.push(feature);
      }
    });
  } else {
    features = layer.features;
  }

  return {
    features,
    deletedCount: deletedFeatures.length,
    missingIds,
    deletedFeatures,
  };
}

function isDeletedFeatureRecord(
  item: DeletedFeatureRecord | GeoFeature,
): item is DeletedFeatureRecord {
  return "feature" in item && isPlainObject(item.feature);
}

export function revertFeatureDeletionPatch(
  currentFeatures: GeoFeature[],
  deletedFeatures: ReadonlyArray<DeletedFeatureRecord | GeoFeature>,
): GeoFeature[] {
  if (deletedFeatures.length === 0) return currentFeatures;

  const seenIds = new Set(currentFeatures.map((feature) => feature.id));
  const withIndex: Array<{ feature: GeoFeature; originalIndex: number; order: number }> = [];
  const withoutIndex: GeoFeature[] = [];

  deletedFeatures.forEach((item, order) => {
    const feature = isDeletedFeatureRecord(item) ? item.feature : item;
    if (!feature || typeof feature.id !== "string" || !feature.id || seenIds.has(feature.id)) {
      return;
    }
    seenIds.add(feature.id);
    const originalIndex = isDeletedFeatureRecord(item) ? item.originalIndex : undefined;
    if (
      typeof originalIndex === "number" &&
      Number.isInteger(originalIndex) &&
      originalIndex >= 0
    ) {
      withIndex.push({ feature, originalIndex, order });
    } else {
      withoutIndex.push(feature);
    }
  });

  if (withIndex.length === 0 && withoutIndex.length === 0) {
    return currentFeatures;
  }

  withIndex.sort((a, b) => a.originalIndex - b.originalIndex || a.order - b.order);
  const result = [...currentFeatures];
  for (const { feature, originalIndex } of withIndex) {
    const insertAt = Math.min(originalIndex, result.length);
    result.splice(insertAt, 0, structuredClone(feature));
  }
  for (const feature of withoutIndex) {
    result.push(structuredClone(feature));
  }
  return result;
}

export function summarizeLayerForAgent(layer: DocumentLayer): AgentContextLayerSummary {
  const fields = displayFields(layer);
  const geometryType =
    layer.geometryType ??
    layer.features.find((f) => f.geometry)?.geometry?.type ??
    "Unknown";
  return {
    id: layer.id,
    name: layer.displayName ?? layer.name,
    visible: layer.visible,
    featureCount: layer.features.length,
    geometryType,
    fields,
    dirty: layer.dirty,
  };
}

function formatListPreview(items: string[], limit: number): string {
  if (items.length === 0) return "无";
  if (items.length <= limit) return items.join(", ");
  return `${items.slice(0, limit).join(", ")} … (共 ${items.length} 项)`;
}

export function formatAgentContextPrompt(
  snapshot: AgentContextSnapshot,
  mode: "full" | "selection" | "layers",
): string {
  if (mode === "layers") {
    if (snapshot.layers.length === 0) {
      return "[zGIS 图层清单] 当前工作区暂无图层。";
    }
    const lines = [`[zGIS 图层清单 (${snapshot.layers.length})]`];
    for (const layer of snapshot.layers) {
      const flags = [
        layer.visible ? "可见" : "隐藏",
        layer.dirty ? "未保存" : null,
        snapshot.activeLayer?.id === layer.id ? "当前" : null,
      ].filter(Boolean);
      lines.push(
        `- ${layer.name} (id=${layer.id}, ${layer.geometryType}, ${layer.featureCount}要素, ${flags.join("/")})`,
      );
    }
    return lines.join("\n");
  }

  if (mode === "selection") {
    if (!snapshot.activeLayer || snapshot.selectedFeatureIds.length === 0) {
      return "[zGIS 选中要素] 当前未选中任何要素。";
    }
    return [
      "[zGIS 选中要素]",
      `当前图层: ${snapshot.activeLayer.name} (id=${snapshot.activeLayer.id})`,
      `选中要素(${snapshot.selectedFeatureIds.length}): ${formatListPreview(snapshot.selectedFeatureIds, 20)}`,
    ].join("\n");
  }

  const lines = ["[zGIS 当前上下文]"];
  if (snapshot.activeLayer) {
    const active = snapshot.activeLayer;
    const flags = [
      active.visible ? "可见" : "隐藏",
      active.dirty ? "未保存" : null,
    ].filter(Boolean);
    lines.push(
      `当前图层: ${active.name} (id=${active.id}, ${active.geometryType}, ${active.featureCount}要素, ${flags.join("/")})`,
    );
    lines.push(`字段(${active.fields.length}): ${formatListPreview(active.fields, 25)}`);
  } else {
    lines.push("当前图层: 无");
  }
  if (snapshot.selectedFeatureIds.length > 0) {
    lines.push(
      `已选中要素(${snapshot.selectedFeatureIds.length}): ${formatListPreview(snapshot.selectedFeatureIds, 12)}`,
    );
  }
  if (
    snapshot.viewportBbox &&
    snapshot.viewportBbox.length === 4 &&
    snapshot.viewportBbox.every(Number.isFinite)
  ) {
    const [w, s, e, n] = snapshot.viewportBbox;
    lines.push(
      `视口范围(WGS84): [${w.toFixed(5)}, ${s.toFixed(5)}, ${e.toFixed(5)}, ${n.toFixed(5)}]`,
    );
  }
  const layerListText = formatListPreview(
    snapshot.layers.map((l) => `${l.name}(id=${l.id}, ${l.featureCount})`),
    12,
  );
  lines.push(`工作区图层(${snapshot.layers.length}): ${layerListText}`);
  return lines.join("\n");
}

export function formatByteSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  let value = bytes;
  let index = 0;
  while (value >= 1024 && index < units.length - 1) {
    value /= 1024;
    index++;
  }
  return index === 0 ? `${Math.round(value)} B` : `${value.toFixed(1)} ${units[index]}`;
}

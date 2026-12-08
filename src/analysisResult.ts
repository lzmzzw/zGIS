import { getAnalysisToolMeta } from "./analysisToolMeta";
import type { GeoFeature } from "./domain/types";

/** Copy-preserving tools return workspace ids; restore file ids before re-importing a result. */
export function restoreAnalysisSourceIds(operation: string, result: Record<string, unknown>, input: GeoFeature[]): Record<string, unknown> {
  if (!["clean_geometries", "extract_by_attribute"].includes(operation) || !Array.isArray(result.features)) return result;
  const sources = new Map(input.map(feature => [feature.id, feature]));
  return { ...result, features: result.features.map(raw => {
    const feature = { ...(raw as Record<string, unknown>) };
    const source = sources.get(String(feature.id));
    if (!source) throw new Error("分析结果包含未知来源要素");
    if (source.sourceFeatureId === undefined) delete feature.id;
    else feature.id = source.sourceFeatureId;
    return feature;
  }) };
}

export interface AnalysisDetail {
  label: string;
  value: string;
  translate?: boolean;
}
export interface AnalysisExplanation {
  details: AnalysisDetail[];
  warnings: string[];
  removed?: { index: number; reason: string }[];
}
interface AnalysisContext {
  operation: string;
  parameters: Record<string, unknown>;
  selectedOnly: boolean;
  inputCount: number;
  targetCount?: number;
}
const models: Record<string, string> = {
  local_equirectangular_approximation: "局部等距圆柱近似",
  WGS84_ellipsoidal_geodesic: "WGS84 椭球测地距离",
  point_geodesic_other_pair_local_approximation:
    "点对使用椭球距离，其他几何对使用局部近似",
  "WGS84 planar": "WGS84 经纬度平面关系",
};
const parameterLabels: Record<string, string> = {
  distanceMeters: "缓冲距离（米）",
  toleranceMeters: "简化容差（米）",
  groupBy: "分组字段",
  predicate: "空间关系",
};
const predicates: Record<string, string> = {
  intersects: "相交或接触",
  within: "输入在目标内部",
  contains: "输入包含目标",
  touches: "仅边界接触",
  disjoint: "与全部目标不相交",
};
function object(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}
function count(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

/** Only known result metadata and tool parameters enter this presentation model. */
export function explainAnalysisResult(
  raw: unknown,
  context: AnalysisContext,
): AnalysisExplanation {
  const result = object(raw);
  const analysis = object(result.analysis);
  const tool = getAnalysisToolMeta(context.operation);
  const details: AnalysisDetail[] = [];
  const warnings: string[] = [];
  const addCount = (label: string, value: unknown) => {
    if (count(value)) details.push({ label, value: String(value) });
  };
  details.push({
    label: "输入范围",
    value: context.selectedOnly ? "仅选中要素" : "当前已加载要素",
    translate: true,
  });
  addCount("输入要素", context.inputCount);
  if (tool?.requiresTarget) addCount("目标要素", context.targetCount);
  if (result.type === "FeatureCollection" && Array.isArray(result.features))
    addCount("输出要素", result.features.length);
  const model = analysis.distanceModel ?? result.relationModel;
  if (typeof model === "string" && models[model]) {
    details.push({ label: "计算模型", value: models[model], translate: true });
    if (model.includes("approximation"))
      warnings.push(
        "结果包含局部平面近似，请结合数据范围核对，不用于高精度测量。",
      );
  }
  if (analysis.units === "meters")
    details.push({ label: "距离单位", value: "米", translate: true });
  if (analysis.aggregationScope === "target_features_per_source") {
    if (analysis.numericPrecision === "approximate_non_financial")
      warnings.push("聚合使用带补偿求和的浮点近似，不用于要求精确小数的财务结算。");
    warnings.push("聚合按每个输入的匹配目标要素计算，MultiPoint 只计一个目标要素；无匹配时计数为 0，数值指标为空值。");
    if (analysis.overlapPolicy === "targets_may_contribute_to_multiple_sources")
      warnings.push("同一目标可计入多个输入区域，各区域合计不等于全图唯一总量。");
    const mappings = Object.entries(object(analysis.aggregationFields))
      .filter((entry): entry is [string, string] => typeof entry[1] === "string")
      .slice(0, 8);
    if (mappings.length) details.push({ label: "聚合输出字段", value: mappings.map(([name, field]) => `${name} → ${field}`).join("; ") });
  }
  addCount("移除要素", analysis.removedCount);
  if (analysis.removedTruncated === true)
    warnings.push("移除明细仅包含部分要素，移除总数以统计值为准。");
  // No source ids, paths, database identities or unrelated form parameters.
  for (const key of tool?.parameters ?? []) {
    const value = context.parameters[key];
    if (
      (key === "distanceMeters" || key === "toleranceMeters") &&
      typeof value === "number" &&
      Number.isFinite(value)
    )
      details.push({ label: parameterLabels[key], value: String(value) });
    else if (key === "groupBy" && typeof value === "string")
      details.push({ label: parameterLabels[key], value });
    else if (
      key === "predicate" &&
      typeof value === "string" &&
      predicates[value]
    )
      details.push({
        label: parameterLabels[key],
        value: predicates[value],
        translate: true,
      });
  }
  if (Array.isArray(result.checks))
    warnings.push(
      "检查仅覆盖列出的检查项；无效几何不参与成对检查，未检查面缝隙或共享边界一致性。",
    );
  const removed = Array.isArray(analysis.removed)
    ? analysis.removed.slice(0, 100).flatMap((item) => {
        const entry = object(item);
        return count(entry.featureIndex) && typeof entry.reason === "string"
          ? [{ index: entry.featureIndex, reason: entry.reason }]
          : [];
      })
    : undefined;
  return { details, warnings, ...(removed ? { removed } : {}) };
}

/** Canonical phrases remain translatable when the UI locale changes. */
export function analysisLayerNotes(explanation: AnalysisExplanation): string[] {
  return [
    ...explanation.details
      .filter(({ label }) =>
        ["计算模型", "距离单位", "移除要素", "聚合输出字段"].includes(label),
      )
      .map(({ label, value }) => `${label}：${value}`),
    ...explanation.warnings,
  ];
}

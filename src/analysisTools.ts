import generatedCatalog from "./generated/analysis-catalog.json" with { type: "json" };
import {
  analysisToolCategories,
  analysisToolMeta,
  type AnalysisGeometryKind,
  type AnalysisParameter,
} from "./analysisToolMeta";

export { analysisToolCategories, type AnalysisGeometryKind, type AnalysisParameter };

export interface AnalysisParameterSchema {
  properties: Record<
    string,
    { type?: string; exclusiveMinimum?: number; maximum?: number } | undefined
  >;
  required: string[];
}

export interface AnalysisTool {
  id: string;
  label: string;
  category: string;
  description: string;
  keywords: string[];
  requiresTarget: boolean;
  sourceKinds: AnalysisGeometryKind[];
  targetKinds?: AnalysisGeometryKind[];
  metric: boolean;
  parameters: AnalysisParameter[];
  help: string;
  report?: boolean;
  parameterSchema: AnalysisParameterSchema;
}

type AnalysisContract = Pick<
  AnalysisTool,
  | "id"
  | "requiresTarget"
  | "sourceKinds"
  | "targetKinds"
  | "metric"
  | "parameters"
  | "report"
  | "parameterSchema"
> & { gui: boolean };
const contracts = new Map(
  (generatedCatalog as AnalysisContract[]).map((spec) => [spec.id, spec]),
);

// Presentation copy stays localizable; behavior comes exclusively from the Rust registry.
export const analysisTools: AnalysisTool[] = analysisToolMeta.map((copy) => {
  const spec = contracts.get(copy.id);
  if (!spec?.gui) throw new Error(`Missing GUI analysis contract: ${copy.id}`);
  return {
    ...copy,
    requiresTarget: spec.requiresTarget,
    sourceKinds: spec.sourceKinds,
    ...(spec.targetKinds ? { targetKinds: spec.targetKinds } : {}),
    metric: spec.metric,
    parameters: spec.parameters,
    parameterSchema: spec.parameterSchema,
    ...(spec.report ? { report: true } : {}),
  };
});

export function validAnalysisNumber(
  tool: AnalysisTool,
  key: AnalysisParameter,
  input: string,
): boolean {
  const schema = tool.parameterSchema.properties[key];
  const value = Number(input);
  return (
    schema?.type === "number" &&
    input.trim() !== "" &&
    Number.isFinite(value) &&
    (schema.exclusiveMinimum === undefined ||
      value > schema.exclusiveMinimum) &&
    (schema.maximum === undefined || value <= schema.maximum)
  );
}

export function getAnalysisTool(id: string): AnalysisTool | undefined {
  return analysisTools.find((tool) => tool.id === id);
}

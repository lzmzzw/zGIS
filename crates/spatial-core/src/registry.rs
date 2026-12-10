//! 分析能力唯一目录；纯参数、GUI 选择限制与宿主来源引用分离。
use serde_json::{json, Value};

pub const DEFAULT_PREDICATE: &str = "intersects";

macro_rules! define_operations {
    ($($variant:ident => $id:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Operation { $($variant,)+ }
        impl Operation {
            pub fn id(self) -> &'static str {
                match self { $(Self::$variant => $id,)+ }
            }
        }
    };
}

define_operations! {
    FieldStatistics => "field_statistics",
    ExtractByAttribute => "extract_by_attribute",
    CleanGeometries => "clean_geometries",
    SpatialQuery => "spatial_query",
    SpatialJoin => "spatial_join",
    Nearest => "nearest",
    TopologyCheck => "topology_check",
    Buffer => "buffer",
    Clip => "clip",
    Dissolve => "dissolve",
    LayerSummary => "layer_summary",
    Intersection => "intersection",
    Difference => "difference",
    SymmetricDifference => "symmetric_difference",
    Centroid => "centroid",
    PointOnSurface => "point_on_surface",
    ConvexHull => "convex_hull",
    Envelope => "envelope",
    MultipartToSingleparts => "multipart_to_singleparts",
    ExtractVertices => "extract_vertices",
    PolygonToLines => "polygon_to_lines",
    Simplify => "simplify",
    GeometryAttributes => "geometry_attributes",
    CountPoints => "count_points",
    Merge => "merge",
    CalculateField => "calculate_field",
    FixGeometries => "fix_geometries",
    Union => "union",
    TableJoin => "table_join",
    SplitByAttribute => "split_by_attribute",
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetRequirement {
    None,
    Optional,
    Required,
}

macro_rules! define_parameters {
    ($($variant:ident => ($key:literal, $req:expr)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug)]
        pub enum Parameter { $($variant,)+ }
        impl Parameter {
            pub fn key(self) -> &'static str {
                match self { $(Self::$variant => $key,)+ }
            }
            pub fn required(self) -> bool {
                match self { $(Self::$variant => $req,)+ }
            }
        }
    };
}

define_parameters! {
    Aggregations => ("aggregations", false),
    Metrics => ("metrics", true),
    StatisticsGroupBy => ("groupBy", false),
    Condition => ("condition", true),
    Predicate => ("predicate", false),
    Bbox => ("bbox", false),
    DistanceMeters => ("distanceMeters", true),
    ToleranceMeters => ("toleranceMeters", true),
    GroupBy => ("groupBy", false),
    OutputField => ("outputField", true),
    Expression => ("expression", true),
    OverwriteExisting => ("overwriteExisting", false),
    OnError => ("onError", false),
    InvalidPolicy => ("invalidPolicy", false),
    SourceField => ("sourceField", true),
    TargetField => ("targetField", true),
    JoinType => ("joinType", false),
    MatchStrategy => ("matchStrategy", false),
    TargetFields => ("targetFields", false),
    Prefix => ("prefix", false),
    CaseSensitive => ("caseSensitive", false),
    CoerceStringNumber => ("coerceStringNumber", false),
    SplitField => ("field", true),
    MaxGroups => ("maxGroups", false),
}

fn enum_schema(values: &[&str], default: &str) -> Value {
    json!({"type": "string", "enum": values, "default": default})
}
fn bool_schema(default: bool) -> Value {
    json!({"type": "boolean", "default": default})
}
fn field_name_schema() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": 256})
}
fn is_valid_field_name(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.is_empty() && s.chars().count() <= 256)
}
fn validate_enum(value: &Value, schema: &Value, type_err: &str, val_err: &str) -> Result<(), String> {
    value.as_str().ok_or(type_err)?;
    if !schema["enum"].as_array().unwrap().contains(value) {
        return Err(val_err.into());
    }
    Ok(())
}

impl Parameter {
    pub fn schema(self) -> Value {
        match self {
            Self::Metrics | Self::Aggregations => crate::statistics::metrics_schema(),
            Self::Condition => crate::attributes::condition_schema(),
            Self::StatisticsGroupBy
            | Self::OutputField
            | Self::SourceField
            | Self::TargetField
            | Self::SplitField => field_name_schema(),
            Self::Predicate => enum_schema(
                &["intersects", "within", "contains", "touches", "disjoint"],
                DEFAULT_PREDICATE,
            ),
            Self::Bbox => json!({"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4}),
            Self::DistanceMeters | Self::ToleranceMeters => {
                json!({"type": "number", "exclusiveMinimum": 0, "maximum": 100000})
            }
            Self::GroupBy => json!({"type": "string", "minLength": 1}),
            Self::Expression => json!({"type": "string", "minLength": 1, "maxLength": crate::expression::MAX_EXPRESSION_CHARS}),
            Self::OverwriteExisting | Self::CoerceStringNumber => bool_schema(false),
            Self::CaseSensitive => bool_schema(true),
            Self::OnError => enum_schema(&["fail", "null"], "fail"),
            Self::InvalidPolicy => enum_schema(&["drop", "keep", "fail"], "drop"),
            Self::JoinType => enum_schema(&["left", "inner"], "left"),
            Self::MatchStrategy => enum_schema(&["first", "all"], "first"),
            Self::TargetFields => json!({"type": "array", "items": field_name_schema(), "minItems": 1, "maxItems": 256}),
            Self::Prefix => json!({"type": "string", "maxLength": 64, "default": "join_"}),
            Self::MaxGroups => json!({"type": "integer", "minimum": 1, "maximum": crate::split::MAX_SPLIT_GROUPS, "default": 200}),
        }
    }

    fn validate(self, value: &Value) -> Result<(), String> {
        match self {
            Self::Metrics | Self::Aggregations => crate::statistics::parse_metrics(value).map(|_| ()),
            Self::Condition => crate::attributes::validate_condition(value),
            Self::StatisticsGroupBy => is_valid_field_name(value)
                .then_some(())
                .ok_or_else(|| "统计分组字段长度必须为1至256".into()),
            Self::OutputField | Self::SourceField | Self::TargetField | Self::SplitField => {
                is_valid_field_name(value)
                    .then_some(())
                    .ok_or_else(|| "字段名称长度必须为 1 至 256".into())
            }
            Self::Predicate => validate_enum(value, &self.schema(), "predicate 必须为字符串", "不支持的空间谓词"),
            Self::OnError | Self::InvalidPolicy | Self::JoinType | Self::MatchStrategy => {
                validate_enum(value, &self.schema(), "枚举参数必须为字符串", "不支持的参数枚举值")
            }
            Self::Bbox => {
                let schema = self.schema();
                let (min, max) = (
                    schema["minItems"].as_u64().unwrap() as usize,
                    schema["maxItems"].as_u64().unwrap() as usize,
                );
                value
                    .as_array()
                    .is_some_and(|a| {
                        a.len() >= min
                            && a.len() <= max
                            && a.iter().all(|n| n.as_f64().is_some_and(f64::is_finite))
                    })
                    .then_some(())
                    .ok_or_else(|| "bbox 必须有四个数值".into())
            }
            Self::DistanceMeters | Self::ToleranceMeters => {
                let schema = self.schema();
                let (min, max) = (
                    schema["exclusiveMinimum"].as_f64().unwrap(),
                    schema["maximum"].as_f64().unwrap(),
                );
                value
                    .as_f64()
                    .is_some_and(|n| n.is_finite() && n > min && n <= max)
                    .then_some(())
                    .ok_or_else(|| {
                        match self {
                            Self::DistanceMeters => "distanceMeters 必须 > 0 且 <= 100000",
                            _ => "toleranceMeters 必须 > 0 且 <= 100000",
                        }
                        .into()
                    })
            }
            Self::GroupBy => {
                let min_len = self.schema()["minLength"].as_u64().unwrap() as usize;
                value
                    .as_str()
                    .is_some_and(|s| s.chars().count() >= min_len)
                    .then_some(())
                    .ok_or_else(|| "groupBy 必须是非空字符串".into())
            }
            Self::Expression => {
                let expr = value
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("expression 必须是非空字符串")?;
                crate::expression::validate_expression(expr)
            }
            Self::OverwriteExisting | Self::CaseSensitive | Self::CoerceStringNumber => value
                .is_boolean()
                .then_some(())
                .ok_or_else(|| "布尔参数必须为 true 或 false".into()),
            Self::TargetFields => {
                let arr = value.as_array().ok_or("targetFields 必须为非空字符串数组")?;
                if arr.is_empty() || arr.len() > 256 || !arr.iter().all(is_valid_field_name) {
                    return Err("targetFields 必须为 1 至 256 个有效字段名".into());
                }
                Ok(())
            }
            Self::Prefix => value
                .as_str()
                .is_some_and(|s| s.chars().count() <= 64)
                .then_some(())
                .ok_or_else(|| "prefix 必须为长度不超过 64 的字符串".into()),
            Self::MaxGroups => value
                .as_u64()
                .is_some_and(|n| (1..=crate::split::MAX_SPLIT_GROUPS as u64).contains(&n))
                .then_some(())
                .ok_or_else(|| "maxGroups 必须为 1 至 1000 的整数".into()),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ResultKind {
    Table,
    Features,
    Report,
}

/// 几何种类字段仅限定 GUI 图层选择；算法仍执行自身的实际几何检查。
pub struct AnalysisSpec {
    pub operation: Operation,
    pub description: &'static str,
    pub target: TargetRequirement,
    pub parameters: &'static [Parameter],
    pub gui: bool,
    pub source_kinds: &'static [&'static str],
    pub target_kinds: &'static [&'static str],
    pub metric: bool,
    pub result_kind: ResultKind,
}

impl AnalysisSpec {
    pub fn id(&self) -> &'static str {
        self.operation.id()
    }
    pub fn parameter_schema(&self) -> Value {
        let properties: serde_json::Map<String, Value> = self
            .parameters
            .iter()
            .map(|p| (p.key().into(), p.schema()))
            .collect();
        let required: Vec<_> = self
            .parameters
            .iter()
            .filter(|p| p.required())
            .map(|p| p.key())
            .collect();
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
    }
    pub fn validate(&self, args: &Value) -> Result<(), String> {
        let object = args.as_object().ok_or("参数必须为对象")?;
        for key in object.keys() {
            if !self.parameters.iter().any(|p| p.key() == key) {
                return Err(format!("未知参数: {key}"));
            }
        }
        for parameter in self.parameters {
            if let Some(value) = object.get(parameter.key()) {
                parameter.validate(value)?;
            } else if parameter.required() {
                parameter.validate(&Value::Null)?;
            }
        }
        Ok(())
    }
    pub fn execute(
        &self,
        args: &Value,
        source: &[Value],
        target: Option<&[Value]>,
    ) -> Result<Value, String> {
        crate::checkpoint()?;
        self.validate(args)?;
        crate::spatial::execute_operation(self.operation, args, source, target)
    }
    pub(crate) fn execute_validated(
        &self,
        args: &Value,
        source: &[Value],
        target: Option<&[Value]>,
    ) -> Result<Value, String> {
        crate::checkpoint()?;
        self.validate(args)?;
        crate::spatial::execute_operation_validated(self.operation, args, source, target)
    }
}

const ALL: &[&str] = &["point", "line", "polygon"];
const ALL_OR_NONE: &[&str] = &["point", "line", "polygon", "none"];
const LINE_POLY: &[&str] = &["line", "polygon"];
const POLY: &[&str] = &["polygon"];
const PT: &[&str] = &["point"];
const NONE: &[&str] = &[];

macro_rules! spec {
    ($op:ident, $desc:expr, $target:ident, [$($param:ident),*], $gui:expr, $src:expr, $tgt:expr, $metric:expr, $res:ident) => {
        AnalysisSpec {
            operation: Operation::$op,
            description: $desc,
            target: TargetRequirement::$target,
            parameters: &[$(Parameter::$param),*],
            gui: $gui,
            source_kinds: $src,
            target_kinds: $tgt,
            metric: $metric,
            result_kind: ResultKind::$res,
        }
    };
}

pub static ANALYSES: &[AnalysisSpec] = &[
    spec!(CleanGeometries, "移除空/无效几何并报告总数及原因预览；生成独立结果，保留有效要素",
        None, [], true, ALL, NONE, false, Features),
    spec!(SpatialQuery, "空间谓词查询；bbox与target二选一；经纬度平面关系，禁止跨日期变更线",
        Optional, [Predicate, Bbox], true, ALL, ALL, false, Features),
    spec!(SpatialJoin, "空间关联，保留源属性并附加匹配目标",
        Required, [Predicate, Aggregations], true, ALL, ALL, false, Features),
    spec!(Nearest, "点对采用 WGS84 椭球测地距离；其他几何采用成对局部等距圆柱近似",
        Required, [], true, ALL, ALL, true, Features),
    spec!(TopologyCheck, "检查无效几何、重复几何及面重叠，返回有界报告",
        None, [], true, ALL, NONE, false, Report),
    spec!(Buffer, "局部等距圆柱近似米制缓冲，限局部低中纬度数据",
        None, [DistanceMeters], true, ALL, NONE, true, Features),
    spec!(Clip, "面与面裁剪",
        Required, [], true, ALL, POLY, false, Features),
    spec!(Dissolve, "合并面几何，可按字段类型和值分组",
        None, [GroupBy], true, POLY, NONE, false, Features),
    spec!(LayerSummary, "图层几何、属性、范围摘要",
        None, [], true, ALL, NONE, false, Report),
    spec!(Intersection, "面相交，逐对保留源属性与 target_ 前缀目标属性",
        Required, [], true, ALL, POLY, false, Features),
    spec!(Difference, "面差集，保留源属性",
        Required, [], true, ALL, POLY, false, Features),
    spec!(SymmetricDifference, "面对称差，分别保留两侧属性",
        Required, [], true, POLY, POLY, false, Features),
    spec!(Centroid, "每个要素的平面质心，可能位于面外",
        None, [], true, ALL, NONE, false, Features),
    spec!(PointOnSurface, "每个要素的表面代表点",
        None, [], true, POLY, NONE, false, Features),
    spec!(ConvexHull, "每个要素的凸包，退化结果为点或线",
        None, [], true, ALL, NONE, false, Features),
    spec!(Envelope, "每个要素的轴对齐包络，退化结果为点或线",
        None, [], true, ALL, NONE, false, Features),
    spec!(MultipartToSingleparts, "多部件转单部件，保留属性并移除旧 ID",
        None, [], true, ALL, NONE, false, Features),
    spec!(ExtractVertices, "提取顶点，面环不重复末尾闭合点，保留部件/环/节点索引",
        None, [], true, ALL, NONE, false, Features),
    spec!(PolygonToLines, "面边界转多线，包含洞",
        None, [], true, POLY, NONE, false, Features),
    spec!(Simplify, "Douglas–Peucker 近似米制简化；无效结果拒绝",
        None, [ToleranceMeters], true, LINE_POLY, NONE, true, Features),
    spec!(GeometryAttributes, "添加近似平方米面积及米制长度（面包含洞周长），冲突字段加下划线",
        None, [], true, ALL, NONE, true, Features),
    spec!(CountPoints, "面内点计数，包含边界，多点按每个点计数",
        Required, [], true, POLY, PT, false, Features),
    spec!(Merge, "合并两层要素，保留属性并移除旧 ID",
        Required, [], true, ALL, ALL, false, Features),
    spec!(ExtractByAttribute, "按结构化属性条件提取完整要素副本；严格类型、区分大小写，保留身份和XYZ；要求有效几何",
        None, [Condition], true, ALL, NONE, false, Features),
    spec!(FieldStatistics, "按单字段分组统计，最多8指标和1000组；严格数值类型，返回只读表格；要求有效几何",
        None, [StatisticsGroupBy, Metrics], true, ALL, NONE, false, Table),
    spec!(CalculateField, "使用有界安全表达式计算派生属性字段；支持四则逻辑、几何内置变量与白名单函数，不修改原几何",
        None, [OutputField, Expression, OverwriteExisting, OnError], false, ALL, NONE, false, Features),
    spec!(FixGeometries, "确定性修复重复顶点、未闭合环、环方向与自交面；无法修复的退化几何按策略丢弃、保留或报错",
        None, [InvalidPolicy], true, ALL, NONE, false, Features),
    spec!(Union, "面与面全联合叠置，输出无重叠拼图，分别保留相交双侧及各自差集属性",
        Required, [], true, POLY, POLY, false, Features),
    spec!(TableJoin, "按属性字段等值连接目标图层或无几何属性表；支持左连接、内连接、首匹配与全匹配",
        Required, [SourceField, TargetField, JoinType, MatchStrategy, TargetFields, Prefix, CaseSensitive, CoerceStringNumber], false, ALL, ALL_OR_NONE, false, Features),
    spec!(SplitByAttribute, "按单属性字段严格类型分组并生成跨平台安全文件名预览报告，不写文件",
        None, [SplitField, MaxGroups], false, ALL, NONE, false, Table),
];

pub fn find(id: &str) -> Option<&'static AnalysisSpec> {
    ANALYSES.iter().find(|s| s.id() == id)
}

pub fn metadata() -> Vec<Value> {
    ANALYSES
        .iter()
        .map(|s| {
            let mut value = json!({
                "id": s.id(),
                "description": s.description,
                "gui": s.gui,
                "requiresTarget": s.target != TargetRequirement::None,
                "sourceKinds": s.source_kinds,
                "metric": s.metric,
                "parameters": s.parameters.iter().filter(|p| !matches!(p, Parameter::Bbox)).map(|p| p.key()).collect::<Vec<_>>(),
                "parameterSchema": s.parameter_schema(),
                "resultKind": match s.result_kind {
                    ResultKind::Features => "features",
                    ResultKind::Report => "report",
                    ResultKind::Table => "table",
                }
            });
            if !s.target_kinds.is_empty() {
                value["targetKinds"] = json!(s.target_kinds);
            }
            if matches!(s.result_kind, ResultKind::Report | ResultKind::Table) {
                value["report"] = json!(true);
            }
            value
        })
        .collect()
}

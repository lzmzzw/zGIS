//! 纯 Rust、WASM 兼容的中英双语 + GIS 同义词工具检索引擎。
//! 无文件系统、网络或平台依赖，供桌面宿主与浏览器共享。

use crate::registry;
use serde::Serialize;
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolSearchEntry {
    pub name: String,
    pub zh_title: String,
    pub en_title: String,
    pub category: String,
    pub risk_level: String,
    pub description: String,
    pub zh_keywords: Vec<String>,
    pub en_keywords: Vec<String>,
    pub synonyms: Vec<String>,
    pub input_kinds: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SearchRequest {
    pub query: String,
    pub category: Option<String>,
    pub level: Option<String>,
    pub active_geometry_kind: Option<String>,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    pub name: String,
    pub score: u32,
    pub zh_title: String,
    pub en_title: String,
    pub category: String,
    pub risk_level: String,
    pub description: String,
    pub matched_terms: Vec<String>,
}

/// 内置 GIS 中英同义词组；同组词元互为语义扩展。
const SYNONYM_GROUPS: &[&[&str]] = &[
    &["缓冲", "缓冲区", "缓冲分析", "外扩", "辐射范围", "周边范围", "buffer", "buffering"],
    &["裁剪", "裁切", "截断", "剪切", "抠图", "点裁剪", "线裁剪", "clip", "clipping", "crop"],
    &["融合", "图斑融合", "消除边界", "聚合面", "按字段合并", "dissolve"],
    &["合并图层", "图层合并", "要素合并", "合并两层", "合图", "拼接", "追加合并", "merge", "append", "combine"],
    &["相交", "求交", "叠置", "叠加", "交集", "重叠区域", "公共区域", "intersection", "intersect", "overlay"],
    &["擦除", "差集", "挖空", "镂空", "减去", "扣除", "剔除区域", "difference", "erase", "subtract"],
    &["对称差", "异或", "双向差集", "非重叠区域", "互补区域", "symmetric_difference", "symdiff", "xor"],
    &[
        "空间查询", "空间筛选", "空间过滤", "空间谓词", "范围查询", "包含查询", "相交查询",
        "落入", "落在范围内", "spatial_query", "intersects", "within", "contains", "touches",
        "disjoint",
    ],
    &["空间连接", "空间关联", "属性挂接", "空间挂接", "空间聚合", "关联属性", "附加属性", "spatial_join", "sjoin"],
    &["最近邻", "最近距离", "邻近分析", "最近要素", "距离最近", "找最近", "nearest", "nearest_neighbor", "closest", "proximity"],
    &["点计数", "统计点数", "面内点数", "面内点计数", "点数统计", "多少个点", "落入点数", "count_points", "point_in_polygon", "pip"],
    &["质心", "中心点", "重心", "几何中心", "面转点", "centroid", "center"],
    &["表面点", "内部点", "面内代表点", "面内点", "保证面内", "代表点", "point_on_surface", "interior_point", "representative_point"],
    &["凸包", "最小凸多边形", "凸壳", "外凸包", "convex_hull", "hull"],
    &["外接矩形", "包络框", "包络矩形", "外包框", "边界框", "最小外接框", "envelope", "bbox", "bounding_box", "bounds"],
    &["多部件转单部件", "多部件", "单部件", "打散", "炸开", "拆分多部件", "分解多部件", "multipart_to_singleparts", "multipart", "singleparts", "explode"],
    &["提取顶点", "转折点", "节点", "拐点", "提取节点", "顶点提取", "折点", "extract_vertices", "vertices", "vertex", "nodes"],
    &["面转线", "边界线", "面边界", "多边形转线", "提取边界", "外轮廓线", "polygon_to_lines", "boundary_lines"],
    &["简化", "抽稀", "化简", "道格拉斯", "容差简化", "减少顶点", "simplify", "douglas", "peucker", "generalize"],
    &["面积", "长度", "周长", "几何属性", "算面积", "计算面积", "计算长度", "计算周长", "量算", "坐标", "geometry_attributes", "area", "length", "perimeter"],
    &["拓扑检查", "拓扑校验", "有效性", "自相交", "重叠检查", "重复几何", "几何校验", "拓扑错误", "topology_check", "topology", "validity", "self_intersection", "overlap"],
    &["清理几何", "去重", "移除无效几何", "清除空几何", "几何清洗", "clean_geometries", "clean"],
    &["修复几何", "几何修复", "自交修复", "蝴蝶结", "修复自相交", "环方向", "闭合环", "fix_geometries", "repair", "fix_geometry", "make_valid"],
    &["全联合", "联合叠置", "叠加联合", "无重叠拼图", "面联合", "union", "overlay_union", "full_union"],
    &["属性表连接", "表连接", "属性连接", "字段关联", "连接Excel", "挂接CSV", "左连接", "内连接", "table_join", "attribute_join", "left_join", "inner_join", "vlookup"],
    &["字段计算", "字段计算器", "表达式计算", "派生字段", "新建计算字段", "公式计算", "calculate_field", "field_calculator", "expression", "formula"],
    &["按属性拆分", "属性分组预览", "拆分预览", "分组拆分", "按字段拆分", "split_by_attribute", "split_preview"],
    &["批量拆分导出", "按属性导出", "拆分导出", "分文件导出", "按区县导出", "export_split_by_attribute", "split_export", "batch_export"],
    &["投影转换", "坐标系转换", "重投影", "转坐标系", "投影变换", "CGCS2000", "WGS84", "Web墨卡托", "高斯投影", "UTM", "reproject", "crs", "epsg", "projection"],
    &["批处理", "批量流水线", "多步流水线", "工作流", "流水线执行", "批量分析", "zgis_batch", "batch", "pipeline", "workflow", "dag"],
    &["查看GDB图层", "GDB图层列表", "FileGDB", "探测GDB", "地理数据库", "inspect_gdb_layers", "gdb", "filegdb"],
    &["查看Excel工作表", "Excel工作表", "工作表列表", "查看sheet", "xlsx", "xls", "inspect_excel_sheets", "excel", "sheets", "workbook"],
    &["图层摘要", "概况", "图层概况", "数据摘要", "范围摘要", "图层信息", "几何范围", "layer_summary", "summary", "overview", "extent"],
    &["属性提取", "条件筛选", "属性筛选", "属性过滤", "条件过滤", "按属性提取", "按条件提取", "筛选要素", "过滤要素", "extract_by_attribute", "attribute_filter", "filter", "where"],
    &["字段统计", "分组汇总", "分组统计", "统计汇总", "求和", "均值", "平均值", "最大值", "最小值", "聚合统计", "field_statistics", "statistics", "stats", "sum", "mean", "avg", "group_by"],
    &["读取文件", "加载矢量", "导入文件", "加载文件", "打开文件", "导入shp", "读取shp", "shapefile", "shp", "geojson", "csv", "wkt", "外部矢量", "load_vector_file", "load", "import"],
    &["发布结果", "添加到地图", "加入图层", "加入地图", "上屏", "显示到地图", "转为图层", "publish_result", "publish", "add_to_map"],
    &["列举图层", "查看图层", "图层列表", "所有图层", "有哪些图层", "当前图层", "list_layers", "layers"],
    &["图层详情", "字段结构", "查看字段", "图层结构", "图层元数据", "要素数", "describe_layer", "schema", "fields"],
    &["读取要素", "查看要素", "查看属性表", "分页读取要素", "浏览要素", "读取数据", "read_features", "features", "records", "rows"],
    &["缓存列表", "查看缓存", "分析缓存", "临时结果列表", "缓存状态", "剩余预算", "list_results", "cache_list", "cached_results"],
    &["读取结果", "查看结果", "查看分析结果", "读取缓存", "读取统计表", "结果内容", "read_result", "inspect_result"],
    &["释放缓存", "清除缓存", "删除缓存", "销毁缓存", "释放临时结果", "清理结果缓存", "release_result", "free_cache", "clear_cache"],
    &["隐藏图层", "显示图层", "切换显隐", "图层可见性", "关闭图层", "打开图层", "set_layer_visibility", "visibility", "hide", "show"],
    &["图层样式", "分类配色", "分级设色", "配色", "符号化", "颜色", "透明度", "线宽", "标注", "标签", "set_layer_style", "style", "symbology", "categorized", "graduated", "labels"],
    &["缩放到图层", "定位图层", "缩放视图", "视图定位", "聚焦", "全图显示", "zoom_to_layer", "zoom", "fit", "pan", "viewport"],
    &["选中要素", "高亮要素", "选择要素", "要素选择", "高亮显示", "清除选择", "select_features", "select", "highlight", "selection"],
    &["切换底图", "更换底图", "底图显示", "隐藏底图", "底图服务", "卫星图", "街道图", "set_basemap", "basemap", "osm", "tile"],
    &["重命名图层", "修改图层名", "改图层名称", "图层改名", "rename_layer", "rename", "display_name"],
    &["批量修改属性", "更新属性", "编辑属性", "修改字段值", "设置属性", "删除属性字段", "update_feature_attributes", "update_attributes", "edit_attributes"],
    &["删除要素", "移除要素", "删掉要素", "工作副本删除", "delete_features", "remove_features", "delete"],
    &["拆分为内存图层", "内存拆分", "按字段拆图层", "拆分图层到地图", "split_layer_to_memory", "split_memory", "split_layers"],
    &["导出图层", "导出文件", "导出GeoPackage", "导出gpkg", "导出geojson", "导出shp", "导出csv", "另存为文件", "export_layer", "geopackage", "gpkg", "save_file"],
];

const ASCII_STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "do", "for", "from", "get", "how", "i", "in",
    "into", "is", "it", "me", "my", "of", "on", "or", "the", "this", "to", "with",
];

fn is_cjk_stop_char(c: char) -> bool {
    matches!(
        c,
        '的' | '了'
            | '把'
            | '给'
            | '用'
            | '在'
            | '从'
            | '将'
            | '和'
            | '与'
            | '或'
            | '对'
            | '按'
            | '为'
            | '中'
            | '上'
            | '下'
            | '内'
            | '外'
            | '里'
            | '个'
            | '每'
            | '一'
            | '两'
            | '多'
            | '少'
            | '有'
            | '无'
            | '是'
            | '不'
            | '要'
            | '想'
            | '请'
            | '帮'
            | '我'
            | '做'
            | '求'
            | '找'
            | '出'
            | '成'
            | '到'
            | '掉'
            | '这'
            | '那'
            | '某'
            | '各'
            | '所'
            | '其'
            | '之'
            | '以'
            | '及'
            | '等'
            | '可'
            | '能'
            | '否'
            | '吗'
            | '吧'
            | '呢'
            | '啊'
            | '着'
            | '过'
            | '并'
            | '且'
            | '向'
            | '被'
            | '让'
            | '使'
    )
}

fn is_cjk_generic_gis_char(c: char) -> bool {
    matches!(
        c,
        '图' | '层'
            | '要'
            | '素'
            | '空'
            | '间'
            | '数'
            | '据'
            | '分'
            | '析'
            | '结'
            | '果'
            | '字'
            | '段'
            | '几'
            | '何'
            | '面'
            | '点'
            | '线'
            | '属'
            | '性'
            | '查'
            | '看'
    )
}

fn is_cjk(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c)
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn spatial_entry(
    name: &str,
    zh_title: &str,
    en_title: &str,
    category: &str,
    zh_keywords: &[&str],
    en_keywords: &[&str],
    synonyms: &[&str],
) -> ToolSearchEntry {
    let spec = registry::find(name);
    let description = spec.map_or("", |s| s.description).to_owned();
    let input_kinds = spec
        .map(|s| s.source_kinds.iter().map(|k| (*k).to_owned()).collect())
        .unwrap_or_default();
    ToolSearchEntry {
        name: name.to_owned(),
        zh_title: zh_title.to_owned(),
        en_title: en_title.to_owned(),
        category: category.to_owned(),
        risk_level: "L0".to_owned(),
        description,
        zh_keywords: strs(zh_keywords),
        en_keywords: strs(en_keywords),
        synonyms: strs(synonyms),
        input_kinds,
    }
}

#[allow(clippy::too_many_arguments)]
fn host_entry(
    name: &str,
    zh_title: &str,
    en_title: &str,
    category: &str,
    risk_level: &str,
    description: &str,
    zh_keywords: &[&str],
    en_keywords: &[&str],
    synonyms: &[&str],
    input_kinds: &[&str],
) -> ToolSearchEntry {
    ToolSearchEntry {
        name: name.to_owned(),
        zh_title: zh_title.to_owned(),
        en_title: en_title.to_owned(),
        category: category.to_owned(),
        risk_level: risk_level.to_owned(),
        description: description.to_owned(),
        zh_keywords: strs(zh_keywords),
        en_keywords: strs(en_keywords),
        synonyms: strs(synonyms),
        input_kinds: strs(input_kinds),
    }
}

/// 返回覆盖全部 53 个工具（23 宿主管理/视图/样式/编辑/导出 + 30 空间分析）的默认检索目录。
pub fn default_tool_entries() -> Vec<ToolSearchEntry> {
    vec![
        // === 13 管理/读取/缓存/IO/批处理工具 ===
        host_entry(
            "list_layers",
            "列举图层",
            "List Layers",
            "workspace",
            "L0",
            "列举当前zGIS图层快照",
            &["列举图层", "查看图层", "图层列表", "所有图层", "有哪些图层", "当前图层", "工作区图层"],
            &["list", "layers", "workspace", "catalog"],
            &["列出图层", "获取图层列表", "地图图层"],
            &[],
        ),
        host_entry(
            "describe_layer",
            "图层详情与字段结构",
            "Describe Layer",
            "workspace",
            "L0",
            "查看图层字段、要素数与快照版本",
            &["图层详情", "查看字段", "字段结构", "图层结构", "要素数", "图层元数据", "快照版本"],
            &["describe", "layer", "schema", "fields", "metadata", "columns"],
            &["字段列表", "有哪些字段", "属性结构", "图层信息"],
            &["point", "line", "polygon"],
        ),
        host_entry(
            "read_features",
            "分页读取图层要素",
            "Read Features",
            "workspace",
            "L0",
            "分页读取当前图层（最多100条）；properties选择属性字段，includeGeometry=false省略几何；按nextOffset推进，超大单条明确报错",
            &["读取要素", "查看要素", "查看属性表", "分页读取", "浏览要素", "读取图层数据", "属性记录"],
            &["read", "features", "records", "rows", "attributes", "paginate"],
            &["查看数据", "读取属性", "要素内容", "表记录"],
            &["point", "line", "polygon"],
        ),
        host_entry(
            "load_vector_file",
            "读取外部矢量文件",
            "Load Vector File",
            "io",
            "L0",
            "读取外部矢量文件并缓存，访问授权由调用Agent负责；支持GeoJSON/CSV/SHP/ZIP；WGS84 XY/XYZ（高程保留，空间分析按 XY）",
            &["读取文件", "加载矢量", "导入文件", "打开文件", "外部矢量", "导入shp", "读取shp", "加载数据"],
            &["load", "vector", "file", "import", "geojson", "shp", "shapefile", "csv", "zip", "wkt"],
            &["导入geojson", "导入csv", "读取本地文件", "加载矢量文件"],
            &[],
        ),
        host_entry(
            "read_result",
            "分页读取分析结果",
            "Read Result",
            "cache",
            "L0",
            "分页读取分析缓存、质量问题或统计表格（最多100条）；要素可选择properties及includeGeometry；按nextOffset推进，超大单条明确报错",
            &["读取结果", "查看结果", "读取缓存", "读取统计表", "查看分析结果", "结果内容", "质量报告"],
            &["read", "result", "cache", "table", "report", "inspect"],
            &["浏览结果", "提取结果记录", "分析输出"],
            &[],
        ),
        host_entry(
            "list_results",
            "列举分析缓存列表",
            "List Results",
            "cache",
            "L0",
            "列举未过期分析缓存、剩余预算及到期秒数；不读取源文件、不占用新缓存",
            &["缓存列表", "查看缓存", "分析缓存", "临时结果列表", "缓存状态", "剩余预算", "过期时间"],
            &["list", "results", "cache", "cached", "budget", "ttl"],
            &["有哪些缓存", "结果列表", "内存缓存"],
            &[],
        ),
        host_entry(
            "publish_result",
            "发布结果到地图图层",
            "Publish Result",
            "workspace",
            "L1",
            "将结果作为独立新图层加入zGIS，不修改源图层，不写文件",
            &["发布结果", "添加到地图", "加入图层", "加入地图", "显示到地图", "上屏", "转为图层", "新建图层"],
            &["publish", "result", "add", "layer", "map"],
            &["把结果加到地图", "发布图层", "展示结果"],
            &[],
        ),
        host_entry(
            "release_result",
            "释放临时分析缓存",
            "Release Result",
            "cache",
            "L1",
            "仅释放指定resultId的临时分析缓存；不可撤销，后续引用失效；不删除已发布图层或待导入副本，重复释放安全",
            &["释放缓存", "清除缓存", "删除缓存", "销毁缓存", "释放临时结果", "清理缓存", "回收内存"],
            &["release", "result", "free", "clear", "delete", "cache", "evict"],
            &["移除缓存", "释放结果", "清空临时结果"],
            &[],
        ),
        host_entry(
            "reproject",
            "坐标系投影转换",
            "Reproject CRS",
            "io",
            "L0",
            "转换图层或缓存结果的坐标系（支持 EPSG:4326/4490/3857/CGCS2000/UTM/高斯分带）并生成新缓存结果",
            &["投影转换", "坐标系转换", "重投影", "转坐标系", "投影变换", "坐标转换", "CGCS2000", "WGS84", "Web墨卡托", "高斯投影", "UTM"],
            &["reproject", "crs", "epsg", "projection", "transform", "srid", "cgcs2000", "wgs84", "utm", "mercator"],
            &["换坐标系", "转换投影", "4326转4490", "3857转4326"],
            &["point", "line", "polygon"],
        ),
        host_entry(
            "zgis_batch",
            "多步批量流水线执行",
            "Batch Pipeline",
            "workflow",
            "L0",
            "按有序流水线一次串联多个空间分析步骤，通过 $step_id 引用上游结果并减少往返调用",
            &["批处理", "批量流水线", "多步流水线", "工作流", "流水线执行", "批量分析", "串联分析", "编排"],
            &["zgis_batch", "batch", "pipeline", "workflow", "dag", "chain", "steps"],
            &["一键执行多步", "连续分析", "自动化流程"],
            &[],
        ),
        host_entry(
            "inspect_gdb_layers",
            "探测 FileGDB 图层清单",
            "Inspect GDB Layers",
            "io",
            "L0",
            "只读检查本地 .gdb 文件夹或 .gdb.zip 压缩包内的图层名称、几何类型、要素数与坐标系元数据",
            &["查看GDB图层", "GDB图层列表", "FileGDB", "探测GDB", "地理数据库", "检查GDB", "GDB结构"],
            &["inspect", "gdb", "filegdb", "layers", "geodatabase", "catalog"],
            &["gdb里有哪些图层", "列出gdb图层", "查看地理数据库"],
            &[],
        ),
        host_entry(
            "inspect_excel_sheets",
            "探测 Excel 工作表与表头",
            "Inspect Excel Sheets",
            "io",
            "L0",
            "只读检查本地 .xlsx/.xls Excel 工作簿内的全部工作表名称、行数与表头字段",
            &["查看Excel工作表", "Excel工作表", "工作表列表", "查看sheet", "Excel表头", "检查Excel", "工作簿"],
            &["inspect", "excel", "sheets", "xlsx", "xls", "workbook", "headers"],
            &["excel里有哪些sheet", "列出工作表", "查看表格结构"],
            &[],
        ),
        host_entry(
            "export_split_by_attribute",
            "按属性批量拆分导出文件",
            "Export Split By Attribute",
            "export",
            "L3",
            "按属性字段将图层或结果拆分为多个跨平台安全命名的独立矢量文件（GeoJSON/CSV WKT/CSV XY/SHP ZIP）并写入指定目录（须经桌面单次确认）",
            &["批量拆分导出", "按属性导出", "按属性拆分导出", "拆分导出", "分文件导出", "按区县导出", "按字段导出多个文件", "导出拆分"],
            &["export", "split", "attribute", "batch", "files", "directory", "disk"],
            &["按乡镇分别导出", "拆分保存为多个文件", "批量导出矢量"],
            &["point", "line", "polygon"],
        ),
        // === Phase 1C L1 视图与样式控制（6 个工具） ===
        host_entry(
            "set_layer_visibility",
            "切换图层显隐",
            "Set Layer Visibility",
            "view",
            "L1",
            "显示或隐藏工作区中的指定图层（支持一键撤销）",
            &["隐藏图层", "显示图层", "图层显隐", "切换显隐", "可见性", "关闭图层", "打开图层"],
            &["visibility", "visible", "hide", "show", "toggle", "layer"],
            &["把图层隐藏", "让图层可见", "隐藏这个图层", "显示该图层"],
            &[],
        ),
        host_entry(
            "set_layer_style",
            "设置图层样式与分类配色",
            "Set Layer Style",
            "style",
            "L1",
            "设置图层单一/分类/分级符号配色、透明度、线宽、点半径、线型与文字标注（支持一键撤销）",
            &["设置样式", "图层样式", "按字段分类配色", "分类配色", "分级设色", "修改颜色", "透明度", "线宽", "点半径", "标注", "符号化"],
            &["style", "color", "fill", "stroke", "opacity", "categorized", "graduated", "labels", "symbology", "choropleth"],
            &["按字段着色", "分层设色", "修改图层颜色", "开启图层标注", "样式配色"],
            &["point", "line", "polygon"],
        ),
        host_entry(
            "zoom_to_layer",
            "缩放到图层或范围",
            "Zoom To Layer",
            "view",
            "L1",
            "将地图视窗平滑缩放定位到指定图层、要素集或 WGS84 经纬度范围",
            &["缩放到图层", "缩放视图", "定位图层", "视角定位", "聚焦图层", "缩放到范围", "全图显示"],
            &["zoom", "fit", "extent", "bbox", "viewport", "focus", "locate", "pan"],
            &["定位到这个图层", "缩放至要素", "跳转到范围", "视角拉近"],
            &[],
        ),
        host_entry(
            "select_features",
            "选中并高亮要素",
            "Select Features",
            "view",
            "L1",
            "在地图工作区中高亮选中指定图层的要素集合（最多 5000 个）并可选自动缩放定位",
            &["选中要素", "高亮要素", "选择要素", "要素高亮", "清除选中", "高亮显示"],
            &["select", "features", "highlight", "selection", "focus"],
            &["帮我选中这些要素", "高亮这几个地块", "定位选中要素"],
            &["point", "line", "polygon"],
        ),
        host_entry(
            "set_basemap",
            "切换底图与显隐",
            "Set Basemap",
            "view",
            "L1",
            "切换工作区底图服务或控制底图显示与隐藏（支持一键撤销）",
            &["切换底图", "更换底图", "隐藏底图", "显示底图", "底图服务", "底图显隐"],
            &["basemap", "background", "tile", "osm", "map", "imagery", "visible"],
            &["换个底图", "关掉底图", "打开底图", "切换卫星底图"],
            &[],
        ),
        host_entry(
            "rename_layer",
            "重命名图层显示名称",
            "Rename Layer",
            "view",
            "L1",
            "修改图层在工作区中的显示名称（仅改内存显示名，不修改磁盘文件，支持一键撤销）",
            &["重命名图层", "修改图层名", "图层改名", "更改显示名称", "改名"],
            &["rename", "layer", "displayname", "name", "title"],
            &["把图层改名为", "修改图层显示名", "重命名当前图层"],
            &[],
        ),
        // === Phase 1C L2 工作副本编辑（3 个工具） ===
        host_entry(
            "update_feature_attributes",
            "批量修改要素属性",
            "Update Feature Attributes",
            "edit",
            "L2",
            "批量设置或删除图层内存工作副本中指定要素的属性字段（1 至 5000 条，不写磁盘，支持撤销）",
            &["批量修改属性", "更新属性", "编辑属性", "修改字段值", "属性赋值", "删除属性字段", "批量编辑"],
            &["update", "feature", "attributes", "properties", "edit", "set", "unset", "modify"],
            &["批量改属性", "给要素打标签", "修改要素字段", "更新属性表"],
            &["point", "line", "polygon"],
        ),
        host_entry(
            "delete_features",
            "删除工作副本要素",
            "Delete Features",
            "edit",
            "L2",
            "从图层内存工作副本中删除指定要素（1 至 5000 条，不修改磁盘源文件，支持撤销）",
            &["删除要素", "移除要素", "删掉要素", "剔除要素", "删除选中要素"],
            &["delete", "remove", "features", "drop", "erase"],
            &["从图层删除这些要素", "批量删除要素", "移除指定记录"],
            &["point", "line", "polygon"],
        ),
        host_entry(
            "split_layer_to_memory",
            "按字段拆分为内存图层",
            "Split Layer To Memory",
            "edit",
            "L2",
            "按属性字段将图层或分析结果拆分为多个可撤销的独立内存图层加入地图（默认上限 20 个，不写磁盘）",
            &["拆分为内存图层", "内存拆分", "按字段拆图层", "拆分图层到地图", "多图层拆分"],
            &["split", "layer", "memory", "layers", "partition", "group"],
            &["把图层按类别拆成多个图层", "拆成独立内存图层", "按区县拆图层"],
            &["point", "line", "polygon"],
        ),
        // === Phase 1C L3 落盘导出（1 个新增 + 上方 export_split_by_attribute） ===
        host_entry(
            "export_layer",
            "导出图层到本地矢量文件",
            "Export Layer",
            "export",
            "L3",
            "将图层或分析结果导出为本地矢量文件（GeoJSON/GeoPackage GPKG/SHP ZIP/CSV WKT/CSV XY）；须经桌面单次确认",
            &["导出图层", "导出文件", "导出GeoPackage", "导出gpkg", "导出geojson", "导出shp", "导出csv", "另存为文件", "落盘导出"],
            &["export", "layer", "save", "geojson", "gpkg", "geopackage", "shp", "shapefile", "csv", "wkt", "disk"],
            &["保存为gpkg", "导出为shapefile", "导出成geojson", "把图层导出到磁盘"],
            &["point", "line", "polygon"],
        ),
        // === 30 空间分析工具（与 registry::ANALYSES 对齐） ===
        spatial_entry(
            "clean_geometries",
            "清理无效与空几何",
            "Clean Geometries",
            "quality",
            &["清理几何", "移除无效几何", "清除空几何", "几何清洗", "剔除坏几何"],
            &["clean", "geometries", "invalid", "empty", "sanitize", "remove"],
            &["去重", "移除无效要素", "过滤空几何", "清洗数据"],
        ),
        spatial_entry(
            "spatial_query",
            "空间谓词查询",
            "Spatial Query",
            "query",
            &["空间查询", "空间筛选", "空间过滤", "空间谓词", "范围查询", "包含查询", "相交查询", "落入", "落在范围内"],
            &["spatial", "query", "predicate", "intersects", "within", "contains", "touches", "disjoint", "bbox", "select"],
            &["按范围筛选", "按位置选择", "空间选择", "框选要素"],
        ),
        spatial_entry(
            "spatial_join",
            "空间连接与属性挂接",
            "Spatial Join",
            "query",
            &["空间连接", "空间关联", "属性挂接", "空间挂接", "空间聚合", "关联属性", "附加属性"],
            &["spatial", "join", "sjoin", "attach", "aggregate", "attributes"],
            &["挂接行政区", "匹配目标属性", "按位置连接"],
        ),
        spatial_entry(
            "nearest",
            "最近邻分析",
            "Nearest Neighbor",
            "query",
            &["最近邻", "最近距离", "邻近分析", "最近要素", "距离最近", "找最近", "测地距离"],
            &["nearest", "neighbor", "closest", "proximity", "distance", "geodesic"],
            &["查找最近点", "最近设施", "邻近搜索"],
        ),
        spatial_entry(
            "topology_check",
            "拓扑与有效性检查",
            "Topology Check",
            "quality",
            &["拓扑检查", "拓扑校验", "有效性", "自相交", "重叠检查", "重复几何", "几何校验", "拓扑错误", "面重叠"],
            &["topology", "check", "validate", "validity", "self_intersection", "overlap", "duplicate", "audit"],
            &["质检", "拓扑质检", "检查几何错误", "检查重叠"],
        ),
        spatial_entry(
            "buffer",
            "缓冲区分析",
            "Buffer",
            "overlay",
            &["缓冲", "缓冲区", "缓冲分析", "外扩", "辐射范围", "周边范围", "米制缓冲"],
            &["buffer", "buffering", "distance", "radius", "expand"],
            &["做缓冲", "生成缓冲区", "向外扩展", "周边半径"],
        ),
        spatial_entry(
            "clip",
            "按面边界裁剪（点/线/面）",
            "Clip",
            "overlay",
            &["裁剪", "裁切", "截断", "剪切", "抠图", "按边界裁剪", "面裁剪", "点裁剪", "线裁剪"],
            &["clip", "clipping", "crop", "mask", "cut"],
            &["按行政区裁剪", "按范围裁切", "掩膜裁剪", "裁剪道路", "裁剪点位"],
        ),
        spatial_entry(
            "dissolve",
            "面融合",
            "Dissolve",
            "overlay",
            &["融合", "图斑融合", "按字段融合", "消除边界", "聚合面", "合并面", "按字段合并"],
            &["dissolve", "group", "aggregate", "groupby"],
            &["相邻合并", "同类融合", "归并图斑"],
        ),
        spatial_entry(
            "layer_summary",
            "图层摘要与概况",
            "Layer Summary",
            "quality",
            &["图层摘要", "图层概况", "概况", "数据摘要", "范围摘要", "几何范围", "外包范围"],
            &["layer", "summary", "overview", "extent", "profile", "info"],
            &["查看概况", "数据总览", "四至范围", "图层统计摘要"],
        ),
        spatial_entry(
            "intersection",
            "面相交叠置",
            "Intersection",
            "overlay",
            &["相交", "求交", "叠置", "叠加", "交集", "重叠区域", "公共区域", "面相交"],
            &["intersection", "intersect", "overlay", "overlap", "common"],
            &["叠加分析", "求重叠部分", "交集分析"],
        ),
        spatial_entry(
            "difference",
            "面差集与擦除",
            "Difference",
            "overlay",
            &["擦除", "差集", "挖空", "镂空", "减去", "扣除", "剔除区域", "面差集"],
            &["difference", "erase", "subtract", "minus", "cutout"],
            &["扣除区域", "去掉重叠", "抠除"],
        ),
        spatial_entry(
            "symmetric_difference",
            "面对称差",
            "Symmetric Difference",
            "overlay",
            &["对称差", "异或", "双向差集", "非重叠区域", "互补区域", "面对称差"],
            &["symmetric", "difference", "symdiff", "xor", "disjoint_union"],
            &["双向擦除", "去掉公共部分", "取差异区域"],
        ),
        spatial_entry(
            "centroid",
            "要素质心",
            "Centroid",
            "geometry",
            &["质心", "中心点", "重心", "几何中心", "面转点", "平面质心"],
            &["centroid", "center", "centre", "midpoint"],
            &["求中心点", "提取质心", "地块中心"],
        ),
        spatial_entry(
            "point_on_surface",
            "面内表面代表点",
            "Point On Surface",
            "geometry",
            &["表面点", "内部点", "面内代表点", "面内点", "保证面内", "代表点"],
            &["point", "surface", "interior", "representative", "inside"],
            &["落在面内的点", "面内部点", "安全中心点"],
        ),
        spatial_entry(
            "convex_hull",
            "最小凸包",
            "Convex Hull",
            "geometry",
            &["凸包", "最小凸多边形", "凸壳", "外凸包"],
            &["convex", "hull", "enclosure"],
            &["生成凸包", "外包凸多边形"],
        ),
        spatial_entry(
            "envelope",
            "外接矩形与包络框",
            "Envelope",
            "geometry",
            &["外接矩形", "包络框", "包络矩形", "外包框", "边界框", "最小外接框"],
            &["envelope", "bbox", "bounding", "box", "bounds", "extent"],
            &["外包矩形", "轴对齐包络", "最小包围盒"],
        ),
        spatial_entry(
            "multipart_to_singleparts",
            "多部件转单部件",
            "Multipart To Singleparts",
            "geometry",
            &["多部件转单部件", "多部件", "单部件", "打散", "炸开", "拆分多部件", "分解多部件"],
            &["multipart", "singleparts", "explode", "split", "multipolygon", "multilinestring", "multipoint"],
            &["要素打散", "拆成单部件", "多面转单面"],
        ),
        spatial_entry(
            "extract_vertices",
            "提取顶点与节点",
            "Extract Vertices",
            "geometry",
            &["提取顶点", "转折点", "节点", "拐点", "提取节点", "顶点提取", "折点"],
            &["extract", "vertices", "vertex", "nodes", "points", "corners"],
            &["折线转顶点", "导出顶点", "边界节点"],
        ),
        spatial_entry(
            "polygon_to_lines",
            "面转线与边界线",
            "Polygon To Lines",
            "geometry",
            &["面转线", "边界线", "面边界", "多边形转线", "提取边界", "外轮廓线"],
            &["polygon", "lines", "boundary", "outline", "ring", "perimeter"],
            &["轮廓线", "多边形边界", "面边转线"],
        ),
        spatial_entry(
            "simplify",
            "几何简化与抽稀",
            "Simplify",
            "geometry",
            &["简化", "抽稀", "化简", "道格拉斯", "容差简化", "减少顶点", "轻量化"],
            &["simplify", "generalize", "douglas", "peucker", "tolerance", "thin", "decimate"],
            &["线抽稀", "面简化", "几何压缩"],
        ),
        spatial_entry(
            "geometry_attributes",
            "计算几何属性（面积/长度/周长）",
            "Geometry Attributes",
            "geometry",
            &["面积", "长度", "周长", "几何属性", "算面积", "计算面积", "计算长度", "计算周长", "量算", "坐标"],
            &["geometry", "attributes", "area", "length", "perimeter", "measure", "metric"],
            &["添加面积字段", "计算平方米", "几何量算"],
        ),
        spatial_entry(
            "count_points",
            "面内点计数",
            "Count Points In Polygon",
            "query",
            &["点计数", "统计点数", "面内点数", "面内点计数", "点数统计", "多少个点", "落入点数", "多边形内", "有多少"],
            &["count", "points", "polygon", "pip", "tally", "poi"],
            &["每个面有多少点", "点落面统计", "POI计数", "POI点"],
        ),
        spatial_entry(
            "merge",
            "合并两层要素",
            "Merge Layers",
            "overlay",
            &["合并图层", "图层合并", "合并两层", "要素合并", "拼接", "合图", "追加合并", "合并"],
            &["merge", "append", "combine", "concat", "union_layers"],
            &["两个图层合并", "合成一个图层", "合并要素"],
        ),
        spatial_entry(
            "extract_by_attribute",
            "按属性条件提取",
            "Extract By Attribute",
            "attribute",
            &["属性提取", "条件筛选", "属性筛选", "属性过滤", "条件过滤", "按属性提取", "按条件提取", "筛选要素", "过滤要素"],
            &["extract", "attribute", "filter", "where", "condition", "select", "subset"],
            &["按字段筛选", "条件查询", "属性查询", "提取满足条件"],
        ),
        spatial_entry(
            "field_statistics",
            "字段分组统计汇总",
            "Field Statistics",
            "attribute",
            &["字段统计", "分组汇总", "分组统计", "统计汇总", "求和", "均值", "平均值", "最大值", "最小值", "聚合统计"],
            &["field", "statistics", "stats", "sum", "mean", "avg", "min", "max", "count", "group", "aggregate"],
            &["汇总表", "分类统计", "按字段统计", "数值统计"],
        ),
        spatial_entry(
            "calculate_field",
            "字段计算器与表达式派生",
            "Calculate Field",
            "attribute",
            &["字段计算", "字段计算器", "表达式计算", "派生字段", "新建计算字段", "公式计算", "计算新字段"],
            &["calculate", "field", "calculator", "expression", "formula", "compute", "derive"],
            &["按公式算字段", "新增表达式字段", "用表达式赋值"],
        ),
        spatial_entry(
            "fix_geometries",
            "确定性几何修复",
            "Fix Geometries",
            "quality",
            &["修复几何", "几何修复", "自交修复", "蝴蝶结", "修复自相交", "环方向", "闭合环", "去重复顶点"],
            &["fix", "geometries", "repair", "make_valid", "bowtie", "self_intersection", "winding"],
            &["修复蝴蝶结面", "修复无效多边形", "自动闭合面环", "修补几何错误"],
        ),
        spatial_entry(
            "union",
            "面全联合叠置",
            "Union Overlay",
            "overlay",
            &["全联合", "联合叠置", "叠加联合", "无重叠拼图", "面联合", "两个面联合"],
            &["union", "overlay_union", "full_union", "mosaic"],
            &["全叠加分析", "保留交集与双侧差集", "面图层联合"],
        ),
        spatial_entry(
            "table_join",
            "属性表字段连接",
            "Table Join",
            "attribute",
            &["属性表连接", "表连接", "属性连接", "字段关联", "连接Excel", "挂接CSV", "左连接", "内连接", "按字段连接"],
            &["table", "join", "attribute_join", "left_join", "inner_join", "lookup", "vlookup", "csv", "excel"],
            &["挂接属性表", "无几何表关联", "按编码关联表格", "连接纯属性表"],
        ),
        spatial_entry(
            "split_by_attribute",
            "按属性分组拆分预览",
            "Split By Attribute",
            "attribute",
            &["按属性拆分", "属性分组预览", "拆分预览", "分组拆分", "按字段拆分", "拆分清单"],
            &["split", "attribute", "group", "partition", "preview"],
            &["按区县分组预览", "统计拆分分组", "查看拆分文件名"],
        ),
    ]
}

fn normalize_geometry_kind(kind: &str) -> Option<&'static str> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "point" | "multipoint" | "点" => Some("point"),
        "line" | "linestring" | "multilinestring" | "线" => Some("line"),
        "polygon" | "multipolygon" | "面" => Some("polygon"),
        _ => None,
    }
}

struct QueryAnalysis {
    normalized: String,
    ascii_tokens: Vec<String>,
    cjk_bigrams: Vec<String>,
    cjk_unigrams: Vec<char>,
    activated_groups: Vec<(usize, String)>,
}

fn tokenize_ascii(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut current = String::new();

    let mut push_token = |raw: &str| {
        let lower = raw.to_ascii_lowercase();
        if lower.is_empty() {
            return;
        }
        if lower.len() >= 2 && !ASCII_STOP_WORDS.contains(&lower.as_str()) && seen.insert(lower.clone()) {
            out.push(lower.clone());
        }
        // Split snake_case / hyphenated / camelCase parts
        if raw.contains('_') || raw.contains('-') {
            for part in lower.split(['_', '-']) {
                if part.len() >= 2
                    && !ASCII_STOP_WORDS.contains(&part)
                    && seen.insert(part.to_owned())
                {
                    out.push(part.to_owned());
                }
            }
        } else if raw.chars().any(|c| c.is_ascii_uppercase())
            && raw.chars().any(|c| c.is_ascii_lowercase())
        {
            let mut seg = String::new();
            for ch in raw.chars() {
                if ch.is_ascii_uppercase() && !seg.is_empty() {
                    let s = seg.to_ascii_lowercase();
                    if s.len() >= 2 && !ASCII_STOP_WORDS.contains(&s.as_str()) && seen.insert(s.clone()) {
                        out.push(s);
                    }
                    seg.clear();
                }
                seg.push(ch);
            }
            let s = seg.to_ascii_lowercase();
            if s.len() >= 2 && !ASCII_STOP_WORDS.contains(&s.as_str()) && seen.insert(s.clone()) {
                out.push(s);
            }
        }
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            current.push(ch);
        } else if !current.is_empty() {
            push_token(&current);
            current.clear();
        }
    }
    if !current.is_empty() {
        push_token(&current);
    }
    out
}

fn extract_cjk_ngrams(text: &str) -> (Vec<String>, Vec<char>) {
    let mut bigrams = Vec::new();
    let mut seen_bi = HashSet::new();
    let mut unigrams = Vec::new();
    let mut seen_uni = HashSet::new();

    let mut run = Vec::new();
    let flush = |run: &mut Vec<char>,
                 bigrams: &mut Vec<String>,
                 seen_bi: &mut HashSet<String>,
                 unigrams: &mut Vec<char>,
                 seen_uni: &mut HashSet<char>| {
        for &c in run.iter() {
            if !is_cjk_stop_char(c) && seen_uni.insert(c) {
                unigrams.push(c);
            }
        }
        for pair in run.windows(2) {
            if is_cjk_stop_char(pair[0]) && is_cjk_stop_char(pair[1]) {
                continue;
            }
            let mut s = String::with_capacity(6);
            s.push(pair[0]);
            s.push(pair[1]);
            if seen_bi.insert(s.clone()) {
                bigrams.push(s);
            }
        }
        run.clear();
    };

    for ch in text.chars() {
        if is_cjk(ch) {
            run.push(ch);
        } else if !run.is_empty() {
            flush(&mut run, &mut bigrams, &mut seen_bi, &mut unigrams, &mut seen_uni);
        }
    }
    if !run.is_empty() {
        flush(&mut run, &mut bigrams, &mut seen_bi, &mut unigrams, &mut seen_uni);
    }
    (bigrams, unigrams)
}

fn term_matches_query(term: &str, normalized_query: &str, ascii_tokens: &[String]) -> bool {
    let lower = term.to_ascii_lowercase();
    if lower.chars().any(is_cjk) {
        normalized_query.contains(&lower)
    } else {
        ascii_tokens.iter().any(|t| t == &lower)
            || (lower.contains('_') && normalized_query.contains(&lower))
            || (lower.len() >= 5 && ascii_tokens.iter().any(|t| t.len() >= 5 && (t.contains(&lower) || lower.contains(t.as_str()))))
    }
}

fn analyze_query(query: &str) -> QueryAnalysis {
    let normalized = query.trim().to_ascii_lowercase();
    let ascii_tokens = tokenize_ascii(query);
    let (cjk_bigrams, cjk_unigrams) = extract_cjk_ngrams(&normalized);

    let mut activated_groups = Vec::new();
    for (idx, group) in SYNONYM_GROUPS.iter().enumerate() {
        let mut best_trigger: Option<&str> = None;
        for &term in *group {
            if term_matches_query(term, &normalized, &ascii_tokens)
                && best_trigger.is_none_or(|prev| term.chars().count() > prev.chars().count())
            {
                best_trigger = Some(term);
            }
        }
        if let Some(trigger) = best_trigger {
            activated_groups.push((idx, trigger.to_owned()));
        }
    }

    QueryAnalysis {
        normalized,
        ascii_tokens,
        cjk_bigrams,
        cjk_unigrams,
        activated_groups,
    }
}

fn entry_matches_synonym_group(entry: &ToolSearchEntry, group: &[&str]) -> bool {
    let name_lower = entry.name.to_ascii_lowercase();
    let zh_title_lower = entry.zh_title.to_ascii_lowercase();
    let en_title_lower = entry.en_title.to_ascii_lowercase();

    for &member in group {
        let m = member.to_ascii_lowercase();
        if name_lower == m {
            return true;
        }
        if m.chars().any(is_cjk) {
            if zh_title_lower.contains(&m)
                || entry.zh_keywords.iter().any(|k| k.to_ascii_lowercase() == m || k.to_ascii_lowercase().contains(&m))
                || entry.synonyms.iter().any(|k| k.to_ascii_lowercase() == m || k.to_ascii_lowercase().contains(&m))
            {
                return true;
            }
        } else {
            if en_title_lower.split_whitespace().any(|w| w == m)
                || entry.en_keywords.iter().any(|k| k.to_ascii_lowercase() == m)
                || entry.synonyms.iter().any(|k| k.to_ascii_lowercase() == m)
            {
                return true;
            }
        }
    }
    false
}

fn record_term(matched_terms: &mut Vec<String>, term: &str) {
    if !term.is_empty() && !matched_terms.iter().any(|t| t.eq_ignore_ascii_case(term)) {
        matched_terms.push(term.to_owned());
    }
}

fn score_entry(
    entry: &ToolSearchEntry,
    qa: &QueryAnalysis,
    active_geom: Option<&'static str>,
) -> (u32, Vec<String>) {
    let mut score: u32 = 0;
    let mut matched_terms = Vec::new();

    let name_lower = entry.name.to_ascii_lowercase();
    let zh_title_lower = entry.zh_title.to_ascii_lowercase();
    let en_title_lower = entry.en_title.to_ascii_lowercase();
    let desc_lower = entry.description.to_ascii_lowercase();

    // 1. Exact tool name match
    if qa.normalized == name_lower || qa.ascii_tokens.iter().any(|t| t == &name_lower) {
        score = score.saturating_add(220);
        record_term(&mut matched_terms, &entry.name);
    } else if name_lower.contains('_') && qa.normalized.contains(&name_lower) {
        score = score.saturating_add(180);
        record_term(&mut matched_terms, &entry.name);
    }

    // 2. Exact title containment
    if !zh_title_lower.is_empty() && qa.normalized.contains(&zh_title_lower) {
        score = score.saturating_add(130);
        record_term(&mut matched_terms, &entry.zh_title);
    }
    if !en_title_lower.is_empty() && qa.normalized.contains(&en_title_lower) {
        score = score.saturating_add(120);
        record_term(&mut matched_terms, &entry.en_title);
    }

    // 3. Direct zh_keywords / synonyms / en_keywords phrase matches
    let mut direct_phrase_hits = 0u32;
    for kw in &entry.zh_keywords {
        let kw_lower = kw.to_ascii_lowercase();
        if kw_lower.chars().count() >= 2 && qa.normalized.contains(&kw_lower) {
            let bonus = 65 + (kw_lower.chars().count().min(6) as u32) * 10;
            score = score.saturating_add(bonus);
            direct_phrase_hits += 1;
            record_term(&mut matched_terms, kw);
        }
    }
    for syn in &entry.synonyms {
        let syn_lower = syn.to_ascii_lowercase();
        let matched = if syn_lower.chars().any(is_cjk) {
            syn_lower.chars().count() >= 2 && qa.normalized.contains(&syn_lower)
        } else {
            qa.ascii_tokens.iter().any(|t| t == &syn_lower)
        };
        if matched {
            let bonus = 55 + (syn_lower.chars().count().min(6) as u32) * 8;
            score = score.saturating_add(bonus);
            direct_phrase_hits += 1;
            record_term(&mut matched_terms, syn);
        }
    }
    for kw in &entry.en_keywords {
        let kw_lower = kw.to_ascii_lowercase();
        if qa.ascii_tokens.iter().any(|t| t == &kw_lower) {
            score = score.saturating_add(70);
            direct_phrase_hits += 1;
            record_term(&mut matched_terms, kw);
        } else if kw_lower.len() >= 4
            && qa
                .ascii_tokens
                .iter()
                .any(|t| t.len() >= 4 && (kw_lower.starts_with(t.as_str()) || t.starts_with(kw_lower.as_str())))
        {
            score = score.saturating_add(30);
            record_term(&mut matched_terms, kw);
        }
    }

    // 4. Synonym-group expansion
    for (group_idx, trigger) in &qa.activated_groups {
        let group = SYNONYM_GROUPS[*group_idx];
        if entry_matches_synonym_group(entry, group) {
            let pts = if direct_phrase_hits > 0 { 30 } else { 60 };
            score = score.saturating_add(pts);
            record_term(&mut matched_terms, trigger);
        }
    }

    // 5. English token overlap against tool name parts / en_title / description
    let name_parts: Vec<&str> = name_lower.split('_').collect();
    let en_title_tokens = tokenize_ascii(&en_title_lower);
    for tok in &qa.ascii_tokens {
        if name_parts.contains(&tok.as_str()) {
            score = score.saturating_add(40);
            record_term(&mut matched_terms, tok);
        } else if en_title_tokens.iter().any(|p| p == tok) {
            score = score.saturating_add(30);
            record_term(&mut matched_terms, tok);
        } else if desc_lower.contains(tok.as_str()) {
            score = score.saturating_add(14);
            record_term(&mut matched_terms, tok);
        }
    }

    // 6. Chinese bigram & unigram matching
    let zh_keyword_blob = entry.zh_keywords.join(" ");
    let syn_blob = entry.synonyms.join(" ");
    for bi in &qa.cjk_bigrams {
        let mut bi_matched = false;
        if zh_title_lower.contains(bi.as_str()) {
            score = score.saturating_add(24);
            bi_matched = true;
        } else if zh_keyword_blob.contains(bi.as_str()) || syn_blob.contains(bi.as_str()) {
            score = score.saturating_add(18);
            bi_matched = true;
        } else if desc_lower.contains(bi.as_str()) {
            score = score.saturating_add(10);
            bi_matched = true;
        }
        if bi_matched {
            record_term(&mut matched_terms, bi);
        }
    }

    for &ch in &qa.cjk_unigrams {
        let weight = if is_cjk_generic_gis_char(ch) { 1 } else { 4 };
        if zh_title_lower.contains(ch) || zh_keyword_blob.contains(ch) || syn_blob.contains(ch) {
            score = score.saturating_add(weight);
        } else if desc_lower.contains(ch) {
            score = score.saturating_add(weight.min(2));
        }
    }

    // 7. Active geometry kind boost (only for entries that matched text)
    if score > 0 {
        if let Some(geom) = active_geom {
            if !entry.input_kinds.is_empty() {
                if entry
                    .input_kinds
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(geom))
                {
                    let boost = match entry.input_kinds.len() {
                        1 => 14,
                        2 => 9,
                        _ => 4,
                    };
                    score = score.saturating_add(boost);
                } else {
                    score = score.saturating_sub(8).max(1);
                }
            }
        }
    }

    (score, matched_terms)
}

/// 在给定目录中检索工具；支持中英双语词元、GIS 同义词扩展、类别/风险过滤与当前几何类型加权。
pub fn search_tools(entries: &[ToolSearchEntry], req: &SearchRequest) -> Vec<SearchHit> {
    if req.limit == 0 {
        return Vec::new();
    }

    let category_filter = req
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let level_filter = req
        .level
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let filtered: Vec<(usize, &ToolSearchEntry)> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            category_filter.is_none_or(|c| e.category.eq_ignore_ascii_case(c))
                && level_filter.is_none_or(|l| e.risk_level.eq_ignore_ascii_case(l))
        })
        .collect();

    if req.query.trim().is_empty() {
        return filtered
            .into_iter()
            .take(req.limit)
            .map(|(_, e)| SearchHit {
                name: e.name.clone(),
                score: 0,
                zh_title: e.zh_title.clone(),
                en_title: e.en_title.clone(),
                category: e.category.clone(),
                risk_level: e.risk_level.clone(),
                description: e.description.clone(),
                matched_terms: Vec::new(),
            })
            .collect();
    }

    let qa = analyze_query(&req.query);
    let active_geom = req
        .active_geometry_kind
        .as_deref()
        .and_then(normalize_geometry_kind);

    let mut scored: Vec<(usize, SearchHit)> = filtered
        .into_iter()
        .filter_map(|(idx, e)| {
            let (score, matched_terms) = score_entry(e, &qa, active_geom);
            (score > 0).then(|| {
                (
                    idx,
                    SearchHit {
                        name: e.name.clone(),
                        score,
                        zh_title: e.zh_title.clone(),
                        en_title: e.en_title.clone(),
                        category: e.category.clone(),
                        risk_level: e.risk_level.clone(),
                        description: e.description.clone(),
                        matched_terms,
                    },
                )
            })
        })
        .collect();

    scored.sort_by(|(idx_a, hit_a), (idx_b, hit_b)| {
        hit_b.score.cmp(&hit_a.score).then_with(|| idx_a.cmp(idx_b))
    });

    scored
        .into_iter()
        .take(req.limit)
        .map(|(_, hit)| hit)
        .collect()
}

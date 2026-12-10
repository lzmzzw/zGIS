# MCP 与 Agent 侧栏

用户可直接通过应用内 [空间分析工具箱](processing-toolbox.md) 运行 25 项矢量分析与统计，不需要启动 Agent 或 MCP。工具箱和 MCP 共用 Rust 引擎，来源保持不变，输出为独立结果。

## 使用入口

桌面应用启动时自动启用 MCP，固定监听 `http://127.0.0.1:9420/mcp`，仅本机访问。「设置 → MCP」可查看状态、停止或重新启用；手动停止仅影响本次运行，下次启动应用仍自动启用。端口占用或凭据读取失败时保留地图工作区，并在设置页显示原因。

Bearer token 首次启动时生成；Windows 保存到当前用户凭据管理器 `zGIS/MCP`，macOS 保存到当前用户钥匙串（service 为 `zGIS`、account 为 `zGIS/MCP`）。以后启动和启停均复用，不自动轮换。令牌不写入配置、恢复文件或日志。停止服务和退出应用关闭监听；固定令牌继续保留。

Codex 使用固定地址与安装包中的认证助手，不需要手动设置令牌环境变量。Windows 的 `mcp-headers.ps1` 只在客户端取得认证请求头时读取凭据管理器。当前用户默认安装路径的配置如下；修改安装目录时同步助手路径。

```toml
[mcp_servers.zgis]
url = "http://127.0.0.1:9420/mcp"
http_headers_helper = 'pwsh -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "C:\Users\PKUWHAI\AppData\Local\zGIS\mcp-headers.ps1"'
enabled = true
```

macOS 将 `zGIS.app` 放到 `/Applications` 后使用以下配置；放到其他目录时同步助手路径。`/bin/sh` 执行 app 内的 `mcp-headers-macos.sh`，助手按需从钥匙串读取固定令牌并返回认证请求头，钥匙串不可访问或令牌无效时失败，不回退到配置文件。不要手动执行助手或记录其标准输出。

```toml
[mcp_servers.zgis]
url = "http://127.0.0.1:9420/mcp"
http_headers_helper = "/bin/sh '/Applications/zGIS.app/Contents/Resources/mcp-headers-macos.sh'"
enabled = true
```

Codex 的 MCP 配置与认证助手支持见 [官方 MCP 文档](https://learn.chatgpt.com/docs/extend/mcp?surface=cli)。添加后重启 Codex 的 MCP 连接或重新打开聊天，再查看 `zgis` 工具。

Agent 对 zGIS 内部图层的操作统一使用 zGIS MCP，具体操作以工具清单和 schema 为准。当前图层自动同步为 WGS84 GeoJSON 快照，包括尚未保存的编辑；只传几何、属性和要素 ID，不传数据库连接、主键基线或密码。外部 GeoJSON、SHP、含 WKT 的 CSV 等数据优先交由 zGIS MCP 加载和分析，由调用 Agent 按自身权限规则判断是否可访问；zGIS 不校验外部文件访问授权。

### 内嵌 Agent

打开主界面右上角的 **Agent**，点击 **Codex CLI**、**Claude Code CLI** 或 **Antigravity CLI** 启动。只需预先在本机安装并登录所选 CLI；zGIS 自动连接本机 `zgis` MCP，无需手动配置。三种 CLI 使用同一套工具，可查询现有图层、进行缓冲或裁剪等矢量分析，也可将结果作为独立未保存图层添加到地图。可用终端的 `/mcp`（若所用 CLI 版本提供此命令）检查连接，也可在「设置 → MCP」查看调用审计。隐藏侧栏保留会话；停止会话后可改选另一种 CLI；停止 MCP 或退出应用会终止所属进程树。

三种 CLI 均在私有工作目录运行，不由 zGIS 改写 CLI 登录或全局配置，不检查或执行 CLI 更新。Codex 沿用只读 sandbox，禁用继承的 MCP、apps、plugins。Claude Code 加载用户级设置以复用已有认证，不加载项目和本地设置；通过本次会话的严格 MCP 配置连接 zGIS，禁用内置工具、用户 hooks 和云连接器，不覆盖组织托管策略，MCP 配置只保存令牌的环境变量引用。Antigravity CLI（`agy`）通过会话级 `--settings` 自动信任当前私有工作目录（仅本次会话生效，不改写 `~/.gemini/antigravity-cli/settings.json`），设置 `allowNonWorkspaceAccess: false`、允许 `mcp(zgis_sidebar/*)` 并拒绝本地命令、文件写入、联网及其他已发现的全局/插件 MCP，在私有会话目录写入 `AGENTS.md` 与私有 `.agents/mcp_config.json`（Unix 权限 `0600`，关闭会话时随目录清理）并预加载 Adaptive 核心工具。提示与工具返回的数据受所选 CLI 服务的数据政策约束。

## 工具

| 工具 | 用途 |
| --- | --- |
| `list_layers` / `describe_layer` | 当前图层、字段、要素数和版本 |
| `read_features` | 当前图层分页要素 |
| `load_vector_file` | 按路径加载外部矢量文件，生成缓存结果 |
| `spatial_query` | bbox 或 intersects/within/contains/touches/disjoint 查询 |
| `spatial_join` | 空间关联，源属性加匹配目标信息，可选 aggregations 指标 |
| `nearest` | 最近目标：点对使用 WGS84 椭球测地距离，其他几何使用成对局部近似 |
| `topology_check` | 无效几何、精确重复、XY 拓扑重复及面重叠报告 |
| `clean_geometries` | 移除空/无效几何，输出独立结果与移除原因预览 |
| `buffer` | 近似米制缓冲 |
| `clip` | 面与面裁剪 |
| `dissolve` | 面合并 |
| `intersection` / `difference` / `symmetric_difference` | 面相交、差集、对称差 |
| `centroid` / `point_on_surface` | 逐要素质心和表面代表点 |
| `convex_hull` / `envelope` | 逐要素凸包和轴对齐包络 |
| `multipart_to_singleparts` / `extract_vertices` / `polygon_to_lines` | 拆部件、提取顶点、面边界转线 |
| `simplify` / `geometry_attributes` | 近似米制简化及面积、长度属性 |
| `count_points` / `merge` | 面内点计数和两个图层汇集 |
| `layer_summary` | 几何、字段、范围摘要 |
| `read_result` | 分页读取结果或拓扑问题 |
| `publish_result` | 导入独立未保存结果图层 |
| `list_results` / `release_result` | 查看缓存预算、到期时间，释放指定临时结果 |

分析的 `source` / `target` 三选一：`{"layerId":"图层ID"}`、`{"resultId":"缓存结果ID"}`、`{"path":"Agent 已判断可访问的文件路径","crs":"EPSG:4326"}`。文件参数另支持 `wktField`、`xField`、`yField`；以工具返回的 schema 为准。示例 tools/call arguments：

```json
{"source":{"layerId":"图层ID"},"bbox":[116,39,117,41]}
```

将返回的 `resultId` 作为 `buffer` 的输入，再发布：

```json
{"source":{"resultId":"查询结果ID"},"distanceMeters":100}
```

```json
{"resultId":"缓冲结果ID","name":"100米缓冲"}
```

发布前检查源图层版本，源已修改则拒绝；同一结果重复发布不会重复创建图层。结果独立于源图层，用户使用现有保存/导出入口处理，不自动写文件或数据库。

当前共 33 个 MCP 工具，其中 25 项为分析。`simplify` 的 `toleranceMeters` 须 >0 且 ≤100000；`dissolve` 可传非空 `groupBy` 字段，按标量类型和值分组。相交的目标属性采用 `target_` 前缀，字段冲突继续加下划线；新字段避免覆盖原属性。输出要素、顶点及字节预算在生成过程中检查，超限不返回部分结果。具体语义见工具箱说明与实际 schema。

空间查询的 `bbox` 与 `target` 必须二选一，同时传入会明确报错；不再隐式按 OR 合并。`topology_check` 的 valid 仅代表所列 checks 范围内无问题；精确重复为 `duplicate_geometry`（含 Z），环起点/方向不同但 XY 相等为 `topological_duplicate`。空/无效几何单独报告，不参与成对关系计算。

`clean_geometries` 同时通过 MCP 与桌面/Web 工具箱提供。它只移除空/无效几何，不做吸附或拓扑修复；保留有效要素的 ID 与属性，源图层不变。摘要 analysis 返回 inputCount、retainedCount、removedCount、removed（前 100 项 index/reason）及 removedTruncated；预览截断不影响完整矢量输出。维度不支持、跨日期线/大跨度等能力限制仍拒绝整次调用，不当作无效几何删除。

### 分页与缓存生命周期

`field_statistics` 接受可选 `groupBy` 和必填 `metrics`（1–8 项 `{name,op,field?}`），`count_all` 不带 field，其余指标必填。返回 `type:table`、分组/输入数量和有界行预览；完整报告通过 `read_result` 的 `resultKind:rows` 分页读取，每行含 typed group、values 与 valid/null/missing counts。报告不能用于矢量来源或 `publish_result`；版本变化、过期和缓存预算规则不变。数值近似与类型规则见工具箱说明。

`read_features` 和 `read_result` 返回 `resultKind`、`returnedCount`、`nextOffset`、`hasMore`、`truncated`。按返回的 `nextOffset` 继续，不按请求 limit 推算；末页游标为 null。拓扑报告使用 `issues`，统计表使用 `rows`，矢量结果使用 `features`。矢量分页可传 `properties:["字段名"]` 只读取指定属性（空数组表示不读属性），以及 `includeGeometry:false` 省略几何及 bbox；投影不修改缓存或源图层。超过响应预算的首条记录明确返回 `RESULT_ITEM_TOO_LARGE`，调整字段/几何选择后重试，不返回无法推进的空成功页。加载/分析预览使用 `sampleTruncated` 提示样本不完整。

`load_vector_file` 的结果摘要包含独立的 `sourceCrs` 与 `workingCrs`。分析中间结果使用完毕后，先用 `list_results` 查看 `resultId`、剩余结果数/要素数/字节数和 `expiresInSeconds`，再调用 `release_result({resultId})`。释放仅影响指定临时缓存，后续读取或分析引用失效；已发布图层和待导入副本不变，重复释放返回 `released:false`。释放与正在执行的分析使用互斥锁协调：分析已取得的独立输入快照不受后续释放影响。没有自动淘汰仍在引用的有效结果。

缓存满返回 `RESULT_CACHE_FULL` 并提示释放中间结果，无需重启应用。上述错误码位于 `structuredContent.error.code`；原有 text 错误消息和 `isError` 保留。缓存释放属于可重算的临时结果操作，标记为非只读、幂等、局部破坏性；沿用 MCP 鉴权与会话代次检查，审计仅记录工具、临时缓存影响域和结果，不记录要素内容、凭据或结果 ID。

## 数据与计算边界

外部读取支持 GeoJSON、UTF-8 CSV（WKT 或 X/Y）、SHP 文件组和仅含一组 SHP 的 ZIP。只支持明确的 EPSG:4326 / EPSG:4490 / EPSG:3857（默认 4326，4490 按近似经纬度转换）；不能可靠识别的 PRJ 需显式指定 CRS，GeoJSON 按传统命名 `crs` 标记识别来源；无标记默认 4326，也可显式指定来源 CRS；显式值与标记冲突时拒绝读取。归一化移除 collection、feature 和 geometry 节点的输入 `bbox/crs`，避免工作坐标与旧投影元数据混用；用户属性中的同名字段保持不变。嵌套 CRS 必须与来源 CRS 一致，不接受混合坐标系。加载器独立保留来源 CRS 与 WGS84 工作 CRS，不把来源信息混入业务属性。中文 DBF 按 CPG 编码读取。高精度 GeoJSON 属性与 ID 转为文本保留；超安全精度 DBF 数值拒绝，避免静默损失。

支持 XY/XYZ，高程随分析、缓存、结果发布保留；未知新增顶点 Z=0。高程归属与多来源冲突规则见[工具箱的适用范围](processing-toolbox.md#适用范围)。空间关系与面叠加使用经纬度平面，拒绝跨日期线。nearest 的 Point 对使用 WGS84 椭球测地距离，不受近似模型的纬度/跨度限制；其他几何对按各自局部范围投影，结果属性明确标注 distanceModel/geodesic。非点最近距离、缓冲、量算与简化仍为局部等距圆柱近似，适用纬度 ±75°、经纬跨度不超过 5°，缓冲最大 100 km，不承诺测绘级精度。Clip 仅支持面。拓扑报告不覆盖完整的缝隙、悬挂线和网络连通规则，也不自动修复。

每个分析输入层与结果最多 10 万要素、100 万顶点；相交类查询、叠加、点计数及拓扑使用 R-tree 索引，单次分析最多 100 万实际包络候选对；裁剪/差集仅构造候选局部掩膜。纯 Point nearest 使用球面索引剪枝，按实际椭球距离计算次数计数；非点 nearest 与 disjoint join 仍按全部需计算的配对计数。局部掩膜、相交、关系、拓扑、融合、缓冲及非点 nearest 的重复处理另限累计 1000 万工作顶点（缓冲按输入顶点的 64 倍估算）；结果限 100 MiB。当前快照最多 10 万要素/100 MiB；缓存最多 20 个结果、20 万要素/100 MiB，30 分钟失效；工具响应样本最多 100 条/512 KiB，完整数据分页读取。MCP HTTP 通道最多并发 8，桌面工具箱与 MCP 共用 2 个计算槽位，请求最多 2 MiB。大规模工程级计算应使用专业 GIS 引擎。

PostGIS 表按实际场景选择 zGIS MCP 分析已加载图层快照，或通过 DBX 直接操作数据库。zGIS MCP 不直连数据库，不提供任意 SQL、shell、源文件覆盖或数据库提交工具；审计保存有界调用摘要，不记录访问 token。

## 工具清单展示

「设置 → MCP」直接显示服务状态、操作、地址和令牌；连接配置默认收起，不再展示最近工具调用；后端有界审计能力保留。「工具详情」按图层与数据、空间分析、分析结果分组，显示中文名称、tool 标识和工具总数；展开单个工具后显示完整说明。清单默认收起，首次展开加载；支持错误重试和空清单提示，服务停止时也可查看。

清单通过只读桌面命令 `gis_mcp_tool_catalog` 读取与 MCP `tools/list` 相同的 `definitions()`，不需要启动服务或访问令牌。新增工具即使没有预设中文名称，也会以原标识列入「其他工具」，不会被过滤。此入口仅展示，不执行 tool。

## 计算调度与工作区同步

计算任务采用 120 秒协作式截止时间，在读取、候选遍历和结果生成检查点响应取消。MCP 客户端可发送经同一 Bearer 鉴权的 `notifications/cancelled`，`params.requestId` 指向当前服务代次的请求；关闭服务取消该代次任务。任务实际结束后才释放计算槽位，单次底层几何运算无法强制中断。缓存或发布已经完成原子提交时，迟到取消不会将其改报为取消。错误码区分 `ANALYSIS_BUSY`、`ANALYSIS_CANCELLED`、`ANALYSIS_TIMEOUT` 与重复任务。详见 [计算运行时](analysis-runtime.md)。

桌面首次同步完整工作区，随后仅发送内容或名称改变的图层及删除 ID；切换活动图层无需重传要素。后端保存不可变共享快照，在接收变更时计算版本和字段，元数据读取不再反复遍历所有要素。增量合并后仍校验工作区总预算；同步失败时 `list_layers` 返回 `synchronized:false` 与 `syncError`，旧快照不能继续用于分析，前端自动重试成功后恢复。

发布队列可重复读取，桌面按稳定结果 ID 去重，成功写入恢复副本后才确认移除。队列跨 MCP 停止/重启保留，但尚未进入恢复副本的队列不能跨 Rust 进程崩溃恢复。释放缓存不影响已接受的发布。分页先对借用数据计数，确认响应预算后才复制所选字段。共享引用、计算槽位和字节预算不等同于全进程 RSS 硬限制。

外部读取增加单要素 100 万坐标位置、单次加载 200 万坐标位置预算。GeoJSON 常见的 type 在 features 之前的顺序可逐要素读取；兼容其他键顺序时仍可能先构造完整 JSON。文件加载与后续分析预算不同，加载成功不保证整层可一次分析。算法及实测范围见 [空间计算性能](spatial-performance.md)。

空间关联 `spatial_join` 可传 `aggregations`，指标定义与 `field_statistics.metrics` 相同；省略时兼容旧输出。每源按匹配目标要素累计，输出字段冲突统一追加下划线，`analysis.aggregationFields` 给出指标名到实际字段名的映射；`aggregationScope` 和 `overlapPolicy` 标明按源统计及跨源重复计入规则。数值保护、预算、取消与缓存规则沿用既有入口，参见[工具箱](processing-toolbox.md)。

# zGIS 原生 IPC

## 应用信息与项目链接

- `check_app_update`：读取当前运行版本并查询固定公开 GitHub Releases API，返回 `{currentVersion,status,latestVersion?}`。status 为 current、available 或 unpublished；404 表示暂无可用公开发行版，HTTP 错误或无效版本返回错误，不当作已是最新。SemVer 比较包含预发布优先级、忽略构建元数据。请求 10 秒超时、256 KB 上限，不附带令牌。
- `download_app_update {expectedVersion}`：仅下载比运行版本新的正式版本，查询固定仓库对应 tag，选择 Windows x64 NSIS 或 macOS ARM64 DMG，核验 `SHA256SUMS.txt` 后保存私有缓存；返回 `{version,installation:'restart'|'manual'}`，不暴露或接受安装路径。连接超时 15 秒，每请求最多 300 秒，元数据/校验文件最多 256 KiB、安装包最多 512 MiB；HTTPS 重定向仅允许 GitHub 发布资源域名，最多 5 次。并发下载被拒绝，下载失败不改变当前应用。
- `install_app_update {expectedVersion}`：仅使用本次进程已下载的匹配版本，安装前重新核验缓存内容。Windows 在工作副本和配置保存成功后启动隐藏系统 PowerShell helper，等待当前进程退出（最多 120 秒），再次核验 SHA-256 后以 `/S /UPDATE /D=<当前 exe 目录>` 运行安装器；安装器最多等待 300 秒，退出码为 0 时删除缓存并重启同一路径应用；失败保留安装包，安装器已退出时重启原应用。超时不强制终止仍在安装的进程，也不并发启动应用。结果写入应用缓存 `updates/install-result.json`，只含版本、success 和无路径的错误码。helper 使用固定编码脚本和环境输入，不接受前端命令或路径；命令返回只证明 helper 启动，最终安装需以新进程版本核验。macOS 仅打开已核验 DMG，用户仍需手动拖入 Applications 替换，应用不自动退出，可重复打开 DMG。SHA-256 校验用于下载完整性验证，与安装包来自同一发行版，不能替代独立数字签名或 Apple 公证。
- `open_project_link {target}`：target 仅允许 github、license、releases，分别映射项目仓库、GNU GPL 3.0 和项目发布页；Windows 使用 ShellExecuteW，macOS 使用系统 `/usr/bin/open` 在默认浏览器打开，不接受任意 URL 或 shell。
- `set_locale {locale}`：同步桌面前端语言设置（`zh-CN` / `en-US`）到原生对话框标题与错误提示。

前端参数使用 camelCase。错误返回中文字符串；数据库密码按用户授权加密持久化：Windows 使用当前用户 DPAPI，macOS 使用 AES-256-GCM，密钥保存在当前用户钥匙串。普通配置与恢复文件不含密码。

## GDB 只读来源

- `gdb_open {requestId,zipped}`：通过原生选择器选择 `.gdb` 目录或 ZIP，返回 `{sourceId,path,fingerprint,layers,warnings}`，取消返回 null。图层目录包含名称、分组、别名、几何类型、可选计数、来源 CRS/WKT、原始字段 schema、supported/reason 和 warnings；不为取得计数扫描全库。
- `gdb_read {requestId,sourceId,layerName,limit,fields?,bounds?,allowApproximateDatum?}`：仅读取本次进程已登记且指纹一致的来源。`limit` 为 1–100000，`bounds` 为不跨日期线的 WGS84 `[west,south,east,north]`，`fields` 使用原始字段名。返回 `{features,sourceCrs,sourceCrsWkt,fields,geometryType,warnings,truncated,loadedCount,readLimit,bounds?,sourceFingerprint,transformation}`；features 使用 WGS84 XY、保留原 Z，源 FID 为文本。CGCS2000 近似转换默认关闭，须显式传入 `allowApproximateDatum:true`。
- `gdb_cancel {requestId}`：取消匹配请求，终止所属隔离读取子进程。目录发现与读取串行，已有任务时返回 `GDB_BUSY`；应用退出释放子进程。命令不接受任意 GDAL 参数、SQL、写模式或运行时路径。

`requestId` 仅允许 1–128 位 ASCII 字母、数字、下划线与连字符。目录发现超时 45 秒，读取超时 120 秒；容量、格式兼容、错误及恢复边界见 [GDB 说明](../docs/gdb.md)。图层始终只读，现有导出生成新副本，不绑定输出来源。

## 数据源管理

- `load_database_sources` / `save_database_sources {sources}`：PostGIS 安全源配置；MySQL 对应 `load_mysql_sources` / `save_mysql_sources`。源为 `{id,name,host,port,database,user,sslMode}`，不接受 password 或未知字段。
- `load_database_source_password {engine,sourceId}`：返回密码或 null；`save_database_source_password {engine,sourceId,password}` 与 `delete_database_source_password {engine,sourceId}` 保存/删除密码。engine 仅 postgis/mysql，两引擎隔离。固定私有文件 `database-passwords.dat`，使用对应平台的上述加密方式并原子写入，密码最大 4096 bytes、存储最大 1 MiB；错误不含密码。
- `discover_database_tables {connectionId}` / `discover_mysql_tables {connectionId}`：返回 `{schemas,tables}`，表包含 schema/table、columns、keyColumns、geometryColumns（name/srid/type）。MySQL schemas 为空，表属于连接指定数据库。
- `preview_database_table {connectionId,schema,table,limit}` / `preview_mysql_table {connectionId,table,limit}`：返回 `{columns,rows,truncated}`，limit 为 10 或 20，单次最多 128 列/1 MiB，15 秒超时；非空值以字符串保留精度，复杂/大字段摘要。
- `connect_mysql_database {config}` / `disconnect_mysql_database {connectionId}`：MySQL 独立会话，TLS require/prefer 均验证证书且不降级，disable 明确启用明文。
- `query_mysql_geometry {connectionId,schema,table,geometryColumn,geometryKind?,limit,srid?,bbox?}`：返回 `{features,srid,truncated,writable}`，最多 100000 条，geometry/WKT 工作坐标 4326；未知 geometry SRID=0 需明确确认，其他拒绝。保留 NULL 几何、稳定主键身份、完整属性及提交基线；geometry 基线保存原始存储。二进制属性或单属性超过 64 KiB/完整结果超过 100 MiB 拒绝。writable=false 时前端只读。
- `commit_mysql_changes {connectionId,layer,changes,schemaChanges?}` 与 PostGIS `commit_changes` 使用相同变更契约。支持新增/修改/删除记录、几何与属性分离，InnoDB 事务锁行比较完整基线，参数化并拒绝字段转换警告。MySQL 几何写回只支持二维，属性修改保持原 geometry/SRID；WKT 字段保留文本类型。几何写入及字段同步要求 MySQL 8+。
- `schemaChanges` 为 `{kind:'add'|'rename'|'delete',name,newName?}[]`，新增 nullable varchar(255)，重命名保留类型。禁止删除/重命名主键、几何、生成字段及不安全依赖。PostGIS ALTER 与记录写入同一事务；MySQL 使用单次原子 ALTER 后再提交记录，结构已提交而数据失败会返回“提交结果待核对”，前端禁止原批次重试并要求重新加载。

| command | 参数 | 返回 |
| --- | --- | --- |
| `rename_source_file` | `{sourceId:string,newName:string}` | `{sourceId,name,path}`；只重命名已打开文件，保留扩展名，SHP 同步组件，检测外部修改且拒绝覆盖；失败回滚 |
| `open_files` | 无 | `[{name,size,sourceId,sourcePath,sourceHash}]`，取消返回空数组 |
| `read_open_file` | `{sourceId}` | 原生二进制响应，前端接收 ArrayBuffer；只允许已登记来源，读取时校验大小和原指纹 |
| `stage_file_content` | UTF-8 二进制分片，附 `x-zgis-output-id/part/final`；单片 1 MiB、累计 256 MiB | 无；只暂存正文，不写源文件或打开对话框 |
| `save_file` | `{sourceId?:string,sourcePath?:string,sourceHash?:string,suggestedName,content?:string,transferId?:string,overwrite,preserveExtension?:string}`，content 与 transferId 必须二选一 | `{sourceId,name,path,sourceHash}\|null`，覆盖保存按来源指纹校验，取消返回 null |
| `export_shapefile` | `{features:Feature[],suggestedName:string,crs?:string}` | `{sourceId,name,path}\|null`，取消返回 null；只保存新的 ZIP |
| `save_shapefile_source` | `{features:Feature[],sourceId?:string,sourcePath?:string,sourceHash?:string,crs?:string,zipMember?:string}` | `{sourceId,name,path,sourceHash}`；回写 SHP 文件组或 ZIP 中指定图层，指纹冲突拒绝，失败回滚；ZIP 保留其他成员 |
| `save_shapefile_folder` | `{features:Feature[],suggestedName,crs?:string}` | `{sourceId,name,path,sourceHash}\|null`；选择文件夹保存新 SHP 文件组，拒绝同名目标 |
| `save_recovery` | UTF-8 原始二进制请求体；大快照附 `x-zgis-recovery-id/part/final` 分片头，最终完整内容必须为合法 JSON；兼容旧单包内部调用 | 无；分片接受不代表已落盘 |
| `load_recovery` | 无 | 原始 UTF-8 `ArrayBuffer`；无副本时为零长度 |
| `connect_database` | `{config:{host,port,database,user,password,sslMode}}` | `connectionId` |
| `disconnect_database` | `{connectionId}` | 无；移除 PostGIS 连接并失效该连接排队请求 |
| `discover_layers` | `{connectionId}` | `Layer[]` |
| `query_layer` | `{connectionId,schema,table,geometryColumn,geometryKind,srid?:number,limit,bbox?:number[]}` | `{features,srid,truncated}` |
| `commit_changes` | `{connectionId,layer,changes,schemaChanges?}` | `{committed,reloadRequired:true}` |
| `export_database` | `{connectionId,schema,table,features,newTable:true}` | `{inserted,schema,table}` |

`Layer={schema,table,geometryColumn,geometryKind:'geometry'|'wkt',srid,keyColumns:string[],columns:{name,type,nullable,generated,hasDefault}[]}`。WKT 候选来自文本列，用户必须自行选择实际 WKT 字段及其 SRID。geometry 类型使用数据库发现的 SRID。

查询 feature 为 `{id,geometry,properties,dbKey,baseline}`。geometry 是 EPSG:4326 GeoJSON；properties 是除几何字段以外的列，全部非 NULL 值使用数据库 `::text` 安全表示。baseline 包含全部列（包括原始几何文本），dbKey 保存主键列值；两者原样传回提交。日期、精确数值、大整数均保持字符串。

变更为 `{kind:'insert'|'update'|'delete',dbKey,baseline,geometry,properties,geometryChanged?:boolean}`。geometry 使用 EPSG:4326 GeoJSON 或 null，后端转换到目标 SRID。属性更新应传 `geometryChanged:false` 以保持原几何不变；新增总写几何。提交重新发现字段，在事务中锁行比较 baseline，任何冲突均整体回滚。生成字段不写入，属性只更新与 baseline 不同的字段；json/jsonb 属性接受合法 JSON 文本。几何写入先通过二维检查和 ST_IsValid。没有主键的图层只读；不支持编辑自定义字段类型。提交成功后必须重新查询获取新基线。

`export_database.features` 接受 GeoJSON FeatureCollection 或 Feature 数组。只创建新表，字段为 `id bigint identity`、`properties jsonb`、`geom geometry(Geometry,4326)`；不展开任意属性为数据库列，不覆盖现有表。

TLS `require` 和 `prefer` 均验证系统受信证书并要求加密；prefer 不自动回退明文，明文仅在用户明确选择 disable 时启用。查询限制 100000 条并返回 truncated，有主键时稳定排序；bbox 为 WGS84 `[west,south,east,north]`，geometry 使用源 CRS 包围盒过滤，WKT 文本忽略 bbox，首版无分页；目标表预览和加载只读取指定表的元数据，不重复扫描全库。导出最多 100000 条，提交最多 10000 条。无真实数据库验证证据时，不声明连接和事务已实测。

PostGIS 通过 `query_raw` 逐行构造要素，目标表元数据验证、查询与遍历共用 30 秒期限；超时失效当前连接；完整响应（含 geometry、properties、dbKey、baseline）最多 100 MiB，超限报错且不返回部分记录。单行网络解码和服务端缓冲峰值不受该预算保护。连接握手及会话初始化分别最多 10 秒。PostGIS/MySQL 各最多 8 连接，耗时请求只锁对应连接，同连接队列等待最多 35 秒；断开移除注册项并使排队请求失效，已经执行的操作允许按原有事务和超时边界结束。

文件读取、GeoJSON/CSV 保存和恢复副本上限 256 MiB；SHP 导出仍受共享内核 100 MiB 预算限制。打开在阻塞任务线程执行，选择单个 SHP 自动带同目录同名 DBF/SHX/PRJ/CPG。路径只在后端句柄表管理，仅 csv/json/geojson 可保存和覆盖。覆盖前比较 SHA-256 指纹；同目录临时写入、sync、内容核验后，Windows 调用 ReplaceFileW，macOS 使用同目录 rename 原子替换。恢复数据保存在应用私有目录 recovery.json，首版只存最近一次快照；读写使用二进制 IPC，避免再次转义整个 JSON 字符串，读盘和保存校验均在阻塞任务线程执行。

恢复分片标识为 UUID，序号从 0 严格递增；每片最多 1 MiB、累计 256 MiB。part=0 替换未完成传输；缺失、重复或不匹配的头、乱序、超限、最终 JSON 无效均拒绝并释放待接收内容，原恢复文件不变。空闲五分钟后释放未结束传输。产品备份 Promise 只有在全部分片及最终原子写入成功后完成，退出屏障等待整个 Promise。

分片接收逐片写入 OS 临时文件，不累计整份 Vec/String；UTF-8 增量校验只保留最多三个尾字节。恢复最终使用 64 KiB 缓冲读取并验证完整 JSON，最多 128 层嵌套。错误、过期和进程退出关闭上传临时文件句柄，释放对应磁盘空间。

GeoJSON/CSV 产品保存逐要素/逐行生成文本，先分片暂存，最后仅以 transferId 和来源元数据调用 save_file。输出传输与恢复传输隔离；输出只保留一份待接收或完成的临时文件，完成后五分钟过期，标识仅消费一次。UTF-8 校验允许 CSV 文本，不强制 JSON；路径选择、来源指纹及禁止覆盖规则仍由原保存入口执行。发布使用固定 64 KiB 缓冲流式复制到目标同目录临时文件，sync_all 后验证完整长度和 SHA-256，关闭句柄后原子替换；Windows 清除临时属性。临时盘与目标盘需要暂存空间；强杀可能留下发布阶段的同目录临时文件，正式文件仍受原子替换保护。旧单包/内联正文兼容入口以及 load_recovery 仍会整份驻留内存。

`export_shapefile` 将 WGS84 二维工作要素转换并写成 SHP/SHX/DBF/PRJ/CPG ZIP。`crs` 可选 EPSG:4326（省略时默认）、EPSG:4490、EPSG:3857，其他值拒绝；PRJ 与输出坐标一致，3857 拒绝超出有效纬度的输入。4490 采用近似经纬度转换，不含测绘级基准改正。输出前检查单一几何类别、字段命名、类型、长度与数值精度；不静默截断或填充缺失属性。原生对话框选择 ZIP，拒绝已存在目标，临时写入与核验后以不覆盖方式提交单个 ZIP；不提供原 SHP 文件组覆盖接口。返回身份仅表示导出文件，不绑定到编辑图层的覆盖句柄。字段和几何限制见根 README 的“SHP 编辑与另存”。

## 空间分析与 Agent

- `gis_mcp_status` / `gis_mcp_set_enabled {enabled}`：返回 `{enabled,endpoint?,token?,startupError?,headersHelper?}`；应用启动自动启用，地址固定为 `http://127.0.0.1:9420/mcp`。token 首次生成后保存到当前用户 Windows 凭据管理器或 macOS 钥匙串并复用，停止和重启不轮换；不写配置或日志。headersHelper 为安装资源目录中的平台认证助手命令，Windows 使用 PowerShell，macOS 使用 `/bin/sh`；startupError 展示启动失败原因。
- `gis_workspace_sync {layers,activeLayerId,incremental?,removedLayerIds?,rejected?}`：layers 为 `{id,name,features}`，只接受标准 GeoJSON Feature 快照。默认全量替换；incremental=true 合并变更并删除 removedLayerIds，按合并后总量检查预算。前端预算超限时传空 layers 和 `rejected="size"|"count"`，原生仅记录同步失败，不接收巨型内容；此参数属于内部 IPC，不对 MCP 工具公开。后台串行执行；包括提前拒绝在内的失败均标记旧快照不可用于新分析，成功后恢复。
- `gis_results_drain`：重复读取待导入的 `{id,name,features}` 结果，不移除队列。`gis_results_ack {resultIds}`：最多确认 20 个结果，幂等移除；前端按稳定 ID 去重并在恢复副本写入成功后确认。队列跨 MCP 重启保留，不跨应用进程崩溃保留。
- MCP 缓存与待导入结果各有独立 100 MiB 大小预算，队列最多 20 个结果；缓存预算检查采用流式计数。HTTP 连接绑定启动代次，服务停止重启后旧连接不能继承新服务。初始化版本取自 Cargo 包版本。
- `gis_mcp_audit`：有界工具审计摘要。
- `gis_mcp_tool_catalog`：返回已注册的 33 个 MCP 工具元数据目录（名称、描述、风险等级与输入 schema）。
- `agent_open {cli}` / `agent_current`：返回 `{sessionId,cli,running}`；`cli` 只能是 `codex`、`claudeCode` 或 `antigravity`，current 无会话时返回 null。如果另一种 CLI 的会话仍在运行，须先停止再启动。
- `agent_read {sessionId}`：`{data,sequence}`；`agent_write {sessionId,data}`、`agent_resize {sessionId,cols,rows}`、`agent_close {sessionId}`。
- 事件 `zgis-agent-output {sessionId,data,sequence}` 与 `zgis-agent-exit {sessionId,cli,running}`；先订阅后回放，按序号去重。启动与关闭按代次串行校验，取消中的启动不能发布会话。

MCP 工具及计算边界见 [空间分析说明](../docs/spatial-mcp.md)。zGIS 内部图层的 Agent 操作统一使用 zGIS MCP，具体操作以工具清单和 schema 为准。外部文件是否可访问由调用 Agent 按自身权限规则判断，zGIS 不校验外部文件访问授权；这些接口不提供任意文件写入、数据库提交或 shell 调用。PostGIS 按场景使用 zGIS 已加载图层快照或 DBX 直接操作，zGIS MCP 不提供数据库直连。

### 默认与来源坐标系

`query_layer.srid` 省略时默认 4326。文本 WKT 按所选 4326/4490/3857 解析后转换到 WGS84；几何提交转换回来源。geometry 列声明 SRID=0 时，仅对实际 SRID=0 的记录在查询表达式中赋予 4326，保留已有非零 SRID；地图范围过滤在 4326 中比较。读取不会持久化重标记，后续几何修改以有效来源 SRID（缺失时 4326）写回。

外部 GeoJSON 支持命名 `crs` 的 EPSG 标记；无标记默认 4326，显式来源与标记冲突或未知标记拒绝。内部同步和数据库传入的工作 GeoJSON 仍为 4326。

### 底图配置

- `save_preferences {content}`：保存 JSON 字符串，Windows 使用当前用户 DPAPI 加密，macOS 使用 AES-256-GCM 加密并将密钥保存到当前用户钥匙串，最大 1 MB。
- `load_preferences`：返回解密后的 JSON 字符串或 null；读取失败不覆盖旧配置。
- 当前配置为 `{version:2, services, selected, visible}`。服务包含 `id/name/type/preview/url/attribution/enabled`，可选 `previewImage` 为不超过 128 KB 的 PNG data URL，`enabled` 缺省为 true；可选 `maxZoom` 为 0–42 的整数，预置 OpenStreetMap 为 19。`url` 为包含 `{z}`、`{x}`、`{y}` 的 HTTP(S) 地址。
- 前端兼容旧配置：补齐 OSM 地址，移除无自定义地址的旧天地图预置，保留自定义服务和顺序；不再保存全局注记或 tk。空服务列表合法，隐藏服务不参与当前选择；没有可显示服务时 `selected` 为 `none`。服务内容校验失败时保留旧文件并显示错误。

- `fetch_basemap_tile {url:string}`：只读下载单张 HTTP(S) 瓦片并返回图片 data URL，仅供设置保存时合成武汉预览，不暴露为 MCP 工具。拒绝 URL 用户名/密码，最多 3 次重定向、8 秒请求超时、2 MB 响应上限；校验图片类型，错误不含服务地址或密钥。前端并行合成 288×144 PNG，整个预览最多等待 8 秒。保存配置超过 1 MB 时仅裁减可重新获取的预览缓存，优先保留当前底图预览，不删除服务信息。取消后忽略晚到结果；失败保留同地址旧预览，地址变化时移除旧缓存，均允许保存服务。

- `gis_run_analysis {operation,parameters,source,target?,jobId?}`：后台纯内存分析，桌面与 MCP 共用 2 个槽位和 120 秒协作式截止时间；jobId 可选。
- `gis_cancel_analysis {jobId}`：仅取消桌面命名空间任务，返回是否接受取消；不代表底层几何调用已经停止。

SHP 的 sourceHash 为整组内容指纹，包含配套与索引文件；ZIP 为整个压缩包指纹。保存成功同步同源句柄与前端图层指纹。恢复仅保存文件关联元数据，不保存运行期句柄；缺失来源 CRS/CSV 配置的旧快照不可直接回写。

原生拖入事件 `gis-files-dropped` 使用同一文件元数据结构，前端先校验批次总量再调用 `read_open_file`。不把源路径作为任意读取命令参数。前端 adapter 兼容旧测试夹具的 bytes，但新原生返回不再 JSON 编码字节数组。两引擎每 256 条加载记录让出 Tokio 执行权，最终结果直接接管要素数组；条数与字节预算包含完整基线，超限整体拒绝。

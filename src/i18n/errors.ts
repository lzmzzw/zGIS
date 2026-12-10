/** Canonical service messages. Placeholders preserve filenames, field names and external details. */
const errors: Record<string, string> = Object.fromEntries(`
单次导入文件总大小不能超过 {0} MB。|The total size of files in one import must not exceed {0} MB.
CSV 表头或首条记录超过 8 MiB，无法生成预览|The CSV header or first record exceeds 8 MiB. Preview cannot be generated.
解析任务已达到并发上限，请等待或取消当前导入|Parser concurrency limit reached. Wait for or cancel the current import.
CSV 预览超过时间预算，请检查记录大小或稍后重试|CSV preview exceeded its time budget. Check record sizes or try again later.
文件解析超过时间预算，请拆分文件后重试|File parsing exceeded its time budget. Split the file and try again.
预览仅包含前 8 MiB 内的完整记录；导入时校验全部记录|The preview contains only complete records in the first 8 MiB. All records are validated on import.
预览仅校验前 5 行；导入时校验全部记录|Only the first five rows are validated in the preview. All records are validated on import.
ANALYSIS_BUSY: 分析任务正在运行，请稍后重试|ANALYSIS_BUSY: An analysis is already running. Try again later.
ANALYSIS_CANCELLED: 分析已取消|ANALYSIS_CANCELLED: Analysis cancelled
ANALYSIS_DUPLICATE: 任务标识正在使用|ANALYSIS_DUPLICATE: Job ID is already in use
ANALYSIS_TIMEOUT: 分析超过时间预算|ANALYSIS_TIMEOUT: Analysis exceeded its time budget
Agent 会话不存在|Agent session does not exist
Agent 启动已取消|Agent startup cancelled
Agent 启动已取消或 MCP 会话已改变|Agent startup cancelled or MCP session changed
Agent 已退出|Agent has exited
Agent 状态不可用|Agent state unavailable
Agent 输入失败|Agent input failed
Codex CLI 不可用或配置无效，请检查安装与登录状态|Codex CLI unavailable or misconfigured. Check installation and sign-in.
Codex MCP 名称无法安全隔离|Codex MCP names cannot be safely isolated
Codex 配置探测超时|Codex configuration probe timed out
Claude Code CLI 探测超时|Claude Code CLI probe timed out
未能启动 Claude Code CLI，请检查安装|Failed to launch Claude Code CLI. Check installation.
无法创建 Claude Code 会话配置|Could not create the Claude Code session configuration.
Antigravity CLI 探测超时|Antigravity CLI probe timed out
未能启动 Antigravity CLI，请检查安装|Failed to launch Antigravity CLI. Check installation.
无法创建 Antigravity 会话配置|Could not create the Antigravity session configuration.
请先停止当前 Agent 会话|Stop the current Agent session first.
DBF包含超出安全精度的数值，请将该字段转换为文本再加载|DBF contains numbers beyond safe precision. Convert the field to text before loading.
DBF头不完整|Incomplete DBF header
EPSG:3857 不支持超出 ±85.05112878° 的纬度|EPSG:3857 does not support latitudes beyond ±85.05112878°
Feature属性必须为对象或null|Feature properties must be an object or null
Feature缺少geometry|Feature is missing geometry
GeoJSON含重复字段|GeoJSON contains duplicate fields
GeoJSON坐标系标记无效或不支持|Invalid or unsupported GeoJSON CRS
GeoJSON嵌套crs标记与来源坐标系冲突，不支持混合坐标系|Nested GeoJSON CRS conflicts with the source CRS. Mixed coordinate systems are unsupported.
MCP 固定令牌无法保存到 Windows 凭据管理器|Cannot save the MCP token to Windows Credential Manager
MCP 固定令牌格式无效|Invalid MCP token format
MCP 固定令牌格式无效，请检查 Windows 凭据管理器的 zGIS/MCP 条目|Invalid MCP token. Check the zGIS/MCP entry in Windows Credential Manager.
MCP 外部客户端鉴权仅支持 Windows|External MCP client authentication is supported only on Windows
Mysql 连接失败，请检查参数、权限与受信证书|MySQL connection failed. Check parameters, permissions and trusted certificates.
Mysql 连接超时|MySQL connection timed out
PRJ无法严格识别为EPSG:4326/4490/3857，请明确指定已核实的crs或预先转换|PRJ cannot be identified as EPSG:4326/4490/3857. Specify a verified CRS or convert first.
PostGIS geometry_columns 不可读取，请确认扩展和权限|Cannot read PostGIS geometry_columns. Check the extension and permissions.
SHP 包含重复配套文件|SHP contains duplicate companion files
SHP 另存仅允许 ZIP 文件；不会覆盖原 SHP 文件组|Save SHP as ZIP only. The source SHP files will not be overwritten.
SHP 另存必须使用新 ZIP 文件名，不能覆盖已有文件|Use a new ZIP filename to save SHP. Existing files cannot be overwritten.
SHP 文件组超过 100 MB|SHP file set exceeds 100 MB
SHP 配套路径不是文件|SHP companion path is not a file
SHP文件组大小超过100MB|SHP file set exceeds 100 MB
SHP缺少PRJ，请明确提供crs|SHP is missing PRJ. Specify the CRS.
SSL 模式无效|Invalid SSL mode
Schema 数量超过浏览上限|Schema count exceeds the browsing limit
TLS 数据库连接失败，请检查连接参数与受信证书|TLS database connection failed. Check connection parameters and trusted certificates.
ZIP 含无效或越界路径|ZIP contains invalid or out-of-bounds paths
ZIP 含重复成员路径|ZIP contains duplicate member paths
ZIP 图层成员路径无效|Invalid ZIP layer member path
ZIP 文件数量超过 1000|ZIP contains more than 1,000 files
ZIP 来源图层成员不存在|Source layer member does not exist in ZIP
ZIP 解压大小超过 100 MB|Uncompressed ZIP exceeds 100 MB
ZIP 输出解压大小超过 100 MB|Uncompressed ZIP output exceeds 100 MB
ZIP 输出超过 100 MB|ZIP output exceeds 100 MB
ZIP包含重复配套文件|ZIP contains duplicate companion files
ZIP只能包含一组SHP|ZIP must contain exactly one SHP file set
ZIP含越界路径|ZIP contains out-of-bounds paths
[已脱敏]|[redacted]
bbox 必须为数值|bbox values must be numbers
bbox 必须有四个数值|bbox must contain four numbers
bbox 范围无效|Invalid bbox extent
bbox 需要有效 WGS84 [west,south,east,north] 边界|bbox requires valid WGS84 [west,south,east,north] bounds
distanceMeters 必须 > 0 且 <= 100000|distanceMeters must be > 0 and <= 100000
groupBy 必须是非空字符串|groupBy must be a nonempty string
macOS 钥匙串中的 MCP 固定令牌格式无效|Invalid MCP token in macOS Keychain
macOS 钥匙串中缺少本机加密密钥|Local encryption key is missing from macOS Keychain
predicate 必须为字符串|predicate must be a string
spatial_query 的 bbox 与 target 必须二选一|spatial_query requires exactly one of bbox or target
sslMode 必须为 disable、require 或 prefer|sslMode must be disable, require or prefer
toleranceMeters 必须 > 0 且 <= 100000|toleranceMeters must be > 0 and <= 100000
wktField不能与xField/yField同时指定|wktField cannot be specified together with xField/yField
zGIS 启动失败|zGIS failed to start
{error}；还原文件组失败：{detail}|{error}; Failed to restore file set: {detail}
下载更新失败或超时|Update download failed or timed out
下载更新服务暂不可用|Update download service is temporarily unavailable
不支持 GeometryCollection|GeometryCollection is unsupported
不支持 WKT M/ZM|WKT M/ZM is unsupported
不支持WKT几何集合|WKT geometry collections are unsupported
不支持Z/M或特殊几何|Z/M or special geometries are unsupported
不支持的CPG编码|Unsupported CPG encoding
不支持的空间谓词|Unsupported spatial predicate
不支持空WKT|Empty WKT is unsupported
不支持空几何|Empty geometries are unsupported
不支持空面|Empty polygons are unsupported
不支持编辑自定义字段类型|Editing custom field types is unsupported
不支持跨日期变更线或跨度超过 180 度的几何|Geometries crossing the antimeridian or spanning more than 180 degrees are unsupported
不能修改自动生成字段|Generated fields cannot be modified
不能删除或重命名主键、几何列或自动生成字段|Primary keys, geometry columns and generated fields cannot be deleted or renamed
不能导入凭据目录中的文件|Files in credential directories cannot be imported
主键目录超过浏览上限|Primary key catalog exceeds the browsing limit
仅允许安装更新的正式版本|Only newer stable releases can be installed
仅支持 GeoJSON、CSV、SHP 文件组和 ZIP|Only GeoJSON, CSV, SHP file sets and ZIP are supported
仅支持 Point、MultiPoint、LineString、MultiLineString、Polygon、MultiPolygon|Only Point, MultiPoint, LineString, MultiLineString, Polygon and MultiPolygon are supported
仅支持 XY/XYZ 坐标，不支持 M/ZM|Only XY/XYZ coordinates are supported; M/ZM is unsupported
仅支持EPSG:4326/4490/3857|Only EPSG:4326/4490/3857 are supported
仅支持GeoJSON、CSV、SHP及SHP ZIP|Only GeoJSON, CSV, SHP and SHP ZIP are supported
仅支持二维坐标，不允许静默丢弃 Z/M|Only 2D coordinates are supported. Z/M values cannot be silently discarded.
仅支持二维或带高程XYZ坐标，不支持M/ZM|Only 2D or XYZ coordinates with elevation are supported; M/ZM is unsupported
仅支持有限二维或XYZ坐标的基础几何；M/ZM、空几何或 GeometryCollection 不可写入|Only basic geometries with finite 2D or XYZ coordinates can be written; M/ZM, empty geometries and GeometryCollection are unsupported
仅重命名字段允许 newName|newName is allowed only when renaming fields
候选对超过 1000000，请缩小输入范围|Candidate pairs exceed 1,000,000. Reduce the input extent.
写入核验失败|Write verification failed
几何 SRID 未指定，请明确使用 WGS84（EPSG:4326）后加载|Geometry SRID is unspecified. Explicitly use WGS84 (EPSG:4326) before loading.
几何引擎拒绝此数据，分析未完成；请先检查几何有效性|The geometry engine rejected this data. Analysis was not completed. Check geometry validity first.
几何拓扑无效，导入已回滚|Invalid geometry topology. Import rolled back.
几何拓扑无效，提交已回滚|Invalid geometry topology. Commit rolled back.
几何数据读取失败|Failed to read geometry data
几何缺少coordinates|Geometry is missing coordinates
几何解析失败，导入已回滚|Geometry parsing failed. Import rolled back.
几何解析失败，提交已回滚|Geometry parsing failed. Commit rolled back.
几何转换失败|Geometry conversion failed
分析参数必须是对象|Analysis parameters must be an object
分析数据超过大小上限|Analysis data exceeds the size limit
分析结果未通过校验: {error}|Analysis result failed validation: {error}
分析结果超过 100 MB，请缩小范围|Analysis result exceeds 100 MB. Reduce the extent.
分析要素只能包含 type、id、geometry、properties|Analysis features may contain only type, id, geometry and properties
分析要素属性必须是对象或 null|Analysis feature properties must be an object or null
分析要素必须是对象|Analysis features must be objects
分析要素类型必须是 Feature|Analysis feature type must be Feature
分析输入超过 100 MB，请缩小范围|Analysis input exceeds 100 MB. Reduce the extent.
分析运行时不可用|Analysis runtime unavailable
分组字段数值指数超过支持范围|Grouping field numeric exponent exceeds the supported range
单次导入文件总大小不能超过 100 MB|Total imported file size must not exceed 100 MB
单次导入最多 100000 条|At most 100,000 records can be imported at once
单次提交最多 10000 条|At most 10,000 records can be committed at once
单次最多 100 个字段操作|At most 100 field operations per request
单要素坐标超过1000000预算|Feature coordinates exceed the 1,000,000 budget
参数必须为对象|Parameters must be an object
发布版本缺少当前平台安装包或校验文件|Release is missing the installer or checksum file for this platform
发布资源大小无效|Invalid release asset size
发布资源重复|Duplicate release assets
变更缺少有效主键|Change is missing a valid primary key
另存为必须保留原文件扩展名，请通过导出为转换格式|Save as must retain the original extension. Use Export to convert formats.
只允许保存 CSV、GeoJSON 或 JSON；SHP 文件组只读|Only CSV, GeoJSON or JSON can be saved; SHP file sets are read-only
合并结果超过 10000 个要素|Merged result exceeds 10,000 features
同一几何不能混合 XY 与 XYZ 坐标|A geometry cannot mix XY and XYZ coordinates
图层超过 10000 个要素，请先缩小范围|Layer exceeds 10,000 features. Reduce the extent first.
坐标分量必须为有限数值|Coordinate components must be finite numbers
坐标必须为 XY 或 XYZ 数组|Coordinates must be XY or XYZ arrays
坐标必须为数组|Coordinates must be arrays
坐标必须为有效 WGS84 经纬度|Coordinates must be valid WGS84 longitude and latitude
坐标必须是有效 WGS84 经纬度|Coordinates must be valid WGS84 longitude and latitude
坐标超出WGS84范围|Coordinates are outside the WGS84 range
多图层 ZIP 必须指定来源图层成员|Specify the source layer member for a ZIP with multiple layers
多面坐标必须为数组|MultiPolygon coordinates must be an array
字段 {0} 不允许 NULL|Field {0} does not allow NULL
字段 {0} 仍有索引、约束或其他依赖，不能删除|Field {0} still has indexes, constraints or other dependencies and cannot be deleted
字段 {0} 需要合法 JSON|Field {0} requires valid JSON
字段“{0}”超过 64 KiB，未加载；请减少字段体积后重试|Field “{0}” exceeds 64 KiB and was not loaded. Reduce its size and try again.
字段“{0}”为二进制类型，无法无损加载到 GeoJSON；请先转换该字段|Field “{0}” is binary and cannot be loaded losslessly into GeoJSON. Convert it first.
字段不存在|Field does not exist
字段不存在或操作顺序无效|Field does not exist or operation order is invalid
字段依赖检查失败，提交已回滚|Field dependency check failed. Commit rolled back.
字段结构修改失败，请检查权限或依赖；提交已回滚|Field schema modification failed. Check permissions or dependencies. Commit rolled back.
安全存储暂不可用|Secure storage is temporarily unavailable
实际空间候选对超过 1000000，请缩小输入范围；未返回截断结果|Spatial candidate pairs exceed 1,000,000. Reduce the input extent. No truncated result was returned.
密码加密失败|Password encryption failed
密码存储不可读|Cannot read password storage
密码存储写入失败|Failed to write password storage
密码存储无效|Invalid password storage
密码存储暂不可用|Password storage is temporarily unavailable
密码存储目录不可写|Password storage directory is not writable
密码存储目录不可用|Password storage directory unavailable
密码存储解密失败|Password storage decryption failed
密码存储过大|Password storage exceeds the size limit
密码超过长度限制|Password exceeds the length limit
属性字段不属于发现的表|Property field does not belong to the discovered table
属性必须为对象|Properties must be an object
属性数据读取失败|Failed to read property data
属性记录必须为对象|Property records must be objects
工具箱只接受已加载的图层内容，不接受文件或缓存引用|The toolbox accepts loaded layer data only, not file or cache references
底图配置加密或解密失败|Basemap configuration encryption or decryption failed
底图配置安全存储仅支持 Windows|Secure basemap configuration storage is supported only on Windows
底图配置无效|Invalid basemap configuration
底图配置过大|Basemap configuration exceeds the size limit
当前平台不支持安装更新|Installing updates is unsupported on this platform
当前平台尚不支持下载更新|Downloading updates is unsupported on this platform
当前应用版本无效|Invalid application version
当前版本无效|Invalid current version
当前系统不支持打开项目链接|Opening the project link is unsupported on this system
恢复数据保存失败|Failed to save recovery data
恢复数据过大|Recovery data exceeds the size limit
指定坐标系与GeoJSON crs标记冲突|Specified CRS conflicts with the GeoJSON CRS declaration
指定的{0}列不存在|Specified column {0} does not exist
提交结果待核对：请确认目标表是否已创建，不要直接重复导入|Commit outcome needs verification: check whether the target table was created before retrying the import
提交结果待核对：连接在事务完成时异常，请重新读取数据库，不要直接重复提交|Commit outcome needs verification: connection failed when completing the transaction. Reload the database before retrying.
提交行数异常，已回滚|Unexpected affected row count. Rolled back.
数值不能超过 15 位有效数字|Numbers must not exceed 15 significant digits
数值超出 DBF 安全精度范围（绝对值必须小于 10^15）|Number exceeds DBF safe precision (absolute value must be less than 10^15)
数值需要超过 8 位小数，不能无损导出 DBF|Number requires more than 8 decimal places and cannot be exported losslessly to DBF
数据库会话初始化失败|Database session initialization failed
数据库会话初始化超时|Database session initialization timed out
数据库字段名必须非空、无控制字符且不超过 63 字节|Database field names must be nonempty, contain no control characters and be at most 63 bytes
数据库连接失败，请检查连接参数|Database connection failed. Check connection parameters.
数据库连接超时|Database connection timed out
数据源 ID 重复|Duplicate data source ID
数据源包含空字段、过长字段或控制字符|Data source contains empty or oversized fields or control characters
数据源字段已变化或不受支持|Data source fields have changed or are unsupported
数据源数量超过上限（64）|Data source count exceeds the limit (64)
数据源标识无效|Invalid data source ID
数据源端口或 SSL 模式无效|Invalid data source port or SSL mode
数据源配置不可读|Cannot read data source configuration
数据源配置包含空字段、过长字段或控制字符|Data source configuration contains empty or oversized fields or control characters
数据源配置无效|Invalid data source configuration
数据源配置过大|Data source configuration exceeds the size limit
文件不存在或不可访问|File does not exist or is inaccessible
文件句柄失效，请重新打开图层|File handle expired. Reopen the layer.
文件名无效，请输入不含路径或保留字符的名称|Invalid filename. Enter a name without paths or reserved characters.
文件必须小于100MB|File must be smaller than 100 MB
文件过大|File exceeds the size limit
新增字段名已存在|New field name already exists
新文件保存失败（目标可能已存在）：{error}|Failed to save new file (destination may already exist): {error}
新表不支持混合二维与XYZ几何，请分图层导出|New tables cannot mix 2D and XYZ geometries. Export separate layers.
无效 DBF 头部|Invalid DBF header
无效 DBF 字段定义|Invalid DBF field definition
无效 SHP 文件名|Invalid SHP filename
无效 SHP/SHX 头部|Invalid SHP/SHX header
无效 SQL 标识|Invalid SQL identifier
无效DBF头|Invalid DBF header
无效DBF字段长度|Invalid DBF field length
无效Feature|Invalid Feature
无效GeoJSON|Invalid GeoJSON
无效PRJ|Invalid PRJ
无效WKT|Invalid WKT
无效X|Invalid X
无效Y|Invalid Y
无效ZIP|Invalid ZIP
无效几何|Invalid geometry
无效分析任务标识|Invalid analysis job ID
无效坐标|Invalid coordinates
无效坐标数组|Invalid coordinate array
无效数值字段|Invalid numeric field
无效纬度|Invalid latitude
无效经度|Invalid longitude
无法保存更新包|Cannot save update package
无法创建 Agent 私有目录|Cannot create Agent private directory
无法创建 Agent 终端|Cannot create Agent terminal
无法创建更新缓存|Cannot create update cache
无法初始化更新下载|Cannot initialize update download
无法取得 Agent 私有目录|Cannot locate Agent private directory
无法启动更新安装，请重试|Cannot start update installation. Try again.
无法安装 macOS 退出确认保护|Cannot install macOS quit confirmation protection
无法定位安装目录|Cannot locate installation directory
无法定位当前应用|Cannot locate current application
无法定位更新缓存|Cannot locate update cache
无法定位系统 PowerShell|Cannot locate system PowerShell
无法将 MCP 固定令牌保存到 macOS 钥匙串|Cannot save MCP token to macOS Keychain
无法将本机加密密钥保存到 macOS 钥匙串|Cannot save local encryption key to macOS Keychain
无法打开 Agent 输入|Cannot open Agent input
无法打开 Agent 输出|Cannot open Agent output
无法打开更新安装包|Cannot open update installer
无法打开系统浏览器|Cannot open system browser
无法获取瓦片，请检查底图服务|Cannot fetch tiles. Check the basemap service.
无法计算包络|Cannot compute envelope
无法计算表面点|Cannot compute point on surface
无法计算质心|Cannot compute centroid
无法读取 Windows 凭据管理器中的 MCP 固定令牌|Cannot read MCP token from Windows Credential Manager
无法读取 macOS 钥匙串，请检查钥匙串访问权限|Cannot read macOS Keychain. Check Keychain access permissions.
无法读取已下载更新包|Cannot read downloaded update package
无法锁定字段结构，提交已回滚|Cannot lock field schema. Commit rolled back.
暂不支持 Mysql EPSG:{0} 空间加载，请先转换为 EPSG:4326|Loading MySQL EPSG:{0} spatial data is unsupported. Convert to EPSG:4326 first.
暂不支持DBF DateTime字段，请先转换|DBF DateTime fields are unsupported. Convert them first.
暂不支持GeometryCollection|GeometryCollection is unsupported
更新下载地址无效|Invalid update download URL
更新下载超过大小限制|Update download exceeds the size limit
更新任务正在执行|An update task is already running
更新信息超过大小限制|Update information exceeds the size limit
更新包已变化，请重新下载|Update package changed. Download it again.
更新包校验失败，请重新下载|Update package verification failed. Download it again.
更新包缺少 SHA-256 校验信息|Update package is missing SHA-256 checksums
更新包超过大小限制|Update package exceeds the size limit
更新发布信息无效|Invalid update release information
更新发布版本不匹配|Update release version mismatch
更新服务暂不可用，请稍后重试|Update service is temporarily unavailable. Try again later.
更新校验信息无效|Invalid update checksums
更新版本信息无效|Invalid update version information
更新版本无效|Invalid update version
更新状态不可用|Update state unavailable
最多100000要素|At most 100,000 features are allowed
未知单层工具|Unknown single-layer tool
未知参数: {0}|Unknown parameter: {0}
未知变更类型|Unknown change type
未知字段操作|Unknown field operation
未知空间工具|Unknown spatial tool
未能启动 Codex CLI，请安装并登录后重试|Failed to launch Codex CLI. Install it and sign in, then try again.
未能启动 Codex CLI，请检查安装|Failed to launch Codex CLI. Check installation.
本机加密密钥无效|Invalid local encryption key
来源 SHP 已不存在|Source SHP no longer exists
来源指纹缺失，请重新打开图层|Source fingerprint missing. Reopen the layer.
来源文件名无效|Invalid source filename
来源文件没有扩展名|Source file has no extension
来源目录无效|Invalid source directory
查询超时，请缩小数据范围|Query timed out. Reduce the data extent.
检查更新超时|Update check timed out
此工具仅支持 Polygon/MultiPolygon|This tool supports only Polygon/MultiPolygon
每次最多导入 100 个文件|At most 100 files can be imported at once
没有稳定主键，仅支持只读|No stable primary key. Read-only access is supported.
源文件已被外部修改，请另存或重新打开|Source file was modified externally. Save as or reopen it.
源文件已被外部修改，请重新打开后重命名|Source file was modified externally. Reopen it before renaming.
瓦片不是支持的图像格式|Unsupported tile image format
瓦片图像内容无效|Invalid tile image data
瓦片地址仅支持无账号密码的 HTTP(S) 地址|Tile URLs must use HTTP(S) without embedded usernames or passwords
瓦片地址无效|Invalid tile URL
瓦片地址过长|Tile URL exceeds the length limit
瓦片大小超过 2 MB|Tile size exceeds 2 MB
瓦片服务返回错误（HTTP {0}）|Tile service returned an error (HTTP {0})
瓦片缺少图像类型|Tile is missing an image content type
瓦片请求不可用|Tile request unavailable
瓦片重定向无效|Invalid tile redirect
生成 SHP 记录核验失败|Generated SHP record verification failed
目录字段缺失|Catalog field is missing
目录字段转换失败|Catalog field conversion failed
目录过大，请使用权限限制需要浏览的表|Catalog exceeds the size limit. Restrict accessible tables using permissions.
目标为空|Target is empty
目标图层仅支持 Point/MultiPoint|Target layer supports only Point/MultiPoint
目标文件夹中已有同名 SHP 文件组，请选择其他文件夹；不会覆盖已有文件|Destination already contains an SHP file set with this name. Choose another folder; existing files will not be overwritten.
目标是已打开的来源文件，请选择新的 ZIP 文件名|Destination is an open source file. Choose a new ZIP filename.
目标目录中已有同名文件，不能覆盖，请使用其他名称|Destination already contains a file with this name. Use another name; overwriting is not allowed.
空间分析执行失败，请重试|Spatial analysis failed. Try again.
空间数据读取失败|Failed to read spatial data
空间数据超过100 MiB，请减少加载条数|Spatial data exceeds 100 MiB. Load fewer records.
空间计算累计处理顶点超过 10000000；未返回截断结果|Spatial computation exceeded 10,000,000 processed vertices. No truncated result was returned.
简化仅支持线或面几何|Simplification supports only line or polygon geometries
简化结果未通过校验，请降低容差: {error}|Simplified result failed validation. Reduce tolerance: {error}
累计坐标超过2000000预算|Total coordinates exceed the 2,000,000 budget
线至少两点，面环至少四点|Lines require at least two points; polygon rings require at least four
终端尺寸无效|Invalid terminal dimensions
结果超过 100 MiB|Result exceeds 100 MiB
结果超过 100 MiB；未返回截断结果|Result exceeds 100 MiB. No truncated result was returned.
结果超过 100 MiB；重复属性未复制，未返回截断结果|Result exceeds 100 MiB. Duplicate properties were not copied; no truncated result was returned.
结果超过 10000 个要素；未返回截断结果|Result exceeds 10,000 features. No truncated result was returned.
结果顶点总数超过 1000000；未返回截断结果|Result exceeds 1,000,000 vertices. No truncated result was returned.
缺少 DBF，不能清空来源图层|DBF is missing. Source layer cannot be emptied.
缺少 SHP 配套文件|SHP companion files are missing
缺少 SHP/SHX，不能清空来源图层|SHP/SHX is missing. Source layer cannot be emptied.
缺少DBF|DBF is missing
缺少SHP|SHP is missing
缺少features|features is missing
缺少几何类型|Geometry type is missing
获取瓦片超时|Tile fetch timed out
表不存在或没有 SELECT 权限|Table does not exist or SELECT permission is missing
表不存在或没有访问权限|Table does not exist or access permission is missing
表字段超过 128 列，暂不支持空间加载|Table exceeds 128 columns. Spatial loading is unsupported.
表字段超过 128 列，暂不支持记录编辑|Table exceeds 128 columns. Record editing is unsupported.
表字段超过 128 列，暂不支持预览|Table exceeds 128 columns. Preview is unsupported.
表存在自定义触发器，不能安全删除或重命名字段|Table has custom triggers. Fields cannot be safely deleted or renamed.
表或字段名称无效|Invalid table or field name
表目录过大，请限制可访问的表|Table catalog exceeds the size limit. Restrict accessible tables.
表预览超时|Table preview timed out
要素 {0} 为空几何|Feature {0} has empty geometry
要素 {0} 几何无效，请先执行 topology_check|Feature {0} has invalid geometry. Run topology_check first.
要素 {0} 缺少 geometry|Feature {0} is missing geometry
要素 {0} 缺少分组字段 {1}|Feature {0} is missing grouping field {1}
要素 {0}: {error}|Feature {0}: {error}
要素 {0}: {reason}；属于能力限制，未清理任何要素|Feature {0}: {reason}; This is a capability limitation. No features were cleaned.
解压大小超过100MB|Uncompressed size exceeds 100 MB
触发器依赖检查失败，提交已回滚|Trigger dependency check failed. Commit rolled back.
记录基线必须为对象|Record baseline must be an object
记录基线缺少删除字段|Record baseline is missing the deleted field
记录基线缺少重命名字段|Record baseline is missing the renamed field
记录已被其他操作修改或删除，字段和数据提交已回滚|Record was modified or deleted by another operation. Field and data changes rolled back.
记录已被其他操作修改或删除，提交已回滚|Record was modified or deleted by another operation. Commit rolled back.
记录编辑需要可读取的标量主键|Record editing requires a readable scalar primary key
该来源格式不支持重命名|Renaming is unsupported for this source format
请先下载并校验该版本更新|Download and verify this version first
请拖入矢量文件，不支持目录|Drop vector files. Directories are unsupported.
读取 Mysql 表目录失败|Failed to read MySQL table catalog
读取 PostGIS 元数据失败|Failed to read PostGIS metadata
读取 PostGIS 几何字段失败|Failed to read PostGIS geometry fields
读取 Schema 失败|Failed to read schemas
读取主键失败|Failed to read primary keys
读取元数据失败|Failed to read metadata
读取失败，请检查 WKT、SRID 和几何类型|Read failed. Check WKT, SRID and geometry type.
读取时文件发生变化，请重试|File changed while reading. Try again.
读取目录超时|Catalog read timed out
读取目录超时，连接已断开|Catalog read timed out. Connection closed.
读取表目录失败|Failed to read table catalog
读取表预览失败，请检查权限或字段类型|Failed to read table preview. Check permissions or field types.
调整终端失败|Failed to resize terminal
跨日期变更线|Crosses the antimeridian
输入图层没有要素|Input layer has no features
输入过长|Input exceeds the length limit
输出不可用|Output unavailable
输出超过 100 MB|Output exceeds 100 MB
连接已失效|Connection expired
连接忙，请等待当前操作完成后重试|Connection is busy. Wait for the current operation to finish and try again.
连接数量已达上限，请断开不用的连接|Connection limit reached. Disconnect unused connections.
配置不可读|Cannot read configuration
配置加密失败|Configuration encryption failed
配置密文格式无效|Invalid encrypted configuration format
配置目录不可写|Configuration directory is not writable
配置目录不可用|Configuration directory unavailable
配置解密失败或密文已损坏|Configuration decryption failed or encrypted data is corrupted
重命名字段缺少 newName|Field rename is missing newName
重命名目标字段已存在|Target field name already exists
链接目标无效|Invalid link target
需要 GeoJSON FeatureCollection|GeoJSON FeatureCollection is required
需要 target|target is required
需要Feature或FeatureCollection|Feature or FeatureCollection is required
需要明确且有效的 SRID|An explicit valid SRID is required
需要非空 target 或 bbox|A nonempty target or bbox is required
非法坐标|Invalid coordinates
面坐标必须为数组|Polygon coordinates must be an array
面环坐标必须为数组|Polygon ring coordinates must be arrays
面环必须闭合|Polygon rings must be closed
面环至少需要四个坐标且首尾必须相等|Polygon rings require at least four coordinates with matching first and last coordinates
面环面积不能为零|Polygon ring area must not be zero
面缺少外环|Polygon is missing its exterior ring
顶点总数超过 1000000|Total vertices exceed 1,000,000
预算|Budget
预览字段转换失败|Preview field conversion failed
预览条数仅支持 10 或 20|Preview row count must be 10 or 20
预览结果无效|Invalid preview result
预览结果超过 1 MiB，请选择更少的预览行|Preview exceeds 1 MiB. Select fewer preview rows.
首版导入只支持创建新表，不覆盖或追加现有表|Import supports creating new tables only; existing tables cannot be overwritten or appended to
高程 Z 必须为有限数值|Elevation Z must be a finite number
CSV列名为空或重复，无法可靠映射|CSV column names are empty or duplicated and cannot be mapped reliably
CSV缺少xField或wktField|CSV is missing xField or wktField
CSV缺少yField|CSV is missing yField
输出超过 100 MB|Output exceeds 100 MB
单次导入文件总大小不能超过 256 MiB|Total imported file size must not exceed 256 MiB
文件来源已失效，请重新打开|File source is no longer available. Open it again.
文件超过 256 MiB|File exceeds 256 MiB
输出超过 256 MiB|Output exceeds 256 MiB
SHP 文件组超过 256 MiB|Shapefile set exceeds 256 MiB
ZIP 解压大小超过 256 MiB|Uncompressed ZIP exceeds 256 MiB
ZIP 输出解压大小超过 256 MiB|Uncompressed ZIP output exceeds 256 MiB
ZIP 输出超过 256 MiB|ZIP output exceeds 256 MiB
来源 ZIP 超过 256 MiB|Source ZIP exceeds 256 MiB
加载条数必须为1至100000|Loaded record count must be between 1 and 100,000
恢复数据结构无效|Invalid recovery data structure
恢复数据编码无效|Invalid recovery data encoding
恢复数据读取失败|Failed to read recovery data
保存正文与传输标识必须二选一|Provide either file content or a transfer identifier
文件保存失败|Failed to save file
恢复|Restore
输出|Output
分片请求头无效|Invalid chunk headers
分片标识无效|Invalid chunk identifier
分片序号无效|Invalid chunk index
分片结束标记无效|Invalid final-chunk flag
数据过大|Data exceeds the size limit
分片超过 1 MiB|Chunk exceeds 1 MiB
分片不存在或已过期，请重新保存|Upload is missing or expired. Save again.
分片顺序或标识不匹配，请重新保存|Chunk order or identifier mismatch. Save again.
分片内存不足|Insufficient memory for upload
分片状态无效|Invalid upload state
数据结构无效|Invalid data structure
数据编码无效|Invalid data encoding
恢复分片请求头无效|Invalid recovery chunk headers
恢复分片标识无效|Invalid recovery chunk identifier
恢复分片序号无效|Invalid recovery chunk index
恢复分片结束标记无效|Invalid recovery final-chunk flag
恢复分片超过 1 MiB|Recovery chunk exceeds 1 MiB
恢复分片不存在或已过期，请重新保存|Recovery upload is missing or expired. Save again.
恢复分片顺序或标识不匹配，请重新保存|Recovery chunk order or identifier mismatch. Save again.
恢复分片内存不足|Insufficient memory for recovery upload
恢复分片状态无效|Invalid recovery upload state
输出分片请求头无效|Invalid output chunk headers
输出分片标识无效|Invalid output chunk identifier
输出分片序号无效|Invalid output chunk index
输出分片结束标记无效|Invalid output final-chunk flag
输出数据过大|Output exceeds the size limit
输出分片不存在或已过期，请重新保存|Output upload is missing or expired. Save again.
输出分片顺序或标识不匹配，请重新保存|Output chunk order or identifier mismatch. Save again.
输出分片内存不足|Insufficient memory for output upload
输出分片状态无效|Invalid output upload state
输出数据结构无效|Invalid output data structure
输出数据编码无效|Invalid output data encoding
输出正文不存在或已过期，请重新保存|Output content is missing or expired. Save again.
输出正文标识不匹配，请重新保存|Output content identifier mismatch. Save again.
输出分片超过 1 MiB|Output chunk exceeds 1 MiB
输出分片结构无效|Invalid output chunk structure
输出分片请求头缺失|Output chunk headers are missing
输出正文接收失败|Failed to receive output content
输出正文标识无效|Invalid output content identifier
图层超过 100000 个要素，请先缩小范围|Layer exceeds 100,000 features. Reduce the extent first.
合并结果超过 100000 个要素|Merged result exceeds 100,000 features
结果超过 100000 个要素；未返回截断结果|Result exceeds 100,000 features. No truncated result was returned.
{0}超过 100000 个要素，请缩小目标范围。|{0} exceeds 100,000 features. Reduce the target extent.
{0}超过 100000 个要素，请缩小输入范围或仅使用选中的要素。|{0} exceeds 100,000 features. Reduce the input extent or use selected features only.
暂存文件创建失败|Failed to create staging file
数据结构无效或嵌套超过 128 层|Invalid data structure or nesting exceeds 128 levels
CSV 预览结果传输失败|CSV preview result transfer failed
解析 Worker 不接受并发请求|Parser Worker does not accept concurrent requests
解析任务已结束|Parsing task has ended
解析结果包含不支持的结构|Parsing result contains an unsupported structure
解析结果确认尚未完成|Parsing result acknowledgement is pending
解析结果确认顺序无效|Invalid parsing result acknowledgement order
图层元数据超过 64 MiB 传输上限|Layer metadata exceeds the 64 MiB transfer limit
单个要素超过 64 MiB 传输上限，请拆分属性或几何后重试|A feature exceeds the 64 MiB transfer limit. Split its attributes or geometry and retry.
解析结果传输协议无效|Invalid parsing result transfer protocol
解析结果尚未完整传输|Parsing result transfer is incomplete
解析结果分片顺序或预算无效|Invalid parsing result chunk order or budget
解析图层元数据无效|Invalid parsed layer metadata
解析要素分片无效|Invalid parsed feature chunk
暂存文件写入失败|Failed to write staging file
暂存文件读取失败|Failed to read staging file
恢复暂存文件创建失败|Failed to create recovery staging file
恢复暂存文件写入失败|Failed to write recovery staging file
恢复暂存文件读取失败|Failed to read recovery staging file
输出暂存文件创建失败|Failed to create output staging file
输出暂存文件写入失败|Failed to write output staging file
输出暂存文件读取失败|Failed to read output staging file
恢复数据结构无效或嵌套超过 128 层|Invalid recovery structure or nesting exceeds 128 levels
新文件保存失败（目标已存在）|Failed to save new file: target already exists
保存目录无效|Invalid save directory
保存临时文件创建失败|Failed to create temporary save file
暂存文件长度发生变化|Staging file length changed
文件同步失败|Failed to sync file
保存临时文件属性设置失败|Failed to set temporary save file attributes
`.trim().split('\n').map((line) => {
  const separator = line.indexOf('|');
  return [line.slice(0, separator), line.slice(separator + 1)];
}));

Object.assign(errors, Object.fromEntries(`
请输入有效值|Enter a valid value
请输入可保真保存的有限数值；高精度数值请使用 JSON 属性编辑|Enter a finite number that can be saved losslessly. Use JSON property editing for high-precision numbers.
请输入 true 或 false|Enter true or false
请输入 JSON 数组|Enter a JSON array
请输入 JSON 对象|Enter a JSON object
预览获取失败|Failed to fetch preview
预览图片过大|Preview image exceeds the size limit
预览生成失败|Failed to generate preview
预览图片无效|Invalid preview image
预览已取消|Preview cancelled
数据库键或基线嵌套过深|Database key or baseline nesting is too deep
数据库键或基线不能包含稀疏数组或额外属性|Database keys or baselines cannot contain sparse arrays or extra properties
数据库键或基线不能包含访问器|Database keys or baselines cannot contain accessors
数据库键或基线必须为普通 JSON|Database keys or baselines must be plain JSON
数据库键或基线不能包含 Symbol|Database keys or baselines cannot contain Symbols
数据库键或基线包含不安全键|Database key or baseline contains an unsafe key
数据库键或基线必须为有限普通 JSON|Database keys or baselines must be finite plain JSON
恢复数据库基线列表无效或超过 100000 条|Recovered database baseline list is invalid or exceeds 100,000 records
数据库记录缺少键或原始基线|Database record is missing its key or original baseline
数据库记录存在重复键，无法核对来源|Database records contain duplicate keys. Source cannot be verified.
数据库来源记录已被修改或删除，恢复工作稿存在冲突，请核对后重新打开|Source database records were modified or deleted. Recovered draft has conflicts. Verify and reopen.
缺少原始数据库基线，无法自动合并恢复工作稿，请重新打开来源|Original database baseline missing. Recovered draft cannot be merged automatically. Reopen the source.
数据库工作稿存在重复要素 ID|Database draft contains duplicate feature IDs
数据库冲突选择不对应当前记录，请重新核对|Database conflict choice does not match the current record. Verify again.
每条数据库冲突都必须明确选择保留本地或原表版本|Choose the local or source table version for every database conflict
恢复数据库{detail}无效|Invalid recovered database {detail}
恢复数据库来源结构无效|Invalid recovered database source structure
恢复数据库引擎无效|Invalid recovered database engine
恢复数据库主键结构无效|Invalid recovered database primary key structure
主键列|Primary key column
恢复数据库主键列重复|Duplicate recovered database primary key columns
恢复数据库字段结构无效|Invalid recovered database field structure
恢复数据库字段定义无效|Invalid recovered database field definition
恢复数据库字段名称重复|Duplicate recovered database field names
恢复数据库几何存储类型无效|Invalid recovered database geometry storage type
恢复数据库 SRID 无效|Invalid recovered database SRID
源配置 ID|Source configuration ID
库/模式|Database/schema
表名|Table name
分组不存在|Group does not exist
分组名称不能为空|Group name cannot be empty
节点标识重复|Duplicate node ID
目标分组不存在|Destination group does not exist
移动节点不存在|Moved node does not exist
不能将节点移动到自身或其后代|A node cannot be moved into itself or its descendants
目标节点不存在|Destination node does not exist
只能移入分组|Nodes can only be moved into groups
根目录只能使用移入操作|Only move-into operations are allowed at the root
恢复要素列表结构无效|Invalid recovered feature list structure
恢复要素结构无效|Invalid recovered feature structure
恢复要素标识无效或重复|Invalid or duplicate recovered feature ID
恢复要素属性结构无效|Invalid recovered feature properties
恢复数据库字段修改列表无效|Invalid recovered database field change list
恢复数据库字段修改无效|Invalid recovered database field change
恢复数据库读取上限无效|Invalid recovered database read limit
恢复数据库读取范围无效|Invalid recovered database read extent
恢复编辑会话结构无效|Invalid recovered editing session structure
恢复编辑会话引用不存在的图层|Recovered editing session references a nonexistent layer
恢复编辑草稿要素标识无效|Invalid recovered editing draft feature ID
恢复编辑草稿引用不存在的要素|Recovered editing draft references a nonexistent feature
恢复绘图草稿结构无效或超出节点限制|Recovered drawing draft is invalid or exceeds the vertex limit
恢复绘图草稿坐标无效，仅支持一致的二维或 XYZ 坐标|Invalid recovered drawing draft coordinates. Consistent 2D or XYZ coordinates are required.
恢复属性草稿结构无效或超出文本限制|Recovered property draft is invalid or exceeds the text limit
恢复属性草稿引用不存在的字段|Recovered property draft references a nonexistent field
恢复要素面板草稿结构无效或超出文本限制|Recovered feature panel draft is invalid or exceeds the text limit
恢复编辑会话不能同时包含多个未完成草稿|Recovered editing session cannot contain multiple unfinished drafts
恢复编辑历史结构无效|Invalid recovered editing history structure
恢复编辑历史要素列表无效|Invalid recovered editing history feature list
恢复编辑历史超出 500000 个要素限制|Recovered editing history exceeds the 500,000 feature limit
恢复编辑历史结构无效或超出 30 步限制|Recovered editing history is invalid or exceeds 30 steps
恢复字段历史结构无效|Invalid recovered field history structure
恢复字段历史与要素历史不一致|Recovered field history does not match feature history
恢复编辑历史基线无效|Invalid recovered editing history baseline
恢复文件必须是图层列表|Recovery file must contain a layer list
恢复图层结构无效|Invalid recovered layer structure
恢复图层显示名无效|Invalid recovered layer display name
恢复图层几何类型无效|Invalid recovered layer geometry type
恢复图层字段结构无效或重复|Invalid or duplicate recovered layer fields
恢复数据库提交状态无效|Invalid recovered database commit state
恢复 CSV 配置无效|Invalid recovered CSV configuration
已恢复数据库工作稿；保存前重新连接来源并核对原始记录。|Database draft recovered. Reconnect to the source and verify original records before saving.
已恢复文件工作副本；保存前检查来源指纹。|File working copy recovered. Check the source fingerprint before saving.
已恢复为工作区图层，保存需选择格式与路径。|Recovered as a workspace layer. Choose a format and path to save.
恢复工作区结构无效|Invalid recovered workspace structure
恢复图层标识无效或重复|Invalid or duplicate recovered layer ID
恢复树节点标识无效或重复|Invalid or duplicate recovered tree node ID
恢复树引用不存在的图层|Recovered tree references a nonexistent layer
恢复树节点结构无效|Invalid recovered tree node structure
恢复树图层引用不完整|Recovered tree layer references are incomplete
不支持 GeometryCollection 或特殊几何|GeometryCollection or special geometries are unsupported
坐标数组不能为空|Coordinate arrays cannot be empty
坐标有 {0} 个分量，仅支持二维或带高程的 XYZ 坐标|Coordinates have {0} components. Only 2D or XYZ coordinates with elevation are supported.
坐标分量必须是有限数值|Coordinate components must be finite numbers
同一几何不能混合二维与 XYZ 坐标|A geometry cannot mix 2D and XYZ coordinates
线至少需要两个顶点|Lines require at least two vertices
面环必须闭合且至少四个坐标|Polygon rings must be closed and contain at least four coordinates
未知坐标系：{0} → {1}|Unknown coordinate system: {0} → {1}
暂不支持 WKT M/ZM；不会把测量值当高程或静默丢弃|WKT M/ZM is unsupported. Measure values will not be treated as elevation or silently discarded.
WKT 解析失败|WKT parsing failed
CSV 第 {0} 行：{error}|CSV row {0}: {error}
CSV 包含重复列名，请先调整列名|CSV contains duplicate column names. Rename them first.
请选择 WKT 列|Select a WKT column
请选择 WKT 列或 X/Y 坐标列|Select a WKT column or X/Y coordinate columns
不存在列 {0}|Column {0} does not exist
X 和 Y 不能使用同一列|X and Y cannot use the same column
X/Y 坐标缺失|X/Y coordinates are missing
属性必须是 JSON 对象|Properties must be a JSON object
GeoJSON 坐标系标记无效或不支持；仅支持 EPSG:4326/4490/3857|Invalid or unsupported GeoJSON CRS. Only EPSG:4326/4490/3857 are supported.
指定坐标系与 GeoJSON crs 标记冲突|Specified CRS conflicts with the GeoJSON CRS declaration
不支持的 GeoJSON 坐标系|Unsupported GeoJSON CRS
无效或不支持的 GeoJSON|Invalid or unsupported GeoJSON
GeoJSON 第 {0} 个要素{1}：{error}|GeoJSON feature {0}{1}: {error}
GeoJSON 第 {0} 个要素{1} · {detail}|GeoJSON feature {0}{1} · {detail}
{detail}：坐标数组为空或结构无效|{detail}: Coordinate array is empty or invalid
{detail}：坐标分量必须是有限数值，不接受字符串或 null|{detail}: Coordinate components must be finite numbers, not strings or null
{detail}：坐标至少需要 X、Y 两个分量|{detail}: Coordinates require at least X and Y components
{detail}：坐标含 {1} 个分量（含 M 或额外分量），仅支持二维或带高程 XYZ；可勾选“按二维副本导入”后重试，原文件不变|{detail}: Coordinates contain {1} components (M or extra components). Only 2D or XYZ with elevation are supported. Select “Import as 2D copy” and retry; the original file is unchanged.
GeoJSON properties 必须是对象或 null|GeoJSON properties must be an object or null
GeoJSON Feature.id 必须是字符串或数值|GeoJSON Feature.id must be a string or number
X/Y CSV 仅支持 Point；线面请导出 WKT|X/Y CSV supports Point only. Export lines and polygons as WKT.
含高程坐标不能无损导出 X/Y CSV，请选择 WKT 或 GeoJSON；或明确导入二维副本|Coordinates with elevation cannot be exported losslessly to X/Y CSV. Choose WKT or GeoJSON, or explicitly import a 2D copy.
{0} 缺少 .prj，不能猜测坐标系|{0} is missing .prj. The CRS cannot be guessed.
{0} 缺少 .dbf|{0} is missing .dbf
SHP 保存回写来源文件组；字段和几何须符合 Shapefile 格式限制|Saving SHP updates the source file set. Fields and geometries must meet Shapefile format constraints.
高精度数值属性以文本保存，导出时保持文本类型|High-precision numeric properties are stored as text and retain text type when exported
已明确选择二维副本；仅载入 X/Y，Z/M 未载入。原文件未修改，保存需另存新文件。|2D copy explicitly selected. Only X/Y were loaded; Z/M were omitted. Original file unchanged. Save to a new file.
ZIP 超过 2000 个文件或 200 MB 解压限制|ZIP exceeds 2,000 files or the 200 MB uncompressed limit
ZIP 包含不安全路径|ZIP contains unsafe paths
不支持文件：{0}|Unsupported file: {0}
未找到可导入图层|No importable layers found
空间分析引擎运行失败|Spatial analysis engine failed
空间分析结果传输失败|Spatial analysis result transfer failed
请选择空间文件|Select spatial files
支持 GeoJSON、CSV 和 Shapefile ZIP；SHP 文件组请打包为 ZIP。|GeoJSON, CSV and Shapefile ZIP are supported. Package SHP file sets as ZIP.
单次导入文件总大小不能超过 100 MB。|Total imported file size must not exceed 100 MB.
导入已取消|Import cancelled
解析 Worker 失败|Parser Worker failed
解析结果传输失败|Parser result transfer failed
请选择有效的几何列，坐标列必须包含数值|Select valid geometry columns. Coordinate columns must contain numbers.
`.trim().split('\n').map((line) => {
  const separator = line.indexOf('|');
  return [line.slice(0, separator), line.slice(separator + 1)];
})));

Object.assign(errors, Object.fromEntries(`
移除空/无效几何并报告总数及原因预览；生成独立结果，保留有效要素|Remove empty or invalid geometries and report totals and reason previews; create an independent result retaining valid features
空间谓词查询；bbox与target二选一；经纬度平面关系，禁止跨日期变更线|Spatial predicate query using either bbox or target; planar longitude/latitude relationships; antimeridian crossing is unsupported
空间关联，保留源属性并附加匹配目标|Spatial join retaining source properties and attaching matching targets
点对采用 WGS84 椭球测地距离；其他几何采用成对局部等距圆柱近似|Point pairs use WGS84 ellipsoidal geodesic distances; other geometries use pairwise local equirectangular approximations
检查无效几何、重复几何及面重叠，返回有界报告|Check invalid geometries, duplicates and polygon overlaps, returning a bounded report
局部等距圆柱近似米制缓冲，限局部低中纬度数据|Approximate metric buffer using a local equirectangular projection, limited to local low/mid-latitude data
面与面裁剪|Clip polygons with polygons
合并面几何，可按字段类型和值分组|Dissolve polygons, optionally grouped by field type and value
图层几何、属性、范围摘要|Summary of layer geometries, properties and extent
面相交，逐对保留源属性与 target_ 前缀目标属性|Polygon intersection retaining source properties and target properties with the target_ prefix for each pair
面差集，保留源属性|Polygon difference retaining source properties
面对称差，分别保留两侧属性|Polygon symmetric difference retaining properties from each side
每个要素的平面质心，可能位于面外|Planar centroid of each feature, which may lie outside the polygon
每个要素的表面代表点|Point on surface for each feature
每个要素的凸包，退化结果为点或线|Convex hull of each feature; degenerate results become points or lines
每个要素的轴对齐包络，退化结果为点或线|Axis-aligned envelope of each feature; degenerate results become points or lines
多部件转单部件，保留属性并移除旧 ID|Convert multipart to singlepart, retaining properties and removing old IDs
提取顶点，面环不重复末尾闭合点，保留部件/环/节点索引|Extract vertices without duplicate closing polygon vertices; retain part, ring and vertex indexes
面边界转多线，包含洞|Convert polygon boundaries to multilines, including holes
Douglas–Peucker 近似米制简化；无效结果拒绝|Douglas–Peucker simplification using approximate metric distances; invalid results rejected
添加近似平方米面积及米制长度（面包含洞周长），冲突字段加下划线|Add approximate areas in square meters and lengths in meters (polygon lengths include holes); conflicting field names gain underscores
面内点计数，包含边界，多点按每个点计数|Count points within polygons, including boundaries; count each point in multipoints
合并两层要素，保留属性并移除旧 ID|Merge features from two layers, retaining properties and removing old IDs
`.trim().split('\n').map((line) => {
  const separator = line.indexOf('|');
  return [line.slice(0, separator), line.slice(separator + 1)];
})));

Object.assign(errors, Object.fromEntries(`
字段名称|Field name
字段类型|Field type
几何列|Geometry column
恢复数据库主键列无效|Invalid recovered database primary key column
恢复数据库字段名称无效|Invalid recovered database field name
恢复数据库字段类型无效|Invalid recovered database field type
恢复数据库源配置 ID无效|Invalid recovered database source configuration ID
恢复数据库库/模式无效|Invalid recovered database database/schema
恢复数据库表名无效|Invalid recovered database table name
恢复数据库几何列无效|Invalid recovered database geometry column
MCP启动已被停止或撤销取消|MCP startup was stopped or cancelled
MCP 启动已取消|MCP startup cancelled
MCP 启动失败：本机端口 9420 不可用，请检查其他 zGIS 实例或端口占用|MCP startup failed: local port 9420 is unavailable. Check other zGIS instances or processes using the port.
MCP未启动|MCP is not running
完成|Completed
拒绝或执行失败|Rejected or execution failed
工作区同步失败|Workspace synchronization failed
最多同步100图层|At most 100 layers can be synchronized
同步图层总大小超过100MB|Synchronized layer data exceeds 100 MB
无效图层id|Invalid layer ID
同步图层标识重复或同时删除|Synchronized layer IDs are duplicated or also marked for deletion
无效图层名称|Invalid layer name
无效要素|Invalid feature
最多同步100000要素|At most 100,000 features can be synchronized
工作区超过100图层或100000要素|Workspace exceeds 100 layers or 100,000 features
发布确认参数超过上限|Publication acknowledgement parameters exceed the limit
缺少参数: {0}|Missing parameter: {0}
RESULT_ITEM_TOO_LARGE: offset={0} 的单条记录超过512KiB响应预算；请指定properties字段或includeGeometry=false后重试|RESULT_ITEM_TOO_LARGE: A record at offset={0} exceeds the 512 KiB response budget. Specify properties or includeGeometry=false and retry.
记录序列化失败|Record serialization failed
记录字段超过 64 KiB 或记录超过 1 MiB|Record field exceeds 64 KiB or record exceeds 1 MiB
主键必须完整且不能为 NULL|Primary key must be complete and non-NULL
读取表事务能力失败|Failed to read table transaction capabilities
原始记录基线不完整，请重新读取记录|Original record baseline is incomplete. Reload the record.
只能修改可编辑字段，非空字段不能设为 NULL|Only editable fields can be modified; non-nullable fields cannot be set to NULL
字段“{0}”不是有效 JSON|Field “{0}” is not valid JSON
表字段超过 128 列|Table exceeds 128 columns
字段“{0}”不支持无损编辑|Field “{0}” does not support lossless editing
字段大小标志缺失|Field size flag is missing
字段大小转换失败|Field size conversion failed
字段“{0}”超过读取体积限制|Field “{0}” exceeds the read size limit
字段缺失|Field is missing
字段转换失败|Field conversion failed
记录基线超过16 MiB|Record baseline exceeds 16 MiB
主键和基线必须为对象|Primary key and baseline must be objects
基线必须保留原始字符串或 NULL|Baseline must retain original strings or NULL
基线无效|Invalid baseline
原始基线不完整或过大，请重新读取图层|Original baseline is incomplete or too large. Reload the layer.
几何字段不存在|Geometry field does not exist
只支持 geometry 或 WGS84 文本 WKT 字段|Only geometry or WGS84 text WKT fields are supported
锁定记录失败，请检查权限|Failed to lock record. Check permissions.
记录已被其他操作删除或主键不唯一，提交已回滚|Record was deleted by another operation or primary key is not unique. Commit rolled back.
记录主键不完整或已变化|Record primary key is incomplete or changed
Mysql 仅支持 WGS84 二维坐标，XYZ 或超范围坐标不可写入|MySQL supports WGS84 2D coordinates only; XYZ or out-of-range coordinates cannot be written
原始几何基线缺少 SRID|Original geometry baseline is missing SRID
原始几何基线无效|Invalid original geometry baseline
暂不支持非0/4326坐标系写回|Writing back coordinate systems other than 0/4326 is unsupported
字段“{0}”需要有效 JSON|Field “{0}” requires valid JSON
普通字段只能写入标量值|Regular fields accept scalar values only
属性字段超过64 KiB，提交已回滚|Property field exceeds 64 KiB. Commit rolled back.
几何/WKT字段必须通过几何编辑写回|Geometry/WKT fields must be updated through geometry editing
属性字段不属于来源表|Property field does not belong to the source table
不支持直接编辑几何、二进制或自定义属性字段|Direct editing of geometry, binary or custom property fields is unsupported
不能修改稳定主键字段|Stable primary key fields cannot be modified
字段“{0}”不允许NULL|Field “{0}” does not allow NULL
几何字段不允许NULL|Geometry field does not allow NULL
新增记录缺少必填字段“{0}”|New record is missing required field “{0}”
写入字段表达式无效|Invalid write field expression
单次最多64个字段变更|At most 64 field changes per request
字段名称超过64字符|Field name exceeds 64 characters
新增字段名称已存在|New field name already exists
字段已不存在|Field no longer exists
不能删除/重命名主键、几何/WKT或生成字段|Primary keys, geometry/WKT fields and generated fields cannot be deleted or renamed
新字段名称缺失|New field name is missing
新字段名称已存在或超过64字符|New field name already exists or exceeds 64 characters
未知字段变更类型|Unknown field change type
字段变更后超过128列|Field changes would exceed 128 columns
字段索引/约束依赖检查失败|Field index/constraint dependency check failed
字段参与索引或外键，不能直接删除/重命名|Field is used by an index or foreign key and cannot be deleted or renamed directly
字段表达式/触发器/视图依赖检查失败|Field expression/trigger/view dependency check failed
来源表存在CHECK、触发器、生成表达式或视图依赖，需先处理依赖再修改字段|Source table has CHECK, trigger, generated expression or view dependencies. Resolve dependencies before changing fields.
单次提交最多10000条且不超过16 MiB|A commit may contain at most 10,000 records and 16 MiB
只支持事务型InnoDB图层写回|Only transactional InnoDB layers support writeback
设置锁超时失败|Failed to set lock timeout
开启严格转换失败|Failed to enable strict conversion
Mysql字段同步仅支持MySQL8/9的原子InnoDB ALTER，请先升级|MySQL field synchronization requires atomic InnoDB ALTER on MySQL 8/9. Upgrade first.
字段变更预检事务失败|Field change preflight transaction failed
记录已变化，字段变更尚未执行，请重新读图层|Records changed. Field changes were not applied. Reload the layer.
字段变更预检结束失败|Failed to complete field change preflight
设置字段锁超时失败|Failed to set field lock timeout
字段同步需要LOCK TABLES与ALTER权限，来源表锁定失败|Field synchronization requires LOCK TABLES and ALTER permissions. Failed to lock source table.
表结构核验失败|Table schema verification failed
来源表结构或事务能力已变化，字段同步未执行，请重新读取图层|Source table schema or transaction capabilities changed. Fields were not synchronized. Reload the layer.
记录在字段锁定前已变化，字段同步未执行，请重新读取图层|Records changed before field locking. Fields were not synchronized. Reload the layer.
字段ALTER执行失败或结果待核对，请重新读取来源表；不要重复提交|Field ALTER failed or outcome needs verification. Reload the source table; do not resubmit.
来源表解锁结果待核对，请断开并重新连接|Source table unlock outcome needs verification. Disconnect and reconnect.
开启编辑事务失败|Failed to start editing transaction
来源表事务锁定失败|Source table transaction lock failed
来源表已失效|Source table is no longer valid
来源表结构或事务能力已变化，请重新读取图层|Source table schema or transaction capabilities changed. Reload the layer.
记录已被其他操作修改或删除，整批提交已回滚|Records were modified or deleted by another operation. Entire commit rolled back.
来源表事务能力已变化，提交已回滚|Source table transaction capabilities changed. Commit rolled back.
删除记录失败，整批已回滚|Failed to delete records. Entire batch rolled back.
删除记录数量异常，整批已回滚|Unexpected deleted row count. Entire batch rolled back.
不能修改自动生成的几何/WKT字段|Generated geometry/WKT fields cannot be modified
只支持SRID0/4326写回|Writeback supports only SRID 0/4326
几何解析/拓扑检查失败，整批已回滚|Geometry parsing/topology check failed. Entire batch rolled back.
几何拓扑无效，整批已回滚|Invalid geometry topology. Entire batch rolled back.
字段类型/约束/写入权限检查失败，整批已回滚|Field type/constraint/write permission check failed. Entire batch rolled back.
写入产生转换警告或范围异常，整批已回滚|Write produced conversion warnings or range errors. Entire batch rolled back.
提交结果待核对，请重新读取数据库，不要直接重复提交|Commit outcome needs verification. Reload the database before retrying.
回滚结果待核对，请断开并重新连接|Rollback outcome needs verification. Disconnect and reconnect.
字段结构已提交；数据修改未完成或结果待核对。请重新读取图层，禁止直接重试原变更。{error}|Field schema committed; data changes are incomplete or outcome needs verification. Reload the layer. Do not retry the original changes directly. {error}
图层提交超时，连接已断开；请重新读取核实结果|Layer commit timed out. Connection closed. Reload to verify the outcome.
字段或数据提交结果待核对，连接已断开；请重新读取来源表，禁止直接重试原变更|Field or data commit outcome needs verification. Connection closed. Reload the source table; do not retry the original changes directly.
Mysql 表预览失败，请检查 SELECT 权限|MySQL table preview failed. Check SELECT permission.
预览序列化失败|Preview serialization failed
预览数据超过 1 MiB|Preview data exceeds 1 MiB
表预览超时，连接已断开|Table preview timed out. Connection closed.
加载条数必须为1至10000|Loaded record count must be between 1 and 10,000
空间读取失败，请检查字段数据、Mysql版本与权限|Spatial read failed. Check field data, MySQL version and permissions.
SRID字段缺失|SRID field is missing
SRID转换失败|SRID conversion failed
几何字段缺失|Geometry field is missing
几何字段转换失败|Geometry field conversion failed
单个几何体超过1 MiB，未加载|A geometry exceeds 1 MiB and was not loaded
属性转换失败|Property conversion failed
主键序列化失败|Primary key serialization failed
空间数据序列化失败|Spatial data serialization failed
空间数据超过16 MiB，请减少加载条数|Spatial data exceeds 16 MiB. Load fewer records.
空间加载超时，连接已断开|Spatial loading timed out. Connection closed.
仅支持 EPSG:4326/4490/3857|Only EPSG:4326/4490/3857 are supported
没有可导出的要素|No features to export
输入必须是 GeoJSON Feature|Input must be a GeoJSON Feature
要素属性必须为对象|Feature properties must be an object
字段 {0}：名称必须为 1–10 位 ASCII 字母/数字/下划线，不能数字开头或大小写重名|Field {0}: Name must contain 1–10 ASCII letters/digits/underscores, must not start with a digit, and must be unique ignoring case
字段 {0}：数值不能超过 15 位有效数字，请转换为文本|Field {0}: Numbers must not exceed 15 significant digits. Convert to text.
无效数值|Invalid number
字段 {0}：不支持 null、缺失值、对象/数组、空文本、首尾空格、NUL 或超过 254 UTF-8 字节的文本|Field {0}: null, missing values, objects/arrays, empty text, surrounding spaces, NUL or text exceeding 254 UTF-8 bytes are unsupported
字段 {0}：属性类型不一致|Field {0}: Inconsistent property types
DBF 字段不能超过 255 个|DBF must not exceed 255 fields
DBF 单条属性记录不能超过 4000 字节，请减少字段或文本长度|A DBF record must not exceed 4,000 bytes. Reduce fields or text length.
SHP 不支持混合 Point/MultiPoint/线/面，请分图层导出|SHP cannot mix Point/MultiPoint/line/polygon geometries. Export separate layers.
非点最近距离累计处理顶点超过 10000000，请缩小输入范围|Non-point nearest-distance computation exceeded 10,000,000 processed vertices. Reduce the input extent.
没有可计算坐标|No coordinates available for computation
米制近似仅支持纬度 ±75° 内、经纬跨度不超过 5° 的局部数据|Metric approximation supports only local data within ±75° latitude and longitude/latitude spans of at most 5°
拓扑检查规模超过上限，请缩小输入范围|Topology check exceeds its scale limit. Reduce the input extent.
拓扑问题超过 10000，请缩小输入范围；未返回截断报告|Topology issues exceed 10,000. Reduce the input extent. No truncated report was returned.
不支持几何类型 {0}|Unsupported geometry type {0}
拓扑检查顶点总数超过上限；未返回截断报告|Topology check vertex count exceeds the limit. No truncated report was returned.
单次导入文件总大小不能超过 256 MiB|Total imported file size must not exceed 256 MiB
文件来源已失效，请重新打开|File source is no longer available. Open it again.
文件超过 256 MiB|File exceeds 256 MiB
输出超过 256 MiB|Output exceeds 256 MiB
SHP 文件组超过 256 MiB|Shapefile set exceeds 256 MiB
ZIP 解压大小超过 256 MiB|Uncompressed ZIP exceeds 256 MiB
ZIP 输出解压大小超过 256 MiB|Uncompressed ZIP output exceeds 256 MiB
ZIP 输出超过 256 MiB|ZIP output exceeds 256 MiB
来源 ZIP 超过 256 MiB|Source ZIP exceeds 256 MiB
加载条数必须为1至100000|Loaded record count must be between 1 and 100,000
图层超过 100000 个要素，请先缩小范围|Layer exceeds 100,000 features. Reduce the extent first.
合并结果超过 100000 个要素|Merged result exceeds 100,000 features
结果超过 100000 个要素；未返回截断结果|Result exceeds 100,000 features. No truncated result was returned.
{0}超过 100000 个要素，请缩小目标范围。|{0} exceeds 100,000 features. Reduce the target extent.
{0}超过 100000 个要素，请缩小输入范围或仅使用选中的要素。|{0} exceeds 100,000 features. Reduce the input extent or use selected features only.
要素 {0}: 缺少有效的 geometry.type|Feature {0}: missing valid geometry.type
要素 {0}: 不支持的几何类型 {1}|Feature {0}: unsupported geometry type {1}
底图配置安全存储仅支持 Windows 和 macOS|Encrypted basemap settings storage is only supported on Windows and macOS
MCP 外部客户端鉴权仅支持 Windows 和 macOS|MCP external client authentication is only supported on Windows and macOS
无法启动更新安装程序|Failed to launch the update installer
结构化属性条件（区分大小写、不转换类型；root 深度 1，最多 4 层、32 个叶子、IN 100 项；null/missing 不参与普通比较）。二选一：逻辑组（all 或 any 单个键，1..32 项子条件）或叶子（field、op、可选 value；eq/ne 支持 string/number/boolean，gt/gte/lt/lte 支持 number，contains 支持 string，in 支持标量数组，is_null/is_missing 禁止传 value）。|Structured attribute condition (case-sensitive, no type coercion; root depth 1, max 4 levels, 32 leaves, 100 IN values; null/missing excluded from standard comparisons). Either a logic group (single key all or any with 1..32 children) or a leaf (field, op, optional value; eq/ne accept string/number/boolean, gt/gte/lt/lte accept number, contains accepts string, in accepts scalar array, is_null/is_missing forbid value).
属性字段名（叶子节点必填）|Attribute field name (required for leaf nodes)
比较运算符（叶子节点必填）|Comparison operator (required for leaf nodes)
比较值（is_null/is_missing 禁止提供；in 为标量数组）|Comparison value (forbidden for is_null/is_missing; scalar array for in)
AND 逻辑组（与 any/field/op/value 互斥，子项同本结构）|AND logic group (mutually exclusive with any/field/op/value)
OR 逻辑组（与 all/field/op/value 互斥，子项同本结构）|OR logic group (mutually exclusive with all/field/op/value)
ANALYSIS_BUSY: 分析排队队列已满，请稍后重试|ANALYSIS_BUSY: Analysis queue is full. Try again later.
ANALYSIS_BUSY: 分析等待计算槽超时，请稍后重试|ANALYSIS_BUSY: Timed out waiting for an analysis compute slot. Try again later.
MCP 启动失败：无法绑定本机回环端口 ({0})|MCP failed to start: unable to bind loopback port ({0})
MCP 启动失败：本机端口不可用，请检查其他 zGIS 实例或端口占用|MCP failed to start: local port unavailable. Check other zGIS instances or port conflicts.
读取外部矢量文件并缓存，访问授权由调用Agent负责；支持GeoJSON/CSV/SHP/ZIP；WGS84 XY/XYZ（高程保留，空间分析按 XY）；默认仅返回摘要不吐全量坐标|Load an external vector file into cache (access authorization is handled by the calling Agent); supports GeoJSON/CSV/SHP/ZIP in WGS84 XY/XYZ; returns summary only by default.
zGIS MCP v2：默认启用 Adaptive 精简模式（8 核心工具）。建议先调 zgis_context 获取工作区版本与图层摘要，再按需用 zgis_discover_tools（支持中英文与 GIS 同义词）检索工具并通过 zgis_call 执行。所有工作几何为 WGS84，分析与读取默认不吐全量原始坐标（需查看时调 zgis_read）。本 MCP 不执行任意脚本、不覆盖源文件、不直连数据库；分析结果通过 publish_result 或 zgis_jobs 发布为独立未保存图层。|zGIS MCP v2: Adaptive compact mode (8 core tools) is enabled by default. Call zgis_context for workspace revision and layer summaries, then use zgis_discover_tools and zgis_call as needed. All working geometries use WGS84; analysis omits raw coordinates by default (use zgis_read). No arbitrary scripts, source file overwrites, or direct database access; publish results as unsaved layers via publish_result or zgis_jobs.
RESULT_CACHE_FULL: 结果缓存已满且所有条目均被锁定保护，请释放不再需要的结果|RESULT_CACHE_FULL: Result cache is full and all entries are pinned. Release unused results first.
REVISION_CONFLICT: 预期工作区版本 {0}，当前为 {1}，请重新调用 zgis_context|REVISION_CONFLICT: Expected workspace revision {0}, current is {1}. Call zgis_context again.
zgis_call 仅用于调用目录中的具体分析或管理工具，禁止嵌套调用自身|zgis_call invokes concrete catalog tools only and cannot be nested.
zgis_read 必须二选一指定 layerId 或 resultId|zgis_read requires either layerId or resultId, but not both.
publish 需要 resultId|publish requires resultId
publish 需要 name|publish requires name
release 需要 resultId|release requires resultId
不支持的 zgis_jobs action|Unsupported zgis_jobs action
无效连接注册表路径|Invalid connection registry path
无法创建连接目录: {0}|Cannot create connection directory: {0}
编码连接文件失败: {0}|Failed to encode connection file: {0}
写入连接文件失败: {0}|Failed to write connection file: {0}
落盘连接文件失败: {0}|Failed to flush connection file: {0}
替换连接文件失败: {0}|Failed to replace connection file: {0}
工作区版本已变化，请先调用 zgis_context 获取最新 workspaceRevision|Workspace revision changed. Call zgis_context to fetch the latest workspaceRevision.
相同 idempotencyKey 使用了不同参数，请更换新的幂等键|The same idempotencyKey was reused with different arguments. Use a new key.
单条要素超 512 KiB，请通过 zgis_read 传 includeGeometry=false 或筛选 properties|A single feature exceeds 512 KiB. Call zgis_read with includeGeometry=false or filter properties.
缓存已满，请释放不再需要的 pinned 结果或调用 zgis_jobs(action='list')|Cache is full. Release pinned results or call zgis_jobs(action='list').
计算队列繁忙，请稍后重试或减少并发分析数量|Compute queue is busy. Try again later or reduce concurrent analyses.
分析已被取消|Analysis was cancelled
分析超过时间预算，请先过滤或简化图层数据|Analysis exceeded the time budget. Filter or simplify the layer first.
参数校验或执行失败，请调用 zgis_discover_tools 核对参数 Schema|Parameter validation or execution failed. Call zgis_discover_tools to check the schema.
IDEMPOTENCY_CONFLICT: 相同 idempotencyKey 的请求参数与之前不一致|IDEMPOTENCY_CONFLICT: Arguments do not match the previous request for this idempotencyKey.
获取工作区字节预算上下文：workspaceRevision、图层摘要、缓存概况，及可选中文/英文 query 触发的工具推荐与近期错误提示|Get a byte-budgeted workspace context including workspaceRevision, layer summaries, cache overview, optional bilingual tool suggestions, and recent hints.
中英双语+GIS同义词检索全部空间分析与管理能力，按置信度自动展开 Top-1/Top-2 参数 Schema|Search all spatial analysis and management tools with bilingual GIS synonyms and confidence-based Top-1/Top-2 schema expansion.
按名称调用任意已注册 zGIS 空间分析或管理工具；支持 ifRevision 乐观锁、idempotencyKey 幂等与 sampleLimit（默认 0 不吐原始坐标）|Invoke any registered zGIS analysis or management tool by name with optional ifRevision, idempotencyKey, and sampleLimit (default 0).
统一分页读取图层或结果缓存（默认 includeGeometry=false 节省上下文，按 nextOffset 推进）|Read paginated layer features or cached results (includeGeometry defaults to false; advance with nextOffset).
统一管理分析结果缓存、发布新图层、释放缓存或查看计算队列状态|Manage cached results, publish new layers, release entries, or inspect compute queue status.
列举当前 zGIS 工作区图层快照与活动图层 ID|List current zGIS workspace layer snapshots and active layer ID.
读取外部矢量文件（GeoJSON/CSV/SHP/ZIP）到临时缓存；默认仅返回摘要不吐全量坐标|Load an external vector file (GeoJSON/CSV/SHP/ZIP) into temporary cache; returns summary only by default.
将分析结果发布为 zGIS 独立未保存图层，不修改源图层也不写文件|Publish a cached result as an independent unsaved layer without modifying source layers or files.
重新打开或新建 Codex 会话后即生效。|Reopen or start a new Codex session for changes to take effect.
重新启动 Claude Code 会话后即生效。|Restart your Claude Code session for changes to take effect.
重启 Antigravity 或在 MCP 面板重新加载后即生效。|Restart Antigravity or reload the MCP panel for changes to take effect.
请从系统托盘（macOS 为菜单栏）彻底退出 Claude Desktop 后重新启动。|Quit Claude Desktop completely from the system tray (or macOS menu bar) and relaunch it.
无法定位当前用户主目录|Cannot locate the current user home directory
无法创建桥接程序目录：{0}|Cannot create bridge binary directory: {0}
无法读取桥接程序源文件：{0} ({1})|Cannot read bridge source binary: {0} ({1})
无法创建桥接程序临时文件：{0}|Cannot create temporary bridge binary file: {0}
复制桥接程序失败：{0}|Failed to copy bridge binary: {0}
刷盘桥接程序临时文件失败：{0}|Failed to flush temporary bridge binary: {0}
更新桥接程序失败（直接替换：{0}；重命名旧文件：{1}）|Failed to update bridge binary (replace: {0}; rename old: {1})
安装新桥接程序失败：{0}|Failed to install new bridge binary: {0}
安装桥接程序失败：{0}|Failed to install bridge binary: {0}
未在指定位置找到桥接程序 {0}：{1}|Bridge binary {0} not found at: {1}
未找到内置桥接程序 {0}，请重新安装 zGIS 或先构建 zgis-mcp-bridge|Bundled bridge binary {0} was not found. Reinstall zGIS or build zgis-mcp-bridge first.
无法打开文件计算校验和：{0} ({1})|Cannot open file for checksum: {0} ({1})
读取文件计算校验和失败：{0}|Failed to read file for checksum: {0}
无法设置桥接程序可执行权限：{0}|Cannot set executable permission on bridge binary: {0}
{0} 已由插件托管 zgis MCP，已跳过写入以避免重复注册。|{0} already has a plugin-managed zgis MCP; skipped writing to avoid duplicate registration.
{0} 当前状态不允许自动写入：{1}|{0} cannot be updated automatically in its current state: {1}
未检测到 {0}，未创建或修改任何配置文件。|{0} was not detected. No configuration file was created or modified.
{0} 存在非 zGIS 托管的同名 zgis 配置，已拒绝覆盖并保持原文件不变。|{0} has an unmanaged zgis entry. Refused to overwrite and left the file unchanged.
{0} 配置文件无法安全解析（{1}），已拒绝覆盖并保持原文件不变。|{0} configuration could not be parsed safely ({1}). Refused to overwrite and left the file unchanged.
未检测到 Codex 配置目录（~/.codex 或 CODEX_HOME）及 codex CLI。|Neither Codex config directory (~/.codex or CODEX_HOME) nor codex CLI was detected.
已检测到 Codex，尚未配置 zGIS MCP。|Codex detected; zGIS MCP is not configured yet.
Codex 存在非托管同名 zgis 配置，已拒绝覆盖。|Codex has an unmanaged zgis entry; overwrite refused.
Codex 配置文件无法安全写入：{0}|Cannot safely write Codex config: {0}
Codex 已指向当前 zGIS 桥接程序，无需重复写入。|Codex already points to the current zGIS bridge binary.
无法创建 Codex 配置目录：{0}|Cannot create Codex config directory: {0}
已备份旧配置并清理历史 [mcp_servers.zgis] 配置，升级为 zGIS stdio 桥接托管块。|Backed up old config, removed legacy [mcp_servers.zgis], and upgraded to the managed zGIS stdio bridge block.
已备份并更新 Codex 中的 zGIS MCP 托管块。|Backed up and updated the managed zGIS MCP block in Codex.
已将 zGIS MCP 托管块写入 Codex 配置。|Wrote the managed zGIS MCP block to Codex config.
Codex 配置中的 zGIS 托管块标记不完整或重复。|Managed zGIS block markers in Codex config are incomplete or duplicated.
Codex TOML 表头语法无效（第 {0} 行）：{1}|Invalid Codex TOML table header on line {0}: {1}
Codex TOML 存在未闭合的多行字符串。|Codex TOML contains an unterminated multiline string.
检测到旧版 zGIS HTTP/headers_helper 配置（含嵌套子表），一键配置将先备份并迁移为 stdio 桥接。|Legacy zGIS HTTP/headers_helper config detected; one-click setup will back it up and migrate to the stdio bridge.
检测到非 zGIS 托管的 [mcp_servers.zgis] 配置，为避免误覆盖已禁用一键写入。|Unmanaged [mcp_servers.zgis] entry detected; automatic write is disabled to avoid overwriting.
检测到旧版 zGIS 托管块，一键配置将升级为 stdio 桥接。|Legacy managed zGIS block detected; one-click setup will upgrade it to the stdio bridge.
已由 zGIS 托管并指向稳定 stdio 桥接程序。|Managed by zGIS and pointing to the stable stdio bridge binary.
已存在 zGIS 托管块（当前路径：{0}），可重新配置同步到当前桥接路径。|Managed zGIS block exists (current path: {0}); reconfigure to sync to the current bridge path.
已存在 zGIS 托管块，但缺少 command 字段，建议重新配置修复。|Managed zGIS block exists but is missing command; reconfigure to repair.
Codex 配置正常，尚未注册 zGIS MCP。|Codex config is valid; zGIS MCP is not registered yet.
数组表头缺少闭合 \`]]\`|Array table header is missing closing \`]]\`
表头缺少闭合 \`]\`|Table header is missing closing \`]\`
表头尾部存在非法内容|Unexpected trailing content after table header
键名双引号未闭合|Unterminated double-quoted key
键名单引号未闭合|Unterminated single-quoted key
存在空表名段|Empty table name segment
表名中出现意外字符 \`{0}\`|Unexpected character \`{0}\` in table name
表名为空|Empty table name
未检测到 Antigravity（~/.gemini 或 GEMINI_HOME）目录。|Antigravity directory (~/.gemini or GEMINI_HOME) was not detected.
检测到插件配置已包含 zgis（{0}），为避免重复注册一般无需在用户配置中再次写入。|A plugin config already provides zgis ({0}); writing to user config is usually unnecessary.
已检测到 Antigravity，尚未配置 zGIS MCP。|Antigravity detected; zGIS MCP is not configured yet.
Antigravity 已指向当前 zGIS 桥接程序，无需重复写入。|Antigravity already points to the current zGIS bridge binary.
已备份旧配置并迁移 Antigravity 的 zGIS MCP 为 stdio 桥接。|Backed up old config and migrated Antigravity zGIS MCP to the stdio bridge.
已将 zGIS MCP 写入 Antigravity 配置。|Wrote zGIS MCP to Antigravity config.
无法解析 Claude Desktop 配置目录（缺少 APPDATA 环境变量）。|Cannot resolve Claude Desktop config directory (APPDATA is unset).
未检测到 Claude Desktop 配置目录。|Claude Desktop config directory was not detected.
已检测到 Claude Desktop，尚未配置 zGIS MCP。|Claude Desktop detected; zGIS MCP is not configured yet.
无法解析 Claude Desktop 配置路径|Cannot resolve Claude Desktop config path
Claude Desktop 已指向当前 zGIS 桥接程序，无需重复写入。|Claude Desktop already points to the current zGIS bridge binary.
已备份旧配置并迁移 Claude Desktop 的 zGIS MCP，请彻底退出系统托盘后重启。|Backed up old config and migrated Claude Desktop zGIS MCP. Quit from the system tray and relaunch.
已写入 Claude Desktop 配置，请彻底退出系统托盘后重启。|Wrote Claude Desktop config. Quit from the system tray and relaunch.
未检测到 claude CLI 及 ~/.claude.json。|Neither claude CLI nor ~/.claude.json was detected.
已检测到 Claude Code CLI（{0}），尚未配置 zGIS MCP。|Claude Code CLI ({0}) detected; zGIS MCP is not configured yet.
{0}（未在 PATH 中找到 claude CLI，将直接安全更新 ~/.claude.json）|{0} (claude CLI not found in PATH; ~/.claude.json will be updated safely)
已备份 ~/.claude.json 并通过 claude CLI 将旧版 zGIS MCP 迁移为 stdio 桥接。|Backed up ~/.claude.json and migrated legacy zGIS MCP to stdio bridge via claude CLI.
已通过 claude CLI 将 zGIS MCP 注册到用户级配置。|Registered zGIS MCP in user scope via claude CLI.
~/.claude.json 已指向当前 zGIS 桥接程序，无需重复写入。|~/.claude.json already points to the current zGIS bridge binary.
未检测到 claude CLI，已备份并安全更新 ~/.claude.json（也可手动执行：{0}）。|claude CLI not found; backed up and updated ~/.claude.json safely (or run manually: {0}).
无法启动 claude CLI（{0}）：{1}|Cannot launch claude CLI ({0}): {1}
claude CLI 执行失败（退出码：{0}）|claude CLI failed (exit code: {0})
claude CLI 执行失败（退出码：{0}）：{1}|claude CLI failed (exit code: {0}): {1}
claude CLI 执行超时|claude CLI timed out
等待 claude CLI 结束失败：{0}|Failed waiting for claude CLI to exit: {0}
CLI 参数包含不安全控制字符或引号|CLI argument contains unsafe control characters or quotes
无法读取配置文件元数据：{0}|Cannot read config file metadata: {0}
配置文件超过 16 MiB 上限，已拒绝解析|Config file exceeds the 16 MiB limit and was rejected
无法读取配置文件：{0}|Cannot read config file: {0}
配置文件不是有效的 UTF-8 编码|Config file is not valid UTF-8
配置文件为空，不是合法 JSON 对象|Config file is empty and not a valid JSON object
JSON 语法损坏：{0}|Corrupt JSON syntax: {0}
JSON 根节点必须是对象|JSON root must be an object
已检测到 {0}，尚未配置 zGIS MCP。|{0} detected; zGIS MCP is not configured yet.
配置文件中的 mcpServers 字段不是 JSON 对象。|The mcpServers field in config is not a JSON object.
mcpServers.zgis 不是对象结构，已拒绝覆盖。|mcpServers.zgis is not an object; overwrite refused.
检测到旧版 zGIS HTTP / headersHelper 配置，一键配置将先备份并迁移为 stdio 桥接。|Legacy zGIS HTTP / headersHelper config detected; one-click setup will back it up and migrate to the stdio bridge.
已指向稳定 zGIS stdio 桥接程序。|Pointing to the stable zGIS stdio bridge binary.
已配置 zGIS stdio 桥接（当前路径：{0}），可重新配置同步到最新路径。|zGIS stdio bridge is configured (current path: {0}); reconfigure to sync to the latest path.
已存在非 zGIS 托管的同名 mcpServers.zgis 配置，为避免覆盖已禁用自动写入。|Unmanaged mcpServers.zgis entry exists; automatic write is disabled to avoid overwriting.
mcpServers 字段不是 JSON 对象，已拒绝写入|The mcpServers field is not a JSON object; write refused.
无法访问 mcpServers 对象|Cannot access mcpServers object
序列化 JSON 配置失败：{0}|Failed to serialize JSON config: {0}
无法创建配置目录：{0}|Cannot create config directory: {0}
无法解析配置文件名|Cannot resolve config filename
备份前读取原配置失败：{0}|Failed to read original config before backup: {0}
无法创建备份文件 {0}：{1}|Cannot create backup file {0}: {1}
写入备份文件失败：{0}|Failed to write backup file: {0}
刷盘备份文件失败：{0}|Failed to flush backup file: {0}
无法创建临时文件：{0}|Cannot create temporary file: {0}
写入临时文件失败：{0}|Failed to write temporary file: {0}
刷盘临时文件失败：{0}|Failed to flush temporary file: {0}
未找到桥接程序：{0}|Bridge binary not found: {0}
无法启动桥接子进程：{0}|Cannot launch bridge child process: {0}
无法连接桥接进程标准输入|Cannot connect to bridge process stdin
无法连接桥接进程标准输出|Cannot connect to bridge process stdout
发送 initialize 失败：{0}|Failed to send initialize: {0}
initialize 返回错误：{0}|initialize returned an error: {0}
发送 notifications/initialized 失败：{0}|Failed to send notifications/initialized: {0}
发送 tools/list 失败：{0}|Failed to send tools/list: {0}
tools/list 返回错误：{0}|tools/list returned an error: {0}
发送 tools/call({0}) 失败：{1}|Failed to send tools/call({0}): {1}
发送 tools/call(list_layers) 失败：{0}|Failed to send tools/call(list_layers): {0}
tools/call 返回错误：{0}|tools/call returned an error: {0}
工具调用返回错误|Tool call returned an error
桥接握手与工具自检通过（工具数：{0}，耗时 {1} ms）|Bridge handshake and tool check passed ({0} tools, {1} ms)
等待桥接程序响应超时|Timed out waiting for bridge response
读取桥接程序输出失败：{0}|Failed to read bridge output: {0}
桥接程序在返回响应前提前退出|Bridge process exited before returning a response
桥接程序返回了非 JSON-RPC 文本：{0}|Bridge returned non-JSON-RPC output: {0}
未知 JSON-RPC 错误|Unknown JSON-RPC error
Bearer [已脱敏]|Bearer [redacted]
查询客户端配置状态失败：{0}|Failed to inspect client configuration status: {0}
配置客户端失败：{0}|Failed to configure client: {0}
执行桥接握手自检失败：{0}|Failed to run bridge handshake test: {0}
同步桥接程序失败：{0}|Failed to sync bridge binary: {0}
属性数值超出有限范围|Attribute number is outside the finite range
字符串结果超过 64 KiB 上限|String result exceeds the 64 KiB limit
表达式不支持数组或对象字段值|Expressions do not support array or object field values
表达式计算结果不是有限数值|Expression evaluated to a non-finite number
条件表达式必须返回布尔值|Conditional expression must evaluate to a boolean
表达式函数参数数量不正确|Incorrect number of arguments for expression function
表达式长度超过上限 2048 字符|Expression length exceeds the 2,048-character limit
表达式语法无效，相等比较请使用双等号|Invalid expression syntax: use == for equality comparison
不支持的逻辑运算符|Unsupported logical operator
字段引用转义不完整|Incomplete escape sequence in field reference
字段引用缺少闭合右括号|Field reference is missing a closing bracket
字段引用名称长度必须为 1 至 256|Field reference name must be 1 to 256 characters
字符串字面量转义不完整|Incomplete escape sequence in string literal
不支持的字符串转义序列|Unsupported string escape sequence
字符串字面量缺少闭合引号|String literal is missing a closing quote
不支持的内置变量: \${0}|Unsupported built-in variable: \${0}
数值字面量格式无效|Invalid numeric literal format
表达式包含不支持的字符|Expression contains unsupported characters
表达式不能为空|Expression cannot be empty
表达式节点数超过上限 128|Expression node count exceeds the limit of 128
表达式嵌套深度超过上限 16|Expression nesting depth exceeds the limit of 16
未知标识符，字段引用请使用方括号: {0}|Unknown identifier; wrap field references in brackets: {0}
不支持的表达式函数: {0}|Unsupported expression function: {0}
函数调用缺少闭合右括号|Function call is missing a closing parenthesis
表达式缺少闭合右括号|Expression is missing a closing parenthesis
表达式语法无效|Invalid expression syntax
表达式末尾包含多余内容|Unexpected trailing tokens in expression
无法计算几何投影范围|Unable to compute geometric projection extent
算术计算结果溢出|Arithmetic result overflowed
算术运算要求数值类型|Arithmetic operators require numeric operands
比较运算要求相同类型的数值或字符串|Comparison operators require matching numeric or string types
除数不能为零|Division by zero
数学函数要求数值参数|Math functions require numeric arguments
round 小数位数必须在 -15 至 15 之间|round decimal places must be between -15 and 15
round 小数位数必须为整数|round decimal places must be an integer
字符串函数要求字符串参数|String functions require string arguments
substr 起始位置必须为整数|substr start position must be an integer
substr 长度必须为非负整数|substr length must be a non-negative integer
无法转换为有限数值|Cannot convert value to a finite number
拆分字段长度必须为 1 至 256|Split field name must be 1 to 256 characters
拆分分组上限必须为 1 至 1000|Split group limit must be between 1 and 1,000
分组值超过4096字节|Group value exceeds 4,096 bytes
分组字段只支持标量或空值|Group field supports only scalar or null values
属性拆分分组超过上限 {0}|Attribute split group count exceeds limit {0}
统计分组字段长度必须为1至256|Statistics grouping field name must be 1 to 256 characters
字段名称长度必须为 1 至 256|Field name must be 1 to 256 characters
expression 必须是非空字符串|expression must be a non-empty string
布尔参数必须为 true 或 false|Boolean parameter must be true or false
枚举参数必须为字符串|Enum parameter must be a string
不支持的参数枚举值|Unsupported enum parameter value
targetFields 必须为非空字符串数组|targetFields must be a non-empty array of strings
targetFields 必须为 1 至 256 个有效字段名|targetFields must contain 1 to 256 valid field names
prefix 必须为长度不超过 64 的字符串|prefix must be a string of at most 64 characters
maxGroups 必须为 1 至 1000 的整数|maxGroups must be an integer from 1 to 1,000
按结构化属性条件提取完整要素副本；严格类型、区分大小写，保留身份和XYZ；要求有效几何|Extract features matching a structured attribute condition; strict types, case-sensitive, preserves identity and XYZ; requires valid geometry.
按单字段分组统计，最多8指标和1000组；严格数值类型，返回只读表格；要求有效几何|Group by a single field with up to 8 metrics and 1,000 groups; strict numeric types, returns read-only table; requires valid geometry.
使用有界安全表达式计算派生属性字段；支持四则逻辑、几何内置变量与白名单函数，不修改原几何|Compute a derived attribute field with a bounded safe expression supporting math, logic, geometry variables, and whitelisted functions.
确定性修复重复顶点、未闭合环、环方向与自交面；无法修复的退化几何按策略丢弃、保留或报错|Deterministically repair duplicate vertices, open rings, ring orientation, and self-intersections; apply drop/keep/fail policy for unfixable geometries.
面与面全联合叠置，输出无重叠拼图，分别保留相交双侧及各自差集属性|Full polygon union producing non-overlapping intersection and difference pieces with preserved attributes.
按属性字段等值连接目标图层或无几何属性表；支持左连接、内连接、首匹配与全匹配|Join attributes by field equality against a target layer or geometry-less table; supports left/inner and first/all matching.
按单属性字段严格类型分组并生成跨平台安全文件名预览报告，不写文件|Group features by a single attribute field and preview cross-platform safe filenames without writing files.
此工具仅支持点、线或面几何|This tool supports only point, line, or polygon geometries
输出字段已存在，请启用覆盖开关或更换字段名: {0}|Output field already exists; enable overwriteExisting or choose another name: {0}
要素缺少 geometry|Feature is missing geometry
要素几何为空|Feature geometry is null
要素为空几何|Feature has empty geometry
退化线几何无法修复|Degenerate line geometry cannot be repaired
退化多线几何无法修复|Degenerate multiline geometry cannot be repaired
退化面几何无法修复|Degenerate polygon geometry cannot be repaired
自交面重构为空，无法修复|Self-intersecting polygon collapsed to empty and cannot be repaired
退化多面几何无法修复|Degenerate multipolygon geometry cannot be repaired
自交多面重构为空，无法修复|Self-intersecting multipolygon collapsed to empty and cannot be repaired
要素 {0} 无法修复几何: {1}|Feature {0} geometry could not be repaired: {1}
不支持的 geometryMode，可选 auto、wkt、xy 或 none|Unsupported geometryMode; expected auto, wkt, xy, or none
单要素坐标超过 1000000 预算|Single feature exceeds the 1,000,000 coordinate budget
Excel 文件不存在或不可访问|Excel file does not exist or is inaccessible
仅支持读取 Excel 文件，不支持目录|Only Excel files are supported; directories are not supported
不能读取凭据目录中的文件|Reading files from credential directories is forbidden
仅支持 .xlsx、.xls、.ods 电子表格文件|Only .xlsx, .xls, and .ods spreadsheet files are supported
无法打开 Excel 文件：{0}|Cannot open Excel file: {0}
无法读取 Excel 文件元数据|Cannot read Excel file metadata
Excel 文件大小不能超过 100 MiB|Excel file size must not exceed 100 MiB
读取 Excel 文件失败：{0}|Failed to read Excel file: {0}
电子表格 ZIP 容器损坏或格式无效|Spreadsheet ZIP container is corrupted or invalid
电子表格 ZIP 条目数超过安全上限 ({0})|Spreadsheet ZIP entry count exceeds safety limit ({0})
读取电子表格 ZIP 条目失败：{0}|Failed to read spreadsheet ZIP entry: {0}
电子表格 ZIP 包含越界路径，已拒绝读取|Spreadsheet ZIP contains a path traversal entry and was rejected
电子表格解压体积超过 200 MiB 安全上限|Spreadsheet uncompressed size exceeds the 200 MiB safety limit
校验电子表格 ZIP 解压流失败：{0}|Failed to verify spreadsheet ZIP stream: {0}
无法解析电子表格文件：{0}|Failed to parse spreadsheet file: {0}
工作表「{0}」行数 ({1}) 超过上限 {2}|Worksheet "{0}" row count ({1}) exceeds limit {2}
工作表「{0}」列数 ({1}) 超过上限 {2}|Worksheet "{0}" column count ({1}) exceeds limit {2}
工作表「{0}」单元格总数溢出|Worksheet "{0}" total cell count overflowed
工作表「{0}」单元格总数 ({1}) 超过上限 {2}|Worksheet "{0}" total cell count ({1}) exceeds limit {2}
工作表「{0}」第 {1} 行「{2}」列包含非有限数值|Worksheet "{0}" row {1} column "{2}" contains a non-finite number
工作表「{0}」第 {1} 行「{2}」列数值无法表示为 JSON|Worksheet "{0}" row {1} column "{2}" cannot be represented as JSON
工作表「{0}」第 {1} 行「{2}」列文本超过 64 KiB 上限|Worksheet "{0}" row {1} column "{2}" text exceeds 64 KiB
工作表「{0}」第 {1} 行「{2}」列时间文本超过 64 KiB 上限|Worksheet "{0}" row {1} column "{2}" datetime text exceeds 64 KiB
工作表「{0}」第 {1} 行「{2}」列包含公式错误：{3}|Worksheet "{0}" row {1} column "{2}" contains a formula error: {3}
工作表「{0}」第 {1} 行 {2} 列表头文本超过 64 KiB 上限|Worksheet "{0}" row {1} column {2} header exceeds 64 KiB
工作表「{0}」第 {1} 行 {2} 列表头包含非有限数值|Worksheet "{0}" row {1} column {2} header contains a non-finite number
工作表「{0}」第 {1} 行 {2} 列表头包含公式错误：{3}|Worksheet "{0}" row {1} column {2} header contains a formula error: {3}
不支持 WKT M/ZM 坐标|WKT M/ZM coordinates are unsupported
WKT 坐标包含非有限数值|WKT coordinates contain a non-finite number
WKT 高程坐标包含非有限数值|WKT elevation contains a non-finite number
不支持空 WKT 点|Empty WKT point is unsupported
暂不支持 WKT GeometryCollection|WKT GeometryCollection is unsupported
工作表「{0}」第 {1} 行「{2}」列坐标为非有限数值|Worksheet "{0}" row {1} column "{2}" coordinate is non-finite
工作表「{0}」第 {1} 行「{2}」列无法解析为坐标数值：{3}|Worksheet "{0}" row {1} column "{2}" cannot be parsed as a coordinate: {3}
工作表「{0}」第 {1} 行「{2}」列坐标类型无效|Worksheet "{0}" row {1} column "{2}" has an invalid coordinate type
仅支持二维或带高程 XYZ 坐标，不支持 M/ZM|Only 2D XY or 3D XYZ coordinates are supported; M/ZM is unsupported
无效 X 坐标|Invalid X coordinate
无效 Y 坐标|Invalid Y coordinate
Feature 缺少 geometry|Feature is missing geometry
几何缺少 coordinates|Geometry is missing coordinates
读取工作表「{0}」失败：{1}|Failed to read worksheet "{0}": {1}
电子表格不包含任何工作表|Spreadsheet contains no worksheets
工作表「{0}」不存在|Worksheet "{0}" does not exist
options 必须为 JSON 对象|options must be a JSON object
headerRow 必须为非负整数|headerRow must be a non-negative integer
wktField 不能与 xField/yField 同时指定|wktField cannot be combined with xField/yField
指定的表头行 headerRow ({0}) 超出工作表「{1}」总行数 ({2})|Specified headerRow ({0}) exceeds worksheet "{1}" row count ({2})
工作表「{0}」缺少表头行|Worksheet "{0}" is missing a header row
指定的 {0} 列「{1}」不存在|Specified {0} column "{1}" does not exist
未找到 WKT 几何列，请显式指定 wktField|WKT geometry column not found; specify wktField explicitly
未找到 X/经度列，请显式指定 xField|X/longitude column not found; specify xField explicitly
未找到 Y/纬度列，请显式指定 yField|Y/latitude column not found; specify yField explicitly
xField 与 yField 不能指向同一列|xField and yField cannot refer to the same column
要素数量超过上限 {0}|Feature count exceeds limit {0}
工作表「{0}」第 {1} 行「{2}」列 WKT 文本超过 64 KiB 上限|Worksheet "{0}" row {1} column "{2}" WKT text exceeds 64 KiB
工作表「{0}」第 {1} 行「{2}」列 WKT 解析失败|Worksheet "{0}" row {1} column "{2}" WKT parsing failed
工作表「{0}」第 {1} 行「{2}」列几何无效：{3}|Worksheet "{0}" row {1} column "{2}" has invalid geometry: {3}
工作表「{0}」第 {1} 行「{2}」列 WKT 值必须为文本|Worksheet "{0}" row {1} column "{2}" WKT value must be text
工作表「{0}」第 {1} 行 X/Y 坐标不完整（仅一列有值）|Worksheet "{0}" row {1} has incomplete X/Y coordinates
当前内置仅支持 EPSG:4326/4490/3857，不支持坐标系 {0}（请通过 PROJ 转换服务处理）|Built-in conversion supports EPSG:4326/4490/3857 only; CRS {0} requires the PROJ transform service
Excel 预览任务异常：{0}|Excel preview task failed: {0}
Excel 导入任务异常：{0}|Excel import task failed: {0}
不支持的导出格式，可选 geojson、csv_wkt、csv_xy 或 shp_zip|Unsupported export format; expected geojson, csv_wkt, csv_xy, or shp_zip
不支持的 conflictPolicy，可选 abort、skip 或 overwrite|Unsupported conflictPolicy; expected abort, skip, or overwrite
输入元素必须为 GeoJSON Feature|Input item must be a GeoJSON Feature
Feature 的 properties 必须为对象或 null|Feature properties must be an object or null
属性值序列化失败：{0}|Failed to serialize property value: {0}
输出目录不能为空|Output directory cannot be empty
禁止导出至凭据目录|Exporting to credential directories is forbidden
指定的输出路径已存在且不是目录|Specified output path exists and is not a directory
非法输出文件名：{0}|Invalid output filename: {0}
检测到非法路径穿越文件名：{0}|Illegal path traversal detected in filename: {0}
检测到路径越界，已拒绝写入：{0}|Output path escapes target directory; write refused: {0}
输出文件名校验不一致：{0}|Output filename verification mismatch: {0}
数据超过 256 MiB 上限|Data exceeds the 256 MiB limit
拆分导出总数据量超过 256 MiB 上限|Split export total data exceeds the 256 MiB limit
拆分字段名不能为空|Split field name cannot be empty
输入要素为空，无法拆分|Input features are empty and cannot be split
拆分分组数量超过上限 ({0})|Split group count exceeds limit ({0})
仅支持二维或三维 XYZ 坐标|Only 2D or 3D XYZ coordinates are supported
无效 Z 坐标|Invalid Z coordinate
坐标序列必须为数组|Coordinate sequence must be an array
不支持空坐标序列|Empty coordinate sequence is unsupported
环集合必须为数组|Polygon rings must be an array
不支持空多边形|Empty polygon is unsupported
无效几何：缺少 type|Invalid geometry: missing type
无效几何：缺少 coordinates|Invalid geometry: missing coordinates
MultiPoint 坐标必须为数组|MultiPoint coordinates must be an array
不支持空 MultiPoint|Empty MultiPoint is unsupported
MultiPolygon 坐标必须为数组|MultiPolygon coordinates must be an array
不支持空 MultiPolygon|Empty MultiPolygon is unsupported
暂不支持将 {0} 导出为 WKT|Exporting {0} to WKT is unsupported
GeoJSON 序列化失败：{0}|GeoJSON serialization failed: {0}
写入 CSV 表头失败：{0}|Failed to write CSV header: {0}
写入 CSV 数据行失败：{0}|Failed to write CSV row: {0}
完成 CSV 缓冲失败：{0}|Failed to finalize CSV buffer: {0}
csv_xy 格式仅支持 Point 点要素或空几何，其他几何类型请改用 csv_wkt|csv_xy supports Point or null geometries only; use csv_wkt for other geometry types
Point 几何缺少有效 coordinates|Point geometry is missing valid coordinates
仅支持二维或三维 XYZ 点坐标|Only 2D or 3D XYZ point coordinates are supported
创建临时文件失败：{0}|Failed to create temporary file: {0}
同步临时文件落盘失败：{0}|Failed to flush temporary file: {0}
检查目标文件状态失败：{0}|Failed to check destination file status: {0}
maxLayers 必须大于 0|maxLayers must be greater than 0
拆分分组数量超过上限|Split group count exceeds the limit
拆分分组数量超过内存图层上限 ({0})，请改用目录批量导出|Split group count exceeds in-memory layer limit ({0}); use directory batch export instead
目标目录已存在 {0} 个同名文件（{1}），已中止整批导出且未写入任何文件|Target directory already contains {0} conflicting file(s) ({1}); batch export aborted with no files written
准备导出文件「{0}」失败：{1}|Failed preparing export file "{0}": {1}
拆分导出输出总大小超过 256 MiB 上限|Split export total output exceeds the 256 MiB limit
创建输出目录失败：{0}|Failed to create output directory: {0}
写入文件「{0}」失败：{1}；未完成临时文件已清理（此前已落盘 {2} 个文件：[{3}]）|Failed writing file "{0}": {1}; temporary file cleaned up ({2} earlier file(s) written: [{3}])
拆分预检任务异常：{0}|Split export planning task failed: {0}
拆分导出任务异常：{0}|Split export task failed: {0}
capture 必须为 final、summary 或 all|capture must be final, summary, or all
zgis_batch 参数必须为对象|zgis_batch arguments must be an object
zgis_batch 缺少 steps 数组|zgis_batch is missing steps array
zgis_batch 步骤数必须为 1 至 25 步|zgis_batch requires 1 to 25 steps
zgis_batch 每个步骤必须为对象|Each zgis_batch step must be an object
zgis_batch 步骤 id 重复：{0}|Duplicate zgis_batch step id: {0}
zgis_batch 步骤缺少有效 tool 名称|zgis_batch step is missing a valid tool name
zgis_batch 禁止嵌套调用管道或发现类工具|zgis_batch cannot nest batch or discovery tools
zgis_batch 步骤 {0} 的 args 必须为对象|zgis_batch step {0} args must be an object
无效的 $ref 步骤引用|Invalid $ref step reference
无效的 $ref 字段路径|Invalid $ref field path
无效的 $ref JSON Pointer 引用|Invalid $ref JSON Pointer reference
$ref 引用了未执行或不存在的步骤：{0}|$ref references an unexecuted or unknown step: {0}
$ref 在步骤 {0} 中找不到字段：{1}|$ref could not find field "{1}" in step {0}
$ref 数组索引无效：{0}|Invalid $ref array index: {0}
$ref 在步骤 {0} 中数组越界：{1}|$ref array index {1} out of bounds in step {0}
$ref 无法从步骤 {0} 的标量值继续访问：{1}|$ref cannot traverse scalar value in step {0} at: {1}
$ref 不能引用未定义或后续步骤：{0}|$ref cannot reference an undefined or later step: {0}
声明式多步空间处理管道：用 $ref 串联多步分析与发布，默认自动清理中间缓存、支持 dryRun 预检与 atomic 失败回滚|Declarative multi-step spatial pipeline chaining analysis and publishing via $ref with automatic ephemeral cleanup, dryRun preflight, and atomic rollback.
读取外部矢量或表格文件（GeoJSON/CSV/SHP/ZIP/XLSX/GPKG/GDB）到临时缓存；支持通用 EPSG 与纯属性表；默认仅返回摘要|Load external vector or tabular files (GeoJSON/CSV/SHP/ZIP/XLSX/GPKG/GDB) into cache with universal EPSG and geometry-less table support; summary only by default.
读取外部矢量或表格文件（GeoJSON/CSV/SHP/ZIP/XLSX/GPKG/GDB）并缓存；支持通用 EPSG 与纯属性表；默认仅返回摘要不吐全量坐标|Load external vector or tabular files (GeoJSON/CSV/SHP/ZIP/XLSX/GPKG/GDB) into cache with universal EPSG and geometry-less table support; summary only by default.
只读预览 Excel 表格（.xlsx/.xls/.ods）的工作表列表、列名、前 5 行样本及自动识别的坐标列|Read-only preview of Excel spreadsheets (.xlsx/.xls/.ods) returning sheets, columns, first 5 rows, and auto-detected coordinate columns.
只读探测 File Geodatabase（.gdb/.gdb.zip）或 GeoPackage（.gpkg）内的图层目录、几何类型、字段与范围|Read-only inspection of File Geodatabase (.gdb/.gdb.zip) or GeoPackage (.gpkg) layer catalog, geometry types, fields, and bounds.
使用随包 PROJ 9.8.1 对图层或结果执行通用 EPSG/WKT 坐标重投影（保留 Z 高程）|Reproject a layer or result across arbitrary EPSG/WKT coordinate systems using bundled PROJ 9.8.1 while preserving Z elevations.
只读预检按属性拆分批量导出计划，返回安全消毒后的文件名清单、分组数与冲突检查结果，不写磁盘|Read-only preflight for split-by-attribute batch export returning sanitized filenames, group counts, and conflict checks without writing files.
序列化 Excel 预览失败|Failed to serialize Excel preview
序列化拆分计划失败|Failed to serialize split export plan
数据集中未找到可读图层|No readable layers found in dataset
无效图层名|Invalid layer name
数据集包含 {0} 个图层，请先调 inspect_gdb_layers 并指定 layer 参数|Dataset contains {0} layers; call inspect_gdb_layers and specify the layer parameter
BATCH_STEP_FAILED: 步骤 {0} 引用了未知工具 {1}|BATCH_STEP_FAILED: Step {0} references unknown tool {1}
BATCH_STEP_FAILED: 步骤 {0} ({1}) 预检失败：{2}|BATCH_STEP_FAILED: Step {0} ({1}) preflight failed: {2}
BATCH_STEP_FAILED: 步骤 {0} ({1}) 参数校验失败：{2}|BATCH_STEP_FAILED: Step {0} ({1}) argument validation failed: {2}
BATCH_STEP_FAILED: 步骤 {0} ({1}, index={2}) 引用解析失败：{3}|BATCH_STEP_FAILED: Step {0} ({1}, index={2}) reference resolution failed: {3}
BATCH_STEP_FAILED: 步骤 {0} ({1}, index={2}) 执行失败：{3}|BATCH_STEP_FAILED: Step {0} ({1}, index={2}) failed: {3}
缺少有效的 geometry.type|Missing valid geometry.type
累计坐标超过 2000000 预算|Total coordinates exceed the 2,000,000 budget
经度|Longitude
纬度|Latitude
UI_CONTROL_UNAVAILABLE: 桌面窗口未就绪，无法执行界面控制操作|UI_CONTROL_UNAVAILABLE: Desktop window is not ready to execute UI commands
UI_CONTROL_UNAVAILABLE: 桌面窗口未就绪，无法确认磁盘写入操作|UI_CONTROL_UNAVAILABLE: Desktop window is not ready to confirm disk write operations
UI_CONTROL_UNAVAILABLE: 桌面窗口已关闭，界面控制已取消|UI_CONTROL_UNAVAILABLE: Desktop window closed; UI control command cancelled
UI_CONTROL_UNAVAILABLE: 该工具仅支持通过异步 MCP 通道执行|UI_CONTROL_UNAVAILABLE: This tool can only run via the async MCP channel
UI_CONTROL_TIMEOUT: 桌面界面控制响应超时|UI_CONTROL_TIMEOUT: Desktop UI control command timed out
桌面界面执行失败|Desktop UI command failed
CONFIRM_QUEUE_FULL: 待确认的磁盘写入请求已达上限，请先处理当前确认条|CONFIRM_QUEUE_FULL: Pending disk write confirmations reached the limit; resolve existing prompts first
USER_REJECTED: 用户已拒绝本次磁盘写入操作|USER_REJECTED: Disk write operation was rejected by the user
USER_REJECTED: 磁盘写入确认已取消，未写入任何文件|USER_REJECTED: Disk write confirmation was cancelled; no files were written
CONFIRM_TIMEOUT: 磁盘写入确认已超时，未写入任何文件|CONFIRM_TIMEOUT: Disk write confirmation timed out; no files were written
BATCH_L3_FORBIDDEN: 落盘导出工具不能在 zgis_batch 中执行，请单独调用并经桌面确认|BATCH_L3_FORBIDDEN: Disk export tools cannot run inside zgis_batch; invoke them individually with desktop confirmation
后台工具执行任务异常|Background tool execution task failed
bbox 必须为 4 个有效 WGS84 数值|bbox must be 4 valid WGS84 numbers
bbox 坐标必须为有限数值|bbox coordinates must be finite numbers
bbox 坐标超出 WGS84 经纬度有效范围|bbox coordinates are out of valid WGS84 range
bbox 最小值不能大于最大值|bbox minimum values cannot exceed maximum values
导出路径不能为空|Export path cannot be empty
导出路径包含非法字符|Export path contains invalid characters
导出路径必须为绝对路径|Export path must be an absolute path
导出路径不能包含上级目录跳转|Export path cannot contain parent directory traversal
导出路径缺少有效文件名|Export path is missing a valid filename
导出目标路径不能是目录|Export target path cannot be a directory
工作区同步失败，旧图层快照不可用于当前操作|Workspace sync failed; stale layer snapshot cannot be used for this operation
set_basemap 至少需要提供 basemapId 或 visible 之一|set_basemap requires at least basemapId or visible
图层显示名称不能为空且不能超过 120 个字符|Layer display name must be 1 to 120 characters
updates 数量必须为 1 至 5000 条|updates count must be between 1 and 5000
每条属性更新至少需要指定 set 或 unset 字段|Each attribute update must specify set or unset
featureIds 数量必须为 1 至 5000 条|featureIds count must be between 1 and 5000
内存拆分任务异常|In-memory split task failed
导出数据超过 256 MiB 上限|Export data exceeds the 256 MiB limit
目标文件已存在，如需覆盖请显式传 overwrite=true 并经桌面确认|Target file already exists; pass overwrite=true explicitly and confirm on desktop
导出执行任务异常|Export execution task failed
目标目录已存在 {0} 个同名文件，已中止整批导出且未写入任何文件|Target directory already has {0} existing file(s); batch export aborted with no files written
序列化拆分导出结果失败|Failed to serialize split export result
创建导出目录失败：{0}|Failed to create export directory: {0}
替换目标 GeoPackage 文件失败：{0}|Failed to replace target GeoPackage file: {0}
不支持的导出格式|Unsupported export format
创建临时导出文件失败：{0}|Failed to create temporary export file: {0}
写入临时导出文件失败：{0}|Failed to write temporary export file: {0}
同步导出文件落盘失败：{0}|Failed to flush temporary export file: {0}
{0} 必须二选一指定 layerId 或 resultId|{0} requires either layerId or resultId
UI_CONTROL_UNAVAILABLE: 桌面窗口已关闭，无法确认磁盘写入操作|UI_CONTROL_UNAVAILABLE: Desktop window is closed; cannot confirm disk write operation
REVISION_CONFLICT: 外层与内层 ifRevision 冲突（预期 {0}）|REVISION_CONFLICT: Outer and inner ifRevision conflict (expected {0})
会话授权或工作区版本已改变|Session authorization or workspace revision changed
禁止访问网络共享路径或设备路径|Access to network share or device paths is forbidden
路径包含非法字符|Path contains illegal characters
路径包含非法冒号或备用数据流|Path contains illegal colon or alternate data stream
禁止访问凭据目录|Access to credentials directory is forbidden
BATCH_ATOMIC_UI_FORBIDDEN: atomic=true 时禁止在 zgis_batch 中调用无法后端回滚的界面变更工具，请改传 atomic=false 或单独调用|BATCH_ATOMIC_UI_FORBIDDEN: UI mutation tools cannot run inside atomic=true zgis_batch; pass atomic=false or invoke individually
读取电子表格 XML 内容失败：{0}|Failed to read spreadsheet XML content: {0}
输出目录包含非法路径字符|Output directory contains illegal path characters
禁止导出至网络共享或设备路径|Exporting to network share or device paths is forbidden
解析输出目录真实路径失败：{0}|Failed to resolve canonical output directory path: {0}
检查输出目录状态失败：{0}|Failed to check output directory status: {0}
`.trim().split('\n').map((line) => {
  const separator = line.indexOf('|');
  return [line.slice(0, separator), line.slice(separator + 1)];
})));

export default errors;

use crate::{
    append_database_feature, bounded_json_size, ident, io_error, table_sql, Backend,
};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};
use tauri::State;
use tokio_postgres::{Client, NoTls};

const EXPORT_BATCH_SIZE: usize = 250;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectionConfig {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) database: String,
    pub(crate) user: String,
    pub(crate) password: String,
    pub(crate) ssl_mode: String,
}

#[tauri::command]
pub async fn connect_database(
    state: State<'_, Backend>,
    config: ConnectionConfig,
) -> Result<String, String> {
    let mut cfg = tokio_postgres::Config::new();
    cfg.host(&config.host)
        .port(config.port)
        .dbname(&config.database)
        .user(&config.user)
        .password(&config.password)
        .connect_timeout(Duration::from_secs(10));
    let client = tokio::time::timeout(Duration::from_secs(10), async {
        Ok::<_, String>(match config.ssl_mode.as_str() {
            "disable" => {
                let (c, connection) = cfg
                    .connect(NoTls)
                    .await
                    .map_err(|_| "数据库连接失败，请检查连接参数".to_string())?;
                tauri::async_runtime::spawn(async move {
                    let _ = connection.await;
                });
                c
            }
            "require" | "prefer" => {
                cfg.ssl_mode(tokio_postgres::config::SslMode::Require);
                let tls = postgres_native_tls::MakeTlsConnector::new(
                    native_tls::TlsConnector::new().map_err(io_error)?,
                );
                let (c, connection) = cfg
                    .connect(tls)
                    .await
                    .map_err(|_| "TLS 数据库连接失败，请检查连接参数与受信证书".to_string())?;
                tauri::async_runtime::spawn(async move {
                    let _ = connection.await;
                });
                c
            }
            _ => return Err("sslMode 必须为 disable、require 或 prefer".into()),
        })
    })
    .await
    .map_err(|_| "数据库连接超时")??;
    tokio::time::timeout(
        Duration::from_secs(10),
        client.batch_execute("SET statement_timeout='30s'; SET lock_timeout='5s'"),
    )
    .await
    .map_err(|_| "数据库会话初始化超时")?
    .map_err(|_| "数据库会话初始化失败")?;
    let id = uuid::Uuid::new_v4().to_string();
    state.databases.insert(id.clone(), client).await?;
    Ok(id)
}

#[tauri::command]
pub async fn disconnect_database(
    state: State<'_, Backend>,
    connection_id: String,
) -> Result<(), String> {
    // 执行中事务允许完成；最后一个操作归还连接时自动释放，不阻塞窗口断开。
    state.databases.remove(&connection_id).await;
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Column {
    pub(crate) name: String,
    #[serde(rename = "type")]
    pub(crate) data_type: String,
    pub(crate) nullable: bool,
    #[serde(default)]
    pub(crate) generated: bool,
    #[serde(default)]
    pub(crate) has_default: bool,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Layer {
    pub(crate) schema: String,
    pub(crate) table: String,
    pub(crate) geometry_column: String,
    pub(crate) geometry_kind: String,
    pub(crate) srid: i32,
    pub(crate) key_columns: Vec<String>,
    pub(crate) columns: Vec<Column>,
}

async fn discover(client: &Client) -> Result<Vec<Layer>, String> {
    discover_scoped(client, None).await
}

pub(crate) fn scoped_metadata_sql(
    base: &str,
    schema_column: &str,
    table_column: &str,
    targeted: bool,
    order: &str,
) -> String {
    let filter = if targeted {
        format!(" AND {schema_column}=$1 AND {table_column}=$2")
    } else {
        String::new()
    };
    format!("{base}{filter}{order} LIMIT 100001")
}

fn geometry_columns_sql(namespace: &str, targeted: bool) -> Result<String, String> {
    let base = format!(
        "SELECT f_table_schema,f_table_name,f_geometry_column,srid FROM {}.geometry_columns WHERE true",
        ident(namespace)?
    );
    Ok(scoped_metadata_sql(
        &base,
        "f_table_schema",
        "f_table_name",
        targeted,
        "",
    ))
}

async fn discover_scoped(
    client: &Client,
    target: Option<(&str, &str)>,
) -> Result<Vec<Layer>, String> {
    let (schema, table) = target.unwrap_or(("", ""));
    let params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = if target.is_some() {
        vec![&schema, &table]
    } else {
        vec![]
    };
    let sql = scoped_metadata_sql(
        "SELECT table_schema,table_name,column_name,data_type,is_nullable,(is_identity='YES' OR is_generated<>'NEVER'),(column_default IS NOT NULL) FROM information_schema.columns WHERE table_schema NOT IN ('pg_catalog','information_schema')",
        "table_schema",
        "table_name",
        target.is_some(),
        " ORDER BY ordinal_position",
    );
    let rows = client.query(&sql, &params).await.map_err(io_error)?;
    if rows.len() > 100000 {
        return Err("目录过大，请使用权限限制需要浏览的表".into());
    }
    let mut tables: HashMap<(String, String), Vec<Column>> = HashMap::new();
    for r in rows {
        tables
            .entry((r.get(0), r.get(1)))
            .or_default()
            .push(Column {
                name: r.get(2),
                data_type: r.get(3),
                nullable: r.get::<_, String>(4) == "YES",
                generated: r.get(5),
                has_default: r.get(6),
            });
    }
    let sql = scoped_metadata_sql(
        "SELECT tc.table_schema,tc.table_name,kcu.column_name FROM information_schema.table_constraints tc JOIN information_schema.key_column_usage kcu ON tc.constraint_name=kcu.constraint_name AND tc.table_schema=kcu.table_schema AND tc.table_name=kcu.table_name WHERE tc.constraint_type='PRIMARY KEY'",
        "tc.table_schema",
        "tc.table_name",
        target.is_some(),
        " ORDER BY kcu.ordinal_position",
    );
    let keys = client.query(&sql, &params).await.map_err(io_error)?;
    if keys.len() > 100000 {
        return Err("主键目录超过浏览上限".into());
    }
    let mut keymap: HashMap<(String, String), Vec<String>> = HashMap::new();
    for r in keys {
        keymap
            .entry((r.get(0), r.get(1)))
            .or_default()
            .push(r.get(2));
    }
    let extension = client
        .query_opt(
            "SELECT n.nspname FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace n ON n.oid=e.extnamespace WHERE e.extname='postgis'",
            &[],
        )
        .await
        .map_err(|_| "PostGIS geometry_columns 不可读取，请确认扩展和权限".to_string())?;
    let namespace: String = extension
        .ok_or_else(|| "PostGIS geometry_columns 不可读取，请确认扩展和权限".to_string())?
        .get(0);
    let sql = geometry_columns_sql(&namespace, target.is_some())?;
    let geom = client
        .query(&sql, &params)
        .await
        .map_err(|_| "PostGIS geometry_columns 不可读取，请确认扩展和权限".to_string())?;
    if geom.len() > 100000 {
        return Err("目录过大，请使用权限限制需要浏览的表".into());
    }
    let mut out = Vec::new();
    for r in geom {
        let schema: String = r.get(0);
        let table: String = r.get(1);
        out.push(Layer {
            columns: tables
                .get(&(schema.clone(), table.clone()))
                .cloned()
                .unwrap_or_default(),
            key_columns: keymap
                .get(&(schema.clone(), table.clone()))
                .cloned()
                .unwrap_or_default(),
            schema,
            table,
            geometry_column: r.get(2),
            geometry_kind: "geometry".into(),
            srid: r.get(3),
        });
    }
    for ((schema, table), columns) in tables {
        for column in &columns {
            if ["text", "character varying", "character"].contains(&column.data_type.as_str()) {
                out.push(Layer {
                    schema: schema.clone(),
                    table: table.clone(),
                    geometry_column: column.name.clone(),
                    geometry_kind: "wkt".into(),
                    srid: 4326,
                    key_columns: keymap
                        .get(&(schema.clone(), table.clone()))
                        .cloned()
                        .unwrap_or_default(),
                    columns: columns.clone(),
                });
            }
        }
    }
    Ok(out)
}

#[tauri::command]
pub async fn discover_layers(
    state: State<'_, Backend>,
    connection_id: String,
) -> Result<Vec<Layer>, String> {
    let mut connection = state.databases.acquire(&connection_id).await?;
    let client = connection.as_mut().ok_or("连接已失效")?;
    match tokio::time::timeout(Duration::from_secs(15), discover(client)).await {
        Ok(result) => result,
        Err(_) => {
            connection.take();
            drop(connection);
            state.databases.remove(&connection_id).await;
            Err("读取目录超时，连接已断开".into())
        }
    }
}

async fn validated(client: &Client, requested: &Layer) -> Result<Layer, String> {
    let mut layer = discover_scoped(client, Some((&requested.schema, &requested.table)))
        .await?
        .into_iter()
        .find(|l| {
            l.schema == requested.schema
                && l.table == requested.table
                && l.geometry_column == requested.geometry_column
                && l.geometry_kind == requested.geometry_kind
        })
        .ok_or("数据源字段已变化或不受支持")?;
    if layer.geometry_kind == "wkt" {
        layer.srid = requested.srid;
    }
    if layer.srid < 0 {
        return Err("需要明确且有效的 SRID".into());
    }
    Ok(layer)
}

fn effective_srid(layer: &Layer) -> i32 {
    if layer.srid == 0 {
        4326
    } else {
        layer.srid
    }
}

fn geometry_expr(layer: &Layer) -> Result<String, String> {
    let col = ident(&layer.geometry_column)?;
    Ok(if layer.geometry_kind == "geometry" {
        if layer.srid == 0 {
            format!("CASE WHEN ST_SRID({col})=0 THEN ST_SetSRID({col},4326) ELSE {col} END")
        } else {
            col
        }
    } else {
        format!("ST_GeomFromText(NULLIF({col},''),{})", effective_srid(layer))
    })
}

fn record_expr(layer: &Layer) -> Result<String, String> {
    if layer.columns.is_empty() {
        return Ok("'{}'::jsonb".into());
    }
    let keys = layer
        .columns
        .iter()
        .map(|c| format!("'{}'", c.name.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",");
    let values = layer
        .columns
        .iter()
        .map(|c| Ok(format!("{}::text", ident(&c.name)?)))
        .collect::<Result<Vec<_>, String>>()?
        .join(",");
    Ok(format!(
        "jsonb_object(ARRAY[{keys}]::text[],ARRAY[{values}]::text[])"
    ))
}

#[tauri::command]
// Tauri IPC 参数保持与前端一致，不能为 lint 改成嵌套请求。
#[allow(clippy::too_many_arguments)]
pub async fn query_layer(
    state: State<'_, Backend>,
    connection_id: String,
    schema: String,
    table: String,
    geometry_column: String,
    geometry_kind: String,
    srid: Option<i32>,
    limit: i64,
    bbox: Option<Vec<f64>>,
) -> Result<Value, String> {
    if !(1..=100000).contains(&limit) {
        return Err("加载条数必须为1至100000".into());
    }
    let mut connection = state.databases.acquire(&connection_id).await?;
    let client = connection.as_mut().ok_or("连接已失效")?;
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let layer = validated(
            client,
            &Layer {
                schema,
                table,
                geometry_column,
                geometry_kind,
                srid: srid.unwrap_or(4326),
                key_columns: vec![],
                columns: vec![],
            },
        )
        .await?;
        let count = limit;
        let geom = geometry_expr(&layer)?;
        let bbox = validate_bbox(bbox)?;
        let filter = if bbox.is_some() && layer.geometry_kind == "geometry" {
            if layer.srid == 0 {
                format!(" WHERE ST_Transform(({geom}),4326) && ST_MakeEnvelope($2,$3,$4,$5,4326)")
            } else {
                format!(
                    " WHERE {geom} && ST_Transform(ST_MakeEnvelope($2,$3,$4,$5,4326),{})",
                    layer.srid
                )
            }
        } else {
            String::new()
        };
        let ordering = order_by(&layer)?;
        let sql = format!(
            "SELECT {}, ST_AsGeoJSON(ST_Transform(({geom}),4326))::jsonb FROM {}{filter}{ordering} LIMIT $1",
            record_expr(&layer)?,
            table_sql(&layer.schema, &layer.table)?
        );
        let take = count + 1;
        let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&take];
        if layer.geometry_kind == "geometry" {
            if let Some(b) = &bbox {
                for n in b {
                    params.push(n);
                }
            }
        }
        let rows = client
            .query_raw(&sql, params.iter().copied())
            .await
            .map_err(|_| "读取失败，请检查 WKT、SRID 和几何类型")?;
        tokio::pin!(rows);
        let mut features = Vec::new();
        let mut truncated = false;
        let mut bytes = bounded_json_size(
            &json!({"features":[],"srid":effective_srid(&layer),"truncated":false}),
            100 * 1024 * 1024,
        )?;
        while let Some(row) = rows.try_next().await.map_err(|_| "空间数据读取失败")? {
            if features.len() >= count as usize {
                truncated = true;
                break;
            }
            let baseline: Value = row.try_get(0).map_err(|_| "属性数据读取失败")?;
            let mut properties = baseline
                .as_object()
                .ok_or("属性记录必须为对象")?
                .clone();
            properties.remove(&layer.geometry_column);
            let key: serde_json::Map<String, Value> = layer
                .key_columns
                .iter()
                .map(|k| (k.clone(), baseline[k].clone()))
                .collect();
            let id = if key.is_empty() {
                features.len().to_string()
            } else {
                Value::Object(key.clone()).to_string()
            };
            let geometry: Option<Value> = row.try_get(1).map_err(|_| "几何数据读取失败")?;
            let feature = json!({"id":id,"geometry":geometry,"properties":properties,"dbKey":key,"baseline":baseline});
            append_database_feature(&mut features, feature, &mut bytes)?;
            if features.len() % 256 == 0 {
                tokio::task::yield_now().await;
            }
        }
        let mut result = json!({"srid":effective_srid(&layer),"truncated":truncated});
        result["features"] = Value::Array(features);
        Ok(result)
    })
    .await;
    match result {
        Ok(result) => result,
        Err(_) => {
            connection.take();
            drop(connection);
            state.databases.remove(&connection_id).await;
            Err("空间加载超时，连接已断开".into())
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Change {
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) db_key: Value,
    #[serde(default)]
    pub(crate) baseline: Value,
    #[serde(default)]
    pub(crate) geometry: Option<Value>,
    #[serde(default)]
    pub(crate) properties: Value,
    #[serde(default)]
    pub(crate) geometry_changed: Option<bool>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SchemaChange {
    pub(crate) kind: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) new_name: Option<String>,
}

fn validate_field_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.len() > 63 || name.chars().any(char::is_control) {
        return Err("数据库字段名必须非空、无控制字符且不超过 63 字节".into());
    }
    Ok(())
}

fn schema_change_plan(
    layer: &Layer,
    changes: &[SchemaChange],
    geometry_columns: &[String],
) -> Result<(Layer, Vec<String>), String> {
    if changes.len() > 100 {
        return Err("单次最多 100 个字段操作".into());
    }
    let mut result = layer.clone();
    let mut statements = Vec::new();
    let target = table_sql(&layer.schema, &layer.table)?;
    for change in changes {
        validate_field_name(&change.name)?;
        if change.kind != "rename" && change.new_name.is_some() {
            return Err("仅重命名字段允许 newName".into());
        }
        let existing = result
            .columns
            .iter()
            .position(|column| column.name == change.name);
        if change.kind != "add" {
            let column = existing
                .map(|i| &result.columns[i])
                .ok_or("字段不存在或操作顺序无效")?;
            if result.key_columns.contains(&change.name)
                || geometry_columns.contains(&change.name)
                || change.name == result.geometry_column
                || column.generated
            {
                return Err("不能删除或重命名主键、几何列或自动生成字段".into());
            }
        }
        let sql = match change.kind.as_str() {
            "add" => {
                if existing.is_some() {
                    return Err("新增字段名已存在".into());
                }
                result.columns.push(Column {
                    name: change.name.clone(),
                    data_type: "character varying".into(),
                    nullable: true,
                    generated: false,
                    has_default: false,
                });
                format!(
                    "ALTER TABLE {target} ADD COLUMN {} pg_catalog.varchar(255)",
                    ident(&change.name)?
                )
            }
            "rename" => {
                let new_name = change.new_name.as_deref().ok_or("重命名字段缺少 newName")?;
                validate_field_name(new_name)?;
                if result.columns.iter().any(|column| column.name == new_name) {
                    return Err("重命名目标字段已存在".into());
                }
                result.columns[existing.ok_or("字段不存在")?].name = new_name.into();
                format!(
                    "ALTER TABLE {target} RENAME COLUMN {} TO {}",
                    ident(&change.name)?,
                    ident(new_name)?
                )
            }
            "delete" => {
                result.columns.remove(existing.ok_or("字段不存在")?);
                format!(
                    "ALTER TABLE {target} DROP COLUMN {} RESTRICT",
                    ident(&change.name)?
                )
            }
            _ => return Err("未知字段操作".into()),
        };
        statements.push(sql);
    }
    Ok((result, statements))
}

fn mapped_schema_baseline(baseline: &Value, changes: &[SchemaChange]) -> Result<Value, String> {
    if changes.is_empty() {
        return Ok(baseline.clone());
    }
    let mut properties = baseline
        .as_object()
        .ok_or("记录基线必须为对象")?
        .clone();
    for change in changes {
        match change.kind.as_str() {
            "add" => {
                properties.insert(change.name.clone(), Value::Null);
            }
            "rename" => {
                let value = properties
                    .remove(&change.name)
                    .ok_or("记录基线缺少重命名字段")?;
                properties.insert(
                    change.new_name.clone().ok_or("重命名字段缺少 newName")?,
                    value,
                );
            }
            "delete" => {
                properties
                    .remove(&change.name)
                    .ok_or("记录基线缺少删除字段")?;
            }
            _ => return Err("未知字段操作".into()),
        }
    }
    Ok(Value::Object(properties))
}

async fn guard_drop_dependencies(
    tx: &tokio_postgres::Transaction<'_>,
    target: &str,
    name: &str,
) -> Result<(), String> {
    let dependent = tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_attribute a WHERE a.attrelid=$1::text::regclass AND a.attname=$2 AND (EXISTS (SELECT 1 FROM pg_catalog.pg_index i WHERE i.indrelid=a.attrelid AND a.attnum=ANY(i.indkey)) OR EXISTS (SELECT 1 FROM pg_catalog.pg_constraint c WHERE (c.conrelid=a.attrelid AND a.attnum=ANY(c.conkey)) OR (c.confrelid=a.attrelid AND a.attnum=ANY(c.confkey))) OR EXISTS (SELECT 1 FROM pg_catalog.pg_depend d WHERE d.refclassid='pg_catalog.pg_class'::regclass AND d.refobjid=a.attrelid AND d.refobjsubid=a.attnum AND d.deptype='n')))",
            &[&target, &name],
        )
        .await
        .map_err(|_| "字段依赖检查失败，提交已回滚")?;
    if dependent.get::<_, bool>(0) {
        return Err(format!("字段 {name} 仍有索引、约束或其他依赖，不能删除"));
    }
    Ok(())
}

async fn guard_schema_triggers(
    tx: &tokio_postgres::Transaction<'_>,
    target: &str,
) -> Result<(), String> {
    let row = tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_trigger WHERE tgrelid=$1::text::regclass AND NOT tgisinternal)",
            &[&target],
        )
        .await
        .map_err(|_| "触发器依赖检查失败，提交已回滚")?;
    if row.get::<_, bool>(0) {
        return Err("表存在自定义触发器，不能安全删除或重命名字段".into());
    }
    Ok(())
}

pub(crate) fn validate_bbox(bbox: Option<Vec<f64>>) -> Result<Option<Vec<f64>>, String> {
    if let Some(b) = &bbox {
        if b.len() != 4
            || !b.iter().all(|n| n.is_finite())
            || b[0] >= b[2]
            || b[1] >= b[3]
            || b[0] < -180.
            || b[2] > 180.
            || b[1] < -90.
            || b[3] > 90.
        {
            return Err("bbox 需要有效 WGS84 [west,south,east,north] 边界".into());
        }
    }
    Ok(bbox)
}

fn order_by(layer: &Layer) -> Result<String, String> {
    if layer.key_columns.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!(
            " ORDER BY {}",
            layer
                .key_columns
                .iter()
                .map(|k| ident(k))
                .collect::<Result<Vec<_>, _>>()?
                .join(",")
        ))
    }
}

/// 为常见标量主键生成可命中 B-tree 主键索引的等值条件；未知或自定义类型回退到文本比较。
fn key_where(layer: &Layer) -> Result<String, String> {
    if layer.key_columns.is_empty() {
        return Err("没有稳定主键，仅支持只读".into());
    }
    Ok(layer
        .key_columns
        .iter()
        .map(|k| {
            let col = ident(k)?;
            let escaped = k.replace('\'', "''");
            let data_type = layer
                .columns
                .iter()
                .find(|c| c.name == *k)
                .map(|c| c.data_type.as_str());
            let predicate = match data_type {
                Some("smallint") => format!("{col} = ($1::jsonb ->> '{escaped}')::smallint"),
                Some("integer") => format!("{col} = ($1::jsonb ->> '{escaped}')::integer"),
                Some("bigint") => format!("{col} = ($1::jsonb ->> '{escaped}')::bigint"),
                Some("uuid") => format!("{col} = ($1::jsonb ->> '{escaped}')::uuid"),
                Some("boolean") => format!("{col} = ($1::jsonb ->> '{escaped}')::boolean"),
                Some("text" | "character varying") => {
                    format!("{col} = ($1::jsonb ->> '{escaped}')")
                }
                _ => format!("{col}::text IS NOT DISTINCT FROM ($1::jsonb ->> '{escaped}')"),
            };
            Ok(predicate)
        })
        .collect::<Result<Vec<_>, String>>()?
        .join(" AND "))
}

fn baseline_matches(current: &Value, baseline: &Value) -> bool {
    current == baseline
}

pub(crate) fn validate_geometry(geometry: &Option<Value>) -> Result<(), String> {
    fn positions(value: &Value) -> bool {
        match value.as_array() {
            Some(a) if a.first().is_some_and(Value::is_number) => {
                [2, 3].contains(&a.len())
                    && a.iter().all(|n| n.as_f64().is_some_and(f64::is_finite))
            }
            Some(a) => !a.is_empty() && a.iter().all(positions),
            None => false,
        }
    }
    if let Some(g) = geometry {
        if g.is_null() {
            return Ok(());
        }
        let kind = g.get("type").and_then(Value::as_str).unwrap_or("");
        if ![
            "Point",
            "MultiPoint",
            "LineString",
            "MultiLineString",
            "Polygon",
            "MultiPolygon",
        ]
        .contains(&kind)
            || !g.get("coordinates").is_some_and(positions)
        {
            return Err(
                "仅支持有限二维或XYZ坐标的基础几何；M/ZM、空几何或 GeometryCollection 不可写入"
                    .into(),
            );
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn commit_changes(
    state: State<'_, Backend>,
    connection_id: String,
    layer: Layer,
    changes: Vec<Change>,
    schema_changes: Option<Vec<SchemaChange>>,
) -> Result<Value, String> {
    if changes.len() > 10000 {
        return Err("单次提交最多 10000 条".into());
    }
    let mut connection = state.databases.acquire(&connection_id).await?;
    let client = connection.as_mut().ok_or("连接已失效")?;
    let result = tokio::time::timeout(Duration::from_secs(35), async {
        let original_layer = validated(client, &layer).await?;
        let schema_changes = schema_changes.unwrap_or_default();
        let geometry_columns = if schema_changes.is_empty() {
            vec![]
        } else {
            discover_scoped(client, Some((&original_layer.schema, &original_layer.table)))
                .await?
                .into_iter()
                .filter(|other| other.geometry_kind == "geometry")
                .map(|other| other.geometry_column)
                .collect()
        };
        let (layer, schema_statements) =
            schema_change_plan(&original_layer, &schema_changes, &geometry_columns)?;
        let target = table_sql(&layer.schema, &layer.table)?;
        let where_clause = key_where(&layer)?;
        let tx = client.transaction().await.map_err(io_error)?;
        tx.batch_execute("SET LOCAL statement_timeout='30s'; SET LOCAL lock_timeout='5s'")
            .await
            .map_err(io_error)?;
        if !schema_changes.is_empty() {
            tx.batch_execute(&format!("LOCK TABLE {target} IN ACCESS EXCLUSIVE MODE"))
                .await
                .map_err(|_| "无法锁定字段结构，提交已回滚")?;
            for change in &changes {
                if change.kind == "insert" {
                    continue;
                }
                if original_layer
                    .key_columns
                    .iter()
                    .any(|name| change.db_key.get(name).is_none() || change.db_key[name].is_null())
                {
                    return Err("变更缺少有效主键".into());
                }
                let sql = format!(
                    "SELECT {} FROM {target} WHERE {} FOR UPDATE",
                    record_expr(&original_layer)?,
                    key_where(&original_layer)?
                );
                let rows = tx.query(&sql, &[&change.db_key]).await.map_err(io_error)?;
                if rows.len() != 1
                    || !baseline_matches(&rows[0].get::<_, Value>(0), &change.baseline)
                {
                    return Err("记录已被其他操作修改或删除，字段和数据提交已回滚".into());
                }
            }
            for (change, statement) in schema_changes.iter().zip(schema_statements) {
                if change.kind == "rename" || change.kind == "delete" {
                    guard_schema_triggers(&tx, &target).await?;
                }
                if change.kind == "delete" {
                    guard_drop_dependencies(&tx, &target, &change.name).await?;
                }
                tx.batch_execute(&statement)
                    .await
                    .map_err(|_| "字段结构修改失败，请检查权限或依赖；提交已回滚")?;
            }
        }
        for change in &changes {
            let baseline = if change.kind == "insert" {
                Value::Null
            } else {
                mapped_schema_baseline(&change.baseline, &schema_changes)?
            };
            let geometry_changed =
                change.kind == "insert" || change.geometry_changed.unwrap_or(true);
            if change.kind != "delete" && geometry_changed {
                validate_geometry(&change.geometry)?;
                let geometry = change
                    .geometry
                    .as_ref()
                    .filter(|v| !v.is_null())
                    .map(Value::to_string);
                let row = tx
                    .query_one(
                        "SELECT ST_IsValid(ST_SetSRID(ST_GeomFromGeoJSON($1::text),4326))",
                        &[&geometry],
                    )
                    .await
                    .map_err(|_| "几何解析失败，提交已回滚")?;
                if row.get::<_, Option<bool>>(0) == Some(false) {
                    return Err("几何拓扑无效，提交已回滚".into());
                }
            }
            if !["insert", "update", "delete"].contains(&change.kind.as_str()) {
                return Err("未知变更类型".into());
            }
            if change.kind != "insert" {
                if layer
                    .key_columns
                    .iter()
                    .any(|k| change.db_key.get(k).is_none() || change.db_key[k].is_null())
                {
                    return Err("变更缺少有效主键".into());
                }
                let sql = format!(
                    "SELECT {} FROM {target} WHERE {where_clause} FOR UPDATE",
                    record_expr(&layer)?
                );
                let rows = tx.query(&sql, &[&change.db_key]).await.map_err(io_error)?;
                if rows.len() != 1 || !baseline_matches(&rows[0].get::<_, Value>(0), &baseline) {
                    return Err("记录已被其他操作修改或删除，提交已回滚".into());
                }
            }
            if change.kind == "delete" {
                tx.execute(
                    &format!("DELETE FROM {target} WHERE {where_clause}"),
                    &[&change.db_key],
                )
                .await
                .map_err(io_error)?;
                continue;
            }
            let props = change.properties.as_object().ok_or("属性必须为对象")?;
            let mut columns = Vec::new();
            let mut expressions = Vec::new();
            let mut normalized = serde_json::Map::new();
            for (name, value) in props {
                if name == &layer.geometry_column {
                    continue;
                }
                let col = layer
                    .columns
                    .iter()
                    .find(|c| &c.name == name)
                    .ok_or("属性字段不属于发现的表")?;
                if col.generated {
                    if change.kind == "update" && baseline.get(name) != Some(value) {
                        return Err("不能修改自动生成字段".into());
                    }
                    continue;
                }
                if change.kind == "update" && baseline.get(name) == Some(value) {
                    continue;
                }
                if value.is_null() && !col.nullable {
                    return Err(format!("字段 {name} 不允许 NULL"));
                }
                if change.kind == "insert" && value.is_null() && col.has_default {
                    continue;
                }
                if col.data_type == "USER-DEFINED" {
                    return Err("不支持编辑自定义字段类型".into());
                }
                columns.push(ident(name)?);
                expressions.push(format!(
                    "(jsonb_populate_record(NULL::{target},$2::jsonb)).{}",
                    ident(name)?
                ));
                let normalized_value =
                    if ["json", "jsonb"].contains(&col.data_type.as_str()) && !value.is_null() {
                        match value.as_str() {
                            Some(text) => serde_json::from_str(text)
                                .map_err(|_| format!("字段 {name} 需要合法 JSON"))?,
                            None => value.clone(),
                        }
                    } else {
                        value.clone()
                    };
                normalized.insert(name.clone(), normalized_value);
            }
            if geometry_changed {
                columns.push(ident(&layer.geometry_column)?);
                let geo = if layer.geometry_kind == "geometry" {
                    format!(
                        "ST_Transform(ST_SetSRID(ST_GeomFromGeoJSON($3::text),4326),{})",
                        effective_srid(&layer)
                    )
                } else {
                    format!(
                        "ST_AsText(ST_Transform(ST_SetSRID(ST_GeomFromGeoJSON($3::text),4326),{}))",
                        effective_srid(&layer)
                    )
                };
                expressions.push(geo);
            }
            if columns.is_empty() {
                continue;
            }
            let geometry = change
                .geometry
                .as_ref()
                .filter(|v| !v.is_null())
                .map(Value::to_string);
            let properties = Value::Object(normalized);
            let sql = if change.kind == "insert" {
                format!(
                    "WITH input AS (SELECT $1::jsonb,$2::jsonb,$3::text) INSERT INTO {target} ({}) SELECT {}",
                    columns.join(","),
                    expressions.join(",")
                )
            } else {
                format!(
                    "WITH input AS (SELECT $1::jsonb,$2::jsonb,$3::text) UPDATE {target} SET {} WHERE {where_clause}",
                    columns
                        .iter()
                        .zip(&expressions)
                        .map(|(c, e)| format!("{c}={e}"))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            };
            let affected = tx
                .execute(&sql, &[&change.db_key, &properties, &geometry])
                .await
                .map_err(io_error)?;
            if affected != 1 {
                return Err("提交行数异常，已回滚".into());
            }
        }
        tx.commit().await.map_err(|_| {
            "提交结果待核对：连接在事务完成时异常，请重新读取数据库，不要直接重复提交".to_string()
        })?;
        Ok(json!({"committed":changes.len(),"reloadRequired":true}))
    })
    .await;
    match result {
        Ok(result) => result,
        Err(_) => {
            connection.take();
            drop(connection);
            state.databases.remove(&connection_id).await;
            Err("图层提交超时，连接已断开；请重新读取核实结果".into())
        }
    }
}

fn export_batch_validate_sql() -> &'static str {
    "SELECT bool_and(CASE WHEN g IS NULL THEN true ELSE ST_IsValid(ST_SetSRID(ST_GeomFromGeoJSON(g),4326)) END) FROM unnest($1::text[]) AS g"
}

fn export_batch_insert_sql(target: &str) -> String {
    format!(
        "INSERT INTO {target}(properties,geom) SELECT p, CASE WHEN g IS NULL THEN NULL ELSE ST_SetSRID(ST_GeomFromGeoJSON(g),4326) END FROM unnest($1::jsonb[],$2::text[]) AS t(p,g)"
    )
}

#[tauri::command]
pub async fn export_database(
    state: State<'_, Backend>,
    connection_id: String,
    schema: String,
    table: String,
    features: Value,
    new_table: bool,
) -> Result<Value, String> {
    if !new_table {
        return Err("首版导入只支持创建新表，不覆盖或追加现有表".into());
    }
    let list = features
        .get("features")
        .and_then(Value::as_array)
        .or_else(|| features.as_array())
        .ok_or("需要 GeoJSON FeatureCollection")?;
    if list.len() > 100000 {
        return Err("单次导入最多 100000 条".into());
    }
    let target = table_sql(&schema, &table)?;
    fn dimensions(v: &Value, dims: &mut std::collections::BTreeSet<usize>) {
        if let Some(a) = v.as_array() {
            if a.first().is_some_and(Value::is_number) {
                dims.insert(a.len());
            } else {
                for child in a {
                    dimensions(child, dims);
                }
            }
        }
    }
    let mut dims = std::collections::BTreeSet::new();
    for f in list {
        dimensions(&f["geometry"]["coordinates"], &mut dims);
        validate_geometry(&f.get("geometry").filter(|v| !v.is_null()).cloned())?;
    }
    if dims.len() > 1 {
        return Err("新表不支持混合二维与XYZ几何，请分图层导出".into());
    }
    let geometry_type = if dims.contains(&3) {
        "GeometryZ"
    } else {
        "Geometry"
    };
    let mut connection = state.databases.acquire(&connection_id).await?;
    let client = connection.as_mut().ok_or("连接已失效")?;
    let insert_sql = export_batch_insert_sql(&target);
    let result = tokio::time::timeout(Duration::from_secs(60), async {
        let tx = client.transaction().await.map_err(io_error)?;
        tx.batch_execute("SET LOCAL statement_timeout='60s'; SET LOCAL lock_timeout='5s'")
            .await
            .map_err(io_error)?;
        tx.batch_execute(&format!(
            "CREATE TABLE {target} (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, properties jsonb NOT NULL, geom geometry({geometry_type},4326))"
        ))
        .await
        .map_err(io_error)?;
        for chunk in list.chunks(EXPORT_BATCH_SIZE) {
            let mut props_batch = Vec::with_capacity(chunk.len());
            let mut geom_batch = Vec::with_capacity(chunk.len());
            for f in chunk {
                props_batch.push(f.get("properties").cloned().unwrap_or_else(|| json!({})));
                geom_batch.push(
                    f.get("geometry")
                        .filter(|v| !v.is_null())
                        .map(Value::to_string),
                );
            }
            let row = tx
                .query_one(export_batch_validate_sql(), &[&geom_batch])
                .await
                .map_err(|_| "几何解析失败，导入已回滚")?;
            if row.get::<_, Option<bool>>(0) == Some(false) {
                return Err("几何拓扑无效，导入已回滚".into());
            }
            tx.execute(&insert_sql, &[&props_batch, &geom_batch])
                .await
                .map_err(io_error)?;
        }
        tx.commit()
            .await
            .map_err(|_| {
                "提交结果待核对：请确认目标表是否已创建，不要直接重复导入".to_string()
            })?;
        Ok(json!({"inserted":list.len(),"schema":schema,"table":table}))
    })
    .await;
    match result {
        Ok(result) => result,
        Err(_) => {
            connection.take();
            drop(connection);
            state.databases.remove(&connection_id).await;
            Err("提交结果待核对：请确认目标表是否已创建，不要直接重复导入".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema_test_layer() -> Layer {
        Layer {
            schema: "public".into(),
            table: "records".into(),
            geometry_column: "geom".into(),
            geometry_kind: "geometry".into(),
            srid: 4326,
            key_columns: vec!["id".into()],
            columns: [
                ("id", "bigint", true),
                ("geom", "USER-DEFINED", false),
                ("name", "text", false),
                ("amount", "numeric", false),
            ]
            .into_iter()
            .map(|(name, kind, generated)| Column {
                name: name.into(),
                data_type: kind.into(),
                nullable: true,
                generated,
                has_default: false,
            })
            .collect(),
        }
    }

    fn schema_op(kind: &str, name: &str, new_name: Option<&str>) -> SchemaChange {
        SchemaChange {
            kind: kind.into(),
            name: name.into(),
            new_name: new_name.map(str::to_string),
        }
    }

    #[test]
    fn selected_postgres_metadata_uses_bound_schema_table_without_changing_discovery() {
        let base = "SELECT column_name FROM information_schema.columns WHERE table_schema NOT IN ('pg_catalog','information_schema')";
        let selected =
            scoped_metadata_sql(base, "table_schema", "table_name", true, " ORDER BY ordinal_position");
        assert!(selected.contains("AND table_schema=$1 AND table_name=$2 ORDER BY ordinal_position"));
        assert!(selected.ends_with("LIMIT 100001"));
        let global = scoped_metadata_sql(
            base,
            "table_schema",
            "table_name",
            false,
            " ORDER BY ordinal_position",
        );
        assert!(!global.contains('$'));
        assert!(global.contains("NOT IN ('pg_catalog','information_schema')"));
        assert!(global.ends_with("ORDER BY ordinal_position LIMIT 100001"));
    }

    #[test]
    fn geometry_columns_query_quotes_extension_namespace() {
        let sql = geometry_columns_sql("postgis_ext", true).unwrap();
        assert!(sql.contains("FROM \"postgis_ext\".geometry_columns WHERE true"));
        assert!(sql.contains("AND f_table_schema=$1 AND f_table_name=$2"));
        assert!(geometry_columns_sql("", false).is_err());
    }

    #[test]
    fn key_where_uses_typed_index_predicates_and_safe_fallback() {
        let mut layer = schema_test_layer();
        assert_eq!(
            key_where(&layer).unwrap(),
            "\"id\" = ($1::jsonb ->> 'id')::bigint"
        );
        layer.columns.push(Column {
            name: "uid".into(),
            data_type: "uuid".into(),
            nullable: false,
            generated: false,
            has_default: false,
        });
        layer.columns.push(Column {
            name: "custom_key".into(),
            data_type: "citext".into(),
            nullable: false,
            generated: false,
            has_default: false,
        });
        layer.key_columns = vec!["uid".into(), "name".into(), "custom_key".into()];
        assert_eq!(
            key_where(&layer).unwrap(),
            "\"uid\" = ($1::jsonb ->> 'uid')::uuid AND \"name\" = ($1::jsonb ->> 'name') AND \"custom_key\"::text IS NOT DISTINCT FROM ($1::jsonb ->> 'custom_key')"
        );
    }

    #[test]
    fn export_batch_sql_validates_and_inserts_via_unnest() {
        assert!(export_batch_validate_sql().contains("unnest($1::text[])"));
        assert!(export_batch_validate_sql().contains("bool_and("));
        let insert = export_batch_insert_sql("\"public\".\"roads\"");
        assert!(insert.contains("INSERT INTO \"public\".\"roads\"(properties,geom)"));
        assert!(insert.contains("unnest($1::jsonb[],$2::text[])"));
    }

    #[test]
    fn postgres_schema_changes_quote_names_preserve_type_and_default_varchar() {
        let layer = schema_test_layer();
        let changes = vec![
            schema_op("add", "new\"field", None),
            schema_op("rename", "amount", Some("total")),
            schema_op("delete", "name", None),
        ];
        let (result, sql) = schema_change_plan(&layer, &changes, &["geom".into()]).unwrap();
        assert!(sql[0].contains("ADD COLUMN \"new\"\"field\" pg_catalog.varchar(255)"));
        assert_eq!(
            result
                .columns
                .iter()
                .find(|column| column.name == "total")
                .unwrap()
                .data_type,
            "numeric"
        );
        assert_eq!(
            result
                .columns
                .iter()
                .find(|column| column.name == "new\"field")
                .unwrap()
                .data_type,
            "character varying"
        );
        assert!(sql[2].ends_with("DROP COLUMN \"name\" RESTRICT"));
        assert!(!sql.iter().any(|statement| statement.contains("CASCADE")));
    }

    #[test]
    fn postgres_schema_protects_keys_all_geometries_generated_and_duplicate_names() {
        let mut layer = schema_test_layer();
        layer.columns.push(Column {
            name: "other_geom".into(),
            data_type: "USER-DEFINED".into(),
            nullable: true,
            generated: false,
            has_default: false,
        });
        layer.columns.push(Column {
            name: "computed".into(),
            data_type: "text".into(),
            nullable: true,
            generated: true,
            has_default: false,
        });
        for name in ["id", "geom", "other_geom", "computed"] {
            for kind in ["rename", "delete"] {
                assert!(schema_change_plan(
                    &layer,
                    &[schema_op(
                        kind,
                        name,
                        if kind == "rename" {
                            Some("changed")
                        } else {
                            None
                        }
                    )],
                    &["geom".into(), "other_geom".into()],
                )
                .is_err());
            }
        }
        for op in [
            schema_op("add", "name", None),
            schema_op("rename", "name", Some("amount")),
            schema_op("rename", "missing", Some("new")),
            schema_op("add", "bad\nname", None),
            schema_op("delete", "name", Some("illegal")),
            schema_op("rename", "name", None),
        ] {
            assert!(schema_change_plan(&layer, &[op], &[]).is_err());
        }
        assert!(schema_change_plan(&layer, &[schema_op("add", &"字".repeat(22), None)], &[]).is_err());
    }

    #[test]
    fn postgres_schema_baseline_maps_exactly_without_mutating_source() {
        let original = serde_json::json!({"id":"9007199254740993","geom":"original-geometry","name":"kept","amount":"123.456"});
        let changes = vec![
            schema_op("add", "extra", None),
            schema_op("rename", "amount", Some("total")),
            schema_op("delete", "name", None),
        ];
        assert_eq!(
            mapped_schema_baseline(&original, &changes).unwrap(),
            serde_json::json!({"id":"9007199254740993","geom":"original-geometry","extra":null,"total":"123.456"})
        );
        assert_eq!(original["amount"], "123.456");
        assert!(mapped_schema_baseline(&original, &[schema_op("delete", "missing", None)]).is_err());
        assert!(mapped_schema_baseline(&serde_json::Value::Null, &changes).is_err());
    }

    #[test]
    fn postgres_schema_supports_staged_operation_sequences_and_rejects_unknown_payloads() {
        let changes = vec![
            schema_op("add", "new", None),
            schema_op("rename", "new", Some("renamed")),
            schema_op("delete", "renamed", None),
        ];
        let (result, _) = schema_change_plan(&schema_test_layer(), &changes, &[]).unwrap();
        assert_eq!(result.columns.len(), 4);
        assert_eq!(
            mapped_schema_baseline(&serde_json::json!({"id":"1"}), &changes).unwrap(),
            serde_json::json!({"id":"1"})
        );
        assert!(serde_json::from_value::<SchemaChange>(
            serde_json::json!({"kind":"add","name":"field","sql":"arbitrary"})
        )
        .is_err());
        assert!(schema_change_plan(
            &schema_test_layer(),
            &vec![schema_op("add", "field", None); 101],
            &[]
        )
        .is_err());
    }

    #[test]
    fn changes_accept_kind_specific_payloads() {
        let insert: Change = serde_json::from_value(
            json!({"kind":"insert","geometry":null,"properties":{"name":"new"}}),
        )
        .unwrap();
        assert!(insert.db_key.is_null());
        let delete: Change = serde_json::from_value(
            json!({"kind":"delete","dbKey":{"id":"1"},"baseline":{"id":"1"}}),
        )
        .unwrap();
        assert!(delete.properties.is_null());
        assert!(delete.geometry.is_none());
    }

    #[test]
    fn bbox_validates_range_and_order() {
        assert!(validate_bbox(Some(vec![-180., -90., 180., 90.])).is_ok());
        assert!(validate_bbox(Some(vec![5., 1., 2., 4.])).is_err());
        assert!(validate_bbox(Some(vec![1., 2., f64::NAN, 4.])).is_err());
        assert!(validate_bbox(Some(vec![1., 2., 181., 4.])).is_err());
    }

    #[test]
    fn geometry_rejects_extra_dimensions() {
        assert!(validate_geometry(&Some(json!({"type":"Point","coordinates":[1,2]}))).is_ok());
        assert!(validate_geometry(&Some(json!({"type":"Point","coordinates":[1,2,3]}))).is_ok());
        assert!(validate_geometry(&Some(json!({"type":"Point","coordinates":[1,2,3,4]}))).is_err());
        assert!(
            validate_geometry(&Some(json!({"type":"GeometryCollection","geometries":[]}))).is_err()
        );
    }

    #[test]
    fn baseline_detects_conflicts() {
        assert!(baseline_matches(&json!({"id":"1"}), &json!({"id":"1"})));
        assert!(!baseline_matches(
            &json!({"id":"1","x":"2"}),
            &json!({"id":"1","x":"3"})
        ));
    }

    #[test]
    fn missing_key_is_readonly() {
        let layer = Layer {
            schema: "s".into(),
            table: "t".into(),
            geometry_column: "g".into(),
            geometry_kind: "geometry".into(),
            srid: 4326,
            key_columns: vec![],
            columns: vec![],
        };
        assert!(key_where(&layer).is_err());
    }

    #[test]
    fn unspecified_geometry_and_wkt_use_4326_without_relabeling_known_srid() {
        let mut layer = Layer {
            schema: "s".into(),
            table: "t".into(),
            geometry_column: "g".into(),
            geometry_kind: "geometry".into(),
            srid: 0,
            key_columns: vec![],
            columns: vec![],
        };
        assert_eq!(effective_srid(&layer), 4326);
        assert_eq!(
            geometry_expr(&layer).unwrap(),
            "CASE WHEN ST_SRID(\"g\")=0 THEN ST_SetSRID(\"g\",4326) ELSE \"g\" END"
        );
        for srid in [4326, 4490, 3857] {
            layer.srid = srid;
            assert_eq!(effective_srid(&layer), srid);
            assert_eq!(geometry_expr(&layer).unwrap(), "\"g\"");
            layer.geometry_kind = "wkt".into();
            assert_eq!(
                geometry_expr(&layer).unwrap(),
                format!("ST_GeomFromText(NULLIF(\"g\",''),{srid})")
            );
            layer.geometry_kind = "geometry".into();
        }
    }
}

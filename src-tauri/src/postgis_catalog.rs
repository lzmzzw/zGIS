use super::{
    atomic_write, bounded_json_size, ident, scoped_metadata_sql, Backend, Column,
    ConnectionRegistry,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};
use tauri::{Manager, State};
use tokio::sync::OwnedMutexGuard;
use tokio_postgres::Client;

const MAX_SOURCES: usize = 64;
const MAX_COLUMNS: usize = 128;
const CELL_CHARS: usize = 1024;
const POSTGIS_SOURCES_FILE: &str = "postgis-sources.json";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatabaseSource {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) database: String,
    pub(crate) user: String,
    pub(crate) ssl_mode: String,
}

pub(crate) fn validate_sources(sources: &[DatabaseSource]) -> Result<(), String> {
    if sources.len() > MAX_SOURCES {
        return Err("数据源数量超过上限（64）".into());
    }
    let mut ids = HashSet::new();
    for s in sources {
        if [&s.id, &s.name, &s.host, &s.database, &s.user]
            .iter()
            .any(|v| v.trim().is_empty() || v.len() > 512 || v.chars().any(char::is_control))
        {
            return Err("数据源配置包含空字段、过长字段或控制字符".into());
        }
        if s.port == 0 || !["disable", "prefer", "require"].contains(&s.ssl_mode.as_str()) {
            return Err("数据源端口或 SSL 模式无效".into());
        }
        if !ids.insert(&s.id) {
            return Err("数据源 ID 重复".into());
        }
    }
    Ok(())
}

pub(crate) fn save_sources(
    app: &tauri::AppHandle,
    filename: &str,
    sources: &[DatabaseSource],
) -> Result<(), String> {
    validate_sources(sources)?;
    let dir = app.path().app_local_data_dir().map_err(|_| "配置目录不可用")?;
    std::fs::create_dir_all(&dir).map_err(|_| "配置目录不可写")?;
    let bytes = serde_json::to_vec(sources).map_err(|_| "数据源配置无效")?;
    atomic_write(&dir.join(filename), &bytes)
}

pub(crate) fn load_sources(
    app: &tauri::AppHandle,
    filename: &str,
) -> Result<Vec<DatabaseSource>, String> {
    let path = app
        .path()
        .app_local_data_dir()
        .map_err(|_| "配置目录不可用")?
        .join(filename);
    if !path.exists() {
        return Ok(vec![]);
    }
    if std::fs::metadata(&path).map_err(|_| "数据源配置不可读")?.len() > 256 * 1024 {
        return Err("数据源配置过大".into());
    }
    let bytes = std::fs::read(path).map_err(|_| "数据源配置不可读")?;
    let sources: Vec<DatabaseSource> =
        serde_json::from_slice(&bytes).map_err(|_| "数据源配置无效")?;
    validate_sources(&sources)?;
    Ok(sources)
}

#[tauri::command]
pub fn save_database_sources(
    app: tauri::AppHandle,
    sources: Vec<DatabaseSource>,
) -> Result<(), String> {
    save_sources(&app, POSTGIS_SOURCES_FILE, &sources)
}

#[tauri::command]
pub fn load_database_sources(app: tauri::AppHandle) -> Result<Vec<DatabaseSource>, String> {
    load_sources(&app, POSTGIS_SOURCES_FILE)
}

#[derive(Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GeometryColumn {
    pub(crate) name: String,
    pub(crate) srid: i32,
    #[serde(rename = "type")]
    pub(crate) kind: String,
}

#[derive(Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseTable {
    pub(crate) schema: String,
    pub(crate) table: String,
    pub(crate) columns: Vec<Column>,
    pub(crate) key_columns: Vec<String>,
    pub(crate) geometry_columns: Vec<GeometryColumn>,
}

#[derive(Serialize)]
pub struct Catalog {
    pub(crate) schemas: Vec<String>,
    pub(crate) tables: Vec<DatabaseTable>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub(crate) columns: Vec<Column>,
    pub(crate) rows: Vec<Vec<Option<String>>>,
    pub(crate) truncated: bool,
}

pub(crate) async fn finish_timed<T, R>(
    registry: &ConnectionRegistry<T>,
    connection_id: &str,
    mut connection: OwnedMutexGuard<Option<T>>,
    result: Result<Result<R, String>, tokio::time::error::Elapsed>,
    timeout_error: &str,
) -> Result<R, String> {
    match result {
        Ok(inner) => inner,
        Err(_) => {
            connection.take();
            drop(connection);
            registry.remove(connection_id).await;
            Err(timeout_error.into())
        }
    }
}

pub(crate) fn finalize_preview(
    columns: Vec<Column>,
    rows: Vec<Vec<Option<String>>>,
    truncated: bool,
    oversize_error: &str,
) -> Result<Preview, String> {
    let preview = Preview { columns, rows, truncated };
    bounded_json_size(&preview, 1024 * 1024).map_err(|_| oversize_error.to_string())?;
    Ok(preview)
}

pub(crate) fn target_params<'a>(
    target: &'a Option<(&'a str, &'a str)>,
) -> Vec<&'a (dyn tokio_postgres::types::ToSql + Sync)> {
    match target {
        Some((s, t)) => vec![s, t],
        None => vec![],
    }
}

pub(crate) async fn query_pg_primary_keys(
    client: &Client,
    target: Option<(&str, &str)>,
    err_msg: &str,
) -> Result<Vec<(String, String, String)>, String> {
    let params = target_params(&target);
    let sql = scoped_metadata_sql(
        "SELECT n.nspname,c.relname,a.attname FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class c ON c.oid=i.indrelid JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace JOIN LATERAL unnest(i.indkey) WITH ORDINALITY k(attnum,pos) ON true JOIN pg_catalog.pg_attribute a ON a.attrelid=c.oid AND a.attnum=k.attnum WHERE i.indisprimary AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'",
        "n.nspname",
        "c.relname",
        target.is_some(),
        " ORDER BY n.nspname,c.relname,k.pos",
    );
    let keys = client.query(&sql, &params).await.map_err(|_| err_msg.to_string())?;
    if keys.len() > 100000 {
        return Err("主键目录超过浏览上限".into());
    }
    Ok(keys.into_iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect())
}

pub(crate) async fn query_postgis_geometry_columns(
    client: &Client,
    target: Option<(&str, &str)>,
    require_extension: bool,
    ext_err: &str,
    geom_err: &str,
) -> Result<Vec<(String, String, String, i32, String)>, String> {
    let ext = client
        .query_opt("SELECT n.nspname FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace n ON n.oid=e.extnamespace WHERE e.extname='postgis'", &[])
        .await
        .map_err(|_| ext_err.to_string())?;
    let Some(row) = ext else {
        return if require_extension { Err(ext_err.into()) } else { Ok(vec![]) };
    };
    let namespace: String = row.get(0);
    let params = target_params(&target);
    let sql = super::postgis::geometry_columns_sql(&namespace, target.is_some())?;
    let rows = client.query(&sql, &params).await.map_err(|_| geom_err.to_string())?;
    if rows.len() > 100000 {
        return Err("目录过大，请使用权限限制需要浏览的表".into());
    }
    Ok(rows.into_iter().map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))).collect())
}

// 目录依据 PostgreSQL 元数据和 SELECT 权限，避免将普通表误判为可加载的空间图层。
async fn catalog_for_table(client: &Client, target: Option<(&str, &str)>) -> Result<Catalog, String> {
    let params = target_params(&target);
    let schemas = if target.is_none() {
        let rows = client
            .query("SELECT nspname FROM pg_catalog.pg_namespace WHERE nspname !~ '^pg_' AND nspname <> 'information_schema' AND has_schema_privilege(oid,'USAGE') ORDER BY nspname LIMIT 10001", &[])
            .await
            .map_err(|_| "读取 Schema 失败")?;
        if rows.len() > 10000 {
            return Err("Schema 数量超过浏览上限".into());
        }
        rows.into_iter().map(|r| r.get(0)).collect()
    } else {
        vec![]
    };
    let sql = scoped_metadata_sql(
        "SELECT n.nspname,c.relname,a.attname,pg_catalog.format_type(a.atttypid,a.atttypmod),NOT a.attnotnull,(a.attidentity <> '' OR a.attgenerated <> ''),a.atthasdef,t.typname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped LEFT JOIN pg_catalog.pg_type t ON t.oid=a.atttypid WHERE c.relkind IN ('r','p','v','m','f') AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' AND has_schema_privilege(n.oid,'USAGE') AND has_table_privilege(c.oid,'SELECT')",
        "n.nspname",
        "c.relname",
        target.is_some(),
        " ORDER BY n.nspname,c.relname,a.attnum",
    );
    let rows = client.query(&sql, &params).await.map_err(|_| "读取表目录失败")?;
    if rows.len() > 100000 {
        return Err("目录过大，请使用权限限制需要浏览的表".into());
    }
    let mut tables = BTreeMap::<(String, String), DatabaseTable>::new();
    for row in rows {
        let (schema, table): (String, String) = (row.get(0), row.get(1));
        let entry = tables.entry((schema.clone(), table.clone())).or_insert_with(|| DatabaseTable {
            schema, table, columns: vec![], key_columns: vec![], geometry_columns: vec![],
        });
        if let Some(name) = row.get::<_, Option<String>>(2) {
            if row.get::<_, Option<String>>(7).as_deref() == Some("geometry") {
                entry.geometry_columns.push(GeometryColumn { name: name.clone(), srid: 0, kind: "Geometry".into() });
            }
            entry.columns.push(Column {
                name, data_type: row.get(3), nullable: row.get(4), generated: row.get(5), has_default: row.get(6),
            });
        }
    }
    for (s, t, col) in query_pg_primary_keys(client, target, "读取主键失败").await? {
        if let Some(table) = tables.get_mut(&(s, t)) {
            table.key_columns.push(col);
        }
    }
    for (s, t, name, srid, kind) in query_postgis_geometry_columns(
        client, target, false, "读取 PostGIS 元数据失败", "读取 PostGIS 几何字段失败",
    )
    .await?
    {
        if let Some(col) = tables.get_mut(&(s, t)).and_then(|tb| tb.geometry_columns.iter_mut().find(|c| c.name == name)) {
            col.srid = srid;
            col.kind = kind;
        }
    }
    Ok(Catalog { schemas, tables: tables.into_values().collect() })
}

#[tauri::command]
pub async fn discover_database_tables(state: State<'_, Backend>, connection_id: String) -> Result<Catalog, String> {
    let mut connection = state.databases.acquire(&connection_id).await?;
    let result = {
        let client = connection.as_mut().ok_or("连接已失效")?;
        tokio::time::timeout(Duration::from_secs(15), catalog_for_table(client, None)).await
    };
    finish_timed(&state.databases, &connection_id, connection, result, "读取目录超时").await
}

fn preview_sql(table: &DatabaseTable, limit: i64) -> Result<String, String> {
    if ![10, 20].contains(&limit) {
        return Err("预览条数仅支持 10 或 20".into());
    }
    if table.columns.len() > MAX_COLUMNS {
        return Err("表字段超过 128 列，暂不支持预览".into());
    }
    let expressions = table.columns.iter().map(|column| {
        let quoted = ident(&column.name)?;
        if let Some(geometry) = table.geometry_columns.iter().find(|g| g.name == column.name) {
            let summary = format!("{} · SRID {}", geometry.kind, geometry.srid).replace('\'', "''");
            return Ok(format!("CASE WHEN {quoted} IS NULL THEN NULL ELSE '{summary}'::text END"));
        }
        // 数组、JSON 和自定义类型可能在小体积 TOAST 中压缩极大的值；不触发其输出函数。
        if !safe_scalar(&column.data_type) {
            return Ok(format!("CASE WHEN {quoted} IS NULL THEN NULL ELSE '[复杂字段，未读取]'::text END"));
        }
        let size = if matches!(column.data_type.as_str(), "text" | "bytea" | "character varying" | "character")
            || column.data_type.starts_with("character varying(")
            || column.data_type.starts_with("character(")
        {
            format!("octet_length({quoted})")
        } else {
            format!("pg_column_size({quoted})")
        };
        Ok(format!("CASE WHEN {quoted} IS NULL THEN NULL WHEN {size}>4096 THEN '[大字段，未读取]'::text ELSE left({quoted}::text,{CELL_CHARS}) END"))
    }).collect::<Result<Vec<String>, String>>()?;
    let columns = if expressions.is_empty() { "NULL::text".into() } else { expressions.join(",") };
    Ok(format!("SELECT {columns} FROM {}.{} LIMIT $1", ident(&table.schema)?, ident(&table.table)?))
}

fn safe_scalar(kind: &str) -> bool {
    matches!(
        kind,
        "text" | "bytea" | "boolean" | "smallint" | "integer" | "bigint" | "real" | "double precision"
            | "money" | "uuid" | "date" | "inet" | "cidr" | "macaddr" | "macaddr8" | "character"
            | "character varying" | "numeric" | "bit" | "bit varying"
            | "timestamp without time zone" | "timestamp with time zone"
            | "time without time zone" | "time with time zone" | "interval"
    ) || [
        "numeric(", "character(", "character varying(", "bit(", "bit varying(",
        "timestamp(", "time(", "interval(", "interval ",
    ]
    .iter()
    .any(|prefix| kind.starts_with(prefix))
}

#[tauri::command]
pub async fn preview_database_table(
    state: State<'_, Backend>,
    connection_id: String,
    schema: String,
    table: String,
    limit: i64,
) -> Result<Preview, String> {
    if ![10, 20].contains(&limit) {
        return Err("预览条数仅支持 10 或 20".into());
    }
    let mut connection = state.databases.acquire(&connection_id).await?;
    let result = {
        let client = connection.as_mut().ok_or("连接已失效")?;
        tokio::time::timeout(Duration::from_secs(15), async {
            let selected = catalog_for_table(client, Some((&schema, &table)))
                .await?
                .tables
                .into_iter()
                .find(|t| t.schema == schema && t.table == table)
                .ok_or("表不存在或没有 SELECT 权限")?;
            let sql = preview_sql(&selected, limit)?;
            let take = limit + 1;
            let result = client.query(&sql, &[&take]).await.map_err(|_| "读取表预览失败，请检查权限或字段类型")?;
            let truncated = result.len() > limit as usize;
            let rows = result
                .into_iter()
                .take(limit as usize)
                .map(|row| {
                    (0..selected.columns.len())
                        .map(|i| row.try_get::<_, Option<String>>(i).map_err(|_| "预览字段转换失败".to_string()))
                        .collect::<Result<Vec<_>, _>>()
                })
                .collect::<Result<Vec<_>, _>>()?;
            finalize_preview(selected.columns, rows, truncated, "预览结果超过 1 MiB，请选择更少的预览行")
        })
        .await
    };
    finish_timed(&state.databases, &connection_id, connection, result, "表预览超时").await
}

#[cfg(test)]
mod tests {
    use super::*;
    fn table() -> DatabaseTable {
        DatabaseTable {
            schema: "public\";DROP TABLE x;--".into(),
            table: "a'b".into(),
            columns: vec![Column {
                name: "value\"".into(),
                data_type: "numeric".into(),
                nullable: true,
                generated: false,
                has_default: false,
            }],
            key_columns: vec![],
            geometry_columns: vec![],
        }
    }
    #[test]
    fn preview_quotes_identifiers_and_keeps_values_as_text() {
        let sql = preview_sql(&table(), 20).unwrap();
        assert!(sql.contains("\"public\"\";DROP TABLE x;--\".\"a'b\""));
        assert!(sql.contains("\"value\"\"\"::text"));
        assert!(sql.ends_with("LIMIT $1"));
    }
    #[test]
    fn preview_limits_rows_columns_and_large_cells() {
        assert!(preview_sql(&table(), 100).is_err());
        let mut t = table();
        t.columns = vec![t.columns[0].clone(); 129];
        assert!(preview_sql(&t, 10).is_err());
        assert!(preview_sql(&table(), 10)
            .unwrap()
            .contains("pg_column_size"));
    }
    #[test]
    fn geometry_preview_never_serializes_geometry() {
        let mut t = table();
        t.geometry_columns.push(GeometryColumn {
            name: t.columns[0].name.clone(),
            srid: 4326,
            kind: "MultiPolygon".into(),
        });
        let sql = preview_sql(&t, 20).unwrap();
        assert!(sql.contains("MultiPolygon · SRID 4326"));
        assert!(!sql.contains("::text,1024"));
    }
    #[test]
    fn compressed_complex_fields_do_not_trigger_unbounded_output_functions() {
        let mut t = table();
        for kind in ["jsonb", "integer[]", "custom_type", "geometry"] {
            t.columns[0].data_type = kind.into();
            let sql = preview_sql(&t, 20).unwrap();
            assert!(sql.contains("复杂字段，未读取"));
            assert!(!sql.contains("left("));
        }
    }
    #[test]
    fn sources_reject_password_unknown_fields_duplicates_and_invalid_settings() {
        let json = r#"{"id":"1","name":"source","host":"localhost","port":5432,"database":"gis","user":"reader","sslMode":"require"}"#;
        let source: DatabaseSource = serde_json::from_str(json).unwrap();
        assert!(validate_sources(&[source.clone()]).is_ok());
        assert!(validate_sources(&[source.clone(), source.clone()]).is_err());
        assert!(serde_json::from_str::<DatabaseSource>(
            &json.replace("\"id\":", "\"password\":\"secret\",\"id\":")
        )
        .is_err());
        let mut invalid = source;
        invalid.port = 0;
        assert!(validate_sources(&[invalid]).is_err());
    }
}

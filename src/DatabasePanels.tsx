import { t, useLocale } from "./i18n";
import { FolderOpen } from "lucide-react";
import type { DbLayer } from "./bridge";

export function LoadPanel({
  engine = "postgis",
  layer,
  column,
  srid,
  limit,
  viewport,
  busy,
  onColumn,
  onSrid,
  onLimit,
  onViewport,
  onLoad,
  onClose,
}: {
  engine?: "postgis" | "mysql";
  layer: DbLayer;
  column: string;
  srid: number;
  limit: number;
  viewport: boolean;
  busy: boolean;
  onColumn: (value: string) => void;
  onSrid: (value: number) => void;
  onLimit: (value: number) => void;
  onViewport: (value: boolean) => void;
  onLoad: () => void;
  onClose: () => void;
}) {
  useLocale();
  const valid =
    Number.isInteger(limit) &&
    limit >= 1 &&
    limit <= 100000 &&
    (layer.geometryKind === "geometry" ||
      (Boolean(column || layer.geometryColumn) &&
        Number.isInteger(srid) &&
        srid > 0));
  return (
    <>
      <div className="data-load-dialog">
        <div className="form-grid">
          <label>
            {t("数据表")}
            <span>
              {layer.schema}.{layer.table}
            </span>
          </label>
          {layer.geometryKind === "wkt" && (
            <>
              <label>
                {t("WKT 文本列")}
                <select
                  aria-label={t("WKT 文本列")}
                  disabled={busy}
                  value={column || layer.geometryColumn}
                  onChange={(event) => onColumn(event.target.value)}
                >
                  <option value="">{t("选择列")}</option>
                  {layer.columns
                    .filter(
                      (item) =>
                        item.type.includes("text") ||
                        item.type.includes("character") ||
                        item.type.includes("varchar") ||
                        item.type.startsWith("char("),
                    )
                    .map((item) => (
                      <option key={item.name}>{item.name}</option>
                    ))}
                </select>
              </label>
              <label>
                {t("来源 SRID")}
                <select
                  aria-label={t("来源 SRID")}
                  disabled={busy}
                  value={srid}
                  onChange={(event) => onSrid(Number(event.target.value))}
                >
                  <option value={4326}>EPSG:4326 · WGS84</option>
                  {engine !== "mysql" && (
                    <option value={4490}>EPSG:4490 · CGCS2000</option>
                  )}
                  {engine !== "mysql" && (
                    <option value={3857}>EPSG:3857 · Web Mercator</option>
                  )}
                </select>
              </label>
            </>
          )}
          {layer.geometryKind === "geometry" && (
            <label className="checkbox-label">
              <input
                type="checkbox"
                checked={viewport}
                disabled={busy}
                onChange={(event) => onViewport(event.target.checked)}
              />
              {t("仅当前地图范围")}
            </label>
          )}
          <label>
            {t("最多读取记录")}
            <input
              aria-label={t("最多读取记录")}
              type="number"
              min={1}
              max={100000}
              value={limit}
              disabled={busy}
              onChange={(event) => onLimit(Number(event.target.value))}
            />
          </label>
        </div>
        <aside className="dialog-summary data-load-summary">
          <header>{t("加载摘要")}</header>
          <dl>
            <dt>{t("几何来源")}</dt>
            <dd>
              {layer.geometryKind === "geometry"
                ? layer.geometryColumn
                : column || t("待选择")}
            </dd>
            <dt>{t("来源坐标")}</dt>
            <dd>
              EPSG:
              {layer.geometryKind === "geometry" ? layer.srid || 4326 : srid}
            </dd>
            <dt>{t("读取范围")}</dt>
            <dd>
              {viewport && layer.geometryKind === "geometry"
                ? t("当前地图范围")
                : t("数据表")}
            </dd>
            <dt>{t("主键")}</dt>
            <dd>{layer.keyColumns.join(", ") || t("无主键 · 只读")}</dd>
            <dt>{t("读取上限")}</dt>
            <dd>{limit.toLocaleString()}</dd>
          </dl>
          <p className="form-note">{t("读取受上限限制，未必载入全表。")}</p>
        </aside>
      </div>
      <div className="modal-actions">
        <button disabled={busy} onClick={onClose}>
          {t("取消")}
        </button>
        <button disabled={busy || !valid} onClick={onLoad}>
          <FolderOpen />
          {busy ? t("加载中") : t("载入")}
        </button>
      </div>
    </>
  );
}

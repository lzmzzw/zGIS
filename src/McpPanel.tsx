import { t, useLocale } from "./i18n";
import { useEffect, useState } from "react";
import { ChevronRight } from "lucide-react";
import {
  api,
  type McpBridgeHealthResult,
  type McpClientConfigStatus,
  type McpClientId,
  type McpClientStatusKind,
  type McpMode,
  type McpStatus,
} from "./bridge";
import McpToolCatalog from "./McpToolCatalog";

const STATUS_LABELS: Record<McpClientStatusKind, string> = {
  notDetected: "未检测到",
  notConfigured: "未配置",
  configured: "已配置",
  legacy: "可升级旧版",
  conflict: "存在冲突",
  error: "配置异常",
};

function configureButtonLabel(status: McpClientStatusKind): string {
  if (status === "legacy") return "升级迁移";
  if (status === "configured") return "重新配置";
  return "一键配置";
}

export default function McpPanel() {
  useLocale();
  const [status, setStatus] = useState<McpStatus>({
    enabled: false,
    mode: "adaptive",
  });
  const [clients, setClients] = useState<McpClientConfigStatus[]>([]);
  const [health, setHealth] = useState<McpBridgeHealthResult | null>(null);
  const [notice, setNotice] = useState("");
  const [showToken, setShowToken] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  async function refresh() {
    const [current, list] = await Promise.all([
      api.mcpStatus(),
      api.mcpOnboardingStatus().catch(() => [] as McpClientConfigStatus[]),
    ]);
    setStatus(current);
    setClients(list);
  }

  useEffect(() => {
    void refresh().catch((e) => setError(String(e)));
  }, []);

  async function action(work: () => Promise<unknown>) {
    setBusy(true);
    setError("");
    try {
      await work();
      await refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  const mode: McpMode = status.mode ?? "adaptive";

  return (
    <div className="mcp-panel">
      <div className="mcp-service-row">
        <strong className={status.enabled ? "mcp-running" : undefined}>
          {status.enabled ? t("运行中") : t("已停止")}
        </strong>
        <div className="mcp-service-actions">
          <button
            title={
              status.enabled ? t("停止本次运行的 MCP 服务") : t("启用 MCP 服务")
            }
            disabled={busy}
            onClick={() =>
              void action(async () => {
                setStatus(await api.mcpEnable(!status.enabled));
                setShowToken(false);
                setHealth(null);
              })
            }
          >
            {status.enabled ? t("停止 MCP") : t("启用 MCP")}
          </button>
          <button
            className="quiet"
            disabled={busy || !status.enabled}
            onClick={() =>
              void action(async () => {
                setNotice("");
                setHealth(await api.mcpTestBridge());
              })
            }
          >
            {t("测试桥接连接")}
          </button>
          <button
            className="quiet"
            disabled={busy}
            onClick={() => void action(refresh)}
          >
            {t("刷新状态")}
          </button>
        </div>
      </div>

      <dl className="summary-list mcp-address">
        <dt>{t("地址")}</dt>
        <dd>{status.endpoint ?? "—"}</dd>
        <dt>{t("桥接程序")}</dt>
        <dd>{status.bridgePath ?? "—"}</dd>
        <dt>{t("工具模式")}</dt>
        <dd>
          <div className="mcp-mode-switch" role="radiogroup" aria-label={t("工具模式")}>
            <label className="mcp-mode-option">
              <input
                type="radio"
                name="mcp-mode"
                checked={mode === "adaptive"}
                disabled={busy}
                onChange={() =>
                  void action(async () => {
                    setStatus(await api.mcpSetMode("adaptive"));
                  })
                }
              />
              <span>{t("精简自适应（默认，8 核心工具 + 中文检索）")}</span>
            </label>
            <label className="mcp-mode-option">
              <input
                type="radio"
                name="mcp-mode"
                checked={mode === "full"}
                disabled={busy}
                onChange={() =>
                  void action(async () => {
                    setStatus(await api.mcpSetMode("full"));
                  })
                }
              />
              <span>{t("完整兼容（全量 33 工具）")}</span>
            </label>
          </div>
        </dd>
      </dl>

      {health && (
        <div
          className={health.ok ? "mcp-health-ok" : "mcp-health-fail"}
          role={health.ok ? "status" : "alert"}
        >
          <strong>
            {health.ok ? t("桥接握手正常") : t("桥接握手失败")}
          </strong>
          <span>
            {health.ok
              ? t(
                  "耗时 {0} ms · 工具 {1} 个 · 版本 {2}",
                  health.latencyMs,
                  health.toolCount ?? 0,
                  health.workspaceRevision ?? 0,
                )
              : t(health.detail)}
          </span>
        </div>
      )}

      {notice && (
        <p className="mcp-notice" role="status">
          {t(notice)}
        </p>
      )}

      {status.startupError && (
        <p className="warning" role="alert">
          {t(status.startupError)}
        </p>
      )}

      <section className="mcp-clients-section" aria-label={t("一键配置 AI 客户端")}>
        <div className="mcp-clients-header">
          <strong>{t("一键配置 AI 客户端")}</strong>
          <span>{t("写入独立 stdio 桥接，不写死端口与令牌，修改前自动留 .bak 备份")}</span>
        </div>
        <div className="mcp-client-list">
          {clients.map((client) => (
            <div key={client.id} className="mcp-client-card">
              <div className="mcp-client-main">
                <div className="mcp-client-title">
                  <strong>{client.name}</strong>
                  <span className={`mcp-client-badge mcp-badge-${client.status}`}>
                    {t(STATUS_LABELS[client.status])}
                  </span>
                  {client.pluginManaged && (
                    <span className="mcp-client-badge mcp-badge-plugin">
                      {t("插件已托管")}
                    </span>
                  )}
                </div>
                {client.configPath && (
                  <code className="mcp-client-path">{client.configPath}</code>
                )}
                <p className="mcp-client-detail">{t(client.detail)}</p>
                {client.restartHint && (
                  <p className="mcp-client-hint">{t(client.restartHint)}</p>
                )}
              </div>
              <div className="mcp-client-actions">
                <button
                  disabled={busy || !client.canConfigure}
                  onClick={() =>
                    void action(async () => {
                      const res = await api.mcpConfigureClient(
                        client.id as McpClientId,
                      );
                      setNotice(
                        res.backupPath
                          ? t("{0}（已备份原配置）", res.message)
                          : res.message,
                      );
                    })
                  }
                >
                  {t(configureButtonLabel(client.status))}
                </button>
              </div>
            </div>
          ))}
        </div>
      </section>

      {status.enabled && (
        <details className="settings-disclosure">
          <summary>
            <ChevronRight />
            {t("高级与旧版 HTTP 连接配置")}
          </summary>
          <div className="settings-disclosure-content">
            <div className="mcp-token-row">
              <label>
                {t("访问令牌")}
                <input
                  aria-label={t("MCP 访问令牌")}
                  readOnly
                  type={showToken ? "text" : "password"}
                  value={status.token ?? ""}
                />
              </label>
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  checked={showToken}
                  onChange={(e) => setShowToken(e.target.checked)}
                />
                {t("显示固定令牌")}
              </label>
            </div>
            <pre>{`[mcp_servers.zgis]\ncommand = ${JSON.stringify(status.bridgePath ?? "zgis-mcp")}\nargs = []`}</pre>
            <dl className="summary-list">
              <dt>{t("文件访问")}</dt>
              <dd>{t("Agent 负责授权")}</dd>
            </dl>
          </div>
        </details>
      )}

      <McpToolCatalog />
      {error && (
        <p className="warning" role="alert">
          {t(error)}
        </p>
      )}
    </div>
  );
}

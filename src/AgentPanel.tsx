import { t, useLocale } from "./i18n";
import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  AlertTriangle,
  ChevronDown,
  ChevronUp,
  Layers,
  MousePointerClick,
  Send,
  Trash2,
  Undo2,
  X,
} from "lucide-react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import "./agent.css";
import {
  formatAgentContextPrompt,
  type AgentContextSnapshot,
  type AiTimelineEntry,
} from "./mcpUiBridge";

export type AgentCli = "codex" | "claudeCode" | "antigravity";
const CLI_LABELS: Record<AgentCli, string> = {
  codex: "Codex CLI",
  claudeCode: "Claude Code CLI",
  antigravity: "Antigravity CLI",
};
type Info = { sessionId: string; cli: AgentCli; running: boolean };

export interface AgentPanelProps {
  onClose: () => void;
  contextSnapshot?: AgentContextSnapshot;
  aiTimeline?: AiTimelineEntry[];
  pendingL3Count?: number;
  onUndoAiEntry?: (entryId: string) => void;
  onClearAiTimeline?: () => void;
}

function formatTime(timestampMs: number): string {
  const date = new Date(timestampMs);
  return [date.getHours(), date.getMinutes(), date.getSeconds()]
    .map((part) => String(part).padStart(2, "0"))
    .join(":");
}

export default function AgentPanel({
  onClose,
  contextSnapshot,
  aiTimeline = [],
  pendingL3Count = 0,
  onUndoAiEntry,
  onClearAiTimeline,
}: AgentPanelProps) {
  useLocale();
  const host = useRef<HTMLDivElement>(null);
  const terminal = useRef<Terminal | null>(null);
  const session = useRef<string | null>(null);
  const [info, setInfo] = useState<Info | null>(null);
  const [busy, setBusy] = useState(true);
  const running = info?.running === true;
  const [error, setError] = useState("");
  const [timelineOpen, setTimelineOpen] = useState(false);
  const attach = useRef<(info: Info) => Promise<void>>(async () => {});

  useEffect(() => {
    let disposed = false;
    const term = new Terminal({
      cursorBlink: true,
      scrollback: 5000,
    });
    const syncTheme = () => {
      const styles = getComputedStyle(host.current!);
      term.options.fontSize = parseFloat(
        styles.getPropertyValue("--font-size-sm"),
      );
      term.options.fontFamily = styles.getPropertyValue("--font-mono").trim();
      term.options.theme = {
        background: styles.getPropertyValue("--panel").trim(),
        foreground: styles.getPropertyValue("--text").trim(),
        cursor: styles.getPropertyValue("--accent").trim(),
        selectionBackground: styles.getPropertyValue("--selected").trim(),
      };
    };
    syncTheme();
    const themeObserver = new MutationObserver(syncTheme);
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host.current!);
    terminal.current = term;
    const resize = () => {
      if (disposed || !host.current?.offsetWidth) return;
      fit.fit();
      if (session.current)
        void invoke("agent_resize", {
          sessionId: session.current,
          cols: term.cols,
          rows: term.rows,
        }).catch(() => {});
    };
    const observer = new ResizeObserver(resize);
    observer.observe(host.current!);
    const input = term.onData((data) => {
      if (session.current)
        void invoke("agent_write", { sessionId: session.current, data }).catch(
          (e) => setError(String(e)),
        );
    });
    // Subscribe before attaching/launching so the first CLI output is never lost.
    const waiting: { sessionId: string; data: string; sequence: number }[] = [];
    let replaying = true;
    let lastSequence = 0;
    const subscriptions = Promise.all([
      listen<{ sessionId: string; data: string; sequence: number }>(
        "zgis-agent-output",
        (e) => {
          if (disposed) return;
          if (replaying) waiting.push(e.payload);
          else if (
            e.payload.sessionId === session.current &&
            e.payload.sequence > lastSequence
          ) {
            term.write(e.payload.data);
            lastSequence = e.payload.sequence;
          }
        },
      ),
      listen<Info>("zgis-agent-exit", ({ payload }) => {
        if (!disposed && payload.sessionId === session.current)
          setInfo(payload);
      }),
    ]);
    attach.current = async (info) => {
      await subscriptions;
      if (disposed) return;
      replaying = true;
      session.current = info.sessionId;
      term.reset();
      const history = await invoke<{ data: string; sequence: number }>(
        "agent_read",
        { sessionId: info.sessionId },
      );
      if (disposed) return;
      term.write(history.data);
      lastSequence = history.sequence;
      for (const output of waiting)
        if (
          output.sessionId === info.sessionId &&
          output.sequence > lastSequence
        ) {
          term.write(output.data);
          lastSequence = output.sequence;
        }
      waiting.length = 0;
      replaying = false;
      const current = await invoke<Info | null>("agent_current");
      if (disposed) return;
      setInfo(current?.sessionId === info.sessionId ? current : null);
      resize();
      if (current?.sessionId === info.sessionId && current.running && host.current?.offsetWidth)
        term.focus();
    };
    void subscriptions
      .then(async () => {
        const info = await invoke<Info | null>("agent_current");
        if (info) await attach.current(info);
        else replaying = false;
      })
      .catch((e) => {
        if (!disposed) setError(String(e));
      })
      .finally(() => {
        if (!disposed) setBusy(false);
      });
    return () => {
      disposed = true;
      themeObserver.disconnect();
      observer.disconnect();
      input.dispose();
      void subscriptions.then((handles) => handles.forEach((stop) => stop()));
      terminal.current = null;
      term.dispose();
    };
  }, []);

  const open = async (cli: AgentCli) => {
    setBusy(true);
    setError("");
    try {
      await attach.current(await invoke<Info>("agent_open", { cli }));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };
  const stop = async () => {
    if (!session.current) return;
    setBusy(true);
    setError("");
    try {
      await invoke("agent_close", { sessionId: session.current });
      session.current = null;
      setInfo(null);
      terminal.current?.writeln(t("\r\n会话已停止。"));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const injectContext = async (mode: "full" | "selection" | "layers") => {
    if (!session.current || !running || !contextSnapshot) return;
    const text = formatAgentContextPrompt(contextSnapshot, mode);
    setError("");
    try {
      await invoke("agent_write", {
        sessionId: session.current,
        data: text,
      });
      terminal.current?.focus();
    } catch (e) {
      setError(String(e));
    }
  };

  const activeLayer = contextSnapshot?.activeLayer;
  const selectedCount = contextSnapshot?.selectedFeatureIds.length ?? 0;
  const layerCount = contextSnapshot?.layers.length ?? 0;

  return (
    <section className="gis-agent-panel" aria-label={t("空间分析助手")}>
      <header className="processing-heading">
        <div>
          <strong>{info ? CLI_LABELS[info.cli] : "Agent"}</strong>
          <span role="status">{busy ? t("请稍候…") : running ? t("运行中") : t("未连接")}</span>
        </div>
        <button
          className="icon-button"
          aria-label={t("隐藏助手侧栏")}
          onClick={onClose}
          title={t("隐藏侧栏，保留会话")}
        >
          <X size={16} />
        </button>
      </header>
      <div className="gis-agent-toolbar">
        {running ? (
          <button disabled={busy} onClick={() => void stop()}>
            {t("停止会话")}
          </button>
        ) : (
          <div className="gis-agent-choices" role="group" aria-label={t("选择要启动的命令行助手")}>
            {(["codex", "claudeCode", "antigravity"] as const).map((cli) => (
              <button key={cli} className="gis-agent-launch" disabled={busy} onClick={() => void open(cli)}>
                {CLI_LABELS[cli]}
              </button>
            ))}
          </div>
        )}
      </div>
      {running && contextSnapshot && (
        <div className="gis-agent-context-bar" aria-label={t("工作区上下文注入")}>
          <div className="gis-agent-context-badges">
            <span
              className="gis-agent-badge"
              title={activeLayer ? `${activeLayer.name} (${activeLayer.id})` : t("无活动图层")}
            >
              {activeLayer
                ? `${activeLayer.name} · ${activeLayer.featureCount}`
                : t("无活动图层")}
            </span>
            {selectedCount > 0 && (
              <span className="gis-agent-badge gis-agent-badge-accent">
                {t("已选 {0}", selectedCount)}
              </span>
            )}
            {pendingL3Count > 0 && (
              <span className="gis-agent-badge gis-agent-badge-warning">
                <AlertTriangle size={12} />
                {t("有 {0} 项写入待确认", pendingL3Count)}
              </span>
            )}
          </div>
          <div className="gis-agent-context-actions">
            <button
              type="button"
              className="gis-agent-inject-btn"
              disabled={busy}
              onClick={() => void injectContext("full")}
            >
              <Send size={12} />
              {t("注入上下文")}
            </button>
            <button
              type="button"
              className="gis-agent-inject-btn"
              disabled={busy || selectedCount === 0}
              onClick={() => void injectContext("selection")}
            >
              <MousePointerClick size={12} />
              {t("注入选中")}
            </button>
            <button
              type="button"
              className="gis-agent-inject-btn"
              disabled={busy || layerCount === 0}
              onClick={() => void injectContext("layers")}
            >
              <Layers size={12} />
              {t("注入图层表")}
            </button>
          </div>
        </div>
      )}
      {!running && <p className="gis-agent-hint">
        {t("请先在本机安装并登录所选 CLI。分析结果可作为独立图层添加到地图。")}
      </p>}
      {error && (
        <p role="alert" className="gis-agent-error">
          {t(error)}
        </p>
      )}
      <div className="gis-agent-terminal" ref={host} />
      <section className="gis-ai-timeline" aria-label={t("AI 操作记录")}>
        <div className="gis-ai-timeline-header">
          <button
            type="button"
            className="quiet gis-ai-timeline-toggle"
            aria-expanded={timelineOpen}
            onClick={() => setTimelineOpen((open) => !open)}
          >
            {timelineOpen ? <ChevronDown size={14} /> : <ChevronUp size={14} />}
            <span>{t("AI 操作记录")}</span>
            <span className="gis-ai-timeline-count">{aiTimeline.length}</span>
          </button>
          {aiTimeline.length > 0 && onClearAiTimeline && (
            <button
              type="button"
              className="quiet gis-ai-timeline-clear"
              onClick={onClearAiTimeline}
              title={t("清空操作记录")}
            >
              <Trash2 size={12} />
              {t("清空")}
            </button>
          )}
        </div>
        {timelineOpen && (
          <div className="gis-ai-timeline-body">
            {aiTimeline.length === 0 ? (
              <p className="gis-ai-timeline-empty">{t("暂无 AI 界面操作记录")}</p>
            ) : (
              <ul className="gis-ai-timeline-list">
                {aiTimeline.map((entry) => (
                  <li
                    key={entry.id}
                    className={`gis-ai-timeline-item ${entry.undone ? "undone" : ""}`}
                  >
                    <span
                      className={`gis-ai-level gis-ai-level-${entry.level.toLowerCase()}`}
                    >
                      {entry.level}
                    </span>
                    <span className="gis-ai-summary" title={entry.summary}>
                      {entry.summary}
                    </span>
                    <time className="gis-ai-time">{formatTime(entry.timestampMs)}</time>
                    {entry.undoable && onUndoAiEntry && (
                      <button
                        type="button"
                        className="gis-ai-undo-btn"
                        disabled={entry.undone}
                        onClick={() => onUndoAiEntry(entry.id)}
                      >
                        <Undo2 size={12} />
                        {entry.undone ? t("已撤销") : t("撤销")}
                      </button>
                    )}
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </section>
    </section>
  );
}

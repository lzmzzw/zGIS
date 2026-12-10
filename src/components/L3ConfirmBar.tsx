import { useEffect, useState } from "react";
import { AlertTriangle, Check, X } from "lucide-react";
import { t, useLocale } from "../i18n";
import { formatByteSize, type PendingL3Action } from "../mcpUiBridge";

export interface L3ConfirmBarProps {
  actions: PendingL3Action[];
  onDecide: (requestId: string, approve: boolean) => Promise<void> | void;
}

export default function L3ConfirmBar({ actions, onDecide }: L3ConfirmBarProps) {
  useLocale();
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [busyId, setBusyId] = useState<string | null>(null);

  const action = actions[0];

  useEffect(() => {
    if (!action) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 1000);
    return () => window.clearInterval(timer);
  }, [action?.requestId]);

  useEffect(() => {
    if (busyId && !actions.some((item) => item.requestId === busyId)) {
      setBusyId(null);
    }
  }, [actions, busyId]);

  if (!action) return null;

  const remainingSeconds = Math.max(
    0,
    Math.ceil((action.expiresAtMs - nowMs) / 1000),
  );
  const isBusy = busyId === action.requestId;

  const handleDecision = async (approve: boolean) => {
    if (isBusy) return;
    setBusyId(action.requestId);
    try {
      await onDecide(action.requestId, approve);
    } finally {
      setBusyId((current) => (current === action.requestId ? null : current));
    }
  };

  return (
    <section
      className="l3-confirm-bar"
      role="region"
      aria-label={t("待确认的磁盘写入操作")}
      aria-live="polite"
    >
      <div className="l3-confirm-main">
        <span className="l3-confirm-icon" aria-hidden="true">
          <AlertTriangle size={16} />
        </span>
        {actions.length > 1 && (
          <span className="l3-confirm-queue" title={t("待处理写入队列")}>
            1 / {actions.length}
          </span>
        )}
        <strong className="l3-confirm-title">{action.title}</strong>
        <code className="l3-confirm-path" title={action.targetPath}>
          {action.targetPath}
        </code>
        <span className="l3-confirm-meta">
          {action.format.toUpperCase()} · {t("{0} 个文件", action.fileCount)} ·{" "}
          {formatByteSize(action.estimatedBytes)}
        </span>
        {action.overwriteWarning && (
          <span className="l3-confirm-overwrite">{t("将覆盖已有文件")}</span>
        )}
        {action.summary && (
          <span className="l3-confirm-summary" title={action.summary}>
            {action.summary}
          </span>
        )}
      </div>
      <div className="l3-confirm-actions">
        <span className="l3-confirm-countdown">
          {t("剩余 {0} 秒", remainingSeconds)}
        </span>
        <button
          type="button"
          className="l3-confirm-approve"
          disabled={isBusy}
          onClick={() => void handleDecision(true)}
        >
          <Check size={14} />
          {isBusy ? t("处理中…") : t("允许此次写入")}
        </button>
        <button
          type="button"
          className="l3-confirm-reject"
          disabled={isBusy}
          onClick={() => void handleDecision(false)}
        >
          <X size={14} />
          {t("拒绝")}
        </button>
      </div>
    </section>
  );
}

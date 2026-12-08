import { Component, type ErrorInfo, type ReactNode } from "react";
import { t } from "./i18n";

interface Props {
  children: ReactNode;
}
interface State {
  error: Error | null;
}

export default class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(_error: Error, _info: ErrorInfo) {
    // Kept silent in production; user can inspect the message or reload.
  }

  render() {
    if (this.state.error) {
      return (
        <div
          role="alert"
          style={{
            padding: "24px",
            maxWidth: "560px",
            margin: "48px auto",
            fontFamily: "system-ui, sans-serif",
          }}
        >
          <h2 style={{ marginTop: 0 }}>{t("界面发生意外错误")}</h2>
          <p style={{ opacity: 0.85 }}>
            {t("可刷新页面恢复界面；未保存的恢复副本仍保存在本地。")}
          </p>
          <pre
            style={{
              padding: "12px",
              overflow: "auto",
              borderRadius: "6px",
              background: "rgba(128,128,128,0.12)",
              fontSize: "12px",
            }}
          >
            {this.state.error.message}
          </pre>
          <button
            type="button"
            onClick={() => window.location.reload()}
            style={{ padding: "8px 16px", cursor: "pointer" }}
          >
            {t("重新加载")}
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}

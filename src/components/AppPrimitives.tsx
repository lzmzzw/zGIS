import {
  createContext,
  useContext,
  useEffect,
  useRef,
  type ReactNode,
} from "react";
import {
  Hand,
  MapPin,
  MousePointer2,
  Move,
  Pencil,
  Pentagon,
  Route,
  Spline,
  X,
} from "lucide-react";
import { normalizeWorkingFeature } from "../domain/core";
import type { GeoFeature } from "../domain/types";
import { t, useLocale } from "../i18n";
import type { Tool } from "../MapView";

export const EDIT_TOOLS: { value: Tool; label: string; icon: typeof Pencil }[] = [
  { value: "pan", label: "手形", icon: Hand },
  { value: "select", label: "选择", icon: MousePointer2 },
  { value: "modify", label: "编辑顶点", icon: Spline },
  { value: "move", label: "移动要素", icon: Move },
  { value: "Point", label: "新增点", icon: MapPin },
  { value: "LineString", label: "新增线", icon: Route },
  { value: "Polygon", label: "新增面", icon: Pentagon },
];

export const stringify = (value: unknown) =>
  typeof value === "object" && value !== null
    ? JSON.stringify(value)
    : String(value ?? "");

export const errorText = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

/** 直接在内存中校验并规范化已解析的 GeoJSON 要素数组，避免 JSON 文本往返。 */
export function normalizeGeoFeatures(rawFeatures: unknown): GeoFeature[] {
  if (!Array.isArray(rawFeatures)) throw new Error("无效或不支持的 GeoJSON");
  return rawFeatures.map((raw) => {
    if (!raw || typeof raw !== "object" || Array.isArray(raw))
      throw new Error("无效或不支持的 GeoJSON");
    const record = raw as {
      geometry?: GeoFeature["geometry"];
      properties?: Record<string, unknown> | null;
      id?: unknown;
    };
    if (
      record.geometry !== undefined &&
      record.geometry !== null &&
      (typeof record.geometry !== "object" || Array.isArray(record.geometry))
    )
      throw new Error("无效或不支持的 GeoJSON");
    return normalizeWorkingFeature({
      id: "",
      geometry: record.geometry ?? null,
      properties: (record.properties ?? {}) as Record<string, unknown>,
      sourceFeatureId: ("id" in record ? record.id : undefined) as
        | string
        | number
        | undefined,
    });
  });
}

export const nativeTextTarget = (target: Element) =>
  Boolean(
    target.closest(
      'textarea, input:not([type="checkbox"]):not([type="radio"]):not([type="range"]):not([type="color"]):not([type="file"]):not([type="button"]):not([type="submit"]), [contenteditable="true"], .xterm',
    ),
  );

export const ErrorContext = createContext("");

export function IconButton({
  label,
  children,
  onClick,
  disabled,
  active,
  className = "",
  type,
}: {
  label: string;
  children: ReactNode;
  onClick: () => void;
  disabled?: boolean;
  active?: boolean;
  className?: string;
  type?: "button" | "submit" | "reset";
}) {
  useLocale();
  return (
    <button
      type={type}
      className={`icon-button ${active ? "active" : ""} ${className}`}
      title={t(label)}
      aria-label={t(label)}
      aria-pressed={active}
      onClick={onClick}
      disabled={disabled}
    >
      {children}
    </button>
  );
}

export function Modal({
  title,
  children,
  onClose,
  showError = true,
  className = "",
  headerClassName,
  headerExtra,
  closeLabel = "关闭",
  busy = false,
  returnFocus,
  autoFocusInput = false,
  trapFocus = false,
}: {
  title: string;
  children: ReactNode;
  onClose: () => void;
  showError?: boolean;
  className?: string;
  headerClassName?: string;
  headerExtra?: ReactNode;
  closeLabel?: string;
  busy?: boolean;
  returnFocus?: HTMLElement | null;
  autoFocusInput?: boolean;
  trapFocus?: boolean;
}) {
  useLocale();
  const error = useContext(ErrorContext);
  const ref = useRef<HTMLDialogElement>(null);
  const initialFocusPending = useRef(autoFocusInput);
  useEffect(() => {
    initialFocusPending.current = autoFocusInput;
    const previous =
      returnFocus !== undefined
        ? returnFocus
        : (document.activeElement as HTMLElement | null);
    const returnTarget =
      returnFocus !== undefined
        ? returnFocus
        : (previous?.closest(".header-menu")?.querySelector("summary") ?? previous);
    const dialog = ref.current;
    dialog?.showModal();
    return () => {
      dialog?.close();
      if (returnTarget?.isConnected) returnTarget.focus();
    };
  }, [returnFocus, autoFocusInput]);
  useEffect(() => {
    if (!autoFocusInput || busy || !initialFocusPending.current) return;
    const target =
      ref.current?.querySelector<HTMLElement>("input:not(:disabled)") ??
      ref.current?.querySelector<HTMLElement>("button:not(:disabled)");
    if (target) {
      target.focus();
      initialFocusPending.current = false;
    }
  }, [autoFocusInput, busy]);
  const translatedTitle = t(title);
  return (
    <dialog
      aria-label={translatedTitle}
      aria-busy={busy || undefined}
      className={className ? `modal ${className}` : "modal"}
      ref={ref}
      onKeyDown={
        trapFocus
          ? (event) => {
              if (event.key !== "Tab") return;
              const items = [
                ...event.currentTarget.querySelectorAll<HTMLElement>(
                  "button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex='0']",
                ),
              ];
              const first = items[0];
              const last = items.at(-1);
              if (event.shiftKey && document.activeElement === first) {
                event.preventDefault();
                last?.focus();
              } else if (!event.shiftKey && document.activeElement === last) {
                event.preventDefault();
                first?.focus();
              }
            }
          : undefined
      }
      onCancel={(event) => {
        event.preventDefault();
        if (!busy) onClose();
      }}
    >
      <header className={headerClassName}>
        <h2>{translatedTitle}</h2>
        {headerExtra}
        <IconButton
          type="button"
          label={closeLabel}
          disabled={busy}
          onClick={onClose}
        >
          <X />
        </IconButton>
      </header>
      {showError && error && (
        <p className="warning" role="alert">
          {t(error)}
        </p>
      )}
      {children}
    </dialog>
  );
}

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
}: {
  label: string;
  children: ReactNode;
  onClick: () => void;
  disabled?: boolean;
  active?: boolean;
  className?: string;
}) {
  useLocale();
  return (
    <button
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
}: {
  title: string;
  children: ReactNode;
  onClose: () => void;
  showError?: boolean;
}) {
  useLocale();
  const error = useContext(ErrorContext);
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    const returnTarget =
      previous?.closest(".header-menu")?.querySelector("summary") ?? previous;
    ref.current?.showModal();
    const dialog = ref.current;
    return () => {
      dialog?.close();
      if (returnTarget?.isConnected) returnTarget.focus();
    };
  }, []);
  return (
    <dialog
      aria-label={t(title)}
      className="modal"
      ref={ref}
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
    >
      <header>
        <h2>{t(title)}</h2>
        <IconButton label={t("关闭")} onClick={onClose}>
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

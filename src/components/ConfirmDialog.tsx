import type { ReactNode } from "react";
import { Modal } from "./AppPrimitives";

export interface ConfirmDialogAction {
  label: ReactNode;
  onClick: () => void;
  variant?: "primary" | "secondary" | "danger";
  disabled?: boolean;
  icon?: ReactNode;
}

export interface ConfirmDialogProps {
  title: string;
  message?: ReactNode;
  children?: ReactNode;
  actions: ConfirmDialogAction[];
  onClose: () => void;
  busy?: boolean;
  className?: string;
  showError?: boolean;
  closeLabel?: string;
  headerExtra?: ReactNode;
}

export function ConfirmDialog({
  title,
  message,
  children,
  actions,
  onClose,
  busy = false,
  className,
  showError,
  closeLabel,
  headerExtra,
}: ConfirmDialogProps) {
  return (
    <Modal
      title={title}
      onClose={onClose}
      busy={busy}
      className={className}
      showError={showError}
      closeLabel={closeLabel}
      headerExtra={headerExtra}
    >
      {message !== undefined && <p>{message}</p>}
      {children}
      <div className="modal-actions">
        {actions.map((action, index) => (
          <button
            key={index}
            className={action.variant === "danger" ? "danger" : undefined}
            disabled={action.disabled ?? busy}
            onClick={action.onClick}
          >
            {action.icon}
            {action.label}
          </button>
        ))}
      </div>
    </Modal>
  );
}

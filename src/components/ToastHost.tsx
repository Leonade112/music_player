import { AlertCircle, CheckCircle2, Info, X } from "lucide-react";

import { useAppStore } from "../stores/useAppStore";

export function ToastHost() {
  const toasts = useAppStore((s) => s.toasts);
  const dismissToast = useAppStore((s) => s.dismissToast);
  const undislikeTrack = useAppStore((s) => s.undislikeTrack);

  if (toasts.length === 0) return null;

  return (
    <div className="toast-host" role="status" aria-live="polite">
      {toasts.map((toast) => (
        <div key={toast.id} className={`toast-pill ${toast.kind}`}>
          <span className="toast-icon" aria-hidden="true">
            {toast.kind === "success" ? (
              <CheckCircle2 size={15} strokeWidth={2} />
            ) : toast.kind === "warning" || toast.kind === "error" ? (
              <AlertCircle size={15} strokeWidth={2} />
            ) : (
              <Info size={15} strokeWidth={2} />
            )}
          </span>
          <span className="toast-text">{toast.message}</span>
          {toast.actionLabel && toast.actionType === "undoDislike" && toast.actionPayload && (
            <button
              type="button"
              className="toast-action-btn"
              onClick={() => {
                const mid = toast.actionPayload!;
                dismissToast(toast.id);
                void undislikeTrack(mid);
              }}
            >
              {toast.actionLabel}
            </button>
          )}
          <button
            type="button"
            className="toast-close-btn"
            onClick={() => dismissToast(toast.id)}
            aria-label="关闭提示"
          >
            <X size={13} strokeWidth={2} />
          </button>
        </div>
      ))}
    </div>
  );
}

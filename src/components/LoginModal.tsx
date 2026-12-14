import { useCallback, useEffect, useRef, useState } from "react";
import { CheckCircle2, Loader2, RefreshCw, Smartphone, X } from "lucide-react";

import { backendBridge, isTauriRuntime } from "../services/bridge";
import { useAppStore } from "../stores/useAppStore";
import type { LoginType, QrStatusKind } from "../types/protocol";

export function LoginModal() {
  const isOpen = useAppStore((s) => s.loginModalOpen);
  const loggedIn = useAppStore((s) => s.auth.loggedIn);
  const authNotice = useAppStore((s) => s.auth.notice);
  const setOpen = useAppStore((s) => s.setLoginModalOpen);

  const [loginType, setLoginType] = useState<LoginType>("wechat");
  const [qrDataUrl, setQrDataUrl] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [status, setStatus] = useState<QrStatusKind>("waiting");
  const [statusMessage, setStatusMessage] = useState("请使用微信扫一扫登录");

  const sessionIdRef = useRef<string | null>(null);
  const requestSeqRef = useRef(0);

  const cancelCurrentSession = useCallback(() => {
    const sid = sessionIdRef.current;
    sessionIdRef.current = null;
    if (isTauriRuntime()) {
      void backendBridge.authCancelQrLogin(sid);
    }
  }, []);

  const startSession = useCallback(
    async (targetType: LoginType) => {
      const reqSeq = ++requestSeqRef.current;
      cancelCurrentSession();
      setLoading(true);
      setQrDataUrl(null);
      setStatus("waiting");
      setStatusMessage(
        targetType === "wechat" ? "正在获取微信登录二维码…" : "正在获取手机 QQ 登录二维码…",
      );

      if (!isTauriRuntime()) {
        setLoading(false);
        setStatus("error");
        setStatusMessage("请在桌面客户端中扫码登录");
        return;
      }

      try {
        const res = await backendBridge.authStartQrLogin(targetType);
        // 若请求返回前已切换 Tab、刷新或关闭弹窗（含 StrictMode 卸载），立刻取消该孤立会话
        if (requestSeqRef.current !== reqSeq || !useAppStore.getState().loginModalOpen) {
          void backendBridge.authCancelQrLogin(res.sessionId);
          return;
        }
        sessionIdRef.current = res.sessionId;
        setQrDataUrl(res.qrDataUrl);
        setStatus("waiting");
        setStatusMessage(
          targetType === "wechat" ? "请使用微信扫一扫登录" : "请使用手机 QQ 扫一扫登录",
        );
      } catch (err) {
        if (requestSeqRef.current !== reqSeq) return;
        setStatus("error");
        setStatusMessage(typeof err === "string" ? err : "获取二维码失败，请点击刷新重试");
      } finally {
        if (requestSeqRef.current === reqSeq) {
          setLoading(false);
        }
      }
    },
    [cancelCurrentSession],
  );

  // 先确保绑定 app://auth-qr-status 事件监听，再发起扫码会话，彻底避免事件竞态与 StrictMode 丢事件
  useEffect(() => {
    if (!isOpen) return;

    let disposed = false;
    let unlisten: (() => void) | null = null;
    let autoCloseTimer: number | null = null;

    const bootstrap = async () => {
      if (isTauriRuntime()) {
        const fn = await backendBridge.listenAuthQrStatus((payload) => {
          if (disposed) return;

          const activeSid = sessionIdRef.current;
          if (activeSid !== null && payload.sessionId !== activeSid) {
            return;
          }
          if (activeSid === null && payload.loginType !== loginType) {
            return;
          }

          setStatus(payload.status);
          setStatusMessage(payload.message);

          if (payload.status === "confirmed") {
            sessionIdRef.current = null;
            if (autoCloseTimer !== null) {
              window.clearTimeout(autoCloseTimer);
            }
            autoCloseTimer = window.setTimeout(() => {
              setOpen(false);
            }, 520);
          }
        });

        if (disposed) {
          fn();
          return;
        }
        unlisten = fn;
      }

      if (!disposed) {
        await startSession(loginType);
      }
    };

    void bootstrap();

    return () => {
      disposed = true;
      if (autoCloseTimer !== null) {
        window.clearTimeout(autoCloseTimer);
      }
      if (unlisten) {
        unlisten();
      }
      requestSeqRef.current += 1;
      cancelCurrentSession();
    };
  }, [isOpen, loginType, startSession, cancelCurrentSession, setOpen]);

  // 兜底闭环：当 AppState.auth.loggedIn 经 app://state-changed 变为 true 时自动平滑关闭弹窗
  useEffect(() => {
    if (!isOpen || !loggedIn) return;

    sessionIdRef.current = null;
    setStatus("confirmed");
    setStatusMessage("登录成功");

    const timer = window.setTimeout(() => {
      setOpen(false);
    }, 480);
    return () => window.clearTimeout(timer);
  }, [isOpen, loggedIn, setOpen]);

  if (!isOpen) return null;

  const handleClose = () => {
    cancelCurrentSession();
    setOpen(false);
  };

  const handleSwitchType = (nextType: LoginType) => {
    if (nextType === loginType) return;
    setLoginType(nextType);
  };

  return (
    <>
      <div className="login-modal-scrim" aria-hidden="true" onClick={handleClose} />

      <section className="login-modal-card" role="dialog" aria-modal="true" aria-label="扫码登录">
        <div className="login-modal-header">
          <div className="login-segmented" role="tablist" aria-label="选择扫码方式">
            <button
              type="button"
              role="tab"
              aria-selected={loginType === "wechat"}
              className={`login-seg-btn ${loginType === "wechat" ? "active" : ""}`}
              onClick={() => handleSwitchType("wechat")}
            >
              微信扫码
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={loginType === "qq"}
              className={`login-seg-btn ${loginType === "qq" ? "active" : ""}`}
              onClick={() => handleSwitchType("qq")}
            >
              QQ 扫码
            </button>
          </div>

          <button
            type="button"
            className="icon-btn"
            onClick={handleClose}
            title="关闭"
            aria-label="关闭登录弹窗"
          >
            <X size={16} strokeWidth={1.85} />
          </button>
        </div>

        {authNotice && <div className="login-notice-pill">{authNotice}</div>}

        <div className="login-qr-stage">
          <div className="login-qr-frame">
            {loading || (!qrDataUrl && status !== "error") ? (
              <div className="login-qr-skeleton" aria-label="正在加载二维码">
                <Loader2 size={24} className="spin-icon" />
              </div>
            ) : qrDataUrl ? (
              <img src={qrDataUrl} alt="扫码登录二维码" className="login-qr-image" />
            ) : null}

            {(status === "scanned" || status === "confirming") && (
              <div className="login-qr-mask">
                {status === "confirming" ? (
                  <Loader2 size={28} className="spin-icon" />
                ) : (
                  <Smartphone size={28} strokeWidth={1.8} />
                )}
                <span>
                  {status === "confirming" ? "正在完成授权登录…" : "已扫码，请在手机上确认"}
                </span>
              </div>
            )}

            {status === "confirmed" && (
              <div className="login-qr-mask success">
                <CheckCircle2 size={32} strokeWidth={1.9} />
                <span>登录成功</span>
              </div>
            )}

            {(status === "expired" || status === "error") && !loading && (
              <button
                type="button"
                className="login-qr-mask interactive"
                onClick={() => void startSession(loginType)}
              >
                <RefreshCw size={24} strokeWidth={1.9} />
                <span>点击刷新二维码</span>
              </button>
            )}
          </div>

          <p className={`login-status-text ${status === "error" ? "error" : ""}`}>
            {statusMessage}
          </p>
        </div>

        <p className="login-footer-hint">
          仅用于登录您的个人官方 QQ 音乐账号，凭证仅保存在本地设备
        </p>
      </section>
    </>
  );
}

//! QQ / 微信双通道扫码登录状态机与可安全取消的后台轮询任务管理。
//!
//! 关键安全与稳定性保证：
//! - 所有扫码、长轮询、OAuth 换票、凭证存储全部在 Rust 侧完成；
//! - 绝不向日志打印 `qrsig`、`p_skey`、`wx_code`、`musickey`、`refresh_key` 等敏感值；
//! - 任何关闭弹窗、切换微信/QQ Tab、刷新二维码或关闭销毁 WebView 窗口的行为，
//!   都会立刻触发 `CancellationToken::cancel()`，终止在途 HTTP 长轮询，零协程泄漏。

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use reqwest::cookie::{CookieStore, Jar};
use reqwest::header::{LOCATION, REFERER};
use reqwest::Url;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio_util::sync::CancellationToken;

use crate::api::client::{detect_image_mime, QqMusicClient};
use crate::api::credential::{Credential, LoginType, StoredCredentialRecord};
use crate::api::sign::hash33;
use crate::core::state::AppState;
use crate::storage::db::StorageDb;

pub const EVENT_AUTH_QR_STATUS: &str = "app://auth-qr-status";

const QQ_PTLOGIN_APPID: &str = "716027609";
const QQ_OAUTH_CLIENT_ID: &str = "100497308";
const QQ_POLL_URL: &str = "https://ssl.ptlogin2.qq.com/ptqrlogin";
const QQ_AUTHORIZE_URL: &str = "https://graph.qq.com/oauth2.0/authorize";
const QQ_REDIRECT_URI: &str =
    "https://y.qq.com/portal/wx_redirect.html?login_type=1&surl=https://y.qq.com/";
const WECHAT_APPID: &str = "wx48db31d50e334801";
const WECHAT_QRCONNECT_URL: &str = "https://open.weixin.qq.com/connect/qrconnect?appid=wx48db31d50e334801&redirect_uri=https%3A%2F%2Fy.qq.com%2Fportal%2Fwx_redirect.html%3Flogin_type%3D2%26surl%3Dhttps%3A%2F%2Fy.qq.com%2F&response_type=code&scope=snsapi_login&state=STATE&href=https%3A%2F%2Fy.qq.com%2Fmediastyle%2Fmusic_v17%2Fsrc%2Fcss%2Fpopup_wechat.css#wechat_redirect";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrSessionStartResult {
    pub session_id: String,
    pub login_type: LoginType,
    pub qr_data_url: String,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum QrStatusKind {
    Waiting,
    Scanned,
    Confirming,
    Confirmed,
    Expired,
    Error,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrStatusEventPayload {
    pub session_id: String,
    pub login_type: LoginType,
    pub status: QrStatusKind,
    pub message: String,
}

struct ActiveQrSlot {
    session_id: String,
    cancel: CancellationToken,
}

#[derive(Clone, Default)]
pub struct QrAuthManager {
    active: Arc<Mutex<Option<ActiveQrSlot>>>,
}

impl QrAuthManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// 取消当前正在进行的扫码轮询；若指定了 `session_id` 则仅当匹配时取消
    pub fn cancel_active(&self, session_id: Option<&str>) {
        if let Ok(mut guard) = self.active.lock() {
            let should_cancel = match (session_id, guard.as_ref()) {
                (None, Some(_)) => true,
                (Some(target), Some(slot)) => slot.session_id == target,
                _ => false,
            };
            if should_cancel {
                if let Some(slot) = guard.take() {
                    slot.cancel.cancel();
                }
            }
        }
    }

    fn replace_active(&self, session_id: String) -> CancellationToken {
        let cancel = CancellationToken::new();
        if let Ok(mut guard) = self.active.lock() {
            if let Some(prev) = guard.replace(ActiveQrSlot {
                session_id,
                cancel: cancel.clone(),
            }) {
                prev.cancel.cancel();
            }
        }
        cancel
    }

    /// 发起新的微信或 QQ 扫码会话：先取消旧会话，获取二维码 Data URL 后启动受控后台轮询
    pub async fn start_qr_login(
        &self,
        login_type: LoginType,
        app: AppHandle,
        api_client: QqMusicClient,
        storage: StorageDb,
    ) -> Result<QrSessionStartResult, String> {
        // 先终止之前的扫码轮询任务，防止切 Tab/刷新时并发泄漏
        self.cancel_active(None);

        let session_id = uuid::Uuid::new_v4().to_string();
        let cancel = self.replace_active(session_id.clone());

        match login_type {
            LoginType::Qq => {
                let login = QqLoginSession::new(&api_client)?;
                let qr_data_url = fetch_qq_qr(&login.client).await?;
                let manager = self.clone();
                let sid = session_id.clone();

                tauri::async_runtime::spawn(async move {
                    run_qq_qr_poll_loop(sid.clone(), login, cancel, app, api_client, storage).await;
                    manager.cancel_active(Some(&sid));
                });

                Ok(QrSessionStartResult {
                    session_id,
                    login_type,
                    qr_data_url,
                })
            }
            LoginType::Wechat => {
                let (qr_data_url, wx_uuid) = fetch_wechat_qr(&api_client).await?;
                let manager = self.clone();
                let sid = session_id.clone();

                tauri::async_runtime::spawn(async move {
                    run_wechat_qr_poll_loop(sid.clone(), wx_uuid, cancel, app, api_client, storage)
                        .await;
                    manager.cancel_active(Some(&sid));
                });

                Ok(QrSessionStartResult {
                    session_id,
                    login_type,
                    qr_data_url,
                })
            }
        }
    }
}

fn emit_qr_status(
    app: &AppHandle,
    session_id: &str,
    login_type: LoginType,
    status: QrStatusKind,
    message: impl Into<String>,
) {
    if app.get_webview_window("main").is_none() {
        return;
    }
    let payload = QrStatusEventPayload {
        session_id: session_id.to_string(),
        login_type,
        status,
        message: message.into(),
    };
    let _ = app.emit(EVENT_AUTH_QR_STATUS, &payload);
}

fn build_no_redirect_client(
    api_client: &QqMusicClient,
    timeout_secs: u64,
) -> Result<reqwest::Client, String> {
    api_client
        .build_custom_client(timeout_secs, true, false)
        .map_err(|e| format!("初始化扫码 HTTP 客户端失败: {e}"))
}

fn now_unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/* ==================== 手机 QQ 扫码登录全链路 ==================== */

/// 一个二维码对应一个内存 Cookie 容器。刷新或切换账号时不复用旧会话。
struct QqLoginSession {
    client: reqwest::Client,
    cookies: Arc<Jar>,
}

impl QqLoginSession {
    fn new(api: &QqMusicClient) -> Result<Self, String> {
        let cookies = Arc::new(Jar::default());
        let client = api
            .custom_client_builder(15, true, false)?
            .cookie_provider(cookies.clone())
            .build()
            .map_err(|e| format!("初始化 QQ 扫码客户端失败: {}", e.without_url()))?;
        Ok(Self { client, cookies })
    }

    // 从该请求实际可用的 Cookie 中读取，遵循域名、路径、Secure 和过期限制。
    fn cookie(&self, url: &Url, name: &str) -> Option<String> {
        let header = self.cookies.cookies(url)?;
        header.to_str().ok()?.split(';').find_map(|pair| {
            let (key, value) = pair.trim().split_once('=')?;
            (key == name && !value.is_empty()).then(|| value.to_owned())
        })
    }
}

async fn fetch_qq_qr(client: &reqwest::Client) -> Result<String, String> {
    let rand_t = format!("0.{}", now_unix_millis() % 1_000_000_000);

    let resp = client
        .get("https://ssl.ptlogin2.qq.com/ptqrshow")
        .header(REFERER, "https://xui.ptlogin2.qq.com/")
        .query(&[
            ("appid", QQ_PTLOGIN_APPID),
            ("e", "2"),
            ("l", "M"),
            ("s", "3"),
            ("d", "72"),
            ("v", "4"),
            ("t", rand_t.as_str()),
            ("daid", "383"),
            ("pt_3rd_aid", QQ_OAUTH_CLIENT_ID),
            ("u1", "https://graph.qq.com/oauth2.0/login_jump"),
        ])
        .send()
        .await
        .map_err(|e| format!("获取 QQ 二维码失败: {}", e.without_url()))?;

    if !resp.status().is_success() {
        return Err(format!("获取 QQ 二维码失败 (HTTP {})", resp.status()));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("读取 QQ 二维码图片失败: {}", e.without_url()))?;
    let (mime, _) = detect_image_mime(&bytes, &content_type);
    let qr_data_url = format!("data:{mime};base64,{}", BASE64_STANDARD.encode(&bytes));

    Ok(qr_data_url)
}

async fn run_qq_qr_poll_loop(
    session_id: String,
    login: QqLoginSession,
    cancel: CancellationToken,
    app: AppHandle,
    api_client: QqMusicClient,
    storage: StorageDb,
) {
    let poll_url = Url::parse(QQ_POLL_URL).expect("valid QQ poll URL");
    let mut last_status = QrStatusKind::Waiting;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_millis(1600)) => {}
        }

        if cancel.is_cancelled() || app.get_webview_window("main").is_none() {
            return;
        }

        let Some(qrsig) = login.cookie(&poll_url, "qrsig") else {
            emit_qr_status(
                &app,
                &session_id,
                LoginType::Qq,
                QrStatusKind::Error,
                "QQ 扫码会话缺失或已过期，请刷新二维码",
            );
            return;
        };
        let ptqrtoken = hash33(&qrsig, 0).to_string();
        let action = format!("0-0-{}", now_unix_millis());
        let req = login
            .client
            .get(poll_url.clone())
            .header(REFERER, "https://xui.ptlogin2.qq.com/")
            .query(&[
                ("u1", "https://graph.qq.com/oauth2.0/login_jump"),
                ("ptqrtoken", ptqrtoken.as_str()),
                ("ptredirect", "0"),
                ("h", "1"),
                ("t", "1"),
                ("g", "1"),
                ("from_ui", "1"),
                ("ptlang", "2052"),
                ("action", action.as_str()),
                ("js_ver", "24081214"),
                ("js_type", "1"),
                ("login_sig", ""),
                ("pt_uistyle", "40"),
                ("aid", QQ_PTLOGIN_APPID),
                ("daid", "383"),
                ("pt_3rd_aid", QQ_OAUTH_CLIENT_ID),
            ]);

        let resp_text = tokio::select! {
            _ = cancel.cancelled() => return,
            res = req.send() => match res {
                Ok(r) => match r.text().await {
                    Ok(t) => t,
                    Err(_) => continue,
                },
                Err(_) => continue,
            }
        };

        let args = parse_ptui_cb(&resp_text);
        let code = args.first().map(String::as_str).unwrap_or("");
        match code {
            "66" => {
                if last_status != QrStatusKind::Waiting {
                    last_status = QrStatusKind::Waiting;
                    emit_qr_status(
                        &app,
                        &session_id,
                        LoginType::Qq,
                        QrStatusKind::Waiting,
                        "请使用手机 QQ 扫码登录",
                    );
                }
            }
            "67" => {
                if last_status != QrStatusKind::Scanned {
                    last_status = QrStatusKind::Scanned;
                    emit_qr_status(
                        &app,
                        &session_id,
                        LoginType::Qq,
                        QrStatusKind::Scanned,
                        "已扫码，请在手机 QQ 上确认登录",
                    );
                }
            }
            "65" => {
                emit_qr_status(
                    &app,
                    &session_id,
                    LoginType::Qq,
                    QrStatusKind::Expired,
                    "二维码已过期，请点击刷新",
                );
                return;
            }
            "68" => {
                emit_qr_status(
                    &app,
                    &session_id,
                    LoginType::Qq,
                    QrStatusKind::Expired,
                    "已在手机端取消登录，请重新扫码",
                );
                return;
            }
            "0" => {
                eprintln!("[auth][qq] poll status=confirmed (code=0)");
                let check_sig_url = args.get(2).cloned().unwrap_or_default();
                if check_sig_url.is_empty() {
                    emit_qr_status(
                        &app,
                        &session_id,
                        LoginType::Qq,
                        QrStatusKind::Error,
                        "登录确认回调地址缺失，请重试",
                    );
                    return;
                }

                emit_qr_status(
                    &app,
                    &session_id,
                    LoginType::Qq,
                    QrStatusKind::Confirming,
                    "正在完成 QQ 授权并换取会话…",
                );

                let result = tokio::select! {
                    _ = cancel.cancelled() => return,
                    res = complete_qq_oauth_exchange(&login, &check_sig_url, &api_client) => res,
                };
                match result {
                    Ok(cred) => {
                        finalize_login_success(
                            &app,
                            &session_id,
                            LoginType::Qq,
                            cred,
                            &api_client,
                            &storage,
                        )
                        .await;
                    }
                    Err(err) => {
                        eprintln!("[auth][qq] exchange failed: {err}");
                        emit_qr_status(&app, &session_id, LoginType::Qq, QrStatusKind::Error, err);
                    }
                }
                return;
            }
            other => {
                if !other.is_empty() {
                    eprintln!("[auth][qq] unexpected poll code={other}");
                }
            }
        }
    }
}

fn qq_callback_url(base: Option<&Url>, target: &str) -> Result<Url, String> {
    let url = match base {
        Some(base) => base.join(target),
        None => Url::parse(target),
    }
    .map_err(|_| "QQ 登录回调地址无效".to_string())?;
    let host = url.host_str().unwrap_or_default();
    let trusted = ["graph.qq.com", "ptlogin2.qq.com"]
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")));
    if !trusted
        || url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("QQ 登录回调地址不受信任，已停止授权".to_string());
    }
    Ok(url)
}

async fn confirm_qq_session(
    login: &QqLoginSession,
    check_sig_url: &str,
    authorize_url: &Url,
) -> Result<String, String> {
    let mut current = qq_callback_url(None, check_sig_url)?;
    for hop in 1..=5 {
        let resp = login
            .client
            .get(current.clone())
            .header(REFERER, "https://xui.ptlogin2.qq.com/")
            .send()
            .await
            .map_err(|e| format!("QQ 登录回调第 {hop} 次请求失败: {}", e.without_url()))?;
        let status = resp.status();
        let http = status.as_u16();
        if !status.is_success() && !status.is_redirection() {
            return Err(format!("QQ 登录回调失败（第 {hop} 次请求，HTTP {http}）"));
        }

        // 轮询与回调的 Set-Cookie 已自动入库，只选授权地址可收到的票据。
        if let Some(ticket) = login.cookie(authorize_url, "p_skey") {
            return Ok(ticket);
        }
        if status.is_redirection() {
            if let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) {
                current = qq_callback_url(Some(&current), loc)?;
                continue;
            }
        }
        return login.cookie(authorize_url, "skey").ok_or_else(|| {
            format!("QQ 登录缺少有效会话票据（回调第 {hop} 次，HTTP {http}），请重新扫码")
        });
    }
    Err("QQ 登录回调重定向次数过多，请重新扫码".to_string())
}

async fn complete_qq_oauth_exchange(
    login: &QqLoginSession,
    check_sig_url: &str,
    api_client: &QqMusicClient,
) -> Result<Credential, String> {
    let authorize_url = Url::parse(QQ_AUTHORIZE_URL).expect("valid QQ authorize URL");
    let p_skey = confirm_qq_session(login, check_sig_url, &authorize_url).await?;
    let g_tk = hash33(&p_skey, 5381).to_string();
    let auth_time = now_unix_millis().to_string();
    let ui_id = uuid::Uuid::new_v4().to_string().to_ascii_uppercase();

    // 2. 向 QQ 互联提交 OAuth2 授权并截获重定向 Location 中的 code
    let referer = format!(
        "https://graph.qq.com/oauth2.0/show?which=Login&display=pc&response_type=code&client_id={QQ_OAUTH_CLIENT_ID}&redirect_uri=https%3A%2F%2Fy.qq.com%2Fportal%2Fwx_redirect.html%3Flogin_type%3D1%26surl%3Dhttps%3A%2F%2Fy.qq.com%2F&state=state&display=pc&scope=get_user_info,get_app_friends"
    );

    let auth_resp = login
        .client
        .post(authorize_url)
        .header(REFERER, referer)
        .form(&[
            ("response_type", "code"),
            ("client_id", QQ_OAUTH_CLIENT_ID),
            ("redirect_uri", QQ_REDIRECT_URI),
            ("scope", "get_user_info,get_app_friends"),
            ("state", "state"),
            ("switch", ""),
            ("from_ptlogin", "1"),
            ("src", "1"),
            ("update_auth", "1"),
            ("openapi", "1010_1030"),
            ("g_tk", g_tk.as_str()),
            ("auth_time", auth_time.as_str()),
            ("ui", ui_id.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("请求 QQ OAuth2 授权失败: {}", e.without_url()))?;

    let location = auth_resp
        .headers()
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| "QQ OAuth2 授权未返回回调地址".to_string())?;

    let oauth_code = extract_query_param(location, "code")
        .ok_or_else(|| "未能从 QQ OAuth2 回调中提取授权码".to_string())?;

    // 3. 调用 QQ 音乐 LoginServer 换取正式凭证
    api_client.exchange_qq_code(&oauth_code).await
}

/* ==================== 微信扫码登录全链路 ==================== */

async fn fetch_wechat_qr(api_client: &QqMusicClient) -> Result<(String, String), String> {
    let client = build_no_redirect_client(api_client, 15)?;

    let html = client
        .get(WECHAT_QRCONNECT_URL)
        .header(REFERER, "https://y.qq.com/")
        .send()
        .await
        .map_err(|e| format!("请求微信扫码页面失败: {e}"))?
        .text()
        .await
        .map_err(|e| format!("读取微信扫码页面失败: {e}"))?;

    let wx_uuid = extract_wechat_uuid(&html)
        .ok_or_else(|| "未能从微信授权页解析二维码标识，请稍后重试".to_string())?;
    eprintln!("[auth][wx] fetched qr uuid_len={}", wx_uuid.len());

    let qr_url = format!("https://open.weixin.qq.com/connect/qrcode/{wx_uuid}");
    let qr_resp = client
        .get(qr_url)
        .header(REFERER, "https://open.weixin.qq.com/")
        .send()
        .await
        .map_err(|e| format!("获取微信二维码图片失败: {e}"))?;

    if !qr_resp.status().is_success() {
        return Err(format!("获取微信二维码失败 (HTTP {})", qr_resp.status()));
    }

    let content_type = qr_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = qr_resp
        .bytes()
        .await
        .map_err(|e| format!("读取微信二维码字节失败: {e}"))?;
    let (mime, _) = detect_image_mime(&bytes, &content_type);
    let qr_data_url = format!("data:{mime};base64,{}", BASE64_STANDARD.encode(&bytes));

    Ok((qr_data_url, wx_uuid))
}

async fn run_wechat_qr_poll_loop(
    session_id: String,
    wx_uuid: String,
    cancel: CancellationToken,
    app: AppHandle,
    api_client: QqMusicClient,
    storage: StorageDb,
) {
    // 微信长轮询会正常挂起约 25~30s 后返回 408，因此单独配置 40s 超时避免误打断
    let Ok(client) = build_no_redirect_client(&api_client, 40) else {
        emit_qr_status(
            &app,
            &session_id,
            LoginType::Wechat,
            QrStatusKind::Error,
            "初始化微信扫码客户端失败",
        );
        return;
    };

    let mut scanned_notified = false;
    let mut consecutive_failures: u32 = 0;

    loop {
        if cancel.is_cancelled() || app.get_webview_window("main").is_none() {
            return;
        }

        let ts = now_unix_millis().to_string();
        let mut req = client
            .get("https://lp.open.weixin.qq.com/connect/l/qrconnect")
            .header(REFERER, "https://open.weixin.qq.com/")
            .query(&[("uuid", wx_uuid.as_str()), ("_", ts.as_str())]);

        // 收到 404（已扫码待确认）后，后续轮询必须持续携带 last=404
        if scanned_notified {
            req = req.query(&[("last", "404")]);
        }

        let resp_res = tokio::select! {
            _ = cancel.cancelled() => return,
            res = req.send() => res,
        };

        let resp = match resp_res {
            Ok(r) => r,
            Err(err) => {
                if err.is_timeout() {
                    // 长轮询单次超时属正常现象，继续下一轮
                    eprintln!("[auth][wx] long-poll timeout, retrying");
                    continue;
                }
                consecutive_failures += 1;
                eprintln!("[auth][wx] poll network error (attempt={consecutive_failures}): {err}");
                if consecutive_failures >= 5 {
                    emit_qr_status(
                        &app,
                        &session_id,
                        LoginType::Wechat,
                        QrStatusKind::Error,
                        "微信扫码轮询网络异常，请检查网络后刷新二维码",
                    );
                    return;
                }
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_millis(1000)) => continue,
                }
            }
        };

        let http_status = resp.status();
        if !http_status.is_success() {
            consecutive_failures += 1;
            eprintln!(
                "[auth][wx] poll non-200 http={} (attempt={consecutive_failures})",
                http_status.as_u16()
            );
            if consecutive_failures >= 3 {
                emit_qr_status(
                    &app,
                    &session_id,
                    LoginType::Wechat,
                    QrStatusKind::Error,
                    format!("微信扫码状态接口返回异常（HTTP {}），请刷新重试", http_status.as_u16()),
                );
                return;
            }
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_millis(1000)) => continue,
            }
        }

        let body = tokio::select! {
            _ = cancel.cancelled() => return,
            res = resp.text() => match res {
                Ok(t) => t,
                Err(err) => {
                    eprintln!("[auth][wx] read poll body error: {err}");
                    continue;
                }
            }
        };

        let (errcode, wx_code) = parse_wechat_poll(&body);
        eprintln!(
            "[auth][wx] poll status={:?} has_code={}",
            errcode,
            wx_code.as_ref().is_some_and(|c| !c.is_empty())
        );

        match errcode {
            Some(408) => {
                consecutive_failures = 0;
                // 等待扫码或等待确认超时，继续下一轮长轮询
            }
            Some(404) => {
                consecutive_failures = 0;
                if !scanned_notified {
                    scanned_notified = true;
                    emit_qr_status(
                        &app,
                        &session_id,
                        LoginType::Wechat,
                        QrStatusKind::Scanned,
                        "已扫码，请在微信上点击确认登录",
                    );
                }
            }
            Some(402) => {
                emit_qr_status(
                    &app,
                    &session_id,
                    LoginType::Wechat,
                    QrStatusKind::Expired,
                    "微信二维码已过期，请点击刷新",
                );
                return;
            }
            Some(403) => {
                emit_qr_status(
                    &app,
                    &session_id,
                    LoginType::Wechat,
                    QrStatusKind::Expired,
                    "已在微信端取消授权，请重新扫码",
                );
                return;
            }
            Some(405) => {
                let Some(code) = wx_code.filter(|s| !s.is_empty()) else {
                    eprintln!("[auth][wx] poll returned 405 without wx_code");
                    emit_qr_status(
                        &app,
                        &session_id,
                        LoginType::Wechat,
                        QrStatusKind::Error,
                        "微信确认成功但未返回授权码，请点击刷新重试",
                    );
                    return;
                };

                emit_qr_status(
                    &app,
                    &session_id,
                    LoginType::Wechat,
                    QrStatusKind::Confirming,
                    "正在完成微信授权并换取会话…",
                );

                match api_client.exchange_wechat_code(&code).await {
                    Ok(cred) => {
                        finalize_login_success(
                            &app,
                            &session_id,
                            LoginType::Wechat,
                            cred,
                            &api_client,
                            &storage,
                        )
                        .await;
                    }
                    Err(err) => {
                        eprintln!("[auth][wx] exchange failed: {err}");
                        emit_qr_status(
                            &app,
                            &session_id,
                            LoginType::Wechat,
                            QrStatusKind::Error,
                            err,
                        );
                    }
                }
                return;
            }
            other => {
                consecutive_failures += 1;
                eprintln!(
                    "[auth][wx] unrecognized poll errcode={other:?} body_len={} (attempt={consecutive_failures})",
                    body.len()
                );
                if consecutive_failures >= 3 {
                    emit_qr_status(
                        &app,
                        &session_id,
                        LoginType::Wechat,
                        QrStatusKind::Error,
                        "解析微信扫码状态失败，请点击刷新二维码重试",
                    );
                    return;
                }
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_millis(1000)) => {}
                }
            }
        }
    }
}

/* ==================== 登录后置：拉取资料 + SQLite 持久化 + 状态广播 ==================== */

async fn finalize_login_success(
    app: &AppHandle,
    session_id: &str,
    login_type: LoginType,
    mut credential: Credential,
    api_client: &QqMusicClient,
    storage: &StorageDb,
) {
    let tag = match login_type {
        LoginType::Wechat => "wx",
        LoginType::Qq => "qq",
    };

    // 1. 只要已拿到有效 musicid/musickey，先立即落盘并更新登录态，绝不因资料接口偶发失败而卡死登录流程
    let initial_record = StoredCredentialRecord {
        credential: credential.clone(),
        nick: "QQ音乐用户".to_string(),
        avatar_url: None,
        avatar_data_url: None,
        vip_level: 0,
        is_green_vip: false,
        vip_label: None,
    };
    if let Err(err) = storage.save_credential(&initial_record) {
        eprintln!("[auth][{tag}] initial persist credential failed: {err}");
    }

    // 2. 补充拉取真实昵称、头像（Rust 代理缓存）与绿钻/VIP 权益
    let final_record = match api_client
        .fetch_user_profile(&credential, Some(storage.covers_cache_dir()))
        .await
    {
        Ok(info) => {
            eprintln!(
                "[auth][{tag}] profile fetched ok (vip_level={}, green_vip={}, has_avatar={})",
                info.vip_level,
                info.is_green_vip,
                info.avatar_data_url.is_some()
            );
            if credential.encrypt_uin.is_empty() {
                if let Some(euin) = info.encrypt_uin {
                    credential.encrypt_uin = euin;
                }
            }
            let enriched = StoredCredentialRecord {
                credential,
                nick: info.nick,
                avatar_url: info.avatar_url,
                avatar_data_url: info.avatar_data_url,
                vip_level: info.vip_level,
                is_green_vip: info.is_green_vip,
                vip_label: info.vip_label,
            };
            if let Err(err) = storage.save_credential(&enriched) {
                eprintln!("[auth][{tag}] enriched persist credential failed: {err}");
            }
            enriched
        }
        Err(err) => {
            eprintln!("[auth][{tag}] profile fetch degraded to fallback nick: {err}");
            initial_record
        }
    };

    let state = app.state::<AppState>();
    state.set_authenticated(final_record, app);

    // 扫码成功后后台同步个人“我喜欢”与自建/收藏歌单
    let app_for_lib = app.clone();
    let state_for_lib = state.inner().clone();
    let api_for_lib = api_client.clone();
    tauri::async_runtime::spawn(async move {
        let _ = crate::commands::sync_user_library_internal(
            &app_for_lib,
            &state_for_lib,
            &api_for_lib,
        )
        .await;
    });

    emit_qr_status(
        app,
        session_id,
        login_type,
        QrStatusKind::Confirmed,
        "登录成功",
    );
}

/* ==================== 解析辅助函数（纯函数 + 单元测试） ==================== */

fn extract_query_param(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?')?.1.split('#').next().unwrap_or("");
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn parse_ptui_cb(body: &str) -> Vec<String> {
    let Some(start) = body.find("ptuiCB(") else {
        return Vec::new();
    };
    let slice = &body[start + 7..];
    let Some(end) = slice.rfind(')') else {
        return Vec::new();
    };
    let inner = &slice[..end];

    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quote = false;
    let mut chars = inner.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                if in_quote {
                    args.push(std::mem::take(&mut current));
                    in_quote = false;
                } else {
                    in_quote = true;
                }
            }
            '\\' if in_quote => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            _ if in_quote => current.push(c),
            _ => {}
        }
    }
    args
}

fn extract_wechat_uuid(html: &str) -> Option<String> {
    for needle in ["/connect/qrcode/", "uuid="] {
        if let Some(pos) = html.find(needle) {
            let rest = &html[pos + needle.len()..];
            let token: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if token.len() >= 8 {
                return Some(token);
            }
        }
    }
    None
}

/// 解析微信长轮询 JS 响应体，兼容单引号/双引号及 `=` 前后可选空格
fn parse_wechat_poll(body: &str) -> (Option<i32>, Option<String>) {
    let errcode = body.find("wx_errcode").and_then(|pos| {
        let after_key = &body[pos + "wx_errcode".len()..];
        let after_eq = after_key.trim_start().strip_prefix('=')?.trim_start();
        let trimmed = after_eq.trim_start_matches(['\'', '"']);
        let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<i32>().ok()
    });

    let wx_code = body.find("wx_code").and_then(|pos| {
        let after_key = &body[pos + "wx_code".len()..];
        let after_eq = after_key.trim_start().strip_prefix('=')?.trim_start();
        let quote = after_eq.chars().next()?;
        if quote != '\'' && quote != '"' {
            return None;
        }
        let rest = &after_eq[1..];
        let end = rest.find(quote)?;
        let val = rest[..end].trim();
        if val.is_empty() {
            None
        } else {
            Some(val.to_string())
        }
    });

    let _ = WECHAT_APPID;
    (errcode, wx_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qq_test_session() -> QqLoginSession {
        use crate::api::client::{NetworkProxyConfig, NetworkProxyMode};

        let config = NetworkProxyConfig {
            mode: NetworkProxyMode::Direct,
            ..Default::default()
        };
        let api = QqMusicClient::new(String::new(), String::new(), config).unwrap();
        QqLoginSession::new(&api).unwrap()
    }

    #[tokio::test]
    async fn qq_poll_cookie_survives_reading_body_and_reaches_callback() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        // 仅本机模拟轮询和回调，只有轮询响应设置 Cookie。
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut received = false;
            for step in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let lines = BufReader::new(&stream).lines().map(Result::unwrap);
                for line in lines.take_while(|line| !line.is_empty()) {
                    if step == 1 && line.eq_ignore_ascii_case("cookie: session=test") {
                        received = true;
                    }
                }
                let header = if step == 0 {
                    "Set-Cookie: session=test; Path=/; HttpOnly\r\n"
                } else {
                    ""
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\n{header}Content-Length: 2\r\nConnection: close\r\n\r\nok"
                )
                .unwrap();
            }
            received
        });
        let client = qq_test_session().client;
        for path in ["/poll", "/callback"] {
            let resp = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(resp.text().await.unwrap(), "ok");
        }
        assert!(server.join().unwrap(), "poll cookie missing from callback");
    }

    #[test]
    fn qq_cookies_obey_scope_expiry_and_session_boundaries() {
        let login = qq_test_session();
        let poll = Url::parse(QQ_POLL_URL).unwrap();
        let auth = Url::parse(QQ_AUTHORIZE_URL).unwrap();
        let callback = Url::parse("https://ssl.ptlogin2.graph.qq.com/check_sig").unwrap();
        login
            .cookies
            .add_cookie_str("qrsig=qr; Path=/; Secure", &poll);
        login
            .cookies
            .add_cookie_str("skey=poll==; Domain=.qq.com; Path=/; HttpOnly", &poll);
        assert_eq!(login.cookie(&poll, "qrsig").as_deref(), Some("qr"));
        assert_eq!(login.cookie(&auth, "qrsig"), None);
        assert_eq!(login.cookie(&auth, "skey").as_deref(), Some("poll=="));
        assert_eq!(qq_test_session().cookie(&auth, "skey"), None);

        login
            .cookies
            .add_cookie_str("p_skey=other; Domain=graph.qq.com; Path=/other", &callback);
        assert_eq!(login.cookie(&auth, "p_skey"), None);
        login.cookies.add_cookie_str(
            "p_skey=confirmed; Domain=graph.qq.com; Path=/; Secure",
            &callback,
        );
        assert_eq!(login.cookie(&auth, "p_skey").as_deref(), Some("confirmed"));
        login
            .cookies
            .add_cookie_str("p_skey=; Domain=graph.qq.com; Path=/; Max-Age=0", &callback);
        assert_eq!(login.cookie(&auth, "p_skey"), None);
    }

    #[test]
    fn qq_callback_resolves_relative_redirects_and_rejects_untrusted_targets() {
        let start = qq_callback_url(None, "https://ssl.ptlogin2.graph.qq.com/check_sig").unwrap();
        let next = qq_callback_url(Some(&start), "/next").unwrap();
        assert_eq!(next.as_str(), "https://ssl.ptlogin2.graph.qq.com/next");
        for url in [
            "//evilgraph.qq.com",
            "http://graph.qq.com",
            "https://graph.qq.com.example.org/",
            "https://example.org@graph.qq.com",
            "https://graph.qq.com:8000",
        ] {
            assert!(qq_callback_url(Some(&start), url).is_err());
        }
    }

    #[test]
    fn parses_qq_ptui_cb_responses() {
        let waiting = "ptuiCB('66','0','','0','二维码未失效。(1234)', '')";
        let args = parse_ptui_cb(waiting);
        assert_eq!(args[0], "66");

        let ok = "ptuiCB('0','0','https://ssl.ptlogin2.graph.qq.com/check_sig?pttype=1','0','登录成功！','昵称')";
        let args_ok = parse_ptui_cb(ok);
        assert_eq!(args_ok[0], "0");
        assert!(args_ok[2].starts_with("https://ssl.ptlogin2.graph.qq.com/check_sig"));
    }

    #[test]
    fn parses_wechat_uuid_and_poll_payloads() {
        let html = r#"<img class="qrcode" src="/connect/qrcode/081aBcDeFgHiJkLm" />"#;
        assert_eq!(extract_wechat_uuid(html).as_deref(), Some("081aBcDeFgHiJkLm"));

        let (code408, token408) = parse_wechat_poll("window.wx_errcode=408;window.wx_code='';");
        assert_eq!(code408, Some(408));
        assert!(token408.is_none());

        let (code405, token405) =
            parse_wechat_poll("window.wx_errcode=405;window.wx_code='021XyZabc123';");
        assert_eq!(code405, Some(405));
        assert_eq!(token405.as_deref(), Some("021XyZabc123"));

        // 兼容双引号与等号周围空白
        let (code_sp, token_sp) =
            parse_wechat_poll("window.wx_errcode = 405; window.wx_code = \"091DoubleQuote\";");
        assert_eq!(code_sp, Some(405));
        assert_eq!(token_sp.as_deref(), Some("091DoubleQuote"));

        let (code404, token404) =
            parse_wechat_poll("window.wx_errcode = 404; window.wx_code = '';");
        assert_eq!(code404, Some(404));
        assert!(token404.is_none());
    }

    #[test]
    fn extracts_oauth_code_from_redirect_location() {
        let loc = "https://y.qq.com/portal/wx_redirect.html?code=ABCDEF123456&state=state#frag";
        assert_eq!(extract_query_param(loc, "code").as_deref(), Some("ABCDEF123456"));
    }
}

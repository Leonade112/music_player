//! QQ 音乐官方 `musicu.fcg` 异步 HTTP 客户端（基于 `reqwest` + `rustls-tls`）。
//!
//! 职责：
//! - 统一注入 `QIMEI36`、合法 `Referer: https://y.qq.com/`、桌面 `User-Agent` 与 `sign=zzc_sign(&body)`；
//! - 严格保证签名输入字符串与最终发送的 POST Body 字节逐字节一致；
//! - 支持 `u6.y.qq.com` 与 `u.y.qq.com` 官方网关及脱敏诊断日志；
//! - 实现 QQ / 微信扫码 `code` 换取正式 `Credential` 与 `refresh_credential` 静默续期；
//! - 实现登录用户信息（昵称、头像、绿钻/VIP 权益）拉取，并在 Rust 侧代理拉取头像转存本地缓存与 Data URL。

use std::fs;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use reqwest::header::{HeaderMap, HeaderValue, COOKIE, ORIGIN, REFERER, USER_AGENT};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::ag1::{decode_ag1_response, encode_ag1_request};
use crate::api::credential::{Credential, LoginType};
use crate::api::sign::zzc_sign;

pub const DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const MUSICU_ENDPOINT: &str = "https://u.y.qq.com/cgi-bin/musicu.fcg";
const MUSICU_U6_ENDPOINT: &str = "https://u6.y.qq.com/cgi-bin/musicu.fcg";
const MUSICS_U6_ENDPOINT: &str = "https://u6.y.qq.com/cgi-bin/musics.fcg";
const WECHAT_APPID: &str = "wx48db31d50e334801";
const MAX_AVATAR_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum NetworkProxyMode {
    #[default]
    System,
    Direct,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct NetworkProxyConfig {
    pub mode: NetworkProxyMode,
    #[serde(default)]
    pub custom_url: String,
}

impl NetworkProxyConfig {
    /// 规范化并校验代理配置（支持 `http://`、`https://`、`socks5://`、`socks5h://`）
    pub fn validated(self) -> Result<Self, String> {
        let trimmed = self.custom_url.trim().to_string();
        if self.mode == NetworkProxyMode::Custom {
            if trimmed.is_empty() {
                return Err("请填写自定义代理地址（如 http://127.0.0.1:7890 或 socks5://127.0.0.1:7891）".to_string());
            }
            if trimmed.chars().any(char::is_whitespace) {
                return Err("代理地址不能包含空格或换行".to_string());
            }
            let lower = trimmed.to_ascii_lowercase();
            let rest = lower
                .strip_prefix("http://")
                .or_else(|| lower.strip_prefix("https://"))
                .or_else(|| lower.strip_prefix("socks5://"))
                .or_else(|| lower.strip_prefix("socks5h://"))
                .ok_or_else(|| {
                    "代理协议仅支持 http://、https://、socks5:// 或 socks5h://".to_string()
                })?;
            let host_part = rest.split('/').next().unwrap_or("").trim();
            let host_without_auth = host_part.rsplit('@').next().unwrap_or("");
            if host_without_auth.is_empty() || host_without_auth.starts_with(':') {
                return Err(
                    "代理地址缺少有效主机名或端口（示例：http://127.0.0.1:7890）".to_string(),
                );
            }
            reqwest::Proxy::all(&trimmed)
                .map_err(|e| format!("代理地址格式无效: {e}"))?;
        }

        Ok(Self {
            mode: self.mode,
            custom_url: trimmed,
        })
    }
}

fn apply_proxy_to_builder(
    builder: reqwest::ClientBuilder,
    config: &NetworkProxyConfig,
) -> Result<reqwest::ClientBuilder, String> {
    match config.mode {
        NetworkProxyMode::System => Ok(builder),
        NetworkProxyMode::Direct => Ok(builder.no_proxy()),
        NetworkProxyMode::Custom => {
            let proxy = reqwest::Proxy::all(config.custom_url.trim())
                .map_err(|e| format!("初始化自定义代理失败: {e}"))?;
            Ok(builder.proxy(proxy))
        }
    }
}

fn build_primary_http_client(config: &NetworkProxyConfig) -> Result<reqwest::Client, String> {
    let mut default_headers = HeaderMap::new();
    default_headers.insert(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT));
    default_headers.insert(REFERER, HeaderValue::from_static("https://y.qq.com/"));
    default_headers.insert(ORIGIN, HeaderValue::from_static("https://y.qq.com"));

    let builder = reqwest::Client::builder()
        .default_headers(default_headers)
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(15))
        .pool_idle_timeout(Duration::from_secs(60))
        .tcp_keepalive(Duration::from_secs(30));

    apply_proxy_to_builder(builder, config)?
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))
}

/// 专用于在线音频流式下载的长连接客户端：设置明确的建连/分片读/空闲连接回收与 TCP Keepalive，
/// 既允许大体积 Hi-Res FLAC 完整传输，又能在休眠/切网后 15s 内干净打断僵尸半开连接。
fn build_stream_http_client(config: &NetworkProxyConfig) -> Result<reqwest::Client, String> {
    let mut default_headers = HeaderMap::new();
    default_headers.insert(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT));
    default_headers.insert(REFERER, HeaderValue::from_static("https://y.qq.com/"));

    let builder = reqwest::Client::builder()
        .default_headers(default_headers)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(15))
        .pool_idle_timeout(Duration::from_secs(60))
        .tcp_keepalive(Duration::from_secs(30));

    apply_proxy_to_builder(builder, config)?
        .build()
        .map_err(|e| format!("初始化流媒体 HTTP 客户端失败: {e}"))
}

#[derive(Debug, Clone)]
pub struct FetchedUserInfo {
    pub nick: String,
    pub avatar_url: Option<String>,
    pub avatar_data_url: Option<String>,
    pub vip_level: u32,
    pub is_green_vip: bool,
    pub vip_label: Option<String>,
    pub encrypt_uin: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MusicuRawResponse {
    pub http_status: u16,
    pub body_len: usize,
    pub json: Value,
}

#[derive(Clone)]
pub struct QqMusicClient {
    http: Arc<RwLock<reqwest::Client>>,
    stream_http: Arc<RwLock<reqwest::Client>>,
    proxy_config: Arc<RwLock<NetworkProxyConfig>>,
    qimei: String,
    guid: String,
}

impl QqMusicClient {
    pub fn new(
        qimei: String,
        guid: String,
        initial_proxy: NetworkProxyConfig,
    ) -> Result<Self, String> {
        let effective_proxy = initial_proxy
            .validated()
            .unwrap_or_else(|_| NetworkProxyConfig::default());
        let http = build_primary_http_client(&effective_proxy)
            .or_else(|_| build_primary_http_client(&NetworkProxyConfig::default()))?;
        let stream_http = build_stream_http_client(&effective_proxy)
            .or_else(|_| build_stream_http_client(&NetworkProxyConfig::default()))?;

        Ok(Self {
            http: Arc::new(RwLock::new(http)),
            stream_http: Arc::new(RwLock::new(stream_http)),
            proxy_config: Arc::new(RwLock::new(effective_proxy)),
            qimei,
            guid,
        })
    }

    fn http_client(&self) -> reqwest::Client {
        self.http
            .read()
            .expect("QqMusicClient HTTP RwLock poisoned")
            .clone()
    }

    fn stream_http_client(&self) -> reqwest::Client {
        self.stream_http
            .read()
            .expect("QqMusicClient stream HTTP RwLock poisoned")
            .clone()
    }

    pub fn proxy_config(&self) -> NetworkProxyConfig {
        self.proxy_config
            .read()
            .expect("QqMusicClient proxy RwLock poisoned")
            .clone()
    }

    /// 热重建内部 `reqwest::Client`，所有在线 API 与音频流下载无需重启客户端即刻生效
    pub fn apply_proxy_config(
        &self,
        config: NetworkProxyConfig,
    ) -> Result<NetworkProxyConfig, String> {
        let validated = config.validated()?;
        let rebuilt = build_primary_http_client(&validated)?;
        let rebuilt_stream = build_stream_http_client(&validated)?;
        {
            let mut guard = self
                .http
                .write()
                .expect("QqMusicClient HTTP RwLock poisoned");
            *guard = rebuilt;
        }
        {
            let mut stream_guard = self
                .stream_http
                .write()
                .expect("QqMusicClient stream HTTP RwLock poisoned");
            *stream_guard = rebuilt_stream;
        }
        {
            let mut cfg_guard = self
                .proxy_config
                .write()
                .expect("QqMusicClient proxy RwLock poisoned");
            *cfg_guard = validated.clone();
        }
        eprintln!("[api/client] network proxy updated mode={:?}", validated.mode);
        Ok(validated)
    }

    /// 供扫码登录、头像拉取等专用请求构造受当前网络代理配置约束的 `reqwest::Client`
    pub fn build_custom_client(
        &self,
        timeout_secs: u64,
        no_redirect: bool,
        with_yqq_referer: bool,
    ) -> Result<reqwest::Client, String> {
        self.custom_client_builder(timeout_secs, no_redirect, with_yqq_referer)?
            .build()
            .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))
    }

    pub(super) fn custom_client_builder(
        &self,
        timeout_secs: u64,
        no_redirect: bool,
        with_yqq_referer: bool,
    ) -> Result<reqwest::ClientBuilder, String> {
        let config = self.proxy_config();
        let mut builder = reqwest::Client::builder()
            .user_agent(DESKTOP_USER_AGENT)
            .timeout(Duration::from_secs(timeout_secs))
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(60))
            .tcp_keepalive(Duration::from_secs(30));
        if no_redirect {
            builder = builder.redirect(Policy::none());
        }
        if with_yqq_referer {
            let mut headers = HeaderMap::new();
            headers.insert(REFERER, HeaderValue::from_static("https://y.qq.com/"));
            builder = builder.default_headers(headers);
        }
        apply_proxy_to_builder(builder, &config)
    }

    pub fn qimei(&self) -> &str {
        &self.qimei
    }

    pub fn guid(&self) -> &str {
        &self.guid
    }

    /// 构造带完整登录态的桌面端 `comm` 公共头（兼容微信 `W_X_...` 与 QQ 凭证）
    pub fn build_auth_comm(&self, credential: Option<&Credential>) -> Value {
        let uin_str = credential
            .map(Credential::effective_uin_string)
            .unwrap_or_else(|| "0".to_string());
        let login_type_str = credential
            .map(|c| c.login_type.tme_login_type_str())
            .unwrap_or("2");
        let authst = credential.map(|c| c.musickey.as_str()).unwrap_or("");

        let mut comm = json!({
            "ct": 11,
            "cv": "13020508",
            "v": "13020508",
            "tmeAppID": "qqmusic",
            "tmeLoginType": login_type_str,
            "format": "json",
            "inCharset": "utf-8",
            "outCharset": "utf-8",
            "uin": uin_str,
            "qq": uin_str,
            "authst": authst,
            "QIMEI36": self.qimei,
            "QIMEI": self.qimei,
            "guid": self.guid,
        });

        if let Some(cred) = credential {
            if let Some(obj) = comm.as_object_mut() {
                if cred.login_type == LoginType::Wechat {
                    obj.insert("wid".to_string(), json!(uin_str));
                    if !cred.openid.is_empty() {
                        obj.insert("openid".to_string(), json!(cred.openid));
                    }
                }
            }
        }

        comm
    }

    /// 向官方音频流 URL 发起长连接流式下载（干净桌面 UA + Referer，带 10s 建连与 15s 分片读超时防止僵尸连接挂起）
    pub async fn open_media_stream(&self, url: &str) -> Result<reqwest::Response, String> {
        let resp = self
            .stream_http_client()
            .get(url)
            .header(USER_AGENT, DESKTOP_USER_AGENT)
            .header(REFERER, "https://y.qq.com/")
            .timeout(Duration::from_secs(600))
            .send()
            .await
            .map_err(|e| format!("连接官方音频流失败: {e}"))?;

        if !resp.status().is_success() {
            eprintln!("[api/stream] audio stream returned http={}", resp.status());
            return Err(format!("官方音频流返回状态码 {}", resp.status()));
        }
        Ok(resp)
    }

    /// 通过 Rust 侧代理拉取受信任官方域名图片字节（用于封面磁盘缓存，规避防盗链）
    pub async fn download_image_bytes(&self, url: &str) -> Result<(Vec<u8>, String), String> {
        let resp = self
            .http_client()
            .get(url)
            .header(REFERER, "https://y.qq.com/")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| format!("拉取封面图片失败: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("封面图片返回状态码 {}", resp.status()));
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
            .map_err(|e| format!("读取封面字节失败: {e}"))?;
        if bytes.is_empty() {
            return Err("封面图片为空".to_string());
        }
        Ok((bytes.to_vec(), content_type))
    }

    /// 带基础凭据 Cookie 发起官方只读 GET JSON（用于兼容部分传统歌单与资料接口）
    pub async fn get_json_with_cred(
        &self,
        url: &str,
        credential: Option<&Credential>,
    ) -> Result<Value, String> {
        let mut req = self
            .http_client()
            .get(url)
            .header(REFERER, "https://y.qq.com/");
        if let Some(cred) = credential {
            if cred.has_key() {
                req = req.header(COOKIE, cred.build_cookie_header());
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("请求接口失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("接口返回 HTTP {}", resp.status()));
        }
        let text = resp
            .text()
            .await
            .map_err(|e| format!("读取响应失败: {e}"))?;
        serde_json::from_str::<Value>(&text).map_err(|e| format!("解析 JSON 失败: {e}"))
    }

    /// 通用 `musicu.fcg` 签名 RPC 调用（`u.y.qq.com`）
    pub async fn post_musicu(
        &self,
        payload: &Value,
        credential: Option<&Credential>,
    ) -> Result<Value, String> {
        let raw = self
            .post_musicu_endpoint(MUSICU_ENDPOINT, payload, credential)
            .await?;
        Ok(raw.json)
    }

    /// 向 `u6.y.qq.com/cgi-bin/musicu.fcg` 发起严格逐字节签名 RPC（用于取流与写操作）
    pub async fn post_musicu_u6(
        &self,
        payload: &Value,
        credential: Option<&Credential>,
    ) -> Result<MusicuRawResponse, String> {
        match self
            .post_musicu_endpoint(MUSICU_U6_ENDPOINT, payload, credential)
            .await
        {
            Ok(raw) => Ok(raw),
            Err(first_err) => {
                eprintln!("[api/client] u6 musicu failed ({first_err}), falling back to u.y.qq.com");
                self.post_musicu_endpoint(MUSICU_ENDPOINT, payload, credential)
                    .await
            }
        }
    }

    async fn post_musicu_endpoint(
        &self,
        endpoint: &str,
        payload: &Value,
        credential: Option<&Credential>,
    ) -> Result<MusicuRawResponse, String> {
        // 严格只序列化一次：zzc_sign 的输入与最终发送的 POST Body 字节 100% 一致
        let body_str = serde_json::to_string(payload)
            .map_err(|e| format!("序列化 musicu 请求体失败: {e}"))?;
        let signature = zzc_sign(&body_str);
        let url = format!("{endpoint}?sign={signature}");

        let mut req = self
            .http_client()
            .post(url)
            .header("Content-Type", "application/json; charset=utf-8")
            .body(body_str);

        if let Some(cred) = credential {
            if cred.has_key() {
                req = req.header(COOKIE, cred.build_cookie_header());
            }
        }

        let resp = req
            .send()
            .await
            .map_err(|e| format!("请求 QQ 音乐接口失败: {e}"))?;

        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("读取 QQ 音乐响应失败: {e}"))?;
        let body_len = bytes.len();

        if !status.is_success() {
            eprintln!("[api/client] musicu non-2xx http={} bytes={body_len}", status.as_u16());
            return Err(format!("QQ 音乐接口返回 HTTP 状态码 {status}"));
        }

        if body_len == 0 {
            eprintln!("[api/client] musicu empty response body http={}", status.as_u16());
            return Err("QQ 音乐接口返回空响应体 (0 bytes)".to_string());
        }

        let json = serde_json::from_slice::<Value>(&bytes).map_err(|e| {
            eprintln!(
                "[api/client] musicu invalid json http={} bytes={body_len}: {e}",
                status.as_u16()
            );
            format!("解析 QQ 音乐响应 JSON 失败: {e}")
        })?;

        Ok(MusicuRawResponse {
            http_status: status.as_u16(),
            body_len,
            json,
        })
    }

    /// 专用于 `musics.fcg?sign=...&encoding=ag-1` 加密通道（如 `dirId = 201` 我喜欢红心增删）：
    /// 1. 基于同一份未加密 JSON 串先计算 `zzc_sign`，再通过 AES-128-GCM `encode_ag1_request` 加密发送；
    /// 2. 关闭自动重定向（防止重定向丢失或泄漏 Cookie），独立 10 秒超时；
    /// 3. 响应二进制经 `decode_ag1_response`（循环 XOR + `from_utf8_lossy`）还原后再严格 `serde_json::from_str` 解析。
    pub async fn call_musics_ag1(
        &self,
        payload: &Value,
        credential: Option<&Credential>,
    ) -> Result<MusicuRawResponse, String> {
        let body_str = serde_json::to_string(payload)
            .map_err(|e| format!("序列化 musics 请求体失败: {e}"))?;
        let signature = zzc_sign(&body_str);
        let encoded_body = encode_ag1_request(body_str.as_bytes())?;
        let url = format!("{MUSICS_U6_ENDPOINT}?sign={signature}&encoding=ag-1");

        // 关闭自动重定向 + 10 秒超时 + 合法 y.qq.com Referer，同时遵守当前网络代理配置
        let client = self.build_custom_client(10, true, true)?;
        let mut req = client
            .post(url)
            .header(ORIGIN, "https://y.qq.com")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(encoded_body);

        if let Some(cred) = credential {
            if cred.has_key() {
                req = req.header(COOKIE, cred.build_cookie_header());
            }
        }

        let resp = req
            .send()
            .await
            .map_err(|e| format!("请求 QQ 音乐 AG1 接口失败: {e}"))?;

        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("读取 QQ 音乐 AG1 响应失败: {e}"))?;
        let body_len = bytes.len();

        if !status.is_success() {
            eprintln!(
                "[api/client] musics ag-1 non-2xx http={} bytes={body_len}",
                status.as_u16()
            );
            return Err(format!("QQ 音乐 AG1 接口返回 HTTP 状态码 {status}"));
        }

        if body_len == 0 {
            eprintln!(
                "[api/client] musics ag-1 empty response body http={}",
                status.as_u16()
            );
            return Err("QQ 音乐 AG1 接口返回空响应体 (0 bytes)".to_string());
        }

        let decoded_text = decode_ag1_response(&bytes);
        let json = match serde_json::from_str::<Value>(&decoded_text) {
            Ok(val) => val,
            Err(first_err) => {
                // 极端情况下若服务端直接回传明文 JSON 错误体，尝试 lossy 明文兜底解析
                let plain_lossy = String::from_utf8_lossy(&bytes);
                if plain_lossy.trim_start().starts_with('{') {
                    serde_json::from_str::<Value>(&plain_lossy).map_err(|_| {
                        eprintln!(
                            "[api/client] musics ag-1 invalid json http={} bytes={body_len}: {first_err}",
                            status.as_u16()
                        );
                        format!("解析 QQ 音乐 AG1 响应 JSON 失败: {first_err}")
                    })?
                } else {
                    eprintln!(
                        "[api/client] musics ag-1 invalid json http={} bytes={body_len}: {first_err}",
                        status.as_u16()
                    );
                    return Err(format!("解析 QQ 音乐 AG1 响应 JSON 失败: {first_err}"));
                }
            }
        };

        Ok(MusicuRawResponse {
            http_status: status.as_u16(),
            body_len,
            json,
        })
    }

    /// 使用 QQ 互联 OAuth `code` 换取正式 QQ 音乐凭证
    pub async fn exchange_qq_code(&self, code: &str) -> Result<Credential, String> {
        let payload = json!({
            "comm": {
                "g_tk": 5381,
                "platform": "yqq",
                "ct": 24,
                "cv": 0,
                "tmeAppID": "qqmusic",
                "tmeLoginType": "2",
                "QIMEI36": self.qimei,
            },
            "req": {
                "module": "QQConnectLogin.LoginServer",
                "method": "QQLogin",
                "param": {
                    "code": code
                }
            }
        });

        let resp = self.post_musicu(&payload, None).await?;
        let top_code = resp.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let req_code = resp.pointer("/req/code").and_then(Value::as_i64).unwrap_or(-1);
        eprintln!("[auth][qq] exchange musicu top_code={top_code} req_code={req_code}");
        parse_login_credential_response(&resp, LoginType::Qq, None)
    }

    /// 使用微信扫码授权 `wx_code` 换取正式 QQ 音乐凭证
    pub async fn exchange_wechat_code(&self, wx_code: &str) -> Result<Credential, String> {
        let payload = json!({
            "comm": {
                "tmeAppID": "qqmusic",
                "tmeLoginType": "1",
                "ct": 11,
                "cv": "13020508",
                "v": "13020508",
                "format": "json",
                "inCharset": "utf-8",
                "outCharset": "utf-8",
                "QIMEI36": self.qimei,
            },
            "req": {
                "module": "music.login.LoginServer",
                "method": "Login",
                "param": {
                    "code": wx_code,
                    "strAppid": WECHAT_APPID
                }
            }
        });

        let resp = self.post_musicu(&payload, None).await?;
        let top_code = resp.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let req_code = resp.pointer("/req/code").and_then(Value::as_i64).unwrap_or(-1);
        eprintln!("[auth][wx] exchange musicu top_code={top_code} req_code={req_code}");
        parse_login_credential_response(&resp, LoginType::Wechat, None)
    }

    /// 使用已有 `refresh_key` / `musickey` 静默续期凭证
    /// 严格区分整数型 `musicid` 与字符串型 `str_musicid`
    pub async fn refresh_credential(&self, current: &Credential) -> Result<Credential, String> {
        if !current.can_refresh() {
            return Err("当前凭证缺少续期密钥，请重新扫码登录".to_string());
        }

        let str_musicid = current.effective_uin_string();
        let numeric_musicid: u64 = if current.musicid > 0 {
            current.musicid
        } else {
            str_musicid.parse::<u64>().unwrap_or(0)
        };

        let payload = json!({
            "comm": self.build_auth_comm(Some(current)),
            "req": {
                "module": "music.login.LoginServer",
                "method": "Login",
                "param": {
                    "openid": current.openid,
                    "refresh_key": current.refresh_key,
                    "refresh_idx": current.refresh_idx,
                    "access_token": current.musickey,
                    "expired_in": 0,
                    "musicid": numeric_musicid,
                    "musickey": current.musickey,
                    "str_musicid": str_musicid,
                    "onlyNeedAccessToken": 0,
                    "refresh_type": 0,
                    "loginMode": 2
                }
            }
        });

        let raw = self.post_musicu_u6(&payload, Some(current)).await?;
        parse_login_credential_response(&raw.json, current.login_type, Some(current))
    }

    /// 批量拉取已登录用户的真实昵称、头像、绿钻与 VIP 权益信息，并代理缓存头像防止防盗链裂图
    pub async fn fetch_user_profile(
        &self,
        credential: &Credential,
        covers_cache_dir: Option<&Path>,
    ) -> Result<FetchedUserInfo, String> {
        let uin_str = credential.effective_uin_string();
        let numeric_uin: u64 = if credential.musicid > 0 {
            credential.musicid
        } else {
            uin_str.parse::<u64>().unwrap_or(0)
        };

        let mut comm = self.build_auth_comm(Some(credential));
        if let Some(obj) = comm.as_object_mut() {
            obj.insert("qq".to_string(), json!(uin_str));
        }

        let payload = json!({
            "comm": comm,
            "userInfo": {
                "module": "music.UserInfo.userInfoServer",
                "method": "GetLoginUserInfo",
                "param": {}
            },
            "vipInfo": {
                "module": "VipLogin.VipLoginInter",
                "method": "vip_login_base",
                "param": {}
            },
            "profileCard": {
                "module": "music.UserInfo.userInfoServer",
                "method": "GetUserProfile",
                "param": {
                    "uin": numeric_uin
                }
            }
        });

        let homepage_url = format!(
            "https://c6.y.qq.com/rsc/fcgi-bin/fcg_get_profile_homepage.fcg?cid=205360838&userid={uin_str}&reqfrom=1&reqtype=0&format=json"
        );

        let (musicu_res, homepage_res) = tokio::join!(
            self.post_musicu(&payload, Some(credential)),
            self.get_json_with_cred(&homepage_url, Some(credential))
        );

        let resp = musicu_res?;
        let homepage_creator = homepage_res
            .as_ref()
            .ok()
            .and_then(|v| v.pointer("/data/creator"));

        let user_code = resp
            .pointer("/userInfo/code")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        let vip_code = resp
            .pointer("/vipInfo/code")
            .and_then(Value::as_i64)
            .unwrap_or(-1);

        if is_auth_expired_code(user_code) && is_auth_expired_code(vip_code) {
            return Err("登录凭证已过期或失效".to_string());
        }

        let user_data = resp.pointer("/userInfo/data");
        let vip_data = resp.pointer("/vipInfo/data");
        let card_data = resp.pointer("/profileCard/data");

        let nick = first_non_empty_str(&[
            homepage_creator.and_then(|d| d.pointer("/nick")),
            user_data.and_then(|d| d.pointer("/nick")),
            user_data.and_then(|d| d.pointer("/nickname")),
            user_data.and_then(|d| d.pointer("/info/nick")),
            vip_data.and_then(|d| d.pointer("/nick")),
            vip_data.and_then(|d| d.pointer("/identity/nick")),
            card_data.and_then(|d| d.pointer("/nick")),
            card_data.and_then(|d| d.pointer("/baseInfo/nick")),
        ])
        .unwrap_or_else(|| "QQ音乐用户".to_string());

        let avatar_url = first_non_empty_str(&[
            homepage_creator.and_then(|d| d.pointer("/headpic")),
            user_data.and_then(|d| d.pointer("/headurl")),
            user_data.and_then(|d| d.pointer("/headpic")),
            user_data.and_then(|d| d.pointer("/pic")),
            user_data.and_then(|d| d.pointer("/avatar")),
            user_data.and_then(|d| d.pointer("/logo")),
            user_data.and_then(|d| d.pointer("/info/headurl")),
            user_data.and_then(|d| d.pointer("/info/headpic")),
            vip_data.and_then(|d| d.pointer("/headurl")),
            vip_data.and_then(|d| d.pointer("/headpic")),
            card_data.and_then(|d| d.pointer("/headurl")),
            card_data.and_then(|d| d.pointer("/headpic")),
            card_data.and_then(|d| d.pointer("/baseInfo/headurl")),
        ])
        .map(normalize_https_url);

        let encrypt_uin = first_non_empty_str(&[
            homepage_creator.and_then(|d| d.pointer("/encrypt_uin")),
            user_data.and_then(|d| d.pointer("/euin")),
            user_data.and_then(|d| d.pointer("/encrypt_uin")),
            vip_data.and_then(|d| d.pointer("/euin")),
        ]);

        let (vip_level, is_green_vip, vip_label) =
            extract_vip_status(vip_data, user_data, homepage_creator);

        // 在 Rust 侧代理拉取头像，缓存到本地 covers 目录并转为 Data URL，彻底避免前端外联与防盗链裂图
        let avatar_data_url = match avatar_url.as_deref() {
            Some(url) => self.fetch_and_cache_avatar(url, covers_cache_dir).await,
            None => None,
        };

        eprintln!(
            "[api/client] profile fetched: has_avatar_url={} has_avatar_data={} vip={} vip_level={} label={:?}",
            avatar_url.is_some(),
            avatar_data_url.is_some(),
            is_green_vip,
            vip_level,
            vip_label
        );

        Ok(FetchedUserInfo {
            nick,
            avatar_url,
            avatar_data_url,
            vip_level,
            is_green_vip,
            vip_label,
            encrypt_uin,
        })
    }

    async fn fetch_and_cache_avatar(
        &self,
        url: &str,
        covers_cache_dir: Option<&Path>,
    ) -> Option<String> {
        let is_wx_qlogo = url.contains("qlogo.cn");

        // 微信头像 CDN（thirdwx.qlogo.cn）有时拒绝外部 Referer，优先无 Referer 请求，失败后再试带 Referer
        let mut resp = if is_wx_qlogo {
            self.fetch_avatar_response(url, false).await
        } else {
            self.fetch_avatar_response(url, true).await
        };

        if resp.is_none() {
            resp = self.fetch_avatar_response(url, is_wx_qlogo).await;
        }

        let (bytes, content_type) = resp?;
        if bytes.is_empty() || bytes.len() > MAX_AVATAR_BYTES {
            return None;
        }

        let (mime, ext) = detect_image_mime(&bytes, &content_type);
        if let Some(dir) = covers_cache_dir {
            let _ = fs::create_dir_all(dir);
            let target = dir.join(format!("user-avatar.{ext}"));
            let _ = fs::write(target, &bytes);
        }

        let encoded = BASE64_STANDARD.encode(&bytes);
        Some(format!("data:{mime};base64,{encoded}"))
    }

    async fn fetch_avatar_response(
        &self,
        url: &str,
        with_yqq_referer: bool,
    ) -> Option<(Vec<u8>, String)> {
        let client = self
            .build_custom_client(15, false, with_yqq_referer)
            .ok()?;
        let resp = client.get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let bytes = resp.bytes().await.ok()?;
        Some((bytes.to_vec(), content_type))
    }
}

fn parse_login_credential_response(
    resp: &Value,
    default_login_type: LoginType,
    fallback: Option<&Credential>,
) -> Result<Credential, String> {
    let req_node = resp
        .get("req")
        .or_else(|| resp.get("req_0"))
        .ok_or_else(|| "登录接口返回数据结构异常（缺少 req 字段）".to_string())?;

    let req_code = req_node.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if req_code != 0 {
        let err_msg = req_node
            .pointer("/data/errMsg")
            .or_else(|| req_node.pointer("/data/msg"))
            .and_then(Value::as_str)
            .unwrap_or("请重新扫码重试");
        return Err(format!("换取音乐凭证失败（code={req_code}）：{err_msg}"));
    }

    let data = req_node
        .get("data")
        .ok_or_else(|| "登录接口未返回凭证数据".to_string())?;

    let musickey = first_non_empty_str(&[data.get("musickey"), data.get("musicKey")])
        .or_else(|| fallback.map(|c| c.musickey.clone()))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "登录响应中缺少有效会话密钥".to_string())?;

    let str_musicid = first_non_empty_str(&[data.get("str_musicid"), data.get("uin")])
        .or_else(|| {
            data.get("musicid")
                .and_then(Value::as_u64)
                .map(|id| id.to_string())
        })
        .or_else(|| fallback.map(|c| c.effective_uin_string()))
        .unwrap_or_default();

    let musicid = data
        .get("musicid")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .or_else(|| str_musicid.parse::<u64>().ok())
        .or_else(|| fallback.map(|c| c.musicid))
        .unwrap_or(0);

    let refresh_key = first_non_empty_str(&[data.get("refresh_key"), data.get("refreshKey")])
        .or_else(|| fallback.map(|c| c.refresh_key.clone()))
        .unwrap_or_default();

    let refresh_idx = data
        .get("refresh_idx")
        .and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
        .or_else(|| fallback.map(|c| c.refresh_idx.clone()))
        .unwrap_or_else(|| "1".to_string());

    let openid = first_non_empty_str(&[data.get("openid")])
        .or_else(|| fallback.map(|c| c.openid.clone()))
        .unwrap_or_default();

    let unionid = first_non_empty_str(&[data.get("unionid")])
        .or_else(|| fallback.map(|c| c.unionid.clone()))
        .unwrap_or_default();

    let encrypt_uin = first_non_empty_str(&[
        data.get("encryptUin"),
        data.get("encrypt_uin"),
        data.get("euin"),
    ])
    .or_else(|| fallback.map(|c| c.encrypt_uin.clone()))
    .unwrap_or_default();

    let login_type = match data.get("loginType").and_then(Value::as_i64) {
        Some(1) => LoginType::Wechat,
        Some(2) => LoginType::Qq,
        _ => default_login_type,
    };

    let expired_in = data
        .get("expired_in")
        .and_then(Value::as_i64)
        .unwrap_or(86_400 * 3);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let expires_at = if expired_in > 0 {
        now + expired_in
    } else {
        now + 86_400 * 3
    };

    Ok(Credential {
        login_type,
        musicid,
        str_musicid: if str_musicid.is_empty() && musicid > 0 {
            musicid.to_string()
        } else {
            str_musicid
        },
        musickey,
        refresh_key,
        refresh_idx,
        openid,
        unionid,
        encrypt_uin,
        expires_at,
    })
}

pub fn is_auth_expired_code(code: i64) -> bool {
    // 明确将 80105 / 2000 归类为业务/签名错误，绝不误判为登录过期而清除账号凭证
    matches!(code, 1000 | 104401 | -1000 | 401)
}

fn extract_vip_status(
    vip_data: Option<&Value>,
    user_data: Option<&Value>,
    homepage_creator: Option<&Value>,
) -> (u32, bool, Option<String>) {
    let super_vip = read_flag(vip_data, "/identity/super_vip")
        || read_flag(vip_data, "/identity/huge_vip")
        || read_flag(vip_data, "/identity/super_green_flag")
        || read_flag(vip_data, "/super_vip")
        || read_flag(vip_data, "/svip_flag")
        || read_flag(vip_data, "/super_green_flag")
        || read_flag(vip_data, "/huge_vip")
        || read_flag(user_data, "/svip")
        || read_flag(user_data, "/super_vip")
        || read_flag(homepage_creator, "/vipinfo/super_vip")
        || read_flag(homepage_creator, "/vipinfo/svip");

    let luxury_green = read_flag(vip_data, "/identity/luxury_flag")
        || read_flag(vip_data, "/luxury_flag")
        || read_flag(vip_data, "/year_flag")
        || read_flag(vip_data, "/eight_vip")
        || read_flag(homepage_creator, "/vipinfo/luxury_flag")
        || read_flag(homepage_creator, "/vipinfo/year_flag");

    let green_flag = read_flag(vip_data, "/identity/vip_flag")
        || read_flag(vip_data, "/identity/green_flag")
        || read_flag(vip_data, "/identity/music_vip")
        || read_flag(vip_data, "/vip_flag")
        || read_flag(vip_data, "/green_flag")
        || read_flag(vip_data, "/music_flag")
        || read_flag(vip_data, "/music_vip")
        || read_flag(vip_data, "/is_vip")
        || read_flag(vip_data, "/vip")
        || read_flag(user_data, "/vip")
        || read_flag(user_data, "/is_vip")
        || read_flag(user_data, "/vip_flag")
        || read_flag(user_data, "/music_vip")
        || read_flag(user_data, "/green_vip")
        || read_flag(user_data, "/vip_info/is_vip")
        || read_flag(user_data, "/vip_info/green_flag")
        || read_flag(homepage_creator, "/vipinfo/vip")
        || read_flag(homepage_creator, "/vipinfo/is_vip")
        || read_flag(homepage_creator, "/vipinfo/green_flag")
        || read_flag(homepage_creator, "/vipinfo/music_flag")
        || read_flag(homepage_creator, "/is_vip")
        || read_flag(homepage_creator, "/vip")
        || super_vip
        || luxury_green;

    let level = first_u32(&[
        vip_data.and_then(|d| d.pointer("/music_level")),
        vip_data.and_then(|d| d.pointer("/identity/music_level")),
        vip_data.and_then(|d| d.pointer("/identity/vip_level")),
        vip_data.and_then(|d| d.pointer("/green_level")),
        vip_data.and_then(|d| d.pointer("/level")),
        vip_data.and_then(|d| d.pointer("/vip_level")),
        user_data.and_then(|d| d.pointer("/vip_level")),
        user_data.and_then(|d| d.pointer("/vip_info/level")),
        homepage_creator.and_then(|d| d.pointer("/vipinfo/level")),
        homepage_creator.and_then(|d| d.pointer("/vipinfo/music_level")),
    ])
    .unwrap_or(0);

    let has_vip_icon = first_non_empty_str(&[
        vip_data.and_then(|d| d.pointer("/identity/huge_vip_icon")),
        vip_data.and_then(|d| d.pointer("/identity/vip_icon")),
        vip_data.and_then(|d| d.pointer("/identity/music_vip_icon")),
        homepage_creator.and_then(|d| d.pointer("/vipinfo/icon")),
    ])
    .is_some();

    let is_green_vip = green_flag || level > 0 || has_vip_icon;

    let label = if super_vip {
        Some("SVIP".to_string())
    } else if luxury_green {
        Some("豪华绿钻".to_string())
    } else if is_green_vip {
        Some("绿钻".to_string())
    } else {
        None
    };

    (level, is_green_vip, label)
}

fn read_flag(root: Option<&Value>, ptr: &str) -> bool {
    let Some(val) = root.and_then(|r| r.pointer(ptr)) else {
        return false;
    };
    val.as_bool()
        .or_else(|| val.as_i64().map(|n| n > 0))
        .unwrap_or(false)
}

fn first_u32(candidates: &[Option<&Value>]) -> Option<u32> {
    for c in candidates.iter().flatten() {
        if let Some(n) = c.as_u64() {
            if n > 0 {
                return Some(n as u32);
            }
        }
        if let Some(s) = c.as_str() {
            if let Ok(n) = s.parse::<u32>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn first_non_empty_str(candidates: &[Option<&Value>]) -> Option<String> {
    for c in candidates.iter().flatten() {
        if let Some(s) = c.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn normalize_https_url(url: String) -> String {
    if let Some(rest) = url.strip_prefix("//") {
        format!("https://{rest}")
    } else if let Some(rest) = url.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        url
    }
}

pub fn detect_image_mime(bytes: &[u8], content_type: &str) -> (&'static str, &'static str) {
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47]) || content_type.contains("png") {
        ("image/png", "png")
    } else if bytes.starts_with(b"RIFF") && bytes.len() > 12 && &bytes[8..12] == b"WEBP" {
        ("image/webp", "webp")
    } else {
        ("image/jpeg", "jpg")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_network_proxy_configs_accurately() {
        assert!(NetworkProxyConfig {
            mode: NetworkProxyMode::System,
            custom_url: String::new(),
        }
        .validated()
        .is_ok());

        assert!(NetworkProxyConfig {
            mode: NetworkProxyMode::Direct,
            custom_url: String::new(),
        }
        .validated()
        .is_ok());

        let http_ok = NetworkProxyConfig {
            mode: NetworkProxyMode::Custom,
            custom_url: "  http://127.0.0.1:7890  ".to_string(),
        }
        .validated()
        .expect("http proxy should pass");
        assert_eq!(http_ok.custom_url, "http://127.0.0.1:7890");

        let socks_ok = NetworkProxyConfig {
            mode: NetworkProxyMode::Custom,
            custom_url: "socks5://127.0.0.1:7891".to_string(),
        }
        .validated()
        .expect("socks5 proxy should pass");
        assert_eq!(socks_ok.custom_url, "socks5://127.0.0.1:7891");

        assert!(NetworkProxyConfig {
            mode: NetworkProxyMode::Custom,
            custom_url: String::new(),
        }
        .validated()
        .is_err());

        assert!(NetworkProxyConfig {
            mode: NetworkProxyMode::Custom,
            custom_url: "ftp://127.0.0.1:21".to_string(),
        }
        .validated()
        .is_err());

        assert!(NetworkProxyConfig {
            mode: NetworkProxyMode::Custom,
            custom_url: "http://127.0.0.1:7890 bad".to_string(),
        }
        .validated()
        .is_err());
    }

    #[test]
    fn hot_rebuilds_reqwest_client_across_proxy_modes() {
        let client = QqMusicClient::new(
            "test-qimei".to_string(),
            "1234567890".to_string(),
            NetworkProxyConfig::default(),
        )
        .expect("init client");

        client
            .apply_proxy_config(NetworkProxyConfig {
                mode: NetworkProxyMode::Direct,
                custom_url: String::new(),
            })
            .expect("switch to direct");
        assert_eq!(client.proxy_config().mode, NetworkProxyMode::Direct);

        client
            .apply_proxy_config(NetworkProxyConfig {
                mode: NetworkProxyMode::Custom,
                custom_url: "socks5://127.0.0.1:7891".to_string(),
            })
            .expect("switch to socks5");
        assert_eq!(client.proxy_config().mode, NetworkProxyMode::Custom);
        assert_eq!(client.proxy_config().custom_url, "socks5://127.0.0.1:7891");
    }
}

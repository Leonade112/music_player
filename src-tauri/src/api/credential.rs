//! QQ 音乐账号凭证与用户资料强类型模型（敏感字段严格脱敏，绝不打印明文）。

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum LoginType {
    Wechat,
    Qq,
}

impl LoginType {
    pub fn tme_login_type(self) -> u8 {
        match self {
            Self::Wechat => 1,
            Self::Qq => 2,
        }
    }

    pub fn tme_login_type_str(self) -> &'static str {
        match self {
            Self::Wechat => "1",
            Self::Qq => "2",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Wechat => "微信登录",
            Self::Qq => "QQ 登录",
        }
    }
}

/// 敏感账号凭证（仅在 Rust 后端内存与本地 SQLite 中持有，严禁暴露给前端或打印明文日志）
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credential {
    pub login_type: LoginType,
    /// 注意：部分 `musicu.fcg` 鉴权与刷新接口严格要求整数类型 `musicid`
    pub musicid: u64,
    /// 对应字符串类型的 `str_musicid` / Cookie `uin`
    pub str_musicid: String,
    pub musickey: String,
    pub refresh_key: String,
    pub refresh_idx: String,
    pub openid: String,
    pub unionid: String,
    pub encrypt_uin: String,
    /// Unix 秒级过期时间戳（0 表示未知）
    pub expires_at: i64,
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credential")
            .field("login_type", &self.login_type)
            .field("musicid", &self.musicid)
            .field("musickey", &"[REDACTED]")
            .field("refresh_key", &"[REDACTED]")
            .field("openid", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl Credential {
    pub fn has_key(&self) -> bool {
        !self.musickey.trim().is_empty() && (self.musicid > 0 || !self.str_musicid.trim().is_empty())
    }

    pub fn can_refresh(&self) -> bool {
        !self.refresh_key.trim().is_empty() && !self.musickey.trim().is_empty()
    }

    pub fn is_near_expiry(&self) -> bool {
        if self.expires_at <= 0 {
            return false;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        // 距离过期不足 6 小时则触发静默续期
        self.expires_at - now < 6 * 3600
    }

    pub fn effective_uin_string(&self) -> String {
        if !self.str_musicid.trim().is_empty() {
            self.str_musicid.clone()
        } else {
            self.musicid.to_string()
        }
    }

    pub fn build_cookie_header(&self) -> String {
        let uin = self.effective_uin_string();
        let mut parts = vec![
            format!("uin={uin}"),
            format!("qqmusic_uin={uin}"),
            format!("qqmusic_key={}", self.musickey),
            format!("qm_keyst={}", self.musickey),
            format!("tmeLoginType={}", self.login_type.tme_login_type()),
        ];
        if self.login_type == LoginType::Wechat {
            parts.push(format!("wxuin={uin}"));
        }
        if !self.encrypt_uin.is_empty() {
            parts.push(format!("euin={}", self.encrypt_uin));
        }
        if !self.openid.is_empty() {
            parts.push(format!("wxopenid={}", self.openid));
            parts.push(format!("openid={}", self.openid));
        }
        if !self.unionid.is_empty() {
            parts.push(format!("wxunionid={}", self.unionid));
        }
        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wechat_cookie_header_contains_full_playback_tickets() {
        let cred = Credential {
            login_type: LoginType::Wechat,
            musicid: 1152921504606846976,
            str_musicid: "1152921504606846976".into(),
            musickey: "W_X_MOCK_KEY".into(),
            refresh_key: "MOCK_REFRESH".into(),
            refresh_idx: "1".into(),
            openid: "oMockOpenId".into(),
            unionid: "oMockUnionId".into(),
            encrypt_uin: "oMockEuin".into(),
            expires_at: 0,
        };
        let cookie = cred.build_cookie_header();
        assert!(cookie.contains("uin=1152921504606846976"));
        assert!(cookie.contains("qqmusic_uin=1152921504606846976"));
        assert!(cookie.contains("wxuin=1152921504606846976"));
        assert!(cookie.contains("qqmusic_key=W_X_MOCK_KEY"));
        assert!(cookie.contains("qm_keyst=W_X_MOCK_KEY"));
        assert!(cookie.contains("tmeLoginType=1"));
        assert!(cookie.contains("wxopenid=oMockOpenId"));
        assert!(cookie.contains("openid=oMockOpenId"));
        assert!(cookie.contains("euin=oMockEuin"));
    }
}

/// SQLite 持久化的完整账号记录
#[derive(Debug, Clone)]
pub struct StoredCredentialRecord {
    pub credential: Credential,
    pub nick: String,
    pub avatar_url: Option<String>,
    pub avatar_data_url: Option<String>,
    pub vip_level: u32,
    pub is_green_vip: bool,
    pub vip_label: Option<String>,
}

/// 暴露给前端的非敏感用户资料（不含任何 Cookie / Key）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserProfile {
    pub login_type: LoginType,
    /// 使用字符串保留完整 `str_musicid`，避免超过 JS 安全整数（2^53 - 1）导致精度丢失
    pub str_musicid: String,
    pub nick: String,
    pub avatar_url: Option<String>,
    /// Rust 代理拉取并缓存的头像 Data URL，彻底规避防盗链裂图与前端外联请求
    pub avatar_data_url: Option<String>,
    pub vip_level: u32,
    pub is_green_vip: bool,
    pub vip_label: Option<String>,
}

impl StoredCredentialRecord {
    pub fn to_user_profile(&self) -> UserProfile {
        UserProfile {
            login_type: self.credential.login_type,
            str_musicid: self.credential.effective_uin_string(),
            nick: if self.nick.trim().is_empty() {
                "QQ音乐用户".to_string()
            } else {
                self.nick.clone()
            },
            avatar_url: self.avatar_url.clone(),
            avatar_data_url: self.avatar_data_url.clone(),
            vip_level: self.vip_level,
            is_green_vip: self.is_green_vip,
            vip_label: self.vip_label.clone(),
        }
    }
}

/// 纳入 `AppSnapshot` 的登录状态快照（关闭/重建 WebView 秒级恢复）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStateSnapshot {
    pub logged_in: bool,
    pub validating: bool,
    pub profile: Option<UserProfile>,
    pub notice: Option<String>,
}

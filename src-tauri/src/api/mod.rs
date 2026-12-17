//! Step 3 & Step 4 QQ 音乐官方协议客户端、请求签名、双通道扫码登录与全量在线曲库层。
//!
//! - `sign`: 纯 Rust `zzc_sign` 请求签名算法与 Hash33 令牌算法
//! - `ag1`: `musics.fcg?encoding=ag-1` AES-128-GCM 请求加密与循环 XOR 响应解码
//! - `credential`: 强类型 `Credential`、`UserProfile` 与脱敏日志保护
//! - `client`: 基于 `reqwest` (`rustls-tls`) 的 `musicu.fcg` / `musics.fcg` RPC、凭证续期与用户资料/流代理
//! - `auth`: 微信/QQ 扫码状态机与 `CancellationToken` 安全取消轮询管理
//! - `cover`: `qmcover` 自定义异步协议与封面本地磁盘缓存
//! - `media`: 官方 `CgiGetVkey` 音质降级解析与通用歌曲模型解析
//! - `recommend`: 首页每日推荐、私人漫游/猜你喜欢、推荐歌单与新歌首发
//! - `search`: 桌面端单曲/歌单/专辑/歌手分页搜索与热词
//! - `library`: 个人“我喜欢”/自建/收藏歌单、歌单/专辑/歌手详情与官方红心同步

pub mod ag1;
pub mod auth;
pub mod client;
pub mod cover;
pub mod credential;
pub mod library;
pub mod media;
pub mod radio;
pub mod recommend;
pub mod search;
pub mod sign;

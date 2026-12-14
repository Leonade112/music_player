import { useEffect, useRef, useState } from "react";
import {
  Clock3,
  Compass,
  HardDrive,
  Heart,
  Home,
  ListMusic,
  LogOut,
  Moon,
  Music2,
  Plus,
  Radio,
  RefreshCw,
  Search,
  Settings,
  SlidersHorizontal,
  Sun,
  UserRound,
} from "lucide-react";

import { useAppStore } from "../stores/useAppStore";
import { getSoftCoverBackground } from "../utils/artwork";
import { CoverImage } from "./CoverImage";

export function Sidebar() {
  const activeRoute = useAppStore((s) => s.activeRoute);
  const localSubView = useAppStore((s) => s.localSubView);
  const playlists = useAppStore((s) => s.playlists);
  const queue = useAppStore((s) => s.queue);
  const favoritesCount = useAppStore((s) => s.favoritesCount);
  const localTracksCount = useAppStore((s) => s.localTracksCount);
  const theme = useAppStore((s) => s.theme);

  const navigateTo = useAppStore((s) => s.navigateTo);
  const setLocalSubView = useAppStore((s) => s.setLocalSubView);
  const playRandomFromFavorites = useAppStore((s) => s.playRandomFromFavorites);
  const playRandomFromPlaylist = useAppStore((s) => s.playRandomFromPlaylist);
  const syncUserLibrary = useAppStore((s) => s.syncUserLibrary);
  const openCreatePlaylistModal = useAppStore((s) => s.openCreatePlaylistModal);
  const toggleTheme = useAppStore((s) => s.toggleTheme);
  const toggleAudioSettingsOpen = useAppStore((s) => s.toggleAudioSettingsOpen);
  const audioSettingsOpen = useAppStore((s) => s.audioSettingsOpen);
  const auth = useAppStore((s) => s.auth);
  const setLoginModalOpen = useAppStore((s) => s.setLoginModalOpen);
  const refreshAuthSession = useAppStore((s) => s.refreshAuthSession);
  const logoutAuth = useAppStore((s) => s.logoutAuth);

  const [playlistTab, setPlaylistTab] = useState<"created" | "collected">("created");
  const [accountMenuOpen, setAccountMenuOpen] = useState(false);
  const accountWrapRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!accountMenuOpen) return;
    const handleOutside = (event: MouseEvent) => {
      if (accountWrapRef.current && !accountWrapRef.current.contains(event.target as Node)) {
        setAccountMenuOpen(false);
      }
    };
    const handleKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopImmediatePropagation();
        setAccountMenuOpen(false);
      }
    };
    window.addEventListener("mousedown", handleOutside);
    window.addEventListener("keydown", handleKey, true);
    return () => {
      window.removeEventListener("mousedown", handleOutside);
      window.removeEventListener("keydown", handleKey, true);
    };
  }, [accountMenuOpen]);

  const createdPlaylists = playlists.filter((pl) => !pl.isCollected);
  const collectedPlaylists = playlists.filter((pl) => pl.isCollected);
  const visiblePlaylists =
    playlistTab === "created" ? createdPlaylists : collectedPlaylists;

  const handleOpenDiscoverPlaylists = async () => {
    if (createdPlaylists.length > 0) {
      await navigateTo({ kind: "playlist", id: createdPlaylists[0].id });
    } else if (playlists.length > 0) {
      await navigateTo({ kind: "playlist", id: playlists[0].id });
    } else {
      await navigateTo({ kind: "discover" });
    }
  };

  const isDiscoverActive = localSubView === null && activeRoute.kind === "discover";
  const isPlaylistActive = localSubView === null && activeRoute.kind === "playlist";
  const isRadioActive = localSubView === null && activeRoute.kind === "radio";
  const isSearchActive = localSubView === null && activeRoute.kind === "search";
  const isFavoritesActive = localSubView === null && activeRoute.kind === "favorites";
  const isLocalCacheActive = localSubView === null && activeRoute.kind === "localCache";

  return (
    <aside className="sidebar">
      {/* 顶部去框化账号区（保留拖拽热区） */}
      <div className="sidebar-account-row" data-tauri-drag-region ref={accountWrapRef}>
        {auth.loggedIn && auth.profile ? (
          <div className="account-popover-anchor">
            <button
              type="button"
              className="account-trigger logged-in"
              title={`${auth.profile.nick}（点击管理登录态）`}
              onClick={() => setAccountMenuOpen((open) => !open)}
            >
              <span className="account-avatar">
                <CoverImage
                  src={auth.profile.avatarDataUrl}
                  alt={auth.profile.nick}
                  fallback={<UserRound size={16} strokeWidth={1.9} />}
                />
              </span>
              <span className="account-name-wrap">
                <span className="account-name">{auth.profile.nick}</span>
                {auth.profile.isGreenVip && (
                  <span className="vip-micro-badge">
                    {auth.profile.vipLabel ?? "绿钻"}
                  </span>
                )}
              </span>
            </button>

            {accountMenuOpen && (
              <div className="account-menu-popover" role="menu" aria-label="账号菜单">
                <div className="account-menu-summary">
                  <div className="account-menu-nick">{auth.profile.nick}</div>
                  <div className="account-menu-meta">
                    {auth.profile.loginType === "wechat" ? "微信登录" : "QQ 登录"}
                    {" · "}
                    {auth.profile.isGreenVip
                      ? `${auth.profile.vipLabel ?? "绿钻"}${auth.profile.vipLevel > 0 ? ` Lv.${auth.profile.vipLevel}` : ""}`
                      : "标准账号"}
                  </div>
                </div>

                <button
                  type="button"
                  role="menuitem"
                  className="account-menu-item"
                  disabled={auth.validating}
                  onClick={() => {
                    void refreshAuthSession();
                  }}
                >
                  <RefreshCw
                    size={14}
                    strokeWidth={1.85}
                    className={auth.validating ? "spin-icon" : ""}
                  />
                  <span>{auth.validating ? "正在刷新登录态…" : "刷新登录态与歌单"}</span>
                </button>

                <button
                  type="button"
                  role="menuitem"
                  className="account-menu-item danger"
                  onClick={() => {
                    setAccountMenuOpen(false);
                    void logoutAuth();
                  }}
                >
                  <LogOut size={14} strokeWidth={1.85} />
                  <span>退出登录</span>
                </button>
              </div>
            )}
          </div>
        ) : (
          <button
            type="button"
            className="account-trigger"
            title={auth.notice ?? "扫码登录个人官方 QQ 音乐账号"}
            onClick={() => setLoginModalOpen(true)}
          >
            <span className="account-avatar">
              <UserRound size={16} strokeWidth={1.9} />
            </span>
            <span className="account-name">点击登录</span>
          </button>
        )}
        <div className="sidebar-drag-filler" data-tauri-drag-region />
      </div>

      {/* 2×2 快捷宫格 */}
      <div className="shortcut-grid" role="navigation" aria-label="快捷入口">
        <button
          type="button"
          className={`shortcut-tile ${isDiscoverActive ? "active" : ""}`}
          title="推荐主页"
          aria-label="推荐主页"
          onClick={() => void navigateTo({ kind: "discover" })}
        >
          <Home size={18} strokeWidth={1.9} />
        </button>

        <button
          type="button"
          className={`shortcut-tile ${isPlaylistActive ? "active" : ""}`}
          title="发现歌单"
          aria-label="发现歌单"
          onClick={() => void handleOpenDiscoverPlaylists()}
        >
          <Compass size={18} strokeWidth={1.9} />
        </button>

        <button
          type="button"
          className={`shortcut-tile ${isRadioActive ? "active" : ""}`}
          title="电台与漫游"
          aria-label="电台与漫游"
          onClick={() => void navigateTo({ kind: "radio" })}
        >
          <Radio size={18} strokeWidth={1.9} />
        </button>

        <button
          type="button"
          className={`shortcut-tile ${isSearchActive ? "active" : ""}`}
          title="搜索"
          aria-label="搜索"
          onClick={() => void navigateTo({ kind: "search" })}
        >
          <Search size={18} strokeWidth={1.9} />
        </button>
      </div>

      <div className="sidebar-scroll">
        {/* 我的音乐 */}
        <nav className="nav-group" aria-label="我的音乐">
          <div className="nav-group-header">
            <span className="nav-group-title">我的音乐</span>
          </div>

          <button
            type="button"
            className={`nav-item ${isFavoritesActive ? "active" : ""}`}
            onClick={() => void navigateTo({ kind: "favorites" })}
            onDoubleClick={(e) => {
              e.preventDefault();
              void playRandomFromFavorites();
            }}
            title={`喜欢${favoritesCount > 0 ? ` (${favoritesCount}首)` : ""} · 双击随机播放`}
          >
            <Heart size={16} strokeWidth={1.9} />
            <span className="nav-item-text">
              <span>喜欢</span>
              <span className="nav-inline-count">· {favoritesCount}</span>
            </span>
          </button>

          <button
            type="button"
            className={`nav-item ${localSubView === "recent" ? "active" : ""}`}
            onClick={() => setLocalSubView("recent")}
          >
            <Clock3 size={16} strokeWidth={1.9} />
            <span className="nav-item-text">最近播放</span>
          </button>

          <button
            type="button"
            className={`nav-item ${isLocalCacheActive ? "active" : ""}`}
            onClick={() => void navigateTo({ kind: "localCache" })}
          >
            <HardDrive size={16} strokeWidth={1.9} />
            <span className="nav-item-text">
              <span>本地与缓存</span>
              {localTracksCount > 0 && (
                <span className="nav-inline-count">· {localTracksCount}</span>
              )}
            </span>
          </button>

          <button
            type="button"
            className={`nav-item ${localSubView === "audition" ? "active" : ""}`}
            onClick={() => setLocalSubView("audition")}
          >
            <ListMusic size={16} strokeWidth={1.9} />
            <span className="nav-item-text">
              <span>试听列表</span>
              <span className="nav-inline-count">· {queue.length}</span>
            </span>
          </button>
        </nav>

        {/* 自建歌单 | 收藏歌单 */}
        <nav className="nav-group" aria-label="歌单">
          <div className="nav-group-header">
            <div className="playlist-tabs">
              <button
                type="button"
                className={`playlist-tab-btn ${playlistTab === "created" ? "active" : ""}`}
                onClick={() => setPlaylistTab("created")}
              >
                自建歌单
              </button>
              <span className="playlist-tab-sep">|</span>
              <button
                type="button"
                className={`playlist-tab-btn ${playlistTab === "collected" ? "active" : ""}`}
                onClick={() => setPlaylistTab("collected")}
              >
                收藏歌单
              </button>
            </div>
            <div className="playlist-header-actions">
              <button
                type="button"
                className="icon-btn-sm"
                title="新建歌单"
                aria-label="新建歌单"
                onClick={() => openCreatePlaylistModal(null)}
              >
                <Plus size={14} strokeWidth={2.1} />
              </button>
              {auth.loggedIn && (
                <button
                  type="button"
                  className="icon-btn-sm"
                  title="同步个人歌单"
                  aria-label="同步个人歌单"
                  onClick={() => void syncUserLibrary()}
                >
                  <RefreshCw size={12.5} strokeWidth={2} />
                </button>
              )}
            </div>
          </div>

          {visiblePlaylists.length === 0 ? (
            <div className="sidebar-playlist-empty">
              {auth.loggedIn
                ? playlistTab === "created"
                  ? "暂无自建歌单"
                  : "暂无收藏歌单"
                : "登录后同步个人歌单"}
            </div>
          ) : (
            visiblePlaylists.map((pl) => {
              const isActive =
                localSubView === null &&
                activeRoute.kind === "playlist" &&
                activeRoute.id === pl.id;
              return (
                <button
                  key={pl.id}
                  type="button"
                  className={`nav-item playlist-nav-item ${isActive ? "active" : ""}`}
                  onClick={() => void navigateTo({ kind: "playlist", id: pl.id })}
                  onDoubleClick={(e) => {
                    e.preventDefault();
                    void playRandomFromPlaylist(pl.id, pl.name);
                  }}
                  title={`${pl.name}${pl.trackCount > 0 ? ` (${pl.trackCount}首)` : ""} · 双击随机播放`}
                >
                  <span
                    className="playlist-mini-thumb"
                    style={{ background: getSoftCoverBackground(pl.id, pl.coverAccent) }}
                  >
                    <CoverImage
                      src={pl.coverUrl}
                      fallback={<Music2 size={12} strokeWidth={2} />}
                    />
                  </span>
                  <span className="nav-item-text">{pl.name}</span>
                </button>
              );
            })
          )}
        </nav>
      </div>

      {/* 底部极简线性工具行 */}
      <div className="sidebar-tools">
        <button
          type="button"
          className="icon-btn"
          onClick={() => void toggleTheme()}
          title={theme === "light" ? "切换深色外观" : "切换浅色外观"}
          aria-label="切换外观主题"
        >
          {theme === "light" ? (
            <Moon size={16} strokeWidth={1.85} />
          ) : (
            <Sun size={16} strokeWidth={1.85} />
          )}
        </button>

        <button
          type="button"
          className={`icon-btn ${audioSettingsOpen ? "accent-active" : ""}`}
          title="音频输出与网络代理设置"
          aria-label="音频输出与网络代理设置"
          onClick={toggleAudioSettingsOpen}
        >
          <SlidersHorizontal size={16} strokeWidth={1.85} />
        </button>

        <button
          type="button"
          className="icon-btn"
          title="本地与缓存设置"
          aria-label="本地与缓存设置"
          onClick={() => void navigateTo({ kind: "localCache" })}
        >
          <Settings size={16} strokeWidth={1.85} />
        </button>
      </div>
    </aside>
  );
}

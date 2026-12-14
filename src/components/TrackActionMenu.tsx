import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  ArrowDownToLine,
  Check,
  ChevronRight,
  Copy,
  Disc3,
  FolderPlus,
  ListEnd,
  LogIn,
  Music2,
  Play,
  Plus,
  Trash2,
  UserRound,
} from "lucide-react";

import { backendBridge, isTauriRuntime } from "../services/bridge";
import { useAppStore } from "../stores/useAppStore";
import { getSoftCoverBackground } from "../utils/artwork";
import { getQualityLabel } from "../utils/format";
import { CoverImage } from "./CoverImage";

const VIEWPORT_PADDING = 10;

export function TrackActionMenu() {
  const menu = useAppStore((s) => s.trackMenu);
  const playlists = useAppStore((s) => s.playlists);
  const quality = useAppStore((s) => s.quality);
  const authLoggedIn = useAppStore((s) => s.auth.loggedIn);
  const downloadedSongMids = useAppStore((s) => s.downloadedSongMids);

  const closeTrackMenu = useAppStore((s) => s.closeTrackMenu);
  const playQueue = useAppStore((s) => s.playQueue);
  const playNextTrack = useAppStore((s) => s.playNextTrack);
  const startDownload = useAppStore((s) => s.startDownload);
  const addSongToPlaylist = useAppStore((s) => s.addSongToPlaylist);
  const removeSongFromPlaylist = useAppStore((s) => s.removeSongFromPlaylist);
  const openCreatePlaylistModal = useAppStore((s) => s.openCreatePlaylistModal);
  const setLoginModalOpen = useAppStore((s) => s.setLoginModalOpen);
  const navigateTo = useAppStore((s) => s.navigateTo);
  const pushToast = useAppStore((s) => s.pushToast);

  const menuRef = useRef<HTMLDivElement | null>(null);
  const submenuRef = useRef<HTMLDivElement | null>(null);
  const addTriggerRef = useRef<HTMLButtonElement | null>(null);
  const submenuCloseTimer = useRef<number | null>(null);

  const [coords, setCoords] = useState({ left: -9999, top: -9999 });
  const [submenuOpen, setSubmenuOpen] = useState(false);
  const [submenuCoords, setSubmenuCoords] = useState({ left: -9999, top: -9999 });
  const [memberDirIds, setMemberDirIds] = useState<Set<number>>(() => new Set());
  const [membershipLoaded, setMembershipLoaded] = useState(false);
  const [busyDirIds, setBusyDirIds] = useState<Set<number>>(() => new Set());

  const createdPlaylists = useMemo(
    () =>
      playlists.filter(
        (pl) => !pl.isCollected && pl.isOnline && pl.dirId !== null && pl.dirId > 0,
      ),
    [playlists],
  );

  // 每次菜单重新打开时重置二级子菜单与归属查询状态
  useEffect(() => {
    setSubmenuOpen(false);
    setBusyDirIds(new Set());
  }, [menu.open, menu.x, menu.y, menu.mode, menu.track?.id]);

  // 当“添加到歌单”浮层或二级子菜单展开时，从 Rust 内存/SQLite 索引实时查询该曲目已在哪些自建歌单中
  const pickerVisible = menu.open && (menu.mode === "addToPlaylist" || submenuOpen);
  const activeSongMid = menu.track?.songMid ?? null;

  useEffect(() => {
    if (!pickerVisible || !authLoggedIn || !activeSongMid || !isTauriRuntime()) {
      setMemberDirIds(new Set());
      setMembershipLoaded(false);
      return;
    }

    let cancelled = false;
    setMembershipLoaded(false);
    void backendBridge
      .playlistGetMembership(activeSongMid)
      .then((dirIds) => {
        if (cancelled) return;
        setMemberDirIds(new Set(dirIds));
        setMembershipLoaded(true);
      })
      .catch(() => {
        if (!cancelled) {
          setMembershipLoaded(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [pickerVisible, authLoggedIn, activeSongMid]);

  // 主菜单视口碰撞检测，防止超出右侧或底部
  useLayoutEffect(() => {
    if (!menu.open || !menuRef.current) return;
    const rect = menuRef.current.getBoundingClientRect();
    let left = menu.x;
    let top = menu.preferUpward ? menu.y - rect.height : menu.y;

    if (left + rect.width > window.innerWidth - VIEWPORT_PADDING) {
      left = Math.max(VIEWPORT_PADDING, window.innerWidth - rect.width - VIEWPORT_PADDING);
    }
    if (top + rect.height > window.innerHeight - VIEWPORT_PADDING) {
      top = Math.max(VIEWPORT_PADDING, window.innerHeight - rect.height - VIEWPORT_PADDING);
    }
    if (top < VIEWPORT_PADDING) {
      top = VIEWPORT_PADDING;
    }
    setCoords({ left, top });
  }, [menu.open, menu.x, menu.y, menu.mode, menu.preferUpward, createdPlaylists.length]);

  // 二级子菜单（添加到歌单）视口碰撞定位：默认展开在主菜单右侧，空间不足自动翻折到左侧
  useLayoutEffect(() => {
    if (!submenuOpen || !menuRef.current || !submenuRef.current || !addTriggerRef.current) return;
    const mainRect = menuRef.current.getBoundingClientRect();
    const triggerRect = addTriggerRef.current.getBoundingClientRect();
    const subRect = submenuRef.current.getBoundingClientRect();

    let left = mainRect.right + 6;
    if (left + subRect.width > window.innerWidth - VIEWPORT_PADDING) {
      left = Math.max(VIEWPORT_PADDING, mainRect.left - subRect.width - 6);
    }

    let top = triggerRect.top - 6;
    if (top + subRect.height > window.innerHeight - VIEWPORT_PADDING) {
      top = Math.max(VIEWPORT_PADDING, window.innerHeight - subRect.height - VIEWPORT_PADDING);
    }
    setSubmenuCoords({ left, top });
  }, [submenuOpen, createdPlaylists.length]);

  // 点击外部、Esc、窗口尺寸变化时自动关闭
  useEffect(() => {
    if (!menu.open) return;

    const handlePointerDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (menuRef.current?.contains(target) || submenuRef.current?.contains(target)) {
        return;
      }
      // 命中任何带 data-menu-trigger-id 的菜单触发按钮时跳过外部关闭，
      // 交由触发按钮自身 onClick 执行标准 Toggle（再点一次干脆收回，不再关闭后重开）
      if (target instanceof Element && target.closest("[data-menu-trigger-id]")) {
        return;
      }
      closeTrackMenu();
    };
    const handleResize = () => closeTrackMenu();

    window.addEventListener("mousedown", handlePointerDown);
    window.addEventListener("resize", handleResize);
    return () => {
      window.removeEventListener("mousedown", handlePointerDown);
      window.removeEventListener("resize", handleResize);
    };
  }, [menu.open, closeTrackMenu]);

  useEffect(() => {
    return () => {
      if (submenuCloseTimer.current !== null) {
        window.clearTimeout(submenuCloseTimer.current);
      }
    };
  }, []);

  if (!menu.open || !menu.track) return null;

  const track = menu.track;
  const isDownloaded = Boolean(track.songMid && downloadedSongMids.includes(track.songMid));
  const canWriteOnline = Boolean(track.songMid || track.songId);

  const openSubmenuNow = () => {
    if (submenuCloseTimer.current !== null) {
      window.clearTimeout(submenuCloseTimer.current);
      submenuCloseTimer.current = null;
    }
    setSubmenuOpen(true);
  };

  const scheduleCloseSubmenu = () => {
    if (submenuCloseTimer.current !== null) {
      window.clearTimeout(submenuCloseTimer.current);
    }
    submenuCloseTimer.current = window.setTimeout(() => {
      setSubmenuOpen(false);
    }, 140);
  };

  const handleTogglePlaylistMembership = async (dirId: number, playlistName: string) => {
    if (busyDirIds.has(dirId)) return;
    const wasMember = memberDirIds.has(dirId);

    setBusyDirIds((prev) => {
      const next = new Set(prev);
      next.add(dirId);
      return next;
    });
    // 乐观更新明暗与勾选状态，提供零延迟交互反馈
    setMemberDirIds((prev) => {
      const next = new Set(prev);
      if (wasMember) {
        next.delete(dirId);
      } else {
        next.add(dirId);
      }
      return next;
    });

    const ok = wasMember
      ? await removeSongFromPlaylist(dirId, playlistName, track)
      : await addSongToPlaylist(dirId, playlistName, track);

    setBusyDirIds((prev) => {
      const next = new Set(prev);
      next.delete(dirId);
      return next;
    });

    if (!ok) {
      // 失败回滚乐观状态
      setMemberDirIds((prev) => {
        const next = new Set(prev);
        if (wasMember) {
          next.add(dirId);
        } else {
          next.delete(dirId);
        }
        return next;
      });
    } else if (wasMember && menu.playlistContext?.dirId === dirId) {
      menu.playlistContext.onRemoved?.();
    }
  };

  const renderPlaylistPickerContent = () => (
    <>
      <div className="track-menu-section-label">
        <span>添加到自建歌单</span>
        {membershipLoaded && memberDirIds.size > 0 && (
          <span className="track-menu-section-meta">已在 {memberDirIds.size} 个歌单中</span>
        )}
      </div>
      {!authLoggedIn ? (
        <button
          type="button"
          className="track-menu-item"
          onClick={() => {
            closeTrackMenu();
            setLoginModalOpen(true);
          }}
        >
          <LogIn size={14} strokeWidth={1.9} />
          <span>扫码登录同步个人歌单</span>
        </button>
      ) : createdPlaylists.length === 0 ? (
        <div className="track-menu-empty">暂无自建歌单，可点击下方新建</div>
      ) : (
        <div className="track-submenu-scroll">
          {createdPlaylists.map((pl) => {
            const dirId = pl.dirId;
            const inPlaylist = dirId !== null && memberDirIds.has(dirId);
            const isBusy = dirId !== null && busyDirIds.has(dirId);
            const stateClass = membershipLoaded
              ? inPlaylist
                ? "in-playlist"
                : "not-in-playlist"
              : "";
            return (
              <button
                key={pl.id}
                type="button"
                disabled={isBusy}
                className={`track-menu-item playlist-pick-item ${stateClass}`}
                title={
                  inPlaylist
                    ? `已在「${pl.name}」中，点击移出`
                    : `点击添加到「${pl.name}」`
                }
                onClick={() => {
                  if (dirId !== null) {
                    void handleTogglePlaylistMembership(dirId, pl.name);
                  }
                }}
              >
                <span
                  className="playlist-mini-thumb"
                  style={{ background: getSoftCoverBackground(pl.id, pl.coverAccent) }}
                >
                  <CoverImage
                    src={pl.coverUrl}
                    fallback={<Music2 size={11} strokeWidth={2} />}
                  />
                </span>
                <span className="track-menu-item-label">{pl.name}</span>
                <span className="track-menu-item-count">{pl.trackCount}</span>
                <span className="playlist-pick-status" aria-hidden="true">
                  {inPlaylist ? (
                    <Check size={14} strokeWidth={2.35} className="playlist-check-icon" />
                  ) : (
                    <Plus size={13} strokeWidth={2} className="playlist-add-hint-icon" />
                  )}
                </span>
              </button>
            );
          })}
        </div>
      )}

      <div className="track-menu-divider" />

      <button
        type="button"
        className="track-menu-item accent"
        onClick={() => {
          openCreatePlaylistModal(canWriteOnline ? track : null);
        }}
      >
        <Plus size={14} strokeWidth={2} />
        <span>新建歌单并添加</span>
      </button>
    </>
  );

  // 模式 1：点击行内 ⊕ 直接弹出的“添加到歌单”浮层
  if (menu.mode === "addToPlaylist") {
    return (
      <div
        ref={menuRef}
        className="track-floating-menu playlist-picker-popover"
        style={{ left: coords.left, top: coords.top }}
        role="menu"
        aria-label="添加到歌单"
      >
        {renderPlaylistPickerContent()}
      </div>
    );
  }

  // 模式 2：行内 ··· 与右键菜单（含悬停/点击展开的二级子菜单）
  return (
    <>
      <div
        ref={menuRef}
        className="track-floating-menu"
        style={{ left: coords.left, top: coords.top }}
        role="menu"
        aria-label="歌曲操作菜单"
      >
        <button
          type="button"
          className="track-menu-item"
          onClick={() => {
            closeTrackMenu();
            if (menu.onPlayNow) {
              menu.onPlayNow();
            } else {
              void playQueue([track], 0);
            }
          }}
        >
          <Play size={14} strokeWidth={1.9} />
          <span>立即播放</span>
        </button>

        <button
          type="button"
          className="track-menu-item"
          onClick={() => {
            closeTrackMenu();
            void playNextTrack(track);
          }}
        >
          <ListEnd size={14} strokeWidth={1.9} />
          <span>下一首播放</span>
        </button>

        {track.songMid && (
          <button
            type="button"
            className="track-menu-item"
            onClick={() => {
              closeTrackMenu();
              void startDownload(track);
            }}
          >
            {isDownloaded ? (
              <Check size={14} strokeWidth={2.1} className="accent-icon" />
            ) : (
              <ArrowDownToLine size={14} strokeWidth={1.9} />
            )}
            <span>
              {isDownloaded
                ? `重新下载（${getQualityLabel(quality)}）`
                : `下载歌曲（${getQualityLabel(quality)}）`}
            </span>
          </button>
        )}

        {canWriteOnline && (
          <button
            ref={addTriggerRef}
            type="button"
            className={`track-menu-item has-submenu ${submenuOpen ? "active" : ""}`}
            onMouseEnter={openSubmenuNow}
            onMouseLeave={scheduleCloseSubmenu}
            onClick={() => setSubmenuOpen((v) => !v)}
          >
            <FolderPlus size={14} strokeWidth={1.9} />
            <span className="track-menu-item-label">添加到歌单</span>
            <ChevronRight size={13.5} strokeWidth={1.9} className="submenu-arrow" />
          </button>
        )}

        <div className="track-menu-divider" />

        {track.albumMid && (
          <button
            type="button"
            className="track-menu-item"
            onClick={() => {
              closeTrackMenu();
              void navigateTo({ kind: "album", mid: track.albumMid! });
            }}
          >
            <Disc3 size={14} strokeWidth={1.9} />
            <span>查看专辑</span>
          </button>
        )}

        {track.singerMid && (
          <button
            type="button"
            className="track-menu-item"
            onClick={() => {
              closeTrackMenu();
              void navigateTo({ kind: "singer", mid: track.singerMid! });
            }}
          >
            <UserRound size={14} strokeWidth={1.9} />
            <span>查看歌手</span>
          </button>
        )}

        {menu.playlistContext && (
          <button
            type="button"
            className="track-menu-item danger"
            onClick={async () => {
              const ctx = menu.playlistContext!;
              closeTrackMenu();
              const ok = await removeSongFromPlaylist(ctx.dirId, ctx.playlistName, track);
              if (ok) ctx.onRemoved?.();
            }}
          >
            <Trash2 size={14} strokeWidth={1.9} />
            <span>从此歌单移除</span>
          </button>
        )}

        <button
          type="button"
          className="track-menu-item"
          onClick={async () => {
            closeTrackMenu();
            const text = `${track.title} - ${track.artist}`;
            try {
              await navigator.clipboard.writeText(text);
              pushToast("success", `已复制：${text}`, 2200);
            } catch {
              pushToast("info", text, 2600);
            }
          }}
        >
          <Copy size={14} strokeWidth={1.9} />
          <span>复制歌名与歌手</span>
        </button>
      </div>

      {/* 二级悬浮子菜单：选择目标自建歌单 */}
      {submenuOpen && canWriteOnline && (
        <div
          ref={submenuRef}
          className="track-floating-menu track-floating-submenu"
          style={{ left: submenuCoords.left, top: submenuCoords.top }}
          role="menu"
          aria-label="选择目标歌单"
          onMouseEnter={openSubmenuNow}
          onMouseLeave={scheduleCloseSubmenu}
        >
          {renderPlaylistPickerContent()}
        </div>
      )}
    </>
  );
}

import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Check, CirclePlus, LogIn, Music2, Plus } from "lucide-react";

import { backendBridge, isTauriRuntime } from "../services/bridge";
import { useAppStore } from "../stores/useAppStore";
import type { TrackSummary } from "../types/protocol";
import { getSoftCoverBackground } from "../utils/artwork";
import { CoverImage } from "./CoverImage";

const VIEWPORT_PADDING = 10;

interface PlaylistPickerPopoverProps {
  track: TrackSummary | null;
  variant?: "default" | "immersive";
}

/**
 * 向上弹出的“添加到歌单”浮层（底栏播放条 & 全屏沉浸页共用）：
 * - 复用 Rust 侧自建歌单曲目归属索引，已包含当前曲目的歌单亮显 + 翠绿 ✓，未包含的柔和变暗（悬停点亮）；
 * - 点击任意歌单即时添加/移出并刷新明暗状态，底部提供「+ 新建歌单并添加」快捷入口；
 * - 使用 fixed 视口碰撞定位与高 z-index，确保在底栏与全屏沉浸页下均不被窗口边缘裁切。
 */
export function PlaylistPickerPopover({
  track,
  variant = "default",
}: PlaylistPickerPopoverProps) {
  const playlists = useAppStore((s) => s.playlists);
  const authLoggedIn = useAppStore((s) => s.auth.loggedIn);
  const addSongToPlaylist = useAppStore((s) => s.addSongToPlaylist);
  const removeSongFromPlaylist = useAppStore((s) => s.removeSongFromPlaylist);
  const openCreatePlaylistModal = useAppStore((s) => s.openCreatePlaylistModal);
  const setLoginModalOpen = useAppStore((s) => s.setLoginModalOpen);
  const closeTrackMenu = useAppStore((s) => s.closeTrackMenu);
  const pushToast = useAppStore((s) => s.pushToast);

  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const popoverRef = useRef<HTMLDivElement | null>(null);

  const [open, setOpen] = useState(false);
  const [coords, setCoords] = useState({ left: -9999, top: -9999 });
  const [memberDirIds, setMemberDirIds] = useState<Set<number>>(() => new Set());
  const [membershipLoaded, setMembershipLoaded] = useState(false);
  const [busyDirIds, setBusyDirIds] = useState<Set<number>>(() => new Set());

  const canWriteOnline = Boolean(track && (track.songMid || track.songId));
  const activeSongMid = track?.songMid ?? null;

  const createdPlaylists = useMemo(
    () =>
      playlists.filter(
        (pl) => !pl.isCollected && pl.isOnline && pl.dirId !== null && pl.dirId > 0,
      ),
    [playlists],
  );

  // 切歌后自动重置并重新查询归属（若浮层仍打开则无缝刷新）
  useEffect(() => {
    setBusyDirIds(new Set());
    if (!canWriteOnline && open) {
      setOpen(false);
    }
  }, [track?.id, canWriteOnline, open]);

  useEffect(() => {
    if (!open || !authLoggedIn || !activeSongMid || !isTauriRuntime()) {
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
  }, [open, authLoggedIn, activeSongMid]);

  // 向上定位并做四边视口边界碰撞检测，防止超出窗口顶部/左右边缘
  useLayoutEffect(() => {
    if (!open || !triggerRef.current || !popoverRef.current) return;
    const triggerRect = triggerRef.current.getBoundingClientRect();
    const popRect = popoverRef.current.getBoundingClientRect();

    let left = triggerRect.left - 8;
    if (left + popRect.width > window.innerWidth - VIEWPORT_PADDING) {
      left = window.innerWidth - popRect.width - VIEWPORT_PADDING;
    }
    if (left < VIEWPORT_PADDING) {
      left = VIEWPORT_PADDING;
    }

    let top = triggerRect.top - popRect.height - 10;
    if (top < VIEWPORT_PADDING) {
      top = Math.min(
        window.innerHeight - popRect.height - VIEWPORT_PADDING,
        triggerRect.bottom + 8,
      );
    }
    setCoords({ left, top: Math.max(VIEWPORT_PADDING, top) });
  }, [open, createdPlaylists.length, authLoggedIn, membershipLoaded]);

  useEffect(() => {
    if (!open) return;

    const handleMouseDown = (event: MouseEvent) => {
      const target = event.target as Node;
      if (triggerRef.current?.contains(target) || popoverRef.current?.contains(target)) {
        return;
      }
      setOpen(false);
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.stopImmediatePropagation();
      setOpen(false);
    };
    const handleResize = () => setOpen(false);

    window.addEventListener("mousedown", handleMouseDown);
    window.addEventListener("keydown", handleKeyDown, true);
    window.addEventListener("resize", handleResize);
    return () => {
      window.removeEventListener("mousedown", handleMouseDown);
      window.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("resize", handleResize);
    };
  }, [open]);

  const handleToggleMembership = async (dirId: number, playlistName: string) => {
    if (!track || busyDirIds.has(dirId)) return;
    const wasMember = memberDirIds.has(dirId);

    setBusyDirIds((prev) => {
      const next = new Set(prev);
      next.add(dirId);
      return next;
    });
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
      setMemberDirIds((prev) => {
        const next = new Set(prev);
        if (wasMember) {
          next.add(dirId);
        } else {
          next.delete(dirId);
        }
        return next;
      });
    }
  };

  const triggerClass =
    variant === "immersive"
      ? `imm-icon-btn ${open ? "active" : ""} ${!canWriteOnline ? "is-disabled" : ""}`
      : `icon-btn-sm ${open ? "accent-active" : ""} ${!canWriteOnline ? "is-disabled" : ""}`;

  const triggerTitle = !track
    ? "暂未播放歌曲"
    : !canWriteOnline
      ? "仅在线曲目支持加入云端歌单"
      : "添加到歌单";

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        className={triggerClass}
        aria-disabled={!canWriteOnline}
        aria-haspopup="menu"
        aria-expanded={open}
        title={triggerTitle}
        aria-label={triggerTitle}
        onClick={() => {
          if (!track) return;
          if (!canWriteOnline) {
            pushToast("info", "仅在线曲目支持加入云端歌单", 2400);
            return;
          }
          if (!open) {
            closeTrackMenu();
          }
          setOpen((v) => !v);
        }}
      >
        <CirclePlus
          size={variant === "immersive" ? 18 : 14.5}
          strokeWidth={1.9}
        />
      </button>

      {open &&
        track &&
        typeof document !== "undefined" &&
        createPortal(
          <div
            ref={popoverRef}
            className={`track-floating-menu playlist-picker-popover upward-picker ${variant}`}
            style={{ left: coords.left, top: coords.top }}
            role="menu"
            aria-label="添加到歌单"
          >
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
                  setOpen(false);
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
                          void handleToggleMembership(dirId, pl.name);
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
                setOpen(false);
                openCreatePlaylistModal(canWriteOnline ? track : null);
              }}
            >
              <Plus size={14} strokeWidth={2} />
              <span>新建歌单并添加</span>
            </button>
          </div>,
          document.body,
        )}
    </>
  );
}

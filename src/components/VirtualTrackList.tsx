import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  ArrowDownToLine,
  Check,
  CirclePlus,
  FolderOpen,
  HardDriveDownload,
  Heart,
  Loader2,
  MoreHorizontal,
  Music2,
  Play,
  Trash2,
} from "lucide-react";

import { useAppStore, type TrackMenuPlaylistContext } from "../stores/useAppStore";
import type { TrackSummary } from "../types/protocol";
import { getSoftCoverBackground } from "../utils/artwork";
import { formatTime } from "../utils/format";
import { CoverImage } from "./CoverImage";
import { QualityBadge } from "./QualityBadge";

interface VirtualTrackListProps {
  tracks: TrackSummary[];
  emptyMessage?: string;
  /** 可选自定义播放回调；默认将当前完整列表设为队列并从该首起播 */
  onPlayTrack?: (track: TrackSummary, index: number) => void;
  /** 可选移除回调（如本地曲库/已下载移除记录） */
  onRemoveTrack?: (track: TrackSummary) => void;
  /** 可选定位本地文件回调（用于已下载页打开文件所在文件夹） */
  onRevealFile?: (track: TrackSummary) => void;
  /** 若当前处于个人自建歌单详情页，传入上下文以在右键/更多菜单展示“从此歌单移除” */
  playlistContext?: TrackMenuPlaylistContext | null;
}

const ROW_HEIGHT = 58;

/**
 * 基于 `@tanstack/react-virtual` 的高性能虚拟歌曲列表：
 * - 支持 800 ~ 5000+ 首长歌单丝滑滚动；
 * - 严禁订阅高频 `usePlaybackTickStore`，播放期间零额外重渲染；
 * - 悬停展示直达线性图标：喜欢（♥）、下载（↓）、添加到歌单（⊕）、更多（···），并支持行右键菜单。
 */
export function VirtualTrackList({
  tracks,
  emptyMessage = "暂无歌曲",
  onPlayTrack,
  onRemoveTrack,
  onRevealFile,
  playlistContext = null,
}: VirtualTrackListProps) {
  const currentTrackId = useAppStore((s) => s.currentTrackId);
  const status = useAppStore((s) => s.status);
  const likedSongMids = useAppStore((s) => s.likedSongMids);
  const likeInFlightKeys = useAppStore((s) => s.likeInFlightKeys);
  const downloadedSongMids = useAppStore((s) => s.downloadedSongMids);
  const downloadingProgress = useAppStore((s) => s.downloadingProgress);

  const playQueue = useAppStore((s) => s.playQueue);
  const toggleLikeTrack = useAppStore((s) => s.toggleLikeTrack);
  const startDownload = useAppStore((s) => s.startDownload);
  const openTrackMenu = useAppStore((s) => s.openTrackMenu);
  const toggleTrackMenu = useAppStore((s) => s.toggleTrackMenu);
  const navigateTo = useAppStore((s) => s.navigateTo);

  const listRef = useRef<HTMLDivElement | null>(null);
  const scrollElRef = useRef<HTMLElement | null>(null);
  const [scrollMargin, setScrollMargin] = useState(0);
  const [selectedRowKey, setSelectedRowKey] = useState<string | null>(null);

  const likedMidSet = useMemo(() => new Set(likedSongMids), [likedSongMids]);
  const downloadedMidSet = useMemo(() => new Set(downloadedSongMids), [downloadedSongMids]);

  useLayoutEffect(() => {
    const listEl = listRef.current;
    if (!listEl) return;

    const scrollEl = listEl.closest(".main-viewport") as HTMLElement | null;
    scrollElRef.current = scrollEl;

    const updateMargin = () => {
      if (!listRef.current || !scrollElRef.current) return;
      const listRect = listRef.current.getBoundingClientRect();
      const scrollRect = scrollElRef.current.getBoundingClientRect();
      const nextMargin = Math.max(
        0,
        Math.round(listRect.top - scrollRect.top + scrollElRef.current.scrollTop),
      );
      setScrollMargin((prev) => (Math.abs(prev - nextMargin) > 1 ? nextMargin : prev));
    };

    updateMargin();

    const container = scrollEl?.querySelector(".view-container");
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined" && container) {
      observer = new ResizeObserver(updateMargin);
      observer.observe(container);
    }
    window.addEventListener("resize", updateMargin);

    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", updateMargin);
    };
  }, [tracks.length]);

  const virtualizer = useVirtualizer({
    count: tracks.length,
    getScrollElement: () => scrollElRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: 10,
    scrollMargin,
  });

  if (tracks.length === 0) {
    return <div className="empty-state">{emptyMessage}</div>;
  }

  const virtualItems = virtualizer.getVirtualItems();

  return (
    <div className="clean-table" role="list">
      <div className="clean-table-head">
        <span>歌名 / 歌手</span>
        <span />
        <span>专辑</span>
        <span style={{ textAlign: "right" }}>时长</span>
      </div>

      <div
        ref={listRef}
        className="virtual-table-body"
        style={{ height: `${virtualizer.getTotalSize()}px` }}
      >
        {virtualItems.map((virtualRow) => {
          const index = virtualRow.index;
          const track = tracks[index];
          const isCurrent = track.id === currentTrackId;
          const isPlaying = isCurrent && status === "playing";
          const isLiked = track.songMid ? likedMidSet.has(track.songMid) : track.liked;
          const isLikeBusy = Boolean(likeInFlightKeys[track.songMid || track.id]);
          const isOnline = Boolean(track.songMid);
          const isDownloading = Boolean(
            track.songMid && track.songMid in downloadingProgress,
          );
          const isDownloaded = Boolean(
            track.songMid && downloadedMidSet.has(track.songMid),
          );
          const coverSrc = track.coverUrl ?? track.coverDataUrl;

          const triggerPlay = () => {
            if (onPlayTrack) {
              onPlayTrack(track, index);
            } else {
              void playQueue(tracks, index);
            }
          };

          const rowKey = `${track.id}-${index}`;
          const isSelected = selectedRowKey === rowKey;

          return (
            <div
              key={rowKey}
              role="listitem"
              aria-selected={isSelected}
              className={`clean-row virtual-row ${isCurrent ? "active" : ""} ${
                isSelected ? "selected" : ""
              }`}
              style={{
                height: `${virtualRow.size - 2}px`,
                transform: `translateY(${virtualRow.start - virtualizer.options.scrollMargin}px)`,
              }}
              onClick={() => setSelectedRowKey(rowKey)}
              onDoubleClick={triggerPlay}
              onContextMenu={(e) => {
                e.preventDefault();
                setSelectedRowKey(rowKey);
                openTrackMenu({
                  mode: "context",
                  x: e.clientX,
                  y: e.clientY,
                  track,
                  onPlayNow: triggerPlay,
                  playlistContext,
                });
              }}
            >
              <div className="clean-row-song">
                <button
                  type="button"
                  className="row-thumb"
                  style={{
                    background: getSoftCoverBackground(
                      track.id,
                      track.coverAccent,
                      track.coverAccentSecondary,
                    ),
                  }}
                  onClick={(e) => {
                    e.stopPropagation();
                    setSelectedRowKey(rowKey);
                    triggerPlay();
                  }}
                  onDoubleClick={(e) => e.stopPropagation()}
                  title={`播放 ${track.title}`}
                  aria-label={`播放 ${track.title}`}
                >
                  <CoverImage
                    src={coverSrc}
                    fallback={<Music2 size={16} strokeWidth={1.8} />}
                  />
                  <span className="row-thumb-mask">
                    {isCurrent ? (
                      <span
                        className={`eq-bars ${isPlaying ? "playing" : ""}`}
                        aria-hidden="true"
                      >
                        <span />
                        <span />
                        <span />
                      </span>
                    ) : (
                      <Play size={15} fill="currentColor" style={{ marginLeft: 2 }} />
                    )}
                  </span>
                </button>

                <div className="row-song-text">
                  <div className="row-song-title-line">
                    <span className="row-song-title" title={track.title}>
                      {track.title}
                    </span>
                    <QualityBadge quality={track.actualQuality ?? track.qualityTag} />
                    {track.isCached && !track.isLocal && (
                      <span className="cached-micro-tag" title="已本地缓存，播放零流量">
                        <HardDriveDownload size={10} strokeWidth={2.1} />
                      </span>
                    )}
                  </div>
                  <div className="row-song-artist" title={track.artist}>
                    {track.singerMid ? (
                      <button
                        type="button"
                        className="inline-meta-link"
                        title={track.artist}
                        onClick={(e) => {
                          e.stopPropagation();
                          void navigateTo({ kind: "singer", mid: track.singerMid! });
                        }}
                      >
                        {track.artist}
                      </button>
                    ) : (
                      <span>{track.artist}</span>
                    )}
                    {track.formatSpec ? ` · ${track.formatSpec}` : ""}
                  </div>
                </div>
              </div>

              <div
                className={`row-hover-actions ${isLiked || isDownloading ? "has-pinned" : ""}`}
              >
                <button
                  type="button"
                  className={`like-btn ${isLiked ? "liked pinned-action" : "secondary-action"}`}
                  disabled={isLikeBusy}
                  onClick={(e) => {
                    e.stopPropagation();
                    void toggleLikeTrack(track);
                  }}
                  title={isLikeBusy ? "正在同步…" : isLiked ? "取消喜欢" : "喜欢"}
                  aria-label={isLiked ? "取消喜欢" : "喜欢"}
                >
                  <Heart
                    size={15}
                    strokeWidth={1.9}
                    fill={isLiked ? "currentColor" : "none"}
                  />
                </button>

                {isOnline && (
                  <button
                    type="button"
                    className={`icon-btn-sm ${
                      isDownloading
                        ? "pinned-action accent-active"
                        : isDownloaded
                          ? "secondary-action downloaded-done"
                          : "secondary-action"
                    }`}
                    onClick={(e) => {
                      e.stopPropagation();
                      void startDownload(track);
                    }}
                    title={
                      isDownloading
                        ? `正在下载 ${Math.round((downloadingProgress[track.songMid!] ?? 0) * 100)}%`
                        : isDownloaded
                          ? "已下载到本地（点击重新下载）"
                          : "下载歌曲到本地"
                    }
                    aria-label="下载歌曲"
                  >
                    {isDownloading ? (
                      <Loader2 size={14.5} strokeWidth={2} className="spin-icon" />
                    ) : isDownloaded ? (
                      <Check size={14.5} strokeWidth={2.2} />
                    ) : (
                      <ArrowDownToLine size={14.5} strokeWidth={1.9} />
                    )}
                  </button>
                )}

                {isOnline && (
                  <button
                    type="button"
                    className="icon-btn-sm secondary-action"
                    data-menu-trigger-id={`row-${rowKey}-add`}
                    onClick={(e) => {
                      e.stopPropagation();
                      const rect = e.currentTarget.getBoundingClientRect();
                      toggleTrackMenu({
                        mode: "addToPlaylist",
                        x: rect.left,
                        y: rect.bottom + 6,
                        triggerId: `row-${rowKey}-add`,
                        track,
                        onPlayNow: triggerPlay,
                        playlistContext,
                      });
                    }}
                    title="添加到歌单"
                    aria-label="添加到歌单"
                  >
                    <CirclePlus size={14.5} strokeWidth={1.9} />
                  </button>
                )}

                <button
                  type="button"
                  className="icon-btn-sm secondary-action"
                  data-menu-trigger-id={`row-${rowKey}-more`}
                  onClick={(e) => {
                    e.stopPropagation();
                    const rect = e.currentTarget.getBoundingClientRect();
                    toggleTrackMenu({
                      mode: "context",
                      x: rect.left,
                      y: rect.bottom + 6,
                      triggerId: `row-${rowKey}-more`,
                      track,
                      onPlayNow: triggerPlay,
                      playlistContext,
                    });
                  }}
                  title="更多操作"
                  aria-label="更多操作"
                >
                  <MoreHorizontal size={15} strokeWidth={1.9} />
                </button>

                {onRevealFile && track.filePath && (
                  <button
                    type="button"
                    className="icon-btn-sm secondary-action"
                    onClick={(e) => {
                      e.stopPropagation();
                      onRevealFile(track);
                    }}
                    title="打开文件所在文件夹"
                    aria-label="打开文件所在文件夹"
                  >
                    <FolderOpen size={14} strokeWidth={1.85} />
                  </button>
                )}

                {onRemoveTrack && (
                  <button
                    type="button"
                    className="icon-btn-sm secondary-action"
                    onClick={(e) => {
                      e.stopPropagation();
                      onRemoveTrack(track);
                    }}
                    title="从列表中移除"
                    aria-label="从列表中移除"
                  >
                    <Trash2 size={14} strokeWidth={1.85} />
                  </button>
                )}
              </div>

              <div className="row-album" title={track.album}>
                {track.albumMid ? (
                  <button
                    type="button"
                    className="inline-meta-link"
                    title={track.album}
                    onClick={(e) => {
                      e.stopPropagation();
                      void navigateTo({ kind: "album", mid: track.albumMid! });
                    }}
                  >
                    {track.album}
                  </button>
                ) : (
                  track.album
                )}
              </div>

              <div className="row-duration">{formatTime(track.durationMs)}</div>
            </div>
          );
        })}
      </div>
    </div>
  );
}

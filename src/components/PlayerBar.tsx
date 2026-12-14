import { useCallback, useEffect, useRef, useState } from "react";
import {
  ChevronUp,
  Heart,
  HeartOff,
  ListMusic,
  MoreHorizontal,
  Music2,
  Pause,
  Play,
  Repeat,
  Repeat1,
  Shuffle,
  SkipBack,
  SkipForward,
  Volume1,
  Volume2,
  VolumeX,
} from "lucide-react";

import { useAppStore } from "../stores/useAppStore";
import { getSoftCoverBackground } from "../utils/artwork";
import { getNextPlayMode, getPlayModeLabel } from "../utils/format";
import { CoverImage } from "./CoverImage";
import { PlaybackProgress } from "./PlaybackProgress";
import { PlaylistPickerPopover } from "./PlaylistPickerPopover";
import { QualitySelectorPopover } from "./QualitySelectorPopover";

export function PlayerBar() {
  const status = useAppStore((s) => s.status);
  const playMode = useAppStore((s) => s.playMode);
  const volume = useAppStore((s) => s.volume);
  const queue = useAppStore((s) => s.queue);
  const currentIndex = useAppStore((s) => s.currentIndex);
  const likedSongMids = useAppStore((s) => s.likedSongMids);
  const likeInFlightKeys = useAppStore((s) => s.likeInFlightKeys);
  const queueDrawerOpen = useAppStore((s) => s.queueDrawerOpen);
  const nowPlayingOpen = useAppStore((s) => s.nowPlayingOpen);
  const trackMenuOpen = useAppStore(
    (s) => s.trackMenu.open && s.trackMenu.triggerId === "playerbar-more",
  );

  const togglePlay = useAppStore((s) => s.togglePlay);
  const nextTrack = useAppStore((s) => s.nextTrack);
  const prevTrack = useAppStore((s) => s.prevTrack);
  const setVolume = useAppStore((s) => s.setVolume);
  const toggleMute = useAppStore((s) => s.toggleMute);
  const setPlayMode = useAppStore((s) => s.setPlayMode);
  const toggleLike = useAppStore((s) => s.toggleLike);
  const dislikeCurrentTrack = useAppStore((s) => s.dislikeCurrentTrack);
  const toggleTrackMenu = useAppStore((s) => s.toggleTrackMenu);
  const toggleQueueDrawer = useAppStore((s) => s.toggleQueueDrawer);
  const toggleNowPlayingOpen = useAppStore((s) => s.toggleNowPlayingOpen);

  const [volumePopoverOpen, setVolumePopoverOpen] = useState(false);
  const [draggingVolume, setDraggingVolume] = useState(false);
  const closeTimerRef = useRef<number | null>(null);
  const volumeTrackRef = useRef<HTMLDivElement | null>(null);

  const currentTrack =
    currentIndex !== null && currentIndex >= 0 && currentIndex < queue.length
      ? queue[currentIndex]
      : null;

  const isPlaying = status === "playing";
  const isLiked = currentTrack
    ? currentTrack.songMid
      ? likedSongMids.includes(currentTrack.songMid)
      : currentTrack.liked
    : false;
  const isLikeInFlight = currentTrack
    ? Boolean(likeInFlightKeys[currentTrack.songMid || currentTrack.id])
    : false;
  const coverSrc = currentTrack?.coverUrl ?? currentTrack?.coverDataUrl;

  const clearCloseTimer = () => {
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
  };

  const openVolumePopover = () => {
    clearCloseTimer();
    setVolumePopoverOpen(true);
  };

  const scheduleCloseVolumePopover = () => {
    clearCloseTimer();
    if (draggingVolume) return;
    closeTimerRef.current = window.setTimeout(() => {
      setVolumePopoverOpen(false);
    }, 180);
  };

  const updateVolumeFromClientY = useCallback(
    (clientY: number) => {
      const el = volumeTrackRef.current;
      if (!el) return;
      const rect = el.getBoundingClientRect();
      const ratio = 1 - (clientY - rect.top) / rect.height;
      const clamped = Math.min(1, Math.max(0, ratio));
      void setVolume(clamped);
    },
    [setVolume],
  );

  useEffect(() => {
    if (!draggingVolume) return;

    const handleMove = (event: MouseEvent) => {
      updateVolumeFromClientY(event.clientY);
    };
    const handleUp = () => {
      setDraggingVolume(false);
    };

    window.addEventListener("mousemove", handleMove);
    window.addEventListener("mouseup", handleUp);
    return () => {
      window.removeEventListener("mousemove", handleMove);
      window.removeEventListener("mouseup", handleUp);
    };
  }, [draggingVolume, updateVolumeFromClientY]);

  useEffect(() => () => clearCloseTimer(), []);

  const renderModeIcon = () => {
    switch (playMode) {
      case "repeatOne":
        return <Repeat1 size={16} strokeWidth={1.85} />;
      case "shuffle":
        return <Shuffle size={15} strokeWidth={1.85} />;
      case "sequential":
        return <Repeat size={15} strokeWidth={1.85} style={{ opacity: 0.55 }} />;
      case "repeatAll":
      default:
        return <Repeat size={15} strokeWidth={1.85} />;
    }
  };

  const renderVolumeIcon = () => {
    if (volume <= 0.005) return <VolumeX size={16} strokeWidth={1.85} />;
    if (volume < 0.5) return <Volume1 size={16} strokeWidth={1.85} />;
    return <Volume2 size={16} strokeWidth={1.85} />;
  };

  const volumePct = Math.round(volume * 100);

  return (
    <footer className="player-island">
      {/* 左侧：48x48 封面 + 上行歌名歌手 / 下行轻线性操作 */}
      <div className="player-left">
        <button
          type="button"
          className="cover-trigger"
          style={{
            background: getSoftCoverBackground(
              currentTrack?.id ?? "mock-001",
              currentTrack?.coverAccent,
              currentTrack?.coverAccentSecondary,
            ),
          }}
          onClick={toggleNowPlayingOpen}
          title={nowPlayingOpen ? "收起歌词页" : "展开歌词页"}
          aria-label={nowPlayingOpen ? "收起歌词页" : "展开歌词页"}
        >
          <CoverImage src={coverSrc} fallback={<Music2 size={20} strokeWidth={1.7} />} />
          <span className="cover-trigger-hint">
            <ChevronUp
              size={18}
              style={{
                transform: nowPlayingOpen ? "rotate(180deg)" : "none",
                transition: "transform 150ms ease",
              }}
            />
          </span>
        </button>

        <div className="player-meta-stack">
          <div className="player-headline">
            <span className="player-headline-title">
              {currentTrack ? currentTrack.title : "暂未播放"}
            </span>
            {currentTrack && (
              <span className="player-headline-artist"> - {currentTrack.artist}</span>
            )}
          </div>

          <div className="player-micro-actions">
            {currentTrack && (
              <button
                type="button"
                className={`like-btn ${isLiked ? "liked" : ""}`}
                disabled={isLikeInFlight}
                onClick={() => void toggleLike(currentTrack.id)}
                title={isLikeInFlight ? "正在同步…" : isLiked ? "取消喜欢" : "喜欢"}
                aria-label={isLiked ? "取消喜欢" : "喜欢"}
              >
                <Heart
                  size={14.5}
                  strokeWidth={1.9}
                  fill={isLiked ? "currentColor" : "none"}
                />
              </button>
            )}
            {currentTrack && (
              <button
                type="button"
                className="icon-btn-sm dislike-btn"
                disabled={currentTrack.sourceKind !== "online" || !currentTrack.songMid}
                onClick={() => void dislikeCurrentTrack()}
                title={
                  currentTrack.sourceKind === "online" && currentTrack.songMid
                    ? "不喜欢（不再推荐并切下一首）"
                    : "仅在线曲目支持标记不喜欢"
                }
                aria-label="不喜欢（不再推荐并切下一首）"
              >
                <HeartOff size={14} strokeWidth={1.85} />
              </button>
            )}
            {currentTrack && (
              <PlaylistPickerPopover track={currentTrack} variant="default" />
            )}
            {currentTrack && (
              <button
                type="button"
                className={`icon-btn-sm ${trackMenuOpen ? "accent-active" : ""}`}
                data-menu-trigger-id="playerbar-more"
                aria-haspopup="menu"
                aria-expanded={trackMenuOpen}
                onClick={(e) => {
                  e.stopPropagation();
                  const rect = e.currentTarget.getBoundingClientRect();
                  toggleTrackMenu({
                    mode: "context",
                    x: rect.left,
                    y: rect.top - 8,
                    preferUpward: true,
                    triggerId: "playerbar-more",
                    track: currentTrack,
                  });
                }}
                title="更多操作"
                aria-label="更多操作"
              >
                <MoreHorizontal size={15} strokeWidth={1.85} />
              </button>
            )}
          </div>
        </div>
      </div>

      {/* 中部：上层控制 + 悬浮音量，下层极细高频隔离进度条 */}
      <div className="player-center">
        <div className="transport-controls">
          <button
            type="button"
            className="icon-btn"
            onClick={() => void setPlayMode(getNextPlayMode(playMode))}
            title={getPlayModeLabel(playMode)}
            aria-label={getPlayModeLabel(playMode)}
          >
            {renderModeIcon()}
          </button>

          <button
            type="button"
            className="icon-btn"
            onClick={() => void prevTrack()}
            title="上一首"
            aria-label="上一首"
          >
            <SkipBack size={17} strokeWidth={1.9} />
          </button>

          <button
            type="button"
            className="play-primary-btn"
            onClick={() => void togglePlay()}
            title={isPlaying ? "暂停" : "播放"}
            aria-label={isPlaying ? "暂停" : "播放"}
          >
            {isPlaying ? (
              <Pause size={16} fill="currentColor" />
            ) : (
              <Play size={16} fill="currentColor" style={{ marginLeft: 2 }} />
            )}
          </button>

          <button
            type="button"
            className="icon-btn"
            onClick={() => void nextTrack()}
            title="下一首"
            aria-label="下一首"
          >
            <SkipForward size={17} strokeWidth={1.9} />
          </button>

          <div
            className="volume-popover-wrap"
            onMouseEnter={openVolumePopover}
            onMouseLeave={scheduleCloseVolumePopover}
          >
            <button
              type="button"
              className="icon-btn"
              onClick={() => void toggleMute()}
              title={`音量 ${volumePct}%`}
              aria-label="音量控制"
            >
              {renderVolumeIcon()}
            </button>

            {(volumePopoverOpen || draggingVolume) && (
              <div
                className="volume-popover"
                onMouseEnter={openVolumePopover}
                onMouseLeave={scheduleCloseVolumePopover}
              >
                <div
                  ref={volumeTrackRef}
                  className="volume-vertical-track"
                  role="slider"
                  aria-label="调节音量"
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={volumePct}
                  tabIndex={0}
                  onMouseDown={(e) => {
                    if (e.button !== 0) return;
                    setDraggingVolume(true);
                    updateVolumeFromClientY(e.clientY);
                  }}
                >
                  <div className="volume-vertical-rail">
                    <div
                      className="volume-vertical-fill"
                      style={{ height: `${volumePct}%` }}
                    />
                    <div
                      className="volume-vertical-thumb"
                      style={{ bottom: `${volumePct}%` }}
                    />
                  </div>
                </div>
                <span className="volume-percent-label">{volumePct}%</span>
              </div>
            )}
          </div>
        </div>

        <PlaybackProgress />
      </div>

      {/* 右侧：弹出式音质选择、词、播放队列 */}
      <div className="player-right">
        <QualitySelectorPopover
          variant="default"
          actualQuality={currentTrack?.actualQuality}
        />

        <button
          type="button"
          className={`lyric-text-btn ${nowPlayingOpen ? "active" : ""}`}
          onClick={toggleNowPlayingOpen}
          title={nowPlayingOpen ? "关闭歌词页" : "打开歌词页"}
          aria-label="歌词"
        >
          词
        </button>

        <button
          type="button"
          className={`icon-btn queue-toggle-btn ${queueDrawerOpen ? "accent-active" : ""}`}
          onClick={toggleQueueDrawer}
          title={queueDrawerOpen ? "收起播放队列" : "打开播放队列"}
          aria-label="播放队列"
        >
          <ListMusic size={17} strokeWidth={1.85} />
          <span className="queue-count-badge">{queue.length}</span>
        </button>
      </div>
    </footer>
  );
}

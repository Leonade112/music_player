import { useEffect, useState, type CSSProperties } from "react";
import {
  ChevronDown,
  Copy,
  Disc3,
  Heart,
  HeartOff,
  Image as ImageIcon,
  ListMusic,
  Minus,
  Music2,
  Pause,
  Play,
  Repeat,
  Repeat1,
  Shuffle,
  SkipBack,
  SkipForward,
  Square,
  Volume1,
  Volume2,
  VolumeX,
  X,
} from "lucide-react";

import { backendBridge } from "../services/bridge";
import { useAppStore } from "../stores/useAppStore";
import { useLyricStore } from "../stores/useLyricStore";
import { getSoftCoverBackground } from "../utils/artwork";
import { getNextPlayMode, getPlayModeLabel } from "../utils/format";
import { CoverImage } from "./CoverImage";
import { KaraokeLyricView } from "./KaraokeLyricView";
import { PlaybackProgress } from "./PlaybackProgress";
import { PlaylistPickerPopover } from "./PlaylistPickerPopover";
import { QualityBadge } from "./QualityBadge";
import { QualitySelectorPopover } from "./QualitySelectorPopover";
import { SpectrumCanvas } from "./SpectrumCanvas";

type ArtworkDisplayMode = "cover" | "vinyl";

export function NowPlayingOverlay() {
  const isOpen = useAppStore((s) => s.nowPlayingOpen);
  const queue = useAppStore((s) => s.queue);
  const currentIndex = useAppStore((s) => s.currentIndex);
  const likedSongMids = useAppStore((s) => s.likedSongMids);
  const likeInFlightKeys = useAppStore((s) => s.likeInFlightKeys);
  const status = useAppStore((s) => s.status);
  const playMode = useAppStore((s) => s.playMode);
  const quality = useAppStore((s) => s.quality);
  const volume = useAppStore((s) => s.volume);
  const queueDrawerOpen = useAppStore((s) => s.queueDrawerOpen);
  const isMaximized = useAppStore((s) => s.isMaximized);
  const coverPalette = useAppStore((s) => s.coverPalette);

  const togglePlay = useAppStore((s) => s.togglePlay);
  const nextTrack = useAppStore((s) => s.nextTrack);
  const prevTrack = useAppStore((s) => s.prevTrack);
  const setVolume = useAppStore((s) => s.setVolume);
  const toggleMute = useAppStore((s) => s.toggleMute);
  const setPlayMode = useAppStore((s) => s.setPlayMode);
  const toggleLike = useAppStore((s) => s.toggleLike);
  const dislikeCurrentTrack = useAppStore((s) => s.dislikeCurrentTrack);
  const toggleQueueDrawer = useAppStore((s) => s.toggleQueueDrawer);
  const setNowPlayingOpen = useAppStore((s) => s.setNowPlayingOpen);
  const navigateTo = useAppStore((s) => s.navigateTo);

  const [artworkMode, setArtworkMode] = useState<ArtworkDisplayMode>("cover");
  const [shouldRender, setShouldRender] = useState(isOpen);
  const [isVisible, setIsVisible] = useState(false);

  useEffect(() => {
    if (isOpen) {
      setShouldRender(true);
      if (useLyricStore.getState().lyric === null) {
        void useLyricStore.getState().hydrateCurrentLyric();
      }
      let raf2 = 0;
      const raf1 = window.requestAnimationFrame(() => {
        raf2 = window.requestAnimationFrame(() => {
          setIsVisible(true);
        });
      });
      return () => {
        window.cancelAnimationFrame(raf1);
        window.cancelAnimationFrame(raf2);
      };
    }

    setIsVisible(false);
    const timer = window.setTimeout(() => {
      setShouldRender(false);
    }, 340);
    return () => window.clearTimeout(timer);
  }, [isOpen]);

  if (!shouldRender) return null;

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
  const coverSrc = currentTrack?.coverUrl ?? currentTrack?.coverDataUrl;
  const displayedQuality = currentTrack?.actualQuality ?? quality;

  const coverBg = getSoftCoverBackground(
    currentTrack?.id ?? "mock-001",
    currentTrack?.coverAccent,
    currentTrack?.coverAccentSecondary,
  );

  const ambientStyle = {
    "--imm-c1": coverPalette.primary,
    "--imm-c2": coverPalette.secondary,
    "--imm-c3": coverPalette.accent,
  } as CSSProperties;

  const renderModeIcon = () => {
    switch (playMode) {
      case "repeatOne":
        return <Repeat1 size={18} strokeWidth={1.85} />;
      case "shuffle":
        return <Shuffle size={17} strokeWidth={1.85} />;
      case "sequential":
        return <Repeat size={17} strokeWidth={1.85} style={{ opacity: 0.55 }} />;
      case "repeatAll":
      default:
        return <Repeat size={17} strokeWidth={1.85} />;
    }
  };

  const renderVolumeIcon = () => {
    if (volume <= 0.005) return <VolumeX size={17} strokeWidth={1.85} />;
    if (volume < 0.5) return <Volume1 size={17} strokeWidth={1.85} />;
    return <Volume2 size={17} strokeWidth={1.85} />;
  };

  const volumePct = Math.round(volume * 100);

  return (
    <section
      className={`immersive-overlay ${isVisible ? "open" : ""}`}
      style={ambientStyle}
      aria-label="沉浸式全屏播放页"
    >
      {/* 柔和缓慢呼吸的多层弥散背景 + 暗调磨砂遮罩 */}
      <div className="imm-ambient-layer" aria-hidden="true">
        <div className="imm-orb imm-orb-a" />
        <div className="imm-orb imm-orb-b" />
        <div className="imm-orb imm-orb-c" />
        <div className="imm-scrim" />
      </div>

      {/* 1. 顶部透明栏（保留窗口拖拽热区与浅色窗控） */}
      <header className="imm-header" data-tauri-drag-region>
        <button
          type="button"
          className="imm-icon-btn"
          onClick={() => setNowPlayingOpen(false)}
          title="收起播放页 (Esc)"
          aria-label="收起播放页"
        >
          <ChevronDown size={22} strokeWidth={1.9} />
        </button>

        <div className="imm-header-spacer" data-tauri-drag-region />

        <div className="imm-win-controls">
          <button
            type="button"
            className="imm-win-btn"
            onClick={() => void backendBridge.windowMinimize()}
            title="最小化"
            aria-label="最小化"
          >
            <Minus size={15} strokeWidth={1.8} />
          </button>
          <button
            type="button"
            className="imm-win-btn"
            onClick={() => void backendBridge.windowToggleMaximize()}
            title={isMaximized ? "还原" : "最大化"}
            aria-label={isMaximized ? "还原" : "最大化"}
          >
            {isMaximized ? (
              <Copy size={12.5} strokeWidth={1.85} />
            ) : (
              <Square size={12.5} strokeWidth={1.85} />
            )}
          </button>
          <button
            type="button"
            className="imm-win-btn close"
            onClick={() => void backendBridge.windowCloseToTray()}
            title="关闭到托盘"
            aria-label="关闭到托盘"
          >
            <X size={16} strokeWidth={1.8} />
          </button>
        </div>
      </header>

      {/* 2. 中部左右黄金分栏：封面/黑胶 + 频谱 | 歌曲信息 + 渐隐滚动歌词 */}
      <div className="imm-main">
        <div className="imm-visual-col">
          <button
            type="button"
            className="imm-stage-trigger"
            onClick={() => setArtworkMode((m) => (m === "cover" ? "vinyl" : "cover"))}
            title={artworkMode === "cover" ? "点击切换黑胶唱片模式" : "点击切换方形封面模式"}
            aria-label="切换封面与黑胶显示模式"
          >
            {artworkMode === "cover" ? (
              <div
                className={`imm-square-cover ${isPlaying ? "playing" : "paused"}`}
                style={{ background: coverBg }}
              >
                <CoverImage
                  src={coverSrc}
                  fallback={<Music2 size={78} strokeWidth={1.3} />}
                />
              </div>
            ) : (
              <div className="imm-vinyl-wrapper">
                <div className={`imm-tonearm ${isPlaying ? "engaged" : ""}`} aria-hidden="true">
                  <div className="imm-tonearm-pivot" />
                  <div className="imm-tonearm-rod" />
                  <div className="imm-tonearm-head" />
                </div>
                <div className={`imm-vinyl-disc ${isPlaying ? "spinning" : "paused"}`}>
                  <div className="imm-vinyl-grooves" />
                  <div className="imm-vinyl-sheen" />
                  <div className="imm-vinyl-label" style={{ background: coverBg }}>
                    <CoverImage
                      src={coverSrc}
                      fallback={<Music2 size={44} strokeWidth={1.4} />}
                    />
                    <span className="imm-vinyl-spindle" />
                  </div>
                </div>
              </div>
            )}
          </button>

          <div className="imm-spectrum-strip">
            <SpectrumCanvas
              width={268}
              height={32}
              barColor="rgba(255, 255, 255, 0.72)"
              idleColor="rgba(255, 255, 255, 0.16)"
            />
          </div>
        </div>

        <div className="imm-lyric-col">
          <div className="imm-track-heading">
            <div className="imm-track-title-row">
              <h1 className="imm-track-title">
                {currentTrack ? currentTrack.title : "暂未播放"}
              </h1>
              <span className="imm-quality-badge-wrap">
                <QualityBadge quality={displayedQuality} />
              </span>
            </div>
            <p className="imm-track-sub">
              {currentTrack ? (
                <>
                  {currentTrack.singerMid ? (
                    <button
                      type="button"
                      className="imm-sub-link"
                      onClick={() => {
                        setNowPlayingOpen(false);
                        void navigateTo({ kind: "singer", mid: currentTrack.singerMid! });
                      }}
                    >
                      {currentTrack.artist}
                    </button>
                  ) : (
                    <span>{currentTrack.artist}</span>
                  )}
                  {"  ·  "}
                  {currentTrack.albumMid ? (
                    <button
                      type="button"
                      className="imm-sub-link"
                      onClick={() => {
                        setNowPlayingOpen(false);
                        void navigateTo({ kind: "album", mid: currentTrack.albumMid! });
                      }}
                    >
                      {currentTrack.album}
                    </button>
                  ) : (
                    <span>{currentTrack.album}</span>
                  )}
                </>
              ) : (
                "选择一首歌曲开始聆听"
              )}
            </p>
          </div>

          <KaraokeLyricView isVisible={isVisible} />
        </div>
      </div>

      {/* 3. 底部透明一体化播控条（复用高频隔离进度条与 Rust 命令） */}
      <footer className="imm-footer">
        <div className="imm-progress-wrap">
          <PlaybackProgress variant="immersive" />
        </div>

        <div className="imm-controls-row">
          {/* 左：收藏、添加到歌单、封面/黑胶切换、音质选择 */}
          <div className="imm-controls-left">
            {currentTrack && (
              <button
                type="button"
                className={`imm-icon-btn ${isLiked ? "liked" : ""}`}
                disabled={Boolean(likeInFlightKeys[currentTrack.songMid || currentTrack.id])}
                onClick={() => void toggleLike(currentTrack.id)}
                title={
                  likeInFlightKeys[currentTrack.songMid || currentTrack.id]
                    ? "正在同步…"
                    : isLiked
                      ? "取消喜欢"
                      : "喜欢"
                }
                aria-label={isLiked ? "取消喜欢" : "喜欢"}
              >
                <Heart
                  size={18}
                  strokeWidth={1.85}
                  fill={isLiked ? "currentColor" : "none"}
                />
              </button>
            )}

            {currentTrack && (
              <button
                type="button"
                className="imm-icon-btn imm-dislike-btn"
                disabled={currentTrack.sourceKind !== "online" || !currentTrack.songMid}
                onClick={() => void dislikeCurrentTrack()}
                title={
                  currentTrack.sourceKind === "online" && currentTrack.songMid
                    ? "不喜欢（不再推荐并切下一首）"
                    : "仅在线曲目支持标记不喜欢"
                }
                aria-label="不喜欢（不再推荐并切下一首）"
              >
                <HeartOff size={17} strokeWidth={1.85} />
              </button>
            )}

            {currentTrack && (
              <PlaylistPickerPopover track={currentTrack} variant="immersive" />
            )}

            <button
              type="button"
              className={`imm-icon-btn ${artworkMode === "vinyl" ? "active" : ""}`}
              onClick={() => setArtworkMode((m) => (m === "cover" ? "vinyl" : "cover"))}
              title={artworkMode === "cover" ? "切换旋转黑胶唱片" : "切换圆角方形封面"}
              aria-label="切换封面与黑胶模式"
            >
              {artworkMode === "cover" ? (
                <Disc3 size={18} strokeWidth={1.85} />
              ) : (
                <ImageIcon size={17} strokeWidth={1.85} />
              )}
            </button>

            <QualitySelectorPopover
              variant="immersive"
              actualQuality={currentTrack?.actualQuality}
            />
          </div>

          {/* 中：播放模式、上一首、播放/暂停、下一首 */}
          <div className="imm-controls-center">
            <button
              type="button"
              className="imm-icon-btn"
              onClick={() => void setPlayMode(getNextPlayMode(playMode))}
              title={getPlayModeLabel(playMode)}
              aria-label={getPlayModeLabel(playMode)}
            >
              {renderModeIcon()}
            </button>

            <button
              type="button"
              className="imm-icon-btn"
              onClick={() => void prevTrack()}
              title="上一首"
              aria-label="上一首"
            >
              <SkipBack size={20} strokeWidth={1.85} />
            </button>

            <button
              type="button"
              className="imm-play-btn"
              onClick={() => void togglePlay()}
              title={isPlaying ? "暂停" : "播放"}
              aria-label={isPlaying ? "暂停" : "播放"}
            >
              {isPlaying ? (
                <Pause size={20} fill="currentColor" />
              ) : (
                <Play size={20} fill="currentColor" style={{ marginLeft: 2 }} />
              )}
            </button>

            <button
              type="button"
              className="imm-icon-btn"
              onClick={() => void nextTrack()}
              title="下一首"
              aria-label="下一首"
            >
              <SkipForward size={20} strokeWidth={1.85} />
            </button>
          </div>

          {/* 右：音量调节（含实时等宽百分比与滚轮微调） + 播放队列浮层触发 */}
          <div className="imm-controls-right">
            <div
              className="imm-volume-group"
              onWheel={(e) => {
                e.preventDefault();
                const delta = e.deltaY < 0 ? 0.04 : -0.04;
                const next = Math.min(1, Math.max(0, Math.round((volume + delta) * 100) / 100));
                if (next !== volume) {
                  void setVolume(next);
                }
              }}
            >
              <button
                type="button"
                className="imm-icon-btn"
                onClick={() => void toggleMute()}
                title={`音量 ${volumePct}%`}
                aria-label="静音切换"
              >
                {renderVolumeIcon()}
              </button>
              <input
                type="range"
                min={0}
                max={100}
                value={volumePct}
                className="imm-volume-slider"
                aria-label="音量调节"
                onChange={(e) => void setVolume(Number(e.target.value) / 100)}
              />
              <span className="imm-volume-percent" aria-live="polite">
                {volumePct}%
              </span>
            </div>

            <button
              type="button"
              className={`imm-icon-btn imm-queue-btn ${queueDrawerOpen ? "active" : ""}`}
              onClick={toggleQueueDrawer}
              title={queueDrawerOpen ? "收起播放队列" : "打开播放队列"}
              aria-label="播放队列"
            >
              <ListMusic size={18} strokeWidth={1.85} />
              <span className="imm-queue-count">{queue.length}</span>
            </button>
          </div>
        </div>
      </footer>
    </section>
  );
}

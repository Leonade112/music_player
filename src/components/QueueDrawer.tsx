import { useMemo } from "react";
import { Heart, X } from "lucide-react";

import { useAppStore } from "../stores/useAppStore";
import { getPlayModeLabel } from "../utils/format";
import { QualityBadge } from "./QualityBadge";

export function QueueDrawer() {
  const isOpen = useAppStore((s) => s.queueDrawerOpen);
  const nowPlayingOpen = useAppStore((s) => s.nowPlayingOpen);
  const queue = useAppStore((s) => s.queue);
  const currentTrackId = useAppStore((s) => s.currentTrackId);
  const likedSongMids = useAppStore((s) => s.likedSongMids);
  const status = useAppStore((s) => s.status);
  const playMode = useAppStore((s) => s.playMode);

  const playTrack = useAppStore((s) => s.playTrack);
  const toggleLike = useAppStore((s) => s.toggleLike);
  const setQueueDrawerOpen = useAppStore((s) => s.setQueueDrawerOpen);

  const likedMidSet = useMemo(() => new Set(likedSongMids), [likedSongMids]);

  if (!isOpen) return null;

  return (
    <>
      <div
        className={`queue-scrim ${nowPlayingOpen ? "immersive" : ""}`}
        aria-hidden="true"
        onClick={() => setQueueDrawerOpen(false)}
      />

      <aside
        className={`queue-floating-drawer ${nowPlayingOpen ? "immersive" : ""}`}
        aria-label="播放队列"
      >
        <div className="queue-header">
          <div>
            <div className="queue-header-title">播放队列</div>
            <div className="queue-header-sub">
              {queue.length} 首歌曲 · {getPlayModeLabel(playMode)}
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            onClick={() => setQueueDrawerOpen(false)}
            title="收起队列"
            aria-label="收起队列"
          >
            <X size={16} strokeWidth={1.85} />
          </button>
        </div>

        <div className="queue-list">
          {queue.map((track) => {
            const isCurrent = track.id === currentTrackId;
            const isPlaying = isCurrent && status === "playing";
            const isLiked = track.songMid ? likedMidSet.has(track.songMid) : track.liked;
            return (
              <div
                key={track.id}
                role="button"
                tabIndex={0}
                className={`queue-item ${isCurrent ? "active" : ""}`}
                onClick={() => void playTrack(track.id)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    void playTrack(track.id);
                  }
                }}
              >
                {isCurrent ? (
                  <div className={`eq-bars ${isPlaying ? "playing" : ""}`} aria-hidden="true">
                    <span />
                    <span />
                    <span />
                  </div>
                ) : null}

                <div className="queue-item-meta">
                  <div style={{ display: "flex", alignItems: "center", gap: 6, minWidth: 0 }}>
                    <span className="queue-item-title">{track.title}</span>
                    <QualityBadge quality={track.actualQuality ?? track.qualityTag} />
                  </div>
                  <div className="queue-item-artist">{track.artist}</div>
                </div>

                <button
                  type="button"
                  className={`like-btn ${isLiked ? "liked" : ""}`}
                  onClick={(e) => {
                    e.stopPropagation();
                    void toggleLike(track.id);
                  }}
                  title={isLiked ? "取消喜欢" : "喜欢"}
                  aria-label={isLiked ? "取消喜欢" : "喜欢"}
                >
                  <Heart
                    size={14}
                    strokeWidth={1.9}
                    fill={isLiked ? "currentColor" : "none"}
                  />
                </button>
              </div>
            );
          })}
        </div>
      </aside>
    </>
  );
}

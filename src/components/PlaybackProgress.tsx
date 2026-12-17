import { useCallback, useEffect, useRef, useState } from "react";

import { useAppStore } from "../stores/useAppStore";
import { usePlaybackTickStore } from "../stores/usePlaybackTickStore";
import { formatTime } from "../utils/format";

/**
 * 独立的高频进度条组件。
 *
 * 严格架构边界：
 * - 只有本组件订阅 `usePlaybackTickStore`（由 Rust `app://playback-tick` 高频驱动）；
 * - 拖拽期间在组件内部维护局部预览进度，松手时调用 Rust `player_seek` 提交真实位置；
 * - 主布局、侧边栏、发现页和播放队列完全不受高频 tick 重渲染影响。
 */
interface PlaybackProgressProps {
  variant?: "default" | "immersive";
}

export function PlaybackProgress({ variant = "default" }: PlaybackProgressProps) {
  const positionMs = usePlaybackTickStore((s) => s.positionMs);
  const durationMs = usePlaybackTickStore((s) => s.durationMs);
  const seek = useAppStore((s) => s.seek);
  const showChorusMarker = useAppStore((s) => s.showChorusMarker);
  const chorusStartMs = useAppStore((s) => {
    const idx = s.currentIndex;
    if (idx === null || idx < 0 || idx >= s.queue.length) return null;
    return s.queue[idx]?.chorusStartMs ?? null;
  });

  const trackRef = useRef<HTMLDivElement | null>(null);
  const [dragMs, setDragMs] = useState<number | null>(null);
  const dragMsRef = useRef<number | null>(null);

  const calcPositionFromClientX = useCallback(
    (clientX: number): number => {
      const el = trackRef.current;
      if (!el || durationMs <= 0) return 0;
      const rect = el.getBoundingClientRect();
      const ratio = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
      return Math.round(ratio * durationMs);
    },
    [durationMs],
  );

  const isDragging = dragMs !== null;

  useEffect(() => {
    if (!isDragging) return;

    // 拖拽过程中（pointermove）仅更新组件本地预览时间，严禁高频调用 player_seek
    const handleMove = (event: PointerEvent) => {
      const next = calcPositionFromClientX(event.clientX);
      dragMsRef.current = next;
      setDragMs(next);
    };

    const commitAndRelease = () => {
      const target = dragMsRef.current;
      dragMsRef.current = null;
      if (target !== null) {
        // 先同步触发一次 player_seek（内部立即乐观写入目标 positionMs 并加锁过滤旧 seq），再释放拖拽态
        void seek(target);
      }
      setDragMs(null);
    };

    const cancelDrag = () => {
      dragMsRef.current = null;
      setDragMs(null);
    };

    window.addEventListener("pointermove", handleMove);
    window.addEventListener("pointerup", commitAndRelease);
    window.addEventListener("pointercancel", cancelDrag);
    window.addEventListener("blur", cancelDrag);
    return () => {
      window.removeEventListener("pointermove", handleMove);
      window.removeEventListener("pointerup", commitAndRelease);
      window.removeEventListener("pointercancel", cancelDrag);
      window.removeEventListener("blur", cancelDrag);
    };
  }, [isDragging, calcPositionFromClientX, seek]);

  const effectiveMs = dragMs ?? positionMs;
  const percent = durationMs > 0 ? Math.min(100, Math.max(0, (effectiveMs / durationMs) * 100)) : 0;
  const hasValidChorus =
    showChorusMarker &&
    typeof chorusStartMs === "number" &&
    chorusStartMs > 0 &&
    durationMs > 0 &&
    chorusStartMs < durationMs;
  const chorusPercent = hasValidChorus
    ? Math.min(99, Math.max(1, (chorusStartMs / durationMs) * 100))
    : 0;
  const chorusLabel = hasValidChorus ? `高潮 ${formatTime(chorusStartMs)}` : "";

  return (
    <div className={`progress-row ${variant === "immersive" ? "immersive" : ""}`}>
      <span className="progress-time">{formatTime(effectiveMs)}</span>

      <div
        ref={trackRef}
        className={`progress-hit-area ${dragMs !== null ? "dragging" : ""}`}
        role="slider"
        aria-label="播放进度"
        aria-valuemin={0}
        aria-valuemax={durationMs}
        aria-valuenow={effectiveMs}
        tabIndex={0}
        onPointerDown={(event) => {
          if (event.button !== 0 || durationMs <= 0) return;
          event.preventDefault();
          const next = calcPositionFromClientX(event.clientX);
          dragMsRef.current = next;
          setDragMs(next);
        }}
        onKeyDown={(event) => {
          if (durationMs <= 0) return;
          if (event.key === "ArrowRight") {
            event.preventDefault();
            void seek(Math.min(durationMs, effectiveMs + 5_000));
          } else if (event.key === "ArrowLeft") {
            event.preventDefault();
            void seek(Math.max(0, effectiveMs - 5_000));
          }
        }}
      >
        <div className="progress-track">
          <div className="progress-fill" style={{ width: `${percent}%` }} />
          {hasValidChorus && (
            <button
              type="button"
              className="progress-chorus-marker"
              style={{ left: `${chorusPercent}%` }}
              data-tooltip={chorusLabel}
              title={`点击跳转至${chorusLabel}`}
              aria-label={`跳转至${chorusLabel}`}
              onPointerDown={(event) => {
                event.stopPropagation();
              }}
              onClick={(event) => {
                event.stopPropagation();
                void seek(chorusStartMs);
              }}
            />
          )}
          <div className="progress-thumb" style={{ left: `${percent}%` }} />
        </div>
      </div>

      <span className="progress-time right">{formatTime(durationMs)}</span>
    </div>
  );
}

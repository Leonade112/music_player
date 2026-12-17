import { create } from "zustand";
import type { PlaybackTickPayload } from "../types/protocol";

/**
 * 独立的高频播放进度 Store（严格与主 AppStore 隔离）。
 *
 * 防竞态机制：
 * - 维护 `minAcceptedSeq` 与 `seekingLockCount`；
 * - 用户点击/松手 Seek 时，先同步乐观写入目标 `positionMs` 并加锁（`seekingLockCount + 1`），
 *   阻塞在途旧帧回写；待 `player_seek` 返回新 `seq` 后更新 `minAcceptedSeq` 并解锁；
 * - 所有 `payload.seq < minAcceptedSeq` 或锁定期内到达的过期 `app://playback-tick` 均直接丢弃，
 *   彻底杜绝点击/拖动松手时进度条闪回旧位置。
 */
interface PlaybackTickState {
  trackId: string | null;
  positionMs: number;
  durationMs: number;
  isPlaying: boolean;
  lastSeq: number;
  minAcceptedSeq: number;
  seekingLockCount: number;
  /** 最近一次进度基准更新的本地单调时间戳（`performance.now()`），供卡拉 OK 逐字 60fps 平滑插值 */
  tickTimestamp: number;

  beginOptimisticSeek: (targetMs: number) => void;
  commitSeekSeq: (returnedSeq: number, authoritativeMs: number) => void;
  abortOptimisticSeek: () => void;
  updateTick: (payload: PlaybackTickPayload) => void;
  syncFromSnapshot: (
    trackId: string | null,
    positionMs: number,
    durationMs: number,
    isPlaying: boolean,
    seq: number,
  ) => void;
}

const SEEK_LOCK_HARD_TIMEOUT_MS = 1_500;
let seekLockTimeoutHandle: number | null = null;

function clearSeekLockTimeout() {
  if (seekLockTimeoutHandle !== null && typeof window !== "undefined") {
    window.clearTimeout(seekLockTimeoutHandle);
    seekLockTimeoutHandle = null;
  }
}

function armSeekLockTimeout(forceUnlock: () => void) {
  clearSeekLockTimeout();
  if (typeof window !== "undefined") {
    seekLockTimeoutHandle = window.setTimeout(() => {
      seekLockTimeoutHandle = null;
      forceUnlock();
    }, SEEK_LOCK_HARD_TIMEOUT_MS);
  }
}

export const usePlaybackTickStore = create<PlaybackTickState>((set) => ({
  trackId: null,
  positionMs: 0,
  durationMs: 0,
  isPlaying: false,
  lastSeq: 0,
  minAcceptedSeq: 0,
  seekingLockCount: 0,
  tickTimestamp: typeof performance !== "undefined" ? performance.now() : 0,

  beginOptimisticSeek: (targetMs) => {
    armSeekLockTimeout(() => {
      set((prev) =>
        prev.seekingLockCount > 0
          ? {
              seekingLockCount: 0,
              tickTimestamp: performance.now(),
            }
          : prev,
      );
    });
    set((prev) => {
      const clamped =
        prev.durationMs > 0
          ? Math.min(prev.durationMs, Math.max(0, Math.round(targetMs)))
          : Math.max(0, Math.round(targetMs));
      return {
        positionMs: clamped,
        seekingLockCount: prev.seekingLockCount + 1,
        tickTimestamp: performance.now(),
      };
    });
  },

  commitSeekSeq: (returnedSeq, authoritativeMs) =>
    set((prev) => {
      const nextLock = Math.max(0, prev.seekingLockCount - 1);
      if (nextLock === 0) {
        clearSeekLockTimeout();
      }
      const nextMinSeq = Math.max(prev.minAcceptedSeq, returnedSeq);
      const nextLastSeq = Math.max(prev.lastSeq, returnedSeq);
      return {
        seekingLockCount: nextLock,
        minAcceptedSeq: nextMinSeq,
        lastSeq: nextLastSeq,
        // 若期间又发起了更新的 Seek（nextLock > 0），保留最新乐观目标值
        positionMs: nextLock === 0 ? authoritativeMs : prev.positionMs,
        tickTimestamp: performance.now(),
      };
    }),

  abortOptimisticSeek: () =>
    set((prev) => {
      const nextLock = Math.max(0, prev.seekingLockCount - 1);
      if (nextLock === 0) {
        clearSeekLockTimeout();
      }
      return {
        seekingLockCount: nextLock,
        tickTimestamp: performance.now(),
      };
    }),

  updateTick: (payload) =>
    set((prev) => {
      // 正在等待 player_seek 返回或到达过期代际帧时，直接丢弃绝不回写旧进度
      if (prev.seekingLockCount > 0) {
        return prev;
      }
      if (payload.seq < prev.minAcceptedSeq) {
        return prev;
      }
      return {
        trackId: payload.trackId,
        positionMs: payload.positionMs,
        durationMs: payload.durationMs,
        isPlaying: payload.isPlaying,
        lastSeq: payload.seq,
        minAcceptedSeq: Math.max(prev.minAcceptedSeq, payload.seq),
        tickTimestamp: performance.now(),
      };
    }),

  syncFromSnapshot: (trackId, positionMs, durationMs, isPlaying, seq) =>
    set((prev) => {
      // Seek 正在提交中时，不让旧快照回写进度条位置
      if (prev.seekingLockCount > 0) {
        return {
          trackId,
          durationMs,
          isPlaying,
        };
      }
      if (seq > 0 && seq < prev.minAcceptedSeq) {
        return prev;
      }
      return {
        trackId,
        positionMs,
        durationMs,
        isPlaying,
        lastSeq: Math.max(prev.lastSeq, seq),
        minAcceptedSeq: Math.max(prev.minAcceptedSeq, seq),
        tickTimestamp: performance.now(),
      };
    }),
}));

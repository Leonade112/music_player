import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";

import { useAppStore } from "../stores/useAppStore";
import { useLyricStore } from "../stores/useLyricStore";
import { usePlaybackTickStore } from "../stores/usePlaybackTickStore";
import type { LyricLine } from "../types/protocol";
import { formatTime } from "../utils/format";

interface KaraokeLyricViewProps {
  isVisible: boolean;
}

function findActiveLineIndex(lines: LyricLine[], nowMs: number): number {
  if (lines.length === 0) return -1;
  if (nowMs < lines[0].startMs) return -1;

  let lo = 0;
  let hi = lines.length - 1;
  let ans = 0;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (lines[mid].startMs <= nowMs) {
      ans = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  return ans;
}

function getInterpolatedNowMs(): number {
  const tick = usePlaybackTickStore.getState();
  if (!tick.isPlaying || tick.seekingLockCount > 0) {
    return tick.positionMs;
  }
  const elapsed = Math.max(0, Math.min(260, performance.now() - tick.tickTimestamp));
  const est = tick.positionMs + elapsed;
  return tick.durationMs > 0 ? Math.min(tick.durationMs, est) : est;
}

/**
 * 独立的高帧率卡拉 OK 逐字歌词视口：
 * - 不通过 React hook 订阅 80ms `positionMs`，仅在当前演唱行号切换时触发极低频 React 状态更新；
 * - 逐字扫色（QRC）由 `requestAnimationFrame` 直接写 DOM `--w-p` CSS 变量驱动 60fps 丝滑渐变，
 *   暂停或收起全屏页时立即停止 rAF 零开销；
 * - 支持滚轮自由浏览（3.5 秒无操作平滑回正）、悬停显示时间胶囊、点击任意句精确 `player_seek`、
 *   以及 `译`（翻译）/ `音`（罗马音）持久化开关。
 */
export function KaraokeLyricView({ isVisible }: KaraokeLyricViewProps) {
  const lyric = useLyricStore((s) => s.lyric);
  const loading = useLyricStore((s) => s.loading);

  const status = useAppStore((s) => s.status);
  const showLyricTrans = useAppStore((s) => s.showLyricTrans);
  const showLyricRoma = useAppStore((s) => s.showLyricRoma);
  const setLyricPrefs = useAppStore((s) => s.setLyricPrefs);
  const seek = useAppStore((s) => s.seek);

  const [activeIndex, setActiveIndex] = useState(-1);
  const [manualBrowsing, setManualBrowsing] = useState(false);

  const viewportRef = useRef<HTMLDivElement | null>(null);
  const lineRefs = useRef<Map<number, HTMLButtonElement>>(new Map());
  const activeWordRefs = useRef<Array<HTMLSpanElement | null>>([]);
  const activeIndexRef = useRef(-1);
  const manualBrowsingRef = useRef(false);
  const browseTimerRef = useRef<number | null>(null);

  const lines = lyric?.lines ?? [];
  const isTimed =
    lyric !== null &&
    lines.length > 0 &&
    (lyric.kind === "qrc" || lyric.kind === "lrc");
  const isQrc = lyric?.kind === "qrc";
  const isPlaying = status === "playing";

  const scrollToLine = useCallback((idx: number, instant = false) => {
    const vp = viewportRef.current;
    if (!vp) return;
    if (idx < 0) {
      vp.scrollTo({ top: 0, behavior: instant ? "auto" : "smooth" });
      return;
    }
    const el = lineRefs.current.get(idx);
    if (!el) return;
    const targetTop = el.offsetTop - (vp.clientHeight - el.offsetHeight) / 2;
    vp.scrollTo({
      top: Math.max(0, targetTop),
      behavior: instant ? "auto" : "smooth",
    });
  }, []);

  const clearBrowseTimer = useCallback(() => {
    if (browseTimerRef.current !== null) {
      window.clearTimeout(browseTimerRef.current);
      browseTimerRef.current = null;
    }
  }, []);

  const exitManualBrowseAndRecenter = useCallback(() => {
    clearBrowseTimer();
    manualBrowsingRef.current = false;
    setManualBrowsing(false);
    scrollToLine(activeIndexRef.current, false);
  }, [clearBrowseTimer, scrollToLine]);

  const paintWordsAt = useCallback(
    (lineIdx: number, nowMs: number) => {
      if (!isQrc || lineIdx < 0 || lineIdx >= lines.length) return;
      const line = lines[lineIdx];
      if (!line || line.words.length === 0) return;

      const spans = activeWordRefs.current;
      for (let i = 0; i < line.words.length; i += 1) {
        const el = spans[i];
        if (!el) continue;
        const w = line.words[i];
        let pct = 0;
        if (nowMs <= w.startMs) {
          pct = 0;
        } else if (w.durationMs <= 0 || nowMs >= w.startMs + w.durationMs) {
          pct = 100;
        } else {
          pct = ((nowMs - w.startMs) / w.durationMs) * 100;
        }
        el.style.setProperty("--w-p", `${pct.toFixed(1)}%`);
        el.dataset.swept = pct >= 99.5 ? "done" : pct > 0.5 ? "mid" : "idle";
      }
    },
    [isQrc, lines],
  );

  // 切歌或加载新歌词文档时重置行定位
  useEffect(() => {
    clearBrowseTimer();
    manualBrowsingRef.current = false;
    setManualBrowsing(false);
    activeWordRefs.current = [];

    if (!isTimed) {
      activeIndexRef.current = -1;
      setActiveIndex(-1);
      return;
    }

    const nowMs = getInterpolatedNowMs();
    const initialIdx = findActiveLineIndex(lines, nowMs);
    activeIndexRef.current = initialIdx;
    setActiveIndex(initialIdx);

    const raf = window.requestAnimationFrame(() => {
      scrollToLine(initialIdx, true);
      paintWordsAt(initialIdx, nowMs);
    });
    return () => window.cancelAnimationFrame(raf);
  }, [lyric, isTimed, lines, clearBrowseTimer, scrollToLine, paintWordsAt]);

  // 当前行号变更或刚展开全屏页时：自动居中滚动 & 首帧立即绘制当前行逐字进度
  useLayoutEffect(() => {
    if (!isVisible || !isTimed) return;
    paintWordsAt(activeIndex, getInterpolatedNowMs());
    if (!manualBrowsingRef.current) {
      scrollToLine(activeIndex, false);
    }
  }, [activeIndex, isVisible, isTimed, paintWordsAt, scrollToLine]);

  // 展开全屏播放页瞬间立刻对准当前行（无多余长距离滚动）
  useEffect(() => {
    if (!isVisible || !isTimed) return;
    const raf = window.requestAnimationFrame(() => {
      scrollToLine(activeIndexRef.current, true);
      paintWordsAt(activeIndexRef.current, getInterpolatedNowMs());
    });
    return () => window.cancelAnimationFrame(raf);
  }, [isVisible, isTimed, scrollToLine, paintWordsAt]);

  // 订阅高频进度 Store 变化（兼容暂停状态下拖动进度条/切歌即时刷新）
  useEffect(() => {
    if (!isVisible || !isTimed) return;

    const syncOnce = () => {
      const nowMs = getInterpolatedNowMs();
      const idx = findActiveLineIndex(lines, nowMs);
      if (idx !== activeIndexRef.current) {
        activeIndexRef.current = idx;
        setActiveIndex(idx);
      } else {
        paintWordsAt(idx, nowMs);
      }
    };

    syncOnce();
    const unsub = usePlaybackTickStore.subscribe(syncOnce);
    return unsub;
  }, [isVisible, isTimed, lines, paintWordsAt]);

  // 仅在全屏页可见且处于播放中时运行 60fps rAF 逐字插值循环
  useEffect(() => {
    if (!isVisible || !isTimed || !isPlaying) return;

    let rafId = 0;
    const step = () => {
      const nowMs = getInterpolatedNowMs();
      const idx = findActiveLineIndex(lines, nowMs);
      if (idx !== activeIndexRef.current) {
        activeIndexRef.current = idx;
        setActiveIndex(idx);
      } else {
        paintWordsAt(idx, nowMs);
      }
      rafId = window.requestAnimationFrame(step);
    };

    rafId = window.requestAnimationFrame(step);
    return () => window.cancelAnimationFrame(rafId);
  }, [isVisible, isTimed, isPlaying, lines, paintWordsAt]);

  useEffect(() => () => clearBrowseTimer(), [clearBrowseTimer]);

  const handleManualScrollIntent = () => {
    if (!isTimed) return;
    manualBrowsingRef.current = true;
    setManualBrowsing(true);
    clearBrowseTimer();
    browseTimerRef.current = window.setTimeout(() => {
      manualBrowsingRef.current = false;
      setManualBrowsing(false);
      scrollToLine(activeIndexRef.current, false);
    }, 3500);
  };

  const handleLineClick = (line: LyricLine, idx: number) => {
    if (!isTimed) return;
    clearBrowseTimer();
    manualBrowsingRef.current = false;
    setManualBrowsing(false);
    activeIndexRef.current = idx;
    setActiveIndex(idx);
    scrollToLine(idx, false);
    void seek(line.startMs);
  };

  const setLineRef = (idx: number, el: HTMLButtonElement | null) => {
    if (el) {
      lineRefs.current.set(idx, el);
    } else {
      lineRefs.current.delete(idx);
    }
  };

  const hasTrans = Boolean(lyric?.hasTrans);
  const hasRoma = Boolean(lyric?.hasRoma);
  const showTransEffective = hasTrans && showLyricTrans;
  const showRomaEffective = hasRoma && showLyricRoma;

  return (
    <div className="imm-karaoke-shell">
      <div
        ref={viewportRef}
        className={`imm-karaoke-viewport ${manualBrowsing ? "browsing" : ""}`}
        aria-label="歌词区域"
        onWheel={handleManualScrollIntent}
        onTouchMove={handleManualScrollIntent}
      >
        {loading && !lyric ? (
          <div className="imm-lyric-empty-state">
            <span className="imm-lyric-status-text">正在加载歌词…</span>
          </div>
        ) : !lyric || lines.length === 0 ? (
          <div className="imm-lyric-empty-state">
            <span className="imm-lyric-status-text">
              {lyric?.notice || (lyric?.kind === "instrumental" ? "纯音乐，请欣赏" : "暂无歌词")}
            </span>
          </div>
        ) : lyric.kind === "plain" ? (
          <div className="imm-karaoke-list plain">
            {lines.map((line, idx) => (
              <div key={`${line.startMs}-${idx}`} className="imm-plain-line">
                {line.text}
              </div>
            ))}
          </div>
        ) : (
          <div className="imm-karaoke-list">
            {lines.map((line, idx) => {
              const isActive = idx === activeIndex;
              const distance = activeIndex >= 0 ? Math.abs(idx - activeIndex) : idx;
              const proximityClass = isActive
                ? "active"
                : distance === 1
                  ? "near"
                  : distance === 2
                    ? "mid"
                    : "far";

              return (
                <button
                  key={`${line.startMs}-${idx}`}
                  ref={(el) => setLineRef(idx, el)}
                  type="button"
                  className={`imm-karaoke-line ${proximityClass}`}
                  onClick={() => handleLineClick(line, idx)}
                >
                  <div className="imm-karaoke-line-body">
                    {showRomaEffective && line.roma && (
                      <div className="imm-lyric-roma">{line.roma}</div>
                    )}

                    <div className="imm-lyric-primary">
                      {isActive && isQrc && line.words.length > 0 ? (
                        line.words.map((word, wi) => (
                          <span
                            key={`${lyric.trackId}-${idx}-${wi}-${word.startMs}`}
                            ref={(el) => {
                              activeWordRefs.current[wi] = el;
                            }}
                            className="imm-qrc-word"
                            style={{ "--w-p": "0%" } as React.CSSProperties}
                          >
                            {word.text}
                          </span>
                        ))
                      ) : (
                        <span>{line.text}</span>
                      )}
                    </div>

                    {showTransEffective && line.trans && (
                      <div className="imm-lyric-trans">{line.trans}</div>
                    )}
                  </div>

                  <span className="imm-lyric-hover-time" aria-hidden="true">
                    {formatTime(line.startMs)}
                  </span>
                </button>
              );
            })}
          </div>
        )}
      </div>

      {/* 右下角极简歌词辅助栏：译 / 音 开关 + 手动浏览时的轻巧回正键 */}
      <div className="imm-lyric-toolbar">
        {manualBrowsing && isTimed && (
          <button
            type="button"
            className="imm-lyric-recenter-btn"
            onClick={exitManualBrowseAndRecenter}
          >
            回到当前
          </button>
        )}

        <div className="imm-lyric-toggle-group">
          <button
            type="button"
            className={`imm-lyric-pill ${showTransEffective ? "active" : ""}`}
            disabled={!hasTrans}
            onClick={() => void setLyricPrefs(!showLyricTrans, showLyricRoma)}
            title={hasTrans ? (showLyricTrans ? "隐藏翻译" : "显示翻译") : "当前歌曲暂无翻译"}
            aria-pressed={showTransEffective}
          >
            译
          </button>
          <button
            type="button"
            className={`imm-lyric-pill ${showRomaEffective ? "active" : ""}`}
            disabled={!hasRoma}
            onClick={() => void setLyricPrefs(showLyricTrans, !showLyricRoma)}
            title={hasRoma ? (showLyricRoma ? "隐藏罗马音" : "显示罗马音") : "当前歌曲暂无罗马音"}
            aria-pressed={showRomaEffective}
          >
            音
          </button>
        </div>
      </div>
    </div>
  );
}

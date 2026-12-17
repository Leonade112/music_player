import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Check } from "lucide-react";

import { useAppStore } from "../stores/useAppStore";
import type { QualityLevel } from "../types/protocol";
import { getQualityLabel } from "../utils/format";
import { QualityBadge } from "./QualityBadge";

const VIEWPORT_PADDING = 10;

interface QualityOption {
  level: QualityLevel;
  title: string;
  spec: string;
}

const QUALITY_OPTIONS: QualityOption[] = [
  { level: "hiRes", title: "Hi-Res", spec: "高解析无损 · 最高 96kHz/24bit" },
  { level: "sq", title: "SQ", spec: "无损品质 · FLAC" },
  { level: "hq", title: "HQ", spec: "极高音质 · 320kbps" },
  { level: "standard", title: "标准", spec: "标准音质 · 128kbps" },
];

interface QualitySelectorPopoverProps {
  variant?: "default" | "immersive";
  actualQuality?: QualityLevel | null;
}

/**
 * 向上弹出的音质二级选择浮层（底栏播放条与全屏沉浸页复用，样式与浅/深/玻璃态主题统一）。
 */
export function QualitySelectorPopover({
  variant = "default",
  actualQuality,
}: QualitySelectorPopoverProps) {
  const quality = useAppStore((s) => s.quality);
  const setQuality = useAppStore((s) => s.setQuality);
  const closeTrackMenu = useAppStore((s) => s.closeTrackMenu);

  const [open, setOpen] = useState(false);
  const [coords, setCoords] = useState({ left: -9999, top: -9999 });
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const popoverRef = useRef<HTMLDivElement | null>(null);

  const displayedQuality = actualQuality ?? quality;
  const isDowngraded = Boolean(actualQuality && actualQuality !== quality);

  const reposition = useCallback(() => {
    if (!triggerRef.current || !popoverRef.current) return;
    const triggerRect = triggerRef.current.getBoundingClientRect();
    const popRect = popoverRef.current.getBoundingClientRect();

    let left =
      variant === "immersive"
        ? triggerRect.left - 8
        : triggerRect.right - popRect.width + 12;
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
  }, [variant]);

  useLayoutEffect(() => {
    if (!open) return;
    reposition();
  }, [open, reposition, isDowngraded]);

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

    window.addEventListener("mousedown", handleMouseDown);
    window.addEventListener("keydown", handleKeyDown, true);
    window.addEventListener("resize", reposition);
    return () => {
      window.removeEventListener("mousedown", handleMouseDown);
      window.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("resize", reposition);
    };
  }, [open, reposition]);

  const handleSelect = (level: QualityLevel) => {
    setOpen(false);
    if (level !== quality) {
      void setQuality(level);
    }
  };

  return (
    <div className={`quality-selector-wrap ${variant}`}>
      <button
        ref={triggerRef}
        type="button"
        className={
          variant === "immersive"
            ? `imm-quality-btn ${open ? "open" : ""}`
            : `quality-switch-btn ${open ? "open" : ""}`
        }
        onClick={() => {
          if (!open) {
            closeTrackMenu();
          }
          setOpen((v) => !v);
        }}
        title={
          isDowngraded && actualQuality
            ? `目标音质 ${getQualityLabel(quality)} · 当前实际以 ${getQualityLabel(actualQuality)} 播放`
            : `音质设置：${getQualityLabel(quality)}`
        }
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label="选择播放音质"
      >
        <QualityBadge quality={displayedQuality} />
      </button>

      {open &&
        createPortal(
          <div
            ref={popoverRef}
            className={`quality-popover ${variant}`}
            style={{ left: coords.left, top: coords.top }}
            role="menu"
            aria-label="音质选择"
          >
            <div className="quality-popover-header">
              <span className="quality-popover-title">优先音质</span>
              {isDowngraded && actualQuality && (
                <span className="quality-popover-downgrade">
                  当前歌曲实际以 {getQualityLabel(actualQuality)} 播放
                </span>
              )}
            </div>

            <div className="quality-popover-list">
              {QUALITY_OPTIONS.map((opt) => {
                const selected = quality === opt.level;
                const isActual = actualQuality === opt.level;
                return (
                  <button
                    key={opt.level}
                    type="button"
                    role="menuitemradio"
                    aria-checked={selected}
                    className={`quality-option-row ${selected ? "selected" : ""}`}
                    onClick={() => handleSelect(opt.level)}
                  >
                    <div className="quality-option-copy">
                      <div className="quality-option-top">
                        <span className="quality-option-name">{opt.title}</span>
                        {isDowngraded && isActual && (
                          <span className="quality-actual-pill">当前播放</span>
                        )}
                      </div>
                      <span className="quality-option-spec">{opt.spec}</span>
                    </div>
                    <span className="quality-option-check" aria-hidden="true">
                      {selected && <Check size={14.5} strokeWidth={2.3} />}
                    </span>
                  </button>
                );
              })}
            </div>
          </div>,
          document.body,
        )}
    </div>
  );
}

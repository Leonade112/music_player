import { useEffect, useRef, useState } from "react";
import { Check } from "lucide-react";

import { useAppStore } from "../stores/useAppStore";
import type { QualityLevel } from "../types/protocol";
import { getQualityLabel } from "../utils/format";
import { QualityBadge } from "./QualityBadge";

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
  const wrapRef = useRef<HTMLDivElement | null>(null);

  const displayedQuality = actualQuality ?? quality;
  const isDowngraded = Boolean(actualQuality && actualQuality !== quality);

  useEffect(() => {
    if (!open) return;

    const handleMouseDown = (event: MouseEvent) => {
      if (wrapRef.current?.contains(event.target as Node)) return;
      setOpen(false);
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.stopImmediatePropagation();
      setOpen(false);
    };

    window.addEventListener("mousedown", handleMouseDown);
    window.addEventListener("keydown", handleKeyDown, true);
    return () => {
      window.removeEventListener("mousedown", handleMouseDown);
      window.removeEventListener("keydown", handleKeyDown, true);
    };
  }, [open]);

  const handleSelect = (level: QualityLevel) => {
    setOpen(false);
    if (level !== quality) {
      void setQuality(level);
    }
  };

  return (
    <div ref={wrapRef} className={`quality-selector-wrap ${variant}`}>
      <button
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

      {open && (
        <div
          className={`quality-popover ${variant}`}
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
        </div>
      )}
    </div>
  );
}

import { useEffect, useRef } from "react";

import { spectrumBus } from "../stores/spectrumBus";

interface SpectrumCanvasProps {
  width: number;
  height: number;
  barColor?: string;
  idleColor?: string;
}

/**
 * 零 React 重渲染的频谱画布组件。
 *
 * 直接订阅 `spectrumBus`（承接 Rust `app://spectrum-frame`），
 * 仅在 Canvas 2D 上下文中重绘柱状频谱，不触发任何 React setState。
 */
export function SpectrumCanvas({
  width,
  height,
  barColor,
  idleColor,
}: SpectrumCanvasProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;

    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.floor(width * dpr);
    canvas.height = Math.floor(height * dpr);
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const draw = (bands: number[], active: boolean) => {
      ctx.save();
      ctx.scale(dpr, dpr);
      ctx.clearRect(0, 0, width, height);

      const accent =
        barColor ||
        getComputedStyle(document.documentElement).getPropertyValue("--accent").trim() ||
        "#31c27c";
      const muted =
        idleColor ||
        getComputedStyle(document.documentElement).getPropertyValue("--track-rail").trim() ||
        "rgba(128,128,128,0.2)";

      const count = bands.length || 24;
      const gap = 3;
      const barWidth = Math.max(2, (width - gap * (count - 1)) / count);

      for (let i = 0; i < count; i++) {
        const val = active ? Math.min(1, Math.max(0.06, bands[i] ?? 0.06)) : 0.08;
        const barH = Math.max(2, val * height);
        const x = i * (barWidth + gap);
        const y = height - barH;

        ctx.fillStyle = active ? accent : muted;
        ctx.globalAlpha = active ? 0.45 + val * 0.55 : 0.6;
        ctx.beginPath();
        ctx.roundRect(x, y, barWidth, barH, Math.min(2, barWidth / 2));
        ctx.fill();
      }
      ctx.restore();
    };

    const unsubscribe = spectrumBus.subscribe((frame) => {
      draw(frame.bands, frame.active);
    });

    return unsubscribe;
  }, [width, height, barColor, idleColor]);

  return (
    <canvas
      ref={canvasRef}
      style={{ width, height, display: "block" }}
      aria-label="音频频谱占位指示"
    />
  );
}

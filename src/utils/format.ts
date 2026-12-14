import type { PlayMode, QualityLevel } from "../types/protocol";

export function formatTime(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return "00:00";
  const totalSeconds = Math.floor(ms / 1000);
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 MB";
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`;
  }
  if (bytes < 1024 * 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

export function formatListenCount(count: number): string {
  if (!Number.isFinite(count) || count <= 0) return "";
  if (count >= 100_000_000) {
    return `${(count / 100_000_000).toFixed(1)}亿`;
  }
  if (count >= 10_000) {
    return `${(count / 10_000).toFixed(1)}万`;
  }
  return `${count}`;
}

export function getQualityLabel(quality: QualityLevel): string {
  switch (quality) {
    case "standard":
      return "标准";
    case "hq":
      return "HQ";
    case "sq":
      return "SQ";
    case "hiRes":
      return "Hi-Res";
  }
}

export function getQualityDescription(quality: QualityLevel): string {
  switch (quality) {
    case "standard":
      return "标准品质 · 128kbps";
    case "hq":
      return "高品质 · 320kbps";
    case "sq":
      return "无损品质 · FLAC 16bit";
    case "hiRes":
      return "高解析度 · 24bit/96kHz";
  }
}

export function getNextQuality(quality: QualityLevel): QualityLevel {
  const order: QualityLevel[] = ["standard", "hq", "sq", "hiRes"];
  const idx = order.indexOf(quality);
  return order[(idx + 1) % order.length];
}

export function getPlayModeLabel(mode: PlayMode): string {
  switch (mode) {
    case "sequential":
      return "顺序播放";
    case "repeatAll":
      return "列表循环";
    case "repeatOne":
      return "单曲循环";
    case "shuffle":
      return "随机播放";
  }
}

export function getNextPlayMode(mode: PlayMode): PlayMode {
  const order: PlayMode[] = ["repeatAll", "repeatOne", "shuffle", "sequential"];
  const idx = order.indexOf(mode);
  return order[(idx + 1) % order.length];
}

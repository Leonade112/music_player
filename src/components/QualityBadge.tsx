import type { QualityLevel } from "../types/protocol";
import { getQualityLabel } from "../utils/format";

interface QualityBadgeProps {
  quality: QualityLevel;
}

/**
 * 统一微缩音质徽标（SQ / HQ / Hi-Res / 标准），克制细描边半透明质感。
 */
export function QualityBadge({ quality }: QualityBadgeProps) {
  return <span className={`q-badge ${quality}`}>{getQualityLabel(quality)}</span>;
}

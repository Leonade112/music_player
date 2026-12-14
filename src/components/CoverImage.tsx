import { useEffect, useMemo, useState, type ReactNode } from "react";

interface CoverImageProps {
  src: string | null | undefined;
  fallbackSrcs?: Array<string | null | undefined>;
  alt?: string;
  className?: string;
  fallback: ReactNode;
}

/**
 * 统一的封面渲染组件：
 * - 优先渲染 Rust `qmcover` 自定义协议磁盘缓存图片或内嵌 Data URL；
 * - 支持传入有序备用封面列表（如每日 30 首无独立封面或首曲封面失败时顺延使用后续曲目真实专辑封面）；
 * - 仅当全部候选地址均为空或加载异常时，才回退到低饱和占位图标，绝不出现裂图。
 */
export function CoverImage({
  src,
  fallbackSrcs,
  alt = "",
  className = "cover-img",
  fallback,
}: CoverImageProps) {
  const candidates = useMemo(() => {
    const out: string[] = [];
    const seen = new Set<string>();
    for (const item of [src, ...(fallbackSrcs ?? [])]) {
      const trimmed = item?.trim();
      if (trimmed && !seen.has(trimmed)) {
        seen.add(trimmed);
        out.push(trimmed);
      }
    }
    return out;
  }, [src, fallbackSrcs]);

  const candidatesKey = candidates.join("|");
  const [candidateIndex, setCandidateIndex] = useState(0);

  useEffect(() => {
    setCandidateIndex(0);
  }, [candidatesKey]);

  const activeSrc = candidates[candidateIndex];
  if (!activeSrc) {
    return <>{fallback}</>;
  }

  return (
    <img
      src={activeSrc}
      alt={alt}
      className={className}
      loading="lazy"
      decoding="async"
      onError={() => setCandidateIndex((idx) => idx + 1)}
    />
  );
}

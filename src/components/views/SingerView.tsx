import { useEffect, useState } from "react";
import { Play, RefreshCw, UserRound } from "lucide-react";

import { backendBridge, isTauriRuntime } from "../../services/bridge";
import { useAppStore } from "../../stores/useAppStore";
import type { SingerDetailData } from "../../types/protocol";
import { getSoftCoverBackground } from "../../utils/artwork";
import { CoverImage } from "../CoverImage";
import { VirtualTrackList } from "../VirtualTrackList";

interface SingerViewProps {
  singerMid: string;
}

export function SingerView({ singerMid }: SingerViewProps) {
  const playQueue = useAppStore((s) => s.playQueue);

  const [detail, setDetail] = useState<SingerDetailData | null>(null);
  const [loading, setLoading] = useState(true);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [reloadTick, setReloadTick] = useState(0);

  useEffect(() => {
    if (!isTauriRuntime()) {
      setLoading(false);
      return;
    }

    let cancelled = false;
    setLoading(true);
    setErrorMsg(null);

    const load = async () => {
      try {
        const res = await backendBridge.onlineGetSingerDetail(singerMid);
        if (!cancelled) setDetail(res);
      } catch (err) {
        if (!cancelled) {
          setDetail(null);
          setErrorMsg(err instanceof Error ? err.message : String(err || "加载歌手详情失败"));
        }
      } finally {
        if (!cancelled) setLoading(false);
      }
    };

    void load();
    return () => {
      cancelled = true;
    };
  }, [singerMid, reloadTick]);

  if (loading) {
    return (
      <div className="view-container">
        <div className="loading-placeholder">正在加载歌手热门歌曲…</div>
      </div>
    );
  }

  if (errorMsg || !detail) {
    return (
      <div className="view-container">
        <div className="empty-state">
          <p style={{ margin: "0 0 12px" }}>{errorMsg ?? "未找到该歌手"}</p>
          <button
            type="button"
            className="soft-capsule-btn"
            onClick={() => setReloadTick((n) => n + 1)}
          >
            <RefreshCw size={14} strokeWidth={1.9} />
            重新加载
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="view-container">
      <div className="playlist-editorial-header">
        <div
          className="playlist-editorial-cover circular"
          style={{ background: getSoftCoverBackground(detail.mid) }}
        >
          <CoverImage
            src={detail.avatarUrl}
            fallback={<UserRound size={42} strokeWidth={1.45} />}
          />
        </div>

        <div className="playlist-editorial-meta">
          <h1 className="page-title" style={{ marginBottom: 6 }}>
            {detail.name}
          </h1>
          <p className="playlist-editorial-desc">
            {detail.totalSongs > 0 ? `热门曲目 · 共 ${detail.totalSongs} 首作品` : "热门歌曲"}
            {detail.description ? ` · ${detail.description}` : ""}
          </p>
          <div className="action-pills" style={{ marginBottom: 0 }}>
            <button
              type="button"
              className="soft-capsule-btn"
              disabled={detail.tracks.length === 0}
              onClick={() => void playQueue(detail.tracks, 0)}
            >
              <Play size={14} fill="currentColor" />
              播放热门歌曲
            </button>
          </div>
        </div>
      </div>

      <VirtualTrackList tracks={detail.tracks} emptyMessage="暂无热门歌曲" />
    </div>
  );
}

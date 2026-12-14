import { useEffect, useState } from "react";
import { Disc3, Play, RefreshCw } from "lucide-react";

import { backendBridge, isTauriRuntime } from "../../services/bridge";
import { useAppStore } from "../../stores/useAppStore";
import type { AlbumDetailData } from "../../types/protocol";
import { getSoftCoverBackground } from "../../utils/artwork";
import { CoverImage } from "../CoverImage";
import { VirtualTrackList } from "../VirtualTrackList";

interface AlbumViewProps {
  albumMid: string;
}

export function AlbumView({ albumMid }: AlbumViewProps) {
  const playQueue = useAppStore((s) => s.playQueue);
  const navigateTo = useAppStore((s) => s.navigateTo);

  const [detail, setDetail] = useState<AlbumDetailData | null>(null);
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
        const res = await backendBridge.onlineGetAlbumDetail(albumMid);
        if (!cancelled) setDetail(res);
      } catch (err) {
        if (!cancelled) {
          setDetail(null);
          setErrorMsg(err instanceof Error ? err.message : String(err || "加载专辑详情失败"));
        }
      } finally {
        if (!cancelled) setLoading(false);
      }
    };

    void load();
    return () => {
      cancelled = true;
    };
  }, [albumMid, reloadTick]);

  if (loading) {
    return (
      <div className="view-container">
        <div className="loading-placeholder">正在加载专辑详情…</div>
      </div>
    );
  }

  if (errorMsg || !detail) {
    return (
      <div className="view-container">
        <div className="empty-state">
          <p style={{ margin: "0 0 12px" }}>{errorMsg ?? "未找到该专辑"}</p>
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
          className="playlist-editorial-cover"
          style={{ background: getSoftCoverBackground(detail.mid) }}
        >
          <CoverImage
            src={detail.coverUrl}
            fallback={<Disc3 size={38} strokeWidth={1.5} />}
          />
        </div>

        <div className="playlist-editorial-meta">
          <h1 className="page-title" style={{ marginBottom: 6 }}>
            {detail.name}
          </h1>
          <p className="playlist-editorial-desc">
            {detail.singerMid ? (
              <button
                type="button"
                className="inline-meta-link"
                onClick={() => void navigateTo({ kind: "singer", mid: detail.singerMid! })}
              >
                {detail.artist}
              </button>
            ) : (
              <span>{detail.artist}</span>
            )}
            {detail.publishTime ? ` · ${detail.publishTime}` : ""}
            {detail.company ? ` · ${detail.company}` : ""}
            {` · ${detail.tracks.length} 首歌曲`}
          </p>
          <div className="action-pills" style={{ marginBottom: 0 }}>
            <button
              type="button"
              className="soft-capsule-btn"
              disabled={detail.tracks.length === 0}
              onClick={() => void playQueue(detail.tracks, 0)}
            >
              <Play size={14} fill="currentColor" />
              播放全部
            </button>
          </div>
        </div>
      </div>

      <VirtualTrackList tracks={detail.tracks} emptyMessage="该专辑暂无可展示曲目" />
    </div>
  );
}

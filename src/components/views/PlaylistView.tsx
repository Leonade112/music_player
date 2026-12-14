import { useEffect, useMemo, useState } from "react";
import { ArrowDownToLine, Music2, Play, RefreshCw } from "lucide-react";

import { backendBridge, isTauriRuntime } from "../../services/bridge";
import { useAppStore } from "../../stores/useAppStore";
import type { PlaylistDetailData } from "../../types/protocol";
import { getSoftCoverBackground } from "../../utils/artwork";
import { CoverImage } from "../CoverImage";
import { VirtualTrackList } from "../VirtualTrackList";

interface PlaylistViewProps {
  playlistId: string;
}

export function PlaylistView({ playlistId }: PlaylistViewProps) {
  const playlists = useAppStore((s) => s.playlists);
  const playQueue = useAppStore((s) => s.playQueue);
  const navigateTo = useAppStore((s) => s.navigateTo);
  const cachePlaylistTracks = useAppStore((s) => s.cachePlaylistTracks);

  const [detail, setDetail] = useState<PlaylistDetailData | null>(null);
  const [loading, setLoading] = useState(true);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [reloadTick, setReloadTick] = useState(0);

  const ownedPlaylist = useMemo(
    () =>
      playlists.find(
        (p) => p.id === playlistId && !p.isCollected && p.isOnline && p.dirId !== null && p.dirId > 0,
      ) ?? null,
    [playlists, playlistId],
  );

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
        const res = await backendBridge.onlineGetPlaylistDetail(playlistId);
        if (!cancelled) {
          setDetail(res);
          cachePlaylistTracks(playlistId, res.tracks);
        }
      } catch (err) {
        if (!cancelled) {
          setDetail(null);
          setErrorMsg(err instanceof Error ? err.message : String(err || "加载歌单详情失败"));
        }
      } finally {
        if (!cancelled) {
          setLoading(false);
        }
      }
    };

    void load();
    return () => {
      cancelled = true;
    };
  }, [playlistId, reloadTick]);

  if (loading) {
    return (
      <div className="view-container">
        <div className="loading-placeholder">正在加载歌单详情…</div>
      </div>
    );
  }

  if (errorMsg || !detail) {
    return (
      <div className="view-container">
        <div className="empty-state">
          <p style={{ margin: "0 0 12px" }}>{errorMsg ?? "未找到该歌单"}</p>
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
          style={{ background: getSoftCoverBackground(detail.id) }}
        >
          <CoverImage
            src={detail.coverUrl}
            fallbackSrcs={detail.tracks
              .slice(0, 5)
              .map((t) => t.coverUrl ?? t.coverDataUrl)}
            fallback={<Music2 size={38} strokeWidth={1.5} />}
          />
        </div>

        <div className="playlist-editorial-meta">
          <h1 className="page-title" style={{ marginBottom: 6 }}>
            {detail.title}
          </h1>
          <p className="playlist-editorial-desc">
            {detail.creator ? `${detail.creator} · ` : ""}
            {detail.totalCount || detail.tracks.length} 首歌曲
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
              播放全部
            </button>

            <button
              type="button"
              className="soft-capsule-btn"
              onClick={() => void navigateTo({ kind: "localCache" })}
            >
              <ArrowDownToLine size={14} strokeWidth={1.9} />
              下载与缓存
            </button>
          </div>
        </div>
      </div>

      <VirtualTrackList
        tracks={detail.tracks}
        emptyMessage="该歌单暂无歌曲"
        playlistContext={
          ownedPlaylist && ownedPlaylist.dirId !== null
            ? {
                dirId: ownedPlaylist.dirId,
                playlistName: detail.title,
                onRemoved: () => setReloadTick((n) => n + 1),
              }
            : null
        }
      />
    </div>
  );
}

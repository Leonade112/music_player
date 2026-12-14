import { useCallback, useEffect, useMemo, useState } from "react";
import { ArrowDownToLine, Disc3, LogIn, Music2, Play, RefreshCw } from "lucide-react";

import { backendBridge, isTauriRuntime } from "../../services/bridge";
import { useAppStore } from "../../stores/useAppStore";
import type { TrackSummary } from "../../types/protocol";
import { getSoftCoverBackground } from "../../utils/artwork";
import { CoverImage } from "../CoverImage";
import { VirtualTrackList } from "../VirtualTrackList";

type FavoriteTab = "songs" | "playlists" | "albums";

export function FavoritesView() {
  const auth = useAppStore((s) => s.auth);
  const playlists = useAppStore((s) => s.playlists);
  const favoritesCount = useAppStore((s) => s.favoritesCount);
  const likedSongMids = useAppStore((s) => s.likedSongMids);

  const playQueue = useAppStore((s) => s.playQueue);
  const navigateTo = useAppStore((s) => s.navigateTo);
  const syncUserLibrary = useAppStore((s) => s.syncUserLibrary);
  const setLoginModalOpen = useAppStore((s) => s.setLoginModalOpen);

  const [activeTab, setActiveTab] = useState<FavoriteTab>("songs");
  const [likedTracks, setLikedTracks] = useState<TrackSummary[]>([]);
  const [syncing, setSyncing] = useState(false);

  const loadFavorites = useCallback(async () => {
    if (!isTauriRuntime()) return;
    const list = await backendBridge.onlineGetFavorites();
    setLikedTracks(list);
  }, []);

  useEffect(() => {
    void loadFavorites();
  }, [loadFavorites, favoritesCount, likedSongMids, auth.loggedIn]);

  const handleSync = async () => {
    setSyncing(true);
    try {
      await syncUserLibrary();
      await loadFavorites();
    } finally {
      setSyncing(false);
    }
  };

  const uniqueAlbums = useMemo(() => {
    const map = new Map<
      string,
      {
        key: string;
        album: string;
        artist: string;
        albumMid: string | null;
        coverUrl: string | null;
        sampleTrackIdx: number;
      }
    >();
    likedTracks.forEach((t, idx) => {
      const key = t.albumMid || t.album;
      if (!key || map.has(key)) return;
      map.set(key, {
        key,
        album: t.album,
        artist: t.artist,
        albumMid: t.albumMid,
        coverUrl: t.coverUrl ?? t.coverDataUrl,
        sampleTrackIdx: idx,
      });
    });
    return Array.from(map.values());
  }, [likedTracks]);

  return (
    <div className="view-container">
      <h1 className="page-title">喜欢</h1>

      <div className="tab-bar" role="tablist" aria-label="喜欢分类">
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "songs"}
          className={`tab-btn ${activeTab === "songs" ? "active" : ""}`}
          onClick={() => setActiveTab("songs")}
        >
          歌曲
          <span className="tab-count">{likedTracks.length}</span>
        </button>

        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "playlists"}
          className={`tab-btn ${activeTab === "playlists" ? "active" : ""}`}
          onClick={() => setActiveTab("playlists")}
        >
          歌单
          <span className="tab-count">{playlists.length}</span>
        </button>

        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "albums"}
          className={`tab-btn ${activeTab === "albums" ? "active" : ""}`}
          onClick={() => setActiveTab("albums")}
        >
          专辑
          <span className="tab-count">{uniqueAlbums.length}</span>
        </button>
      </div>

      {activeTab === "songs" && (
        <>
          <div className="action-pills">
            <button
              type="button"
              className="soft-capsule-btn"
              disabled={likedTracks.length === 0}
              onClick={() => {
                if (likedTracks.length > 0) {
                  void playQueue(likedTracks, 0);
                }
              }}
            >
              <Play size={14} fill="currentColor" />
              播放全部
            </button>

            {auth.loggedIn ? (
              <button
                type="button"
                className="soft-capsule-btn"
                disabled={syncing}
                onClick={() => void handleSync()}
              >
                <RefreshCw size={14} strokeWidth={1.9} className={syncing ? "spin-icon" : ""} />
                {syncing ? "正在同步…" : "同步我喜欢"}
              </button>
            ) : (
              <button
                type="button"
                className="soft-capsule-btn"
                onClick={() => setLoginModalOpen(true)}
              >
                <LogIn size={14} strokeWidth={1.9} />
                扫码登录同步
              </button>
            )}

            <button
              type="button"
              className="soft-capsule-btn"
              onClick={() => void navigateTo({ kind: "localCache" })}
            >
              <ArrowDownToLine size={14} strokeWidth={1.9} />
              缓存管理
            </button>
          </div>

          <VirtualTrackList
            tracks={likedTracks}
            emptyMessage={
              auth.loggedIn
                ? "还没有喜欢的歌曲，点击曲目心形图标即可同步收藏到个人账号"
                : "扫码登录个人官方 QQ 音乐账号后，将自动同步您的“我喜欢”曲库"
            }
          />
        </>
      )}

      {activeTab === "playlists" &&
        (playlists.length === 0 ? (
          <div className="empty-state">
            {auth.loggedIn ? "暂无个人歌单" : "登录后自动同步您的自建与收藏歌单"}
          </div>
        ) : (
          <div className="card-grid-4">
            {playlists.map((pl) => (
              <button
                key={pl.id}
                type="button"
                className="square-card"
                onClick={() => void navigateTo({ kind: "playlist", id: pl.id })}
              >
                <div
                  className="square-cover"
                  style={{ background: getSoftCoverBackground(pl.id, pl.coverAccent) }}
                >
                  <CoverImage
                    src={pl.coverUrl}
                    fallback={<Music2 size={28} strokeWidth={1.5} />}
                  />
                  <span className="square-cover-badge">
                    {pl.trackCount || pl.trackIds.length} 首
                  </span>
                </div>
                <div className="square-card-title">{pl.name}</div>
                <div className="square-card-sub">
                  {pl.isCollected ? "收藏歌单" : "自建歌单"}
                </div>
              </button>
            ))}
          </div>
        ))}

      {activeTab === "albums" &&
        (uniqueAlbums.length === 0 ? (
          <div className="empty-state">暂无收藏专辑</div>
        ) : (
          <div className="card-grid-4">
            {uniqueAlbums.map((item) => (
              <button
                key={item.key}
                type="button"
                className="square-card"
                onClick={() => {
                  if (item.albumMid) {
                    void navigateTo({ kind: "album", mid: item.albumMid });
                  } else {
                    void playQueue(likedTracks, item.sampleTrackIdx);
                  }
                }}
              >
                <div
                  className="square-cover"
                  style={{ background: getSoftCoverBackground(item.key) }}
                >
                  <CoverImage
                    src={item.coverUrl}
                    fallback={<Disc3 size={30} strokeWidth={1.5} />}
                  />
                </div>
                <div className="square-card-title">{item.album}</div>
                <div className="square-card-sub">{item.artist}</div>
              </button>
            ))}
          </div>
        ))}
    </div>
  );
}

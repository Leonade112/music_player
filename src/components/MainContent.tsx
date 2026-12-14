import { useEffect, useState } from "react";
import { Play } from "lucide-react";

import { backendBridge, isTauriRuntime } from "../services/bridge";
import { useAppStore } from "../stores/useAppStore";
import type { TrackSummary } from "../types/protocol";
import { VirtualTrackList } from "./VirtualTrackList";
import { AlbumView } from "./views/AlbumView";
import { DiscoverView } from "./views/DiscoverView";
import { FavoritesView } from "./views/FavoritesView";
import { LocalCacheView } from "./views/LocalCacheView";
import { PlaylistView } from "./views/PlaylistView";
import { RadioView } from "./views/RadioView";
import { SearchView } from "./views/SearchView";
import { SingerView } from "./views/SingerView";

function RecentPlaysSubView() {
  const currentTrackId = useAppStore((s) => s.currentTrackId);
  const playQueue = useAppStore((s) => s.playQueue);
  const [recentTracks, setRecentTracks] = useState<TrackSummary[]>([]);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let cancelled = false;
    const load = async () => {
      const list = await backendBridge.libraryGetRecentPlays();
      if (!cancelled) setRecentTracks(list);
    };
    void load();
    return () => {
      cancelled = true;
    };
  }, [currentTrackId]);

  return (
    <div className="view-container">
      <h1 className="page-title">最近播放</h1>
      <div className="action-pills">
        <button
          type="button"
          className="soft-capsule-btn"
          disabled={recentTracks.length === 0}
          onClick={() => void playQueue(recentTracks, 0)}
        >
          <Play size={14} fill="currentColor" />
          播放全部
        </button>
      </div>
      <VirtualTrackList tracks={recentTracks} emptyMessage="暂无最近播放记录" />
    </div>
  );
}

export function MainContent() {
  const activeRoute = useAppStore((s) => s.activeRoute);
  const localSubView = useAppStore((s) => s.localSubView);
  const queue = useAppStore((s) => s.queue);
  const playTrack = useAppStore((s) => s.playTrack);

  const renderRoute = () => {
    if (localSubView === "recent") {
      return <RecentPlaysSubView />;
    }

    if (localSubView === "audition") {
      return (
        <div className="view-container">
          <h1 className="page-title">试听列表</h1>
          <div className="action-pills">
            <button
              type="button"
              className="soft-capsule-btn"
              disabled={queue.length === 0}
              onClick={() => {
                if (queue[0]) void playTrack(queue[0].id);
              }}
            >
              <Play size={14} fill="currentColor" />
              播放全部
            </button>
          </div>
          <VirtualTrackList
            tracks={queue}
            onPlayTrack={(track) => void playTrack(track.id)}
            emptyMessage="试听列表为空"
          />
        </div>
      );
    }

    switch (activeRoute.kind) {
      case "discover":
        return <DiscoverView />;
      case "radio":
        return <RadioView />;
      case "search":
        return <SearchView />;
      case "favorites":
        return <FavoritesView />;
      case "localCache":
        return <LocalCacheView />;
      case "playlist":
        return <PlaylistView playlistId={activeRoute.id} />;
      case "album":
        return <AlbumView albumMid={activeRoute.mid} />;
      case "singer":
        return <SingerView singerMid={activeRoute.mid} />;
    }
  };

  return <main className="main-viewport">{renderRoute()}</main>;
}

import { useCallback, useEffect, useRef, useState } from "react";
import { Disc3, Music2, Play, RefreshCw, Search, Trash2, UserRound } from "lucide-react";

import { backendBridge, isTauriRuntime } from "../../services/bridge";
import { useAppStore } from "../../stores/useAppStore";
import type {
  AlbumCardSummary,
  OnlinePlaylistCard,
  SearchKind,
  SingerCardSummary,
  TrackSummary,
} from "../../types/protocol";
import { getSoftCoverBackground } from "../../utils/artwork";
import { formatListenCount } from "../../utils/format";
import { CoverImage } from "../CoverImage";
import { VirtualTrackList } from "../VirtualTrackList";

const SEARCH_TABS: Array<{ kind: SearchKind; label: string }> = [
  { kind: "song", label: "单曲" },
  { kind: "playlist", label: "歌单" },
  { kind: "album", label: "专辑" },
  { kind: "singer", label: "歌手" },
];

export function SearchView() {
  const searchQuery = useAppStore((s) => s.searchQuery);
  const submittedSearchQuery = useAppStore((s) => s.submittedSearchQuery);
  const searchSubmitSeq = useAppStore((s) => s.searchSubmitSeq);
  const submitSearch = useAppStore((s) => s.submitSearch);
  const navigateTo = useAppStore((s) => s.navigateTo);

  const [kind, setKind] = useState<SearchKind>("song");
  const [hotKeys, setHotKeys] = useState<string[]>([]);
  const [history, setHistory] = useState<string[]>([]);

  const [songs, setSongs] = useState<TrackSummary[]>([]);
  const [playlists, setPlaylists] = useState<OnlinePlaylistCard[]>([]);
  const [albums, setAlbums] = useState<AlbumCardSummary[]>([]);
  const [singers, setSingers] = useState<SingerCardSummary[]>([]);
  const [page, setPage] = useState(1);
  const [total, setTotal] = useState(0);
  const [hasMore, setHasMore] = useState(false);
  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const requestIdRef = useRef(0);

  const loadMeta = useCallback(async () => {
    if (!isTauriRuntime()) return;
    try {
      const meta = await backendBridge.onlineGetSearchMeta();
      setHotKeys(meta.hotKeys);
      setHistory(meta.history);
    } catch {
      // 忽略热搜与历史加载异常
    }
  }, []);

  useEffect(() => {
    void loadMeta();
  }, [loadMeta]);

  const runSearch = useCallback(
    async (query: string, targetKind: SearchKind, targetPage: number, append: boolean) => {
      const reqId = ++requestIdRef.current;
      const trimmed = query.trim();

      if (!trimmed) {
        setSongs([]);
        setPlaylists([]);
        setAlbums([]);
        setSingers([]);
        setTotal(0);
        setHasMore(false);
        setErrorMsg(null);
        setLoading(false);
        setLoadingMore(false);
        return;
      }

      if (!isTauriRuntime()) {
        setLoading(false);
        setErrorMsg("当前处于非桌面预览环境，无法请求在线搜索服务");
        return;
      }

      if (append) {
        setLoadingMore(true);
      } else {
        setLoading(true);
        setErrorMsg(null);
      }

      try {
        const res = await backendBridge.onlineSearch(trimmed, targetKind, targetPage, 30);
        if (reqId !== requestIdRef.current) return;

        setPage(res.page);
        setTotal(res.total);
        setHasMore(res.hasMore);

        if (targetKind === "song") {
          setSongs((prev) => (append ? [...prev, ...res.songs] : res.songs));
        } else if (targetKind === "playlist") {
          setPlaylists((prev) => (append ? [...prev, ...res.playlists] : res.playlists));
        } else if (targetKind === "album") {
          setAlbums((prev) => (append ? [...prev, ...res.albums] : res.albums));
        } else {
          setSingers((prev) => (append ? [...prev, ...res.singers] : res.singers));
        }

        if (!append) {
          void loadMeta();
        }
      } catch (err) {
        if (reqId !== requestIdRef.current) return;
        setErrorMsg(err instanceof Error ? err.message : String(err || "搜索失败，请稍后重试"));
      } finally {
        if (reqId === requestIdRef.current) {
          setLoading(false);
          setLoadingMore(false);
        }
      }
    },
    [loadMeta],
  );

  useEffect(() => {
    void runSearch(submittedSearchQuery, kind, 1, false);
  }, [submittedSearchQuery, searchSubmitSeq, kind, runSearch]);

  const handleClearHistory = async () => {
    if (!isTauriRuntime()) return;
    await backendBridge.onlineClearSearchHistory();
    setHistory([]);
  };

  const activeQuery = submittedSearchQuery.trim();
  const pendingDraft = searchQuery.trim();
  const hasActiveQuery = activeQuery.length > 0;

  return (
    <div className="view-container">
      <h1 className="page-title">
        {hasActiveQuery ? `“${activeQuery}” 的搜索结果` : "搜索"}
      </h1>

      {!hasActiveQuery ? (
        <div className="search-discovery-blocks">
          {pendingDraft && (
            <div className="search-draft-prompt">
              <button
                type="button"
                className="soft-capsule-btn"
                onClick={() => void submitSearch(pendingDraft)}
              >
                <Search size={14} strokeWidth={1.9} />
                按回车或点击搜索 “{pendingDraft}”
              </button>
            </div>
          )}

          {history.length > 0 && (
            <section className="search-chip-section">
              <div className="search-chip-header">
                <span className="search-chip-title">搜索历史</span>
                <button
                  type="button"
                  className="section-link-btn"
                  onClick={() => void handleClearHistory()}
                >
                  <Trash2 size={12.5} strokeWidth={1.9} />
                  清空
                </button>
              </div>
              <div className="chip-row">
                {history.map((word) => (
                  <button
                    key={word}
                    type="button"
                    className="chip-btn"
                    onClick={() => void submitSearch(word)}
                  >
                    {word}
                  </button>
                ))}
              </div>
            </section>
          )}

          <section className="search-chip-section">
            <div className="search-chip-header">
              <span className="search-chip-title">大家都在搜</span>
            </div>
            <div className="chip-row" aria-label="热搜关键词">
              {hotKeys.map((word) => (
                <button
                  key={word}
                  type="button"
                  className="chip-btn"
                  onClick={() => void submitSearch(word)}
                >
                  {word}
                </button>
              ))}
            </div>
          </section>
        </div>
      ) : (
        <>
          <div className="tab-bar" role="tablist" aria-label="搜索分类">
            {SEARCH_TABS.map((tab) => (
              <button
                key={tab.kind}
                type="button"
                role="tab"
                aria-selected={kind === tab.kind}
                className={`tab-btn ${kind === tab.kind ? "active" : ""}`}
                onClick={() => setKind(tab.kind)}
              >
                {tab.label}
                {kind === tab.kind && total > 0 && (
                  <span className="tab-count">{total}</span>
                )}
              </button>
            ))}
          </div>

          {loading ? (
            <div className="search-skeleton-list" aria-busy="true" aria-label="正在搜索">
              {Array.from({ length: 6 }).map((_, idx) => (
                <div key={idx} className="search-skeleton-row">
                  <div className="skeleton-box thumb" />
                  <div className="skeleton-col">
                    <div className="skeleton-box line-lg" />
                    <div className="skeleton-box line-sm" />
                  </div>
                </div>
              ))}
            </div>
          ) : errorMsg ? (
            <div className="empty-state">
              <p style={{ margin: "0 0 12px" }}>{errorMsg}</p>
              <button
                type="button"
                className="soft-capsule-btn"
                onClick={() => void runSearch(activeQuery, kind, 1, false)}
              >
                <RefreshCw size={14} strokeWidth={1.9} />
                重新搜索
              </button>
            </div>
          ) : (
            <>
              {kind === "song" && (
                <VirtualTrackList
                  tracks={songs}
                  emptyMessage={`未找到与 “${activeQuery}” 相关的单曲`}
                />
              )}

              {kind === "playlist" &&
                (playlists.length === 0 ? (
                  <div className="empty-state">未找到与 “{activeQuery}” 相关的歌单</div>
                ) : (
                  <div className="card-grid-4">
                    {playlists.map((pl) => {
                      const listenLabel = formatListenCount(pl.listenNum);
                      return (
                        <div
                          key={pl.id}
                          role="button"
                          tabIndex={0}
                          className="square-card"
                          onClick={() => void navigateTo({ kind: "playlist", id: pl.id })}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" || e.key === " ") {
                              e.preventDefault();
                              void navigateTo({ kind: "playlist", id: pl.id });
                            }
                          }}
                        >
                          <div
                            className="square-cover"
                            style={{ background: getSoftCoverBackground(pl.id) }}
                          >
                            <CoverImage
                              src={pl.coverUrl}
                              fallback={<Music2 size={28} strokeWidth={1.5} />}
                            />
                            {listenLabel && (
                              <span className="square-cover-badge">{listenLabel}</span>
                            )}
                            <span className="square-cover-play" aria-hidden="true">
                              <Play size={14} fill="currentColor" style={{ marginLeft: 2 }} />
                            </span>
                          </div>
                          <div className="square-card-title">{pl.title}</div>
                          <div className="square-card-sub">
                            {pl.subtitle || `${pl.songCount} 首`}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                ))}

              {kind === "album" &&
                (albums.length === 0 ? (
                  <div className="empty-state">未找到与 “{activeQuery}” 相关的专辑</div>
                ) : (
                  <div className="card-grid-4">
                    {albums.map((album) => (
                      <div
                        key={album.mid}
                        role="button"
                        tabIndex={0}
                        className="square-card"
                        onClick={() => void navigateTo({ kind: "album", mid: album.mid })}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            void navigateTo({ kind: "album", mid: album.mid });
                          }
                        }}
                      >
                        <div
                          className="square-cover"
                          style={{ background: getSoftCoverBackground(album.mid) }}
                        >
                          <CoverImage
                            src={album.coverUrl}
                            fallback={<Disc3 size={30} strokeWidth={1.5} />}
                          />
                        </div>
                        <div className="square-card-title">{album.name}</div>
                        <div className="square-card-sub">
                          {album.artist}
                          {album.publishTime ? ` · ${album.publishTime}` : ""}
                        </div>
                      </div>
                    ))}
                  </div>
                ))}

              {kind === "singer" &&
                (singers.length === 0 ? (
                  <div className="empty-state">未找到与 “{activeQuery}” 相关的歌手</div>
                ) : (
                  <div className="card-grid-4">
                    {singers.map((singer) => (
                      <button
                        key={singer.mid}
                        type="button"
                        className="singer-card"
                        onClick={() => void navigateTo({ kind: "singer", mid: singer.mid })}
                      >
                        <div
                          className="singer-avatar-circle"
                          style={{ background: getSoftCoverBackground(singer.mid) }}
                        >
                          <CoverImage
                            src={singer.avatarUrl}
                            fallback={<UserRound size={34} strokeWidth={1.5} />}
                          />
                        </div>
                        <div className="singer-card-name">{singer.name}</div>
                        <div className="singer-card-meta">
                          {singer.songCount > 0 ? `${singer.songCount} 首单曲` : "歌手"}
                          {singer.albumCount > 0 ? ` · ${singer.albumCount} 张专辑` : ""}
                        </div>
                      </button>
                    ))}
                  </div>
                ))}

              {hasMore && (
                <div className="load-more-row">
                  <button
                    type="button"
                    className="soft-capsule-btn"
                    disabled={loadingMore}
                    onClick={() => void runSearch(activeQuery, kind, page + 1, true)}
                  >
                    {loadingMore ? "正在加载…" : "加载更多"}
                  </button>
                </div>
              )}
            </>
          )}
        </>
      )}
    </div>
  );
}

import { useCallback, useEffect, useState } from "react";
import { ArrowLeft, Disc3, Music2, Play, RefreshCw } from "lucide-react";

import { backendBridge, isTauriRuntime } from "../../services/bridge";
import { useAppStore } from "../../stores/useAppStore";
import type { HomeRecommendData } from "../../types/protocol";
import { getSoftCoverBackground } from "../../utils/artwork";
import { formatListenCount } from "../../utils/format";
import { CoverImage } from "../CoverImage";
import { QualityBadge } from "../QualityBadge";
import { VirtualTrackList } from "../VirtualTrackList";

// 轻量内存缓存：同自然日页面切换秒显；跨自然日、手动点击刷新或切换账号时重新请求真实推荐
let cachedHomeData: HomeRecommendData | null = null;
let cachedForLoginState: boolean | null = null;
let cachedDateKey: string | null = null;

function todayDateKey(): string {
  const now = new Date();
  return `${now.getFullYear()}-${now.getMonth() + 1}-${now.getDate()}`;
}

export function DiscoverView() {
  const authLoggedIn = useAppStore((s) => s.auth.loggedIn);
  const queue = useAppStore((s) => s.queue);
  const userPlaylists = useAppStore((s) => s.playlists);
  const currentTrackId = useAppStore((s) => s.currentTrackId);
  const status = useAppStore((s) => s.status);

  const navigateTo = useAppStore((s) => s.navigateTo);
  const playQueue = useAppStore((s) => s.playQueue);
  const startOnlineRoam = useAppStore((s) => s.startOnlineRoam);
  const playRadioBatch = useAppStore((s) => s.playRadioBatch);
  const openTrackMenu = useAppStore((s) => s.openTrackMenu);

  const [data, setData] = useState<HomeRecommendData | null>(() =>
    cachedForLoginState === authLoggedIn && cachedDateKey === todayDateKey()
      ? cachedHomeData
      : null,
  );
  const [loading, setLoading] = useState<boolean>(data === null);
  const [showDailyDetail, setShowDailyDetail] = useState(false);
  const [selectedNewSongKey, setSelectedNewSongKey] = useState<string | null>(null);

  const loadRecommendations = useCallback(
    async (force = false) => {
      if (!isTauriRuntime()) {
        setLoading(false);
        return;
      }
      const today = todayDateKey();
      if (
        !force &&
        cachedHomeData &&
        cachedForLoginState === authLoggedIn &&
        cachedDateKey === today
      ) {
        setData(cachedHomeData);
        setLoading(false);
        return;
      }
      setLoading(true);
      try {
        const res = await backendBridge.onlineGetHomeRecommend();
        cachedHomeData = res;
        cachedForLoginState = authLoggedIn;
        cachedDateKey = today;
        setData(res);
      } catch (err) {
        setData((prev) =>
          prev ?? {
            dailyTracks: [],
            roamTracks: [],
            playlists: [],
            newSongs: [],
            partialNotice:
              err instanceof Error ? err.message : "暂时无法获取在线推荐，请检查网络",
          },
        );
      } finally {
        setLoading(false);
      }
    },
    [authLoggedIn],
  );

  useEffect(() => {
    void loadRecommendations(false);
  }, [loadRecommendations]);

  const dailyTracks = data?.dailyTracks ?? [];
  const roamTracks = data?.roamTracks ?? [];
  const playlists = data?.playlists ?? [];
  const newSongs =
    data && data.newSongs.length > 0
      ? data.newSongs
      : dailyTracks.length > 0
        ? dailyTracks
        : queue;

  const roamLeadTrack = roamTracks[0] ?? dailyTracks[0] ?? queue[0] ?? null;
  const dailyCoverCandidates = [
    data?.dailyCoverUrl,
    ...dailyTracks.slice(0, 8).map((t) => t.coverUrl ?? t.coverDataUrl),
  ];
  const dailyPrimaryCover = dailyCoverCandidates.find((u): u is string => Boolean(u)) ?? null;
  const dailyFallbackCovers = dailyCoverCandidates.filter(
    (u): u is string => Boolean(u) && u !== dailyPrimaryCover,
  );
  const roamFallbackCovers = roamTracks
    .slice(1, 6)
    .map((t) => t.coverUrl ?? t.coverDataUrl)
    .filter((u): u is string => Boolean(u));

  // 若推荐歌单不足 2 张（如弱网或接口波动），用个人在线歌单自然补齐首排右侧卡位，绝不留出大块空白
  const featuredPlaylists =
    playlists.length >= 2
      ? playlists.slice(0, 2)
      : [
          ...playlists,
          ...userPlaylists
            .filter((p) => p.isOnline && !playlists.some((r) => r.id === p.id))
            .slice(0, 2 - playlists.length)
            .map((p) => ({
              id: p.id,
              title: p.name,
              subtitle: p.isCollected ? "收藏歌单" : "自建歌单",
              coverUrl: p.coverUrl,
              listenNum: 0,
              songCount: p.trackCount,
            })),
        ];

  // 所见即所得：直接以首页私人漫游卡片展示的那批新鲜雷达曲目建队并从首曲开播，同时激活队列末尾自动续拉
  const handleStartRoam = async () => {
    if (roamTracks.length > 0) {
      await playRadioBatch(99, "私人漫游 · 猜你喜欢", roamTracks, 0);
    } else {
      await startOnlineRoam();
    }
  };

  if (showDailyDetail) {
    return (
      <div className="view-container">
        <div className="detail-back-row">
          <button
            type="button"
            className="soft-capsule-btn"
            onClick={() => setShowDailyDetail(false)}
          >
            <ArrowLeft size={14} strokeWidth={1.9} />
            返回推荐主页
          </button>
        </div>

        <div className="playlist-editorial-header">
          <div
            className="playlist-editorial-cover"
            style={{ background: getSoftCoverBackground("daily-30") }}
          >
            <CoverImage
              src={dailyPrimaryCover}
              fallbackSrcs={dailyFallbackCovers}
              fallback={<Music2 size={38} strokeWidth={1.5} />}
            />
          </div>
          <div className="playlist-editorial-meta">
            <h1 className="page-title" style={{ marginBottom: 6 }}>
              每日 30 首
            </h1>
            <p className="playlist-editorial-desc">
              根据你的听歌口味每日精选 · {dailyTracks.length} 首歌曲
            </p>
            <div className="action-pills" style={{ marginBottom: 0 }}>
              <button
                type="button"
                className="soft-capsule-btn"
                disabled={dailyTracks.length === 0}
                onClick={() => void playQueue(dailyTracks, 0)}
              >
                <Play size={14} fill="currentColor" />
                播放全部
              </button>
            </div>
          </div>
        </div>

        <VirtualTrackList tracks={dailyTracks} emptyMessage="暂无每日推荐曲目" />
      </div>
    );
  }

  return (
    <div className="view-container">
      {/* 顶部：今日为你推荐（所有卡片图形高度严格等高 176px，下方两行文字基线严格齐平） */}
      <div className="section-header first">
        <h2 className="section-title">今日为你推荐</h2>
        <button
          type="button"
          className="icon-btn"
          disabled={loading}
          onClick={() => void loadRecommendations(true)}
          title="刷新推荐"
          aria-label="刷新推荐"
        >
          <RefreshCw size={15} strokeWidth={1.85} className={loading ? "spin-icon" : ""} />
        </button>
      </div>

      {data?.partialNotice && (
        <div className="subtle-inline-notice">{data.partialNotice}</div>
      )}

      <section
        className={`featured-strip featured-cols-${1 + 1 + featuredPlaylists.length}`}
        aria-label="今日为你推荐"
      >
        {/* 第 1 张：宽幅柔和私人漫游卡（与右侧等高 176px + 下方两行齐平文字） */}
        <div
          role="button"
          tabIndex={0}
          className="square-card roam-column"
          onClick={() => void handleStartRoam()}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              void handleStartRoam();
            }
          }}
        >
          <div className="roam-card featured-graphic-box">
            <div className="roam-card-copy">
              <div>
                <div className="roam-eyebrow">猜你喜欢</div>
                <div className="roam-title">私人漫游</div>
                <p className="roam-sub">专属雷达 · 随心畅听</p>
              </div>
              <span className="roam-play-btn" aria-hidden="true">
                <Play size={15} fill="currentColor" style={{ marginLeft: 2 }} />
              </span>
            </div>

            <div className="roam-vinyl-stage" aria-hidden="true">
              <div className="vinyl-disc" />
              <div
                className="roam-cover-art"
                style={{
                  background: getSoftCoverBackground(roamLeadTrack?.id ?? "mock-001"),
                }}
              >
                <CoverImage
                  src={roamLeadTrack?.coverUrl ?? roamLeadTrack?.coverDataUrl}
                  fallbackSrcs={roamFallbackCovers}
                  fallback={<Disc3 size={30} strokeWidth={1.5} />}
                />
              </div>
            </div>
          </div>

          <div className="square-card-title">
            {roamLeadTrack ? `${roamLeadTrack.title} - ${roamLeadTrack.artist}` : "私人漫游"}
          </div>
          <div className="square-card-sub">猜你喜欢 · 沉浸漫游</div>
        </div>

        {/* 第 2 张：每日 30 首无框方形卡 */}
        <div
          role="button"
          tabIndex={0}
          className="square-card"
          onClick={() => {
            if (dailyTracks.length > 0) {
              setShowDailyDetail(true);
            }
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              if (dailyTracks.length > 0) {
                setShowDailyDetail(true);
              }
            }
          }}
        >
          <div
            className="square-cover featured-graphic-box"
            style={{ background: getSoftCoverBackground("daily-30") }}
          >
            <CoverImage
              src={dailyPrimaryCover}
              fallbackSrcs={dailyFallbackCovers}
              fallback={<Music2 size={30} strokeWidth={1.5} />}
            />
            <span className="square-cover-badge">每日推荐</span>
            <span
              className="square-cover-play"
              onClick={(e) => {
                e.stopPropagation();
                if (dailyTracks.length > 0) {
                  void playQueue(dailyTracks, 0);
                }
              }}
            >
              <Play size={14} fill="currentColor" style={{ marginLeft: 2 }} />
            </span>
          </div>
          <div className="square-card-title">每日 30 首</div>
          <div className="square-card-sub">
            {dailyTracks.length > 0 ? `${dailyTracks.length} 首精选曲目` : "根据你的口味精选"}
          </div>
        </div>

        {/* 右侧推荐歌单无框方形卡（自然铺满首排横向空间） */}
        {featuredPlaylists.map((pl) => {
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
                className="square-cover featured-graphic-box"
                style={{ background: getSoftCoverBackground(pl.id) }}
              >
                <CoverImage
                  src={pl.coverUrl}
                  fallback={<Music2 size={28} strokeWidth={1.5} />}
                />
                {listenLabel ? (
                  <span className="square-cover-badge">{listenLabel}</span>
                ) : pl.songCount > 0 ? (
                  <span className="square-cover-badge">{pl.songCount} 首</span>
                ) : null}
                <span className="square-cover-play" aria-hidden="true">
                  <Play size={14} fill="currentColor" style={{ marginLeft: 2 }} />
                </span>
              </div>
              <div className="square-card-title">{pl.title}</div>
              <div className="square-card-sub">{pl.subtitle || "精选歌单"}</div>
            </div>
          );
        })}
      </section>

      {/* 新歌首发（三列紧凑单曲网格，支持右键呼出完整二级操作菜单） */}
      <div className="section-header">
        <h2 className="section-title">新歌首发</h2>
        {newSongs.length > 0 && (
          <button
            type="button"
            className="section-link-btn"
            onClick={() => void playQueue(newSongs, 0)}
          >
            播放全部
          </button>
        )}
      </div>

      {loading && newSongs.length === 0 ? (
        <div className="loading-placeholder">正在加载精选新歌…</div>
      ) : newSongs.length === 0 ? (
        <div className="empty-state">暂无新歌数据，点击右上角刷新重试</div>
      ) : (
        <section className="compact-track-grid" aria-label="新歌首发">
          {newSongs.slice(0, 9).map((track, idx) => {
            const itemKey = `${track.id}-${idx}`;
            const isCurrent = track.id === currentTrackId;
            const isPlaying = isCurrent && status === "playing";
            const isSelected = selectedNewSongKey === itemKey;
            const coverSrc = track.coverUrl ?? track.coverDataUrl;
            return (
              <div
                key={itemKey}
                role="button"
                tabIndex={0}
                aria-selected={isSelected}
                className={`compact-track-item ${isCurrent ? "active" : ""} ${
                  isSelected ? "selected" : ""
                }`}
                onClick={() => setSelectedNewSongKey(itemKey)}
                onDoubleClick={() => void playQueue(newSongs, idx)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void playQueue(newSongs, idx);
                  }
                }}
                onContextMenu={(e) => {
                  e.preventDefault();
                  setSelectedNewSongKey(itemKey);
                  openTrackMenu({
                    mode: "context",
                    x: e.clientX,
                    y: e.clientY,
                    track,
                    onPlayNow: () => void playQueue(newSongs, idx),
                  });
                }}
              >
                <button
                  type="button"
                  className="compact-cover"
                  style={{
                    background: getSoftCoverBackground(
                      track.id,
                      track.coverAccent,
                      track.coverAccentSecondary,
                    ),
                  }}
                  onClick={(e) => {
                    e.stopPropagation();
                    setSelectedNewSongKey(itemKey);
                    void playQueue(newSongs, idx);
                  }}
                  onDoubleClick={(e) => e.stopPropagation()}
                  title={`播放 ${track.title}`}
                  aria-label={`播放 ${track.title}`}
                >
                  <CoverImage
                    src={coverSrc}
                    fallback={<Music2 size={18} strokeWidth={1.7} />}
                  />
                  <span className="compact-cover-hover">
                    {isCurrent ? (
                      <span
                        className={`eq-bars ${isPlaying ? "playing" : ""}`}
                        aria-hidden="true"
                      >
                        <span />
                        <span />
                        <span />
                      </span>
                    ) : (
                      <Play size={16} fill="currentColor" style={{ marginLeft: 2 }} />
                    )}
                  </span>
                </button>

                <div className="compact-meta">
                  <div className="compact-title-line">
                    <span className="compact-title">{track.title}</span>
                    <QualityBadge quality={track.actualQuality ?? track.qualityTag} />
                  </div>
                  <div className="compact-artist">{track.artist}</div>
                </div>
              </div>
            );
          })}
        </section>
      )}

      {/* 推荐歌单 */}
      {playlists.length > 2 && (
        <>
          <div className="section-header">
            <h2 className="section-title">推荐歌单</h2>
          </div>

          <section className="card-grid-4" aria-label="推荐歌单">
            {playlists.slice(2, 10).map((pl) => {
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
                    {listenLabel && <span className="square-cover-badge">{listenLabel}</span>}
                    <span className="square-cover-play" aria-hidden="true">
                      <Play size={14} fill="currentColor" style={{ marginLeft: 2 }} />
                    </span>
                  </div>
                  <div className="square-card-title">{pl.title}</div>
                  <div className="square-card-sub">{pl.subtitle || "精选歌单"}</div>
                </div>
              );
            })}
          </section>
        </>
      )}
    </div>
  );
}

import { useCallback, useEffect, useMemo, useState } from "react";
import { Disc3, Play, Radio, RefreshCw, Sparkles } from "lucide-react";

import { backendBridge, isTauriRuntime } from "../../services/bridge";
import { useAppStore } from "../../stores/useAppStore";
import type {
  RadioDirectoryData,
  RadioStationCard,
  RoamDiscoveryMode,
  TrackSummary,
} from "../../types/protocol";
import { getSoftCoverBackground } from "../../utils/artwork";
import { formatListenCount } from "../../utils/format";
import { CoverImage } from "../CoverImage";
import { QualityBadge } from "../QualityBadge";

const PERSONAL_ROAM_RADIO_ID = 99;

let cachedDirectory: RadioDirectoryData | null = null;
let cachedForLoggedIn: boolean | null = null;

export function RadioView() {
  const authLoggedIn = useAppStore((s) => s.auth.loggedIn);
  const activeRadio = useAppStore((s) => s.activeRadio);
  const status = useAppStore((s) => s.status);
  const currentTrackId = useAppStore((s) => s.currentTrackId);
  const roamDiscoveryMode = useAppStore((s) => s.roamDiscoveryMode);

  const startOnlineRoam = useAppStore((s) => s.startOnlineRoam);
  const playRadioStation = useAppStore((s) => s.playRadioStation);
  const playRadioBatch = useAppStore((s) => s.playRadioBatch);
  const setRoamDiscoveryMode = useAppStore((s) => s.setRoamDiscoveryMode);
  const togglePlay = useAppStore((s) => s.togglePlay);
  const pushToast = useAppStore((s) => s.pushToast);

  const [directory, setDirectory] = useState<RadioDirectoryData | null>(() =>
    cachedForLoggedIn === authLoggedIn ? cachedDirectory : null,
  );
  const [roamPreview, setRoamPreview] = useState<TrackSummary[]>(
    () => (cachedForLoggedIn === authLoggedIn ? cachedDirectory?.roamPreview ?? [] : []),
  );
  const [loading, setLoading] = useState<boolean>(directory === null);
  const [refreshingRoam, setRefreshingRoam] = useState(false);
  const [startingStationId, setStartingStationId] = useState<number | null>(null);
  const [selectedStationId, setSelectedStationId] = useState<number | null>(null);
  const [activeGroupId, setActiveGroupId] = useState<string>("__all__");

  const loadDirectory = useCallback(
    async (force = false) => {
      if (!isTauriRuntime()) {
        setLoading(false);
        return;
      }
      if (!force && cachedDirectory && cachedForLoggedIn === authLoggedIn) {
        setDirectory(cachedDirectory);
        setRoamPreview(cachedDirectory.roamPreview);
        setLoading(false);
        return;
      }
      setLoading(true);
      try {
        const res = await backendBridge.radioGetDirectory();
        cachedDirectory = res;
        cachedForLoggedIn = authLoggedIn;
        setDirectory(res);
        setRoamPreview(res.roamPreview);
      } catch (err) {
        pushToast(
          "warning",
          err instanceof Error ? err.message : "电台目录加载失败，请稍后重试",
        );
      } finally {
        setLoading(false);
      }
    },
    [authLoggedIn, pushToast],
  );

  useEffect(() => {
    void loadDirectory(false);
  }, [loadDirectory]);

  const groups = useMemo(() => directory?.groups ?? [], [directory]);

  const visibleStations = useMemo<RadioStationCard[]>(() => {
    if (activeGroupId === "__all__") {
      const seen = new Set<number>();
      const all: RadioStationCard[] = [];
      for (const grp of groups) {
        for (const st of grp.stations) {
          if (!seen.has(st.id)) {
            seen.add(st.id);
            all.push(st);
          }
        }
      }
      return all;
    }
    return groups.find((g) => g.id === activeGroupId)?.stations ?? [];
  }, [activeGroupId, groups]);

  const isRoamCurrent = activeRadio?.radioId === PERSONAL_ROAM_RADIO_ID;
  const isRoamPlaying = isRoamCurrent && status === "playing";
  const roamLeadTrack = roamPreview[0] ?? null;

  const handleHeroRoamAction = async () => {
    if (startingStationId !== null) return;
    if (isRoamCurrent) {
      await togglePlay();
      return;
    }
    setStartingStationId(PERSONAL_ROAM_RADIO_ID);
    try {
      if (roamPreview.length > 0) {
        await playRadioBatch(
          PERSONAL_ROAM_RADIO_ID,
          "私人漫游 · 猜你喜欢",
          roamPreview,
          0,
        );
      } else {
        await startOnlineRoam();
      }
    } finally {
      setStartingStationId(null);
    }
  };

  const handleRefreshRoamBatch = async () => {
    if (!isTauriRuntime() || refreshingRoam) return;
    setRefreshingRoam(true);
    try {
      const currentMids = roamPreview
        .map((t) => t.songMid)
        .filter((m): m is string => Boolean(m));
      const freshTracks = await backendBridge.radioRefreshRoam(currentMids);
      setRoamPreview(freshTracks);
      if (cachedDirectory) {
        cachedDirectory = { ...cachedDirectory, roamPreview: freshTracks };
      }
      if (freshTracks.length > 0) {
        pushToast("info", `已为你换一批新鲜漫游曲目（${freshTracks.length} 首）`, 2200);
      }
    } catch (err) {
      pushToast(
        "warning",
        err instanceof Error ? err.message : "换一批失败，请稍后重试",
      );
    } finally {
      setRefreshingRoam(false);
    }
  };

  const handleSwitchDiscoveryMode = async (mode: RoamDiscoveryMode) => {
    if (mode === roamDiscoveryMode) return;
    await setRoamDiscoveryMode(mode);
    pushToast(
      "info",
      mode === "pureDiscovery"
        ? "已切换为「纯挖新歌」（100% 过滤已收藏曲目）"
        : "已切换为「均衡漫游」（约 80% 新歌 + 20% 红心熟歌）",
      2400,
    );
    if (isTauriRuntime() && !refreshingRoam) {
      setRefreshingRoam(true);
      try {
        const freshTracks = await backendBridge.radioRefreshRoam([]);
        setRoamPreview(freshTracks);
        if (cachedDirectory) {
          cachedDirectory = { ...cachedDirectory, roamPreview: freshTracks };
        }
      } catch {
        // 保持当前预览即可
      } finally {
        setRefreshingRoam(false);
      }
    }
  };

  const handlePlayStation = async (station: RadioStationCard) => {
    if (startingStationId !== null) return;
    setSelectedStationId(station.id);
    setStartingStationId(station.id);
    try {
      await playRadioStation(station.id, station.title);
    } finally {
      setStartingStationId(null);
    }
  };

  return (
    <div className="view-container">
      <div className="section-header first">
        <div className="radio-page-heading">
          <h1 className="page-title" style={{ marginBottom: 0 }}>
            电台与漫游
          </h1>
          {activeRadio && (
            <span className="radio-live-pill">
              <Radio size={12} strokeWidth={2.1} />
              <span>
                {status === "playing" ? "正在漫游" : "当前电台"}：{activeRadio.radioName}
              </span>
            </span>
          )}
        </div>
        <button
          type="button"
          className="icon-btn"
          disabled={loading}
          onClick={() => void loadDirectory(true)}
          title="刷新电台列表"
          aria-label="刷新电台列表"
        >
          <RefreshCw size={15} strokeWidth={1.85} className={loading ? "spin-icon" : ""} />
        </button>
      </div>

      {directory?.partialNotice && (
        <div className="subtle-inline-notice">{directory.partialNotice}</div>
      )}

      {/* 顶部突出：私人漫游（猜你喜欢）大卡片 */}
      <section className="radio-hero-card" aria-label="私人漫游">
        <div className="radio-hero-main">
          <div className="radio-hero-copy">
            <div className="radio-hero-eyebrow">
              <Sparkles size={12.5} strokeWidth={2} />
              <span>猜你喜欢 · 队列末尾自动无限续播</span>
            </div>
            <h2 className="radio-hero-title">私人漫游</h2>
            <p className="radio-hero-sub">
              {roamLeadTrack
                ? `即将为你播放：${roamLeadTrack.title} - ${roamLeadTrack.artist}`
                : "根据你的听歌偏好实时生成，越听越懂你"}
            </p>

            <div className="radio-hero-actions">
              <button
                type="button"
                className="radio-primary-btn"
                disabled={startingStationId === PERSONAL_ROAM_RADIO_ID}
                onClick={() => void handleHeroRoamAction()}
              >
                <Play size={14} fill="currentColor" style={{ marginLeft: 1 }} />
                <span>
                  {startingStationId === PERSONAL_ROAM_RADIO_ID
                    ? "正在开启…"
                    : isRoamPlaying
                      ? "暂停漫游"
                      : isRoamCurrent
                        ? "继续漫游"
                        : "开启漫游"}
                </span>
              </button>

              <button
                type="button"
                className="soft-capsule-btn"
                disabled={refreshingRoam}
                onClick={() => void handleRefreshRoamBatch()}
                title="获取全新一批不重复的猜你喜欢曲目"
              >
                <RefreshCw
                  size={13.5}
                  strokeWidth={2}
                  className={refreshingRoam ? "spin-icon" : ""}
                />
                <span>{refreshingRoam ? "换一批中…" : "换一批"}</span>
              </button>

              <div
                className="roam-mode-segment"
                role="radiogroup"
                aria-label="漫游探索比例"
              >
                <button
                  type="button"
                  role="radio"
                  aria-checked={roamDiscoveryMode === "pureDiscovery"}
                  className={`roam-mode-pill ${
                    roamDiscoveryMode === "pureDiscovery" ? "active" : ""
                  }`}
                  onClick={() => void handleSwitchDiscoveryMode("pureDiscovery")}
                  title="100% 探索未收藏的新鲜曲目"
                >
                  纯挖新歌
                </button>
                <button
                  type="button"
                  role="radio"
                  aria-checked={roamDiscoveryMode === "balanced"}
                  className={`roam-mode-pill ${
                    roamDiscoveryMode === "balanced" ? "active" : ""
                  }`}
                  onClick={() => void handleSwitchDiscoveryMode("balanced")}
                  title="约 80% 新鲜探索 + 20% 红心熟歌"
                >
                  均衡漫游
                </button>
              </div>
            </div>
          </div>

          <div className="radio-hero-art" aria-hidden="true">
            <div className={`radio-hero-vinyl ${isRoamPlaying ? "spinning" : ""}`} />
            <div
              className="radio-hero-cover"
              style={{
                background: getSoftCoverBackground(roamLeadTrack?.id ?? "radio-99"),
              }}
            >
              <CoverImage
                src={
                  roamLeadTrack?.coverUrl ??
                  roamLeadTrack?.coverDataUrl ??
                  directory?.roamStation.coverUrl
                }
                fallback={<Disc3 size={34} strokeWidth={1.5} />}
              />
            </div>
          </div>
        </div>

        {/* 当前批次前 3 首新鲜漫游预览（点击换一批即时刷新可见） */}
        {roamPreview.length > 0 && (
          <div className="radio-preview-strip" aria-label="本批新鲜漫游曲目预览">
            {roamPreview.slice(0, 3).map((track, idx) => {
              const isCurrent = track.id === currentTrackId;
              return (
                <button
                  key={`${track.id}-${idx}`}
                  type="button"
                  className={`radio-preview-chip ${isCurrent ? "active" : ""}`}
                  onClick={() =>
                    void playRadioBatch(
                      PERSONAL_ROAM_RADIO_ID,
                      "私人漫游 · 猜你喜欢",
                      roamPreview,
                      idx,
                    )
                  }
                  title={`点击立即播放 · ${track.title} - ${track.artist}`}
                >
                  <span
                    className="radio-preview-thumb"
                    style={{
                      background: getSoftCoverBackground(
                        track.id,
                        track.coverAccent,
                        track.coverAccentSecondary,
                      ),
                    }}
                  >
                    <CoverImage
                      src={track.coverUrl ?? track.coverDataUrl}
                      fallback={<Disc3 size={14} strokeWidth={1.7} />}
                    />
                  </span>
                  <span className="radio-preview-meta">
                    <span className="radio-preview-title-row">
                      <span className="radio-preview-title">{track.title}</span>
                      <QualityBadge quality={track.actualQuality ?? track.qualityTag} />
                    </span>
                    <span className="radio-preview-artist">{track.artist}</span>
                  </span>
                </button>
              );
            })}
          </div>
        )}
      </section>

      {/* 下方：官方场景电台分类标签与无边框圆角方图网格 */}
      <div className="section-header">
        <h2 className="section-title">场景电台</h2>
        <span className="radio-grid-hint">双击电台卡片或点击播放按钮即可无限续播</span>
      </div>

      {groups.length > 1 && (
        <div className="underline-tabs radio-category-tabs" role="tablist" aria-label="电台分类">
          <button
            type="button"
            role="tab"
            aria-selected={activeGroupId === "__all__"}
            className={`underline-tab ${activeGroupId === "__all__" ? "active" : ""}`}
            onClick={() => setActiveGroupId("__all__")}
          >
            全部
          </button>
          {groups.map((grp) => (
            <button
              key={grp.id}
              type="button"
              role="tab"
              aria-selected={activeGroupId === grp.id}
              className={`underline-tab ${activeGroupId === grp.id ? "active" : ""}`}
              onClick={() => setActiveGroupId(grp.id)}
            >
              {grp.name}
            </button>
          ))}
        </div>
      )}

      {loading && visibleStations.length === 0 ? (
        <div className="loading-placeholder">正在加载官方电台频道…</div>
      ) : visibleStations.length === 0 ? (
        <div className="empty-state">暂无电台频道，点击右上角刷新重试</div>
      ) : (
        <section className="card-grid-4 radio-station-grid" aria-label="场景电台列表">
          {visibleStations.map((station) => {
            const isStationActive = activeRadio?.radioId === station.id;
            const isStationPlaying = isStationActive && status === "playing";
            const isSelected = selectedStationId === station.id;
            const isBusy = startingStationId === station.id;
            const listenLabel = formatListenCount(station.listenNum);

            return (
              <div
                key={station.id}
                role="button"
                tabIndex={0}
                className={`square-card radio-station-card ${isSelected ? "selected" : ""} ${
                  isStationActive ? "playing-station" : ""
                }`}
                onClick={() => setSelectedStationId(station.id)}
                onDoubleClick={() => void handlePlayStation(station)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void handlePlayStation(station);
                  }
                }}
              >
                <div
                  className="square-cover radio-station-cover"
                  style={{ background: getSoftCoverBackground(`radio-${station.id}`) }}
                >
                  <CoverImage
                    src={station.coverUrl}
                    fallback={
                      <div className="radio-cover-fallback">
                        <Radio size={30} strokeWidth={1.6} />
                      </div>
                    }
                  />
                  {isStationActive ? (
                    <span className="square-cover-badge radio-active-badge">
                      {isStationPlaying ? "播放中" : "当前电台"}
                    </span>
                  ) : listenLabel ? (
                    <span className="square-cover-badge">{listenLabel}</span>
                  ) : (
                    <span className="square-cover-badge">{station.category}</span>
                  )}

                  <button
                    type="button"
                    className={`square-cover-play ${isStationActive ? "always-visible" : ""}`}
                    disabled={isBusy}
                    title={`播放「${station.title}」电台`}
                    aria-label={`播放「${station.title}」电台`}
                    onClick={(e) => {
                      e.stopPropagation();
                      if (isStationActive) {
                        void togglePlay();
                      } else {
                        void handlePlayStation(station);
                      }
                    }}
                    onDoubleClick={(e) => e.stopPropagation()}
                  >
                    {isStationPlaying ? (
                      <span className="eq-bars playing" aria-hidden="true">
                        <span />
                        <span />
                        <span />
                      </span>
                    ) : (
                      <Play size={14} fill="currentColor" style={{ marginLeft: 2 }} />
                    )}
                  </button>
                </div>

                <div className="square-card-title">{station.title}</div>
                <div className="square-card-sub">{station.subtitle}</div>
              </div>
            );
          })}
        </section>
      )}
    </div>
  );
}

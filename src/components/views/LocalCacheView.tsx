import { useCallback, useEffect, useMemo, useState } from "react";
import {
  FileAudio,
  FolderOpen,
  Play,
  RefreshCw,
  SlidersHorizontal,
  Sparkles,
  Trash2,
  Upload,
} from "lucide-react";

import { backendBridge, isTauriRuntime } from "../../services/bridge";
import { useAppStore } from "../../stores/useAppStore";
import type {
  CachedAudioEntryView,
  CacheStats,
  DownloadedTrackRecord,
  QualityLevel,
  TrackSummary,
} from "../../types/protocol";
import { formatBytes } from "../../utils/format";
import { VirtualTrackList } from "../VirtualTrackList";

type LocalCacheTab = "downloads" | "local" | "cache";

const CACHE_LIMIT_OPTIONS = [512, 1024, 2048, 4096];

function formatRateLabel(rate: number): string {
  if (!rate) return "待机";
  return rate % 1000 === 0 ? `${rate / 1000}kHz` : `${(rate / 1000).toFixed(1)}kHz`;
}

function parseQualityKey(raw: string): QualityLevel {
  switch (raw.toLowerCase()) {
    case "hires":
      return "hiRes";
    case "sq":
      return "sq";
    case "hq":
      return "hq";
    default:
      return "standard";
  }
}

export function LocalCacheView() {
  const pipeline = useAppStore((s) => s.audioPipeline);
  const importingLocal = useAppStore((s) => s.importingLocal);
  const lastImportMessage = useAppStore((s) => s.lastImportMessage);
  const localTracksVersion = useAppStore((s) => s.localTracksVersion);
  const localTracksCount = useAppStore((s) => s.localTracksCount);
  const downloadsVersion = useAppStore((s) => s.downloadsVersion);

  const importLocalFiles = useAppStore((s) => s.importLocalFiles);
  const importLocalFolder = useAppStore((s) => s.importLocalFolder);
  const removeLocalTrack = useAppStore((s) => s.removeLocalTrack);
  const deleteDownloadedTrack = useAppStore((s) => s.deleteDownloadedTrack);
  const openDownloadFolder = useAppStore((s) => s.openDownloadFolder);
  const playQueue = useAppStore((s) => s.playQueue);
  const playTestTone = useAppStore((s) => s.playTestTone);
  const setAudioSettingsOpen = useAppStore((s) => s.setAudioSettingsOpen);
  const pushToast = useAppStore((s) => s.pushToast);

  const [activeTab, setActiveTab] = useState<LocalCacheTab>("downloads");
  const [downloadedRecords, setDownloadedRecords] = useState<DownloadedTrackRecord[]>([]);
  const [downloadsDir, setDownloadsDir] = useState<string>("");
  const [localTracks, setLocalTracks] = useState<TrackSummary[]>([]);
  const [cacheStats, setCacheStats] = useState<CacheStats | null>(null);
  const [cachedEntries, setCachedEntries] = useState<CachedAudioEntryView[]>([]);
  const [loadingList, setLoadingList] = useState(false);

  const loadDownloads = useCallback(async () => {
    if (!isTauriRuntime()) return;
    setLoadingList(true);
    try {
      const res = await backendBridge.downloadList();
      setDownloadedRecords(res.tracks);
      setDownloadsDir(res.downloadsDir);
    } finally {
      setLoadingList(false);
    }
  }, []);

  const loadLocalTracks = useCallback(async () => {
    if (!isTauriRuntime()) return;
    const list = await backendBridge.localGetTracks();
    setLocalTracks(list);
  }, []);

  const loadCacheData = useCallback(async () => {
    if (!isTauriRuntime()) return;
    setLoadingList(true);
    try {
      const [stats, entries] = await Promise.all([
        backendBridge.cacheGetStats(),
        backendBridge.cacheListAudio(),
      ]);
      setCacheStats(stats);
      setCachedEntries(entries);
    } finally {
      setLoadingList(false);
    }
  }, []);

  useEffect(() => {
    void loadDownloads();
  }, [loadDownloads, downloadsVersion, activeTab]);

  useEffect(() => {
    void loadLocalTracks();
  }, [loadLocalTracks, localTracksVersion, localTracksCount]);

  useEffect(() => {
    void loadCacheData();
  }, [loadCacheData, activeTab]);

  const totalDownloadedBytes = useMemo(
    () => downloadedRecords.reduce((acc, r) => acc + r.fileSize, 0),
    [downloadedRecords],
  );

  // 将已下载歌曲投影为本地零流量直接播放列表
  const downloadedTracks = useMemo<TrackSummary[]>(() => {
    return downloadedRecords.map((rec) => {
      const q = parseQualityKey(rec.quality);
      return {
        ...rec.track,
        id: `downloaded:${rec.songMid}`,
        isLocal: true,
        sourceKind: "local",
        filePath: rec.filePath,
        isCached: true,
        actualQuality: q,
        formatSpec: `已下载 ${rec.quality.toUpperCase()} · ${formatBytes(rec.fileSize)}`,
      };
    });
  }, [downloadedRecords]);

  // 将已完整缓存的在线音频映射为离线直播列表（零网络流量秒播）
  const cachedTracks = useMemo<TrackSummary[]>(() => {
    return cachedEntries.map((entry) => {
      const q = parseQualityKey(entry.quality);
      const sizeText = formatBytes(entry.sizeBytes);
      if (entry.track) {
        return {
          ...entry.track,
          id: `cached:${entry.cacheKey}`,
          isLocal: true,
          sourceKind: "local",
          filePath: entry.filePath,
          isCached: true,
          actualQuality: q,
          formatSpec: `${entry.quality.toUpperCase()} 缓存 · ${sizeText}`,
        };
      }
      return {
        id: `cached:${entry.cacheKey}`,
        title: entry.songMid,
        artist: "已缓存音频",
        album: "边听边存",
        durationMs: 0,
        qualityTag: q,
        coverAccent: "#568976",
        coverAccentSecondary: "#3d5e66",
        coverDataUrl: null,
        coverUrl: null,
        liked: false,
        isLocal: true,
        sourceKind: "local",
        songId: null,
        songMid: entry.songMid,
        mediaMid: null,
        albumMid: null,
        singerMid: null,
        actualQuality: q,
        isCached: true,
        filePath: entry.filePath,
        formatSpec: `${entry.quality.toUpperCase()} 缓存 · ${sizeText}`,
        sampleRate: null,
        bitDepth: null,
      };
    });
  }, [cachedEntries]);

  const handleSetCacheLimit = async (limitMb: number) => {
    if (!isTauriRuntime()) return;
    const stats = await backendBridge.cacheSetLimitMb(limitMb);
    setCacheStats(stats);
    const entries = await backendBridge.cacheListAudio();
    setCachedEntries(entries);
    pushToast(
      "success",
      `音频缓存上限已调整为 ${limitMb >= 1024 ? `${limitMb / 1024} GB` : `${limitMb} MB`}`,
      2400,
    );
  };

  const handleClearCache = async (kind: "audio" | "cover") => {
    if (!isTauriRuntime()) return;
    const stats = await backendBridge.cacheClear(kind);
    setCacheStats(stats);
    if (kind === "audio") {
      setCachedEntries([]);
      pushToast("success", "已清理全部边听边存音频缓存", 2600);
    } else {
      pushToast("success", "已清理全部本地封面缓存", 2600);
    }
  };

  return (
    <div className="view-container">
      <h1 className="page-title">本地与缓存</h1>

      <div className="tab-bar" role="tablist" aria-label="本地与缓存分类">
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "downloads"}
          className={`tab-btn ${activeTab === "downloads" ? "active" : ""}`}
          onClick={() => setActiveTab("downloads")}
        >
          已下载
          <span className="tab-count">{downloadedRecords.length}</span>
        </button>

        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "local"}
          className={`tab-btn ${activeTab === "local" ? "active" : ""}`}
          onClick={() => setActiveTab("local")}
        >
          本地音乐
          <span className="tab-count">{localTracks.length}</span>
        </button>

        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "cache"}
          className={`tab-btn ${activeTab === "cache" ? "active" : ""}`}
          onClick={() => setActiveTab("cache")}
        >
          边听边存缓存
          <span className="tab-count">{cacheStats?.audioCount ?? cachedEntries.length}</span>
        </button>
      </div>

      {activeTab === "downloads" && (
        <>
          <div className="action-pills">
            {downloadedTracks.length > 0 && (
              <button
                type="button"
                className="soft-capsule-btn"
                onClick={() => void playQueue(downloadedTracks, 0)}
              >
                <Play size={14} fill="currentColor" />
                播放全部
              </button>
            )}

            <button
              type="button"
              className="soft-capsule-btn"
              onClick={() => void openDownloadFolder(null)}
            >
              <FolderOpen size={14} strokeWidth={1.85} />
              打开下载目录
            </button>

            <button
              type="button"
              className="soft-capsule-btn"
              disabled={loadingList}
              onClick={() => void loadDownloads()}
            >
              <RefreshCw size={14} strokeWidth={1.85} className={loadingList ? "spin-icon" : ""} />
              刷新列表
            </button>
          </div>

          <div className="metric-grid">
            <div className="metric-card">
              <div className="metric-label">已下载曲目</div>
              <div className="metric-value">{downloadedRecords.length} 首</div>
              <div className="metric-sub">离线零流量本地无损播放</div>
            </div>

            <div className="metric-card">
              <div className="metric-label">下载占用空间</div>
              <div className="metric-value">{formatBytes(totalDownloadedBytes)}</div>
              <div className="metric-sub">独立存储，不受 LRU 缓存淘汰影响</div>
            </div>

            <div className="metric-card">
              <div className="metric-label">本地下载路径</div>
              <button
                type="button"
                className="download-path-link"
                onClick={() => void openDownloadFolder(null)}
                title={downloadsDir || "打开下载目录"}
              >
                {downloadsDir || "应用数据目录 / downloads"}
              </button>
              <div className="metric-sub">点击路径可直接打开文件夹</div>
            </div>
          </div>

          <VirtualTrackList
            tracks={downloadedTracks}
            emptyMessage="暂无已下载歌曲，在任意歌单或搜索列表中点击曲目行 ↓ 图标即可下载到本地"
            onRevealFile={(track) => {
              if (track.filePath) {
                void openDownloadFolder(track.filePath);
              }
            }}
            onRemoveTrack={(track) => {
              if (track.songMid) {
                void deleteDownloadedTrack(track.songMid, true);
              }
            }}
          />
        </>
      )}

      {activeTab === "local" && (
        <>
          <div className="action-pills">
            <button
              type="button"
              className="soft-capsule-btn"
              disabled={importingLocal}
              onClick={() => void importLocalFiles()}
            >
              <FileAudio size={14} strokeWidth={1.85} />
              {importingLocal ? "正在解析…" : "导入音频文件"}
            </button>

            <button
              type="button"
              className="soft-capsule-btn"
              disabled={importingLocal}
              onClick={() => void importLocalFolder()}
            >
              <FolderOpen size={14} strokeWidth={1.85} />
              导入文件夹
            </button>

            {localTracks.length > 0 && (
              <button
                type="button"
                className="soft-capsule-btn"
                onClick={() => void playQueue(localTracks, 0)}
              >
                <Play size={14} fill="currentColor" />
                播放全部
              </button>
            )}

            <button
              type="button"
              className="soft-capsule-btn"
              onClick={() => void playTestTone()}
            >
              <Sparkles size={14} strokeWidth={1.85} />
              试听内建音轨
            </button>

            <button
              type="button"
              className="soft-capsule-btn"
              onClick={() => setAudioSettingsOpen(true)}
            >
              <SlidersHorizontal size={14} strokeWidth={1.85} />
              音频输出
            </button>
          </div>

          <div className="metric-grid">
            <div className="metric-card">
              <div className="metric-label">本地音乐</div>
              <div className="metric-value">{localTracks.length} 首</div>
            </div>
            <div className="metric-card">
              <div className="metric-label">输出管线</div>
              <div className="metric-value" style={{ fontSize: 16 }}>
                {pipeline.modeLabel} · {formatRateLabel(pipeline.outputSampleRate)}
              </div>
            </div>
            <div className="metric-card">
              <div className="metric-label">支持开放格式</div>
              <div className="metric-value" style={{ fontSize: 13.5, fontWeight: 500 }}>
                FLAC · WAV · ALAC · MP3 · M4A · OGG · AIFF
              </div>
            </div>
          </div>

          <div className="drop-hint-strip">
            <Upload size={14} strokeWidth={1.9} />
            <span>
              支持直接将本地音频文件或文件夹拖入窗口导入（专有加密格式如 .mflac 将自动合规跳过）
            </span>
          </div>

          {lastImportMessage && <div className="import-feedback">{lastImportMessage}</div>}

          {localTracks.length > 0 ? (
            <VirtualTrackList
              tracks={localTracks}
              onRemoveTrack={(track) => {
                if (track.filePath) {
                  void removeLocalTrack(track.filePath);
                }
              }}
            />
          ) : (
            <div className="empty-state">
              <p style={{ margin: "0 0 14px" }}>
                暂未导入本地音频，可点击上方按钮或直接拖拽本地音乐文件 / 文件夹到窗口内
              </p>
              <div style={{ display: "inline-flex", gap: 10 }}>
                <button
                  type="button"
                  className="soft-capsule-btn"
                  onClick={() => void importLocalFiles()}
                >
                  <FileAudio size={14} strokeWidth={1.85} />
                  导入音频文件
                </button>
                <button
                  type="button"
                  className="soft-capsule-btn"
                  onClick={() => void playTestTone()}
                >
                  <Sparkles size={14} strokeWidth={1.85} />
                  先听内建和弦试音
                </button>
              </div>
            </div>
          )}
        </>
      )}

      {activeTab === "cache" && (
        <>
          <div className="action-pills">
            {cachedTracks.length > 0 && (
              <button
                type="button"
                className="soft-capsule-btn"
                onClick={() => void playQueue(cachedTracks, 0)}
              >
                <Play size={14} fill="currentColor" />
                播放全部缓存
              </button>
            )}

            <button
              type="button"
              className="soft-capsule-btn"
              disabled={loadingList}
              onClick={() => void loadCacheData()}
            >
              <RefreshCw size={14} strokeWidth={1.85} className={loadingList ? "spin-icon" : ""} />
              刷新统计
            </button>

            <button
              type="button"
              className="soft-capsule-btn"
              disabled={(cacheStats?.audioCount ?? 0) === 0}
              onClick={() => void handleClearCache("audio")}
            >
              <Trash2 size={14} strokeWidth={1.85} />
              清理音频缓存
            </button>

            <button
              type="button"
              className="soft-capsule-btn"
              disabled={(cacheStats?.coverCount ?? 0) === 0}
              onClick={() => void handleClearCache("cover")}
            >
              <Trash2 size={14} strokeWidth={1.85} />
              清理封面缓存
            </button>
          </div>

          <div className="metric-grid">
            <div className="metric-card">
              <div className="metric-label">音频缓存占用</div>
              <div className="metric-value">
                {formatBytes(cacheStats?.audioBytes ?? 0)}
              </div>
              <div className="metric-sub">
                已完整缓存 {cacheStats?.audioCount ?? 0} 首（再次播放零流量秒开）
              </div>
            </div>

            <div className="metric-card">
              <div className="metric-label">封面磁盘缓存</div>
              <div className="metric-value">
                {formatBytes(cacheStats?.coverBytes ?? 0)}
              </div>
              <div className="metric-sub">
                共 {cacheStats?.coverCount ?? 0} 张高清封面
              </div>
            </div>

            <div className="metric-card">
              <div className="metric-label">LRU 缓存上限</div>
              <div className="cache-limit-pills">
                {CACHE_LIMIT_OPTIONS.map((mb) => {
                  const active = (cacheStats?.maxCacheMb ?? 2048) === mb;
                  return (
                    <button
                      key={mb}
                      type="button"
                      className={`cache-limit-pill ${active ? "active" : ""}`}
                      onClick={() => void handleSetCacheLimit(mb)}
                    >
                      {mb >= 1024 ? `${mb / 1024}G` : `${mb}M`}
                    </button>
                  );
                })}
              </div>
              <div className="metric-sub">超出上限时自动淘汰最久未播文件</div>
            </div>
          </div>

          <VirtualTrackList
            tracks={cachedTracks}
            emptyMessage="播放在线歌曲时将自动边听边存，完整落盘后在此展示并支持零流量离线直播"
          />
        </>
      )}
    </div>
  );
}

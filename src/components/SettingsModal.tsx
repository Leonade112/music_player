import { useEffect, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  FolderOpen,
  Globe,
  HardDrive,
  HeartOff,
  Keyboard,
  RefreshCw,
  RotateCcw,
  Settings,
  SlidersHorizontal,
  X,
} from "lucide-react";

import { backendBridge, isTauriRuntime } from "../services/bridge";
import { useAppStore } from "../stores/useAppStore";
import type {
  AudioPipelineInfo,
  CacheStats,
  DislikedTrackRecord,
  GlobalHotkeyStatus,
  NetworkProxyMode,
} from "../types/protocol";

type SettingsTabId = "audio" | "hotkeys" | "network";

const LOUDNESS_PRESETS: ReadonlyArray<{ lufs: number; label: string }> = [
  { lufs: -16.0, label: "柔和 (-16)" },
  { lufs: -14.0, label: "标准 (-14)" },
  { lufs: -11.0, label: "响亮 (-11)" },
];

const TRACK_FADE_PRESETS: ReadonlyArray<{ durationMs: number; label: string }> = [
  { durationMs: 300, label: "柔和 300ms" },
  { durationMs: 1_000, label: "经典 1000ms" },
  { durationMs: 2_000, label: "舒缓 2000ms" },
];

function formatHotkeyStatusLabel(status: GlobalHotkeyStatus): string {
  switch (status) {
    case "active":
      return "已启用";
    case "occupied":
      return "被占用";
    case "disabled":
      return "已关闭";
  }
}

function keyboardEventToAccelerator(event: KeyboardEvent): string | null {
  if (
    event.key === "Control" ||
    event.key === "Shift" ||
    event.key === "Alt" ||
    event.key === "Meta"
  ) {
    return null;
  }

  let primary: string | null = null;
  if (/^F([1-9]|1[0-2])$/.test(event.code)) {
    primary = event.code;
  } else if (
    event.code === "ArrowLeft" ||
    event.code === "ArrowRight" ||
    event.code === "ArrowUp" ||
    event.code === "ArrowDown" ||
    event.code === "Space" ||
    event.code === "Home" ||
    event.code === "End" ||
    event.code === "PageUp" ||
    event.code === "PageDown" ||
    event.code === "Minus" ||
    event.code === "Equal" ||
    event.code === "BracketLeft" ||
    event.code === "BracketRight" ||
    event.code === "Comma" ||
    event.code === "Period" ||
    event.code === "Slash"
  ) {
    primary = event.code;
  } else if (/^Key[A-Z]$/.test(event.code)) {
    primary = event.code.slice(3);
  } else if (/^Digit[0-9]$/.test(event.code)) {
    primary = event.code.slice(5);
  }

  if (!primary) return null;

  const parts: string[] = [];
  if (event.ctrlKey) parts.push("Ctrl");
  if (event.altKey) parts.push("Alt");
  if (event.shiftKey) parts.push("Shift");
  parts.push(primary);
  return parts.join("+");
}

function formatRateKhz(rate: number): string {
  if (!rate) return "--";
  return rate % 1000 === 0 ? `${rate / 1000}kHz` : `${(rate / 1000).toFixed(1)}kHz`;
}

function formatBytesMb(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 MB";
  const mb = bytes / (1024 * 1024);
  if (mb < 1) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

function formatNormBadge(info: AudioPipelineInfo): { text: string; title: string } | null {
  if (!info.loudnessNormEnabled) return null;
  const sourceShort =
    info.normSource === "official"
      ? "官方响度"
      : info.normSource === "tag"
        ? "本地标签"
        : info.normSource === "cached"
          ? "缓存响度"
          : info.normSource === "live"
            ? "实时分析"
            : "待机";

  if (typeof info.normGainDb === "number" && Number.isFinite(info.normGainDb)) {
    const rounded = Math.round(info.normGainDb * 10) / 10;
    const signed = rounded > 0 ? `+${rounded.toFixed(1)}` : rounded.toFixed(1);
    return {
      text: `${sourceShort} ${signed} dB`,
      title: `目标 ${info.loudnessTargetLufs} LUFS · 来源：${sourceShort} · 已启用防削波软限幅`,
    };
  }
  if (info.normSource === "live") {
    return {
      text: "响度分析中",
      title: `目标 ${info.loudnessTargetLufs} LUFS · 正在平滑评估当前曲目响度`,
    };
  }
  return {
    text: `音量平衡 ${info.loudnessTargetLufs} LUFS`,
    title: `目标 ${info.loudnessTargetLufs} LUFS · 开启时自动启用防削波保护`,
  };
}

function buildPipelineSummary(info: AudioPipelineInfo): string {
  if (info.sourceSampleRate === 0) {
    return `${info.modeLabel} · 待机 (${formatRateKhz(info.outputSampleRate)})`;
  }

  const src = formatRateKhz(info.sourceSampleRate);
  const out = formatRateKhz(info.outputSampleRate);
  const bit = info.bitDepth ? ` / ${info.bitDepth}bit` : "";

  if (info.resampled) {
    return `${info.modeLabel} · ${src} → ${out} (Rubato)`;
  }

  return `${info.modeLabel} · ${out}${bit} 直通`;
}

export function SettingsModal() {
  const isOpen = useAppStore((s) => s.settingsOpen);
  const devices = useAppStore((s) => s.audioDevices);
  const pipeline = useAppStore((s) => s.audioPipeline);
  const loudnessNorm = useAppStore((s) => s.loudnessNorm);
  const trackFade = useAppStore((s) => s.trackFade);
  const showChorusMarker = useAppStore((s) => s.showChorusMarker);
  const networkProxy = useAppStore((s) => s.networkProxy);
  const globalHotkeys = useAppStore((s) => s.globalHotkeys);
  const radioFeedbackStats = useAppStore((s) => s.radioFeedbackStats);

  const setOpen = useAppStore((s) => s.setSettingsOpen);
  const navigateTo = useAppStore((s) => s.navigateTo);
  const refreshDevices = useAppStore((s) => s.refreshAudioDevices);
  const setOutputConfig = useAppStore((s) => s.setAudioOutputConfig);
  const setLoudnessNormConfig = useAppStore((s) => s.setLoudnessNormConfig);
  const setTrackFadeConfig = useAppStore((s) => s.setTrackFadeConfig);
  const setShowChorusMarker = useAppStore((s) => s.setShowChorusMarker);
  const resetAudioEngine = useAppStore((s) => s.resetAudioEngine);
  const setNetworkProxy = useAppStore((s) => s.setNetworkProxy);
  const setGlobalHotkeysEnabled = useAppStore((s) => s.setGlobalHotkeysEnabled);
  const reregisterGlobalHotkeys = useAppStore((s) => s.reregisterGlobalHotkeys);
  const setGlobalHotkeyBinding = useAppStore((s) => s.setGlobalHotkeyBinding);
  const resetGlobalHotkeys = useAppStore((s) => s.resetGlobalHotkeys);
  const undislikeTrack = useAppStore((s) => s.undislikeTrack);
  const resetRadioFeedback = useAppStore((s) => s.resetRadioFeedback);
  const openDownloadFolder = useAppStore((s) => s.openDownloadFolder);

  const [activeTab, setActiveTab] = useState<SettingsTabId>("audio");
  const [proxyModeDraft, setProxyModeDraft] = useState<NetworkProxyMode>(networkProxy.mode);
  const [proxyUrlDraft, setProxyUrlDraft] = useState(networkProxy.customUrl);
  const [proxySaving, setProxySaving] = useState(false);
  const [proxyError, setProxyError] = useState<string | null>(null);
  const [recordingActionId, setRecordingActionId] = useState<string | null>(null);
  const [hotkeyError, setHotkeyError] = useState<string | null>(null);
  const [reregistering, setReregistering] = useState(false);
  const [resettingEngine, setResettingEngine] = useState(false);
  const [dislikedExpanded, setDislikedExpanded] = useState(false);
  const [dislikedList, setDislikedList] = useState<DislikedTrackRecord[]>([]);
  const [loadingDisliked, setLoadingDisliked] = useState(false);
  const [confirmResetFeedback, setConfirmResetFeedback] = useState(false);
  const [cacheStats, setCacheStats] = useState<CacheStats | null>(null);

  useEffect(() => {
    if (!isOpen) {
      setRecordingActionId(null);
      setHotkeyError(null);
      setConfirmResetFeedback(false);
      return;
    }
    setProxyModeDraft(networkProxy.mode);
    setProxyUrlDraft(networkProxy.customUrl);
    setProxyError(null);
  }, [isOpen, networkProxy.mode, networkProxy.customUrl]);

  useEffect(() => {
    if (!isOpen) return;
    if (activeTab === "audio") {
      void refreshDevices();
    } else if (activeTab === "network" && isTauriRuntime()) {
      void backendBridge
        .cacheGetStats()
        .then((stats) => setCacheStats(stats))
        .catch(() => {});
    }
  }, [isOpen, activeTab, refreshDevices]);

  useEffect(() => {
    if (!isOpen || activeTab !== "hotkeys" || !dislikedExpanded || !isTauriRuntime()) return;
    let cancelled = false;
    setLoadingDisliked(true);
    void backendBridge
      .radioListDisliked()
      .then((list) => {
        if (!cancelled) setDislikedList(list);
      })
      .finally(() => {
        if (!cancelled) setLoadingDisliked(false);
      });
    return () => {
      cancelled = true;
    };
  }, [isOpen, activeTab, dislikedExpanded, radioFeedbackStats.dislikedCount]);

  // 录制自定义全局快捷键时，在捕获阶段拦截按键，防止干扰应用内快捷键或意外关闭弹窗
  useEffect(() => {
    if (!recordingActionId) return;

    const handleCaptureKeyDown = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopImmediatePropagation();

      if (event.key === "Escape") {
        setRecordingActionId(null);
        setHotkeyError(null);
        return;
      }

      const accel = keyboardEventToAccelerator(event);
      if (!accel) return;

      if (!event.ctrlKey && !event.altKey && !event.shiftKey) {
        setHotkeyError("请至少包含 Ctrl / Alt / Shift 修饰键之一");
        return;
      }

      const targetId = recordingActionId;
      setRecordingActionId(null);
      setHotkeyError(null);
      void setGlobalHotkeyBinding(targetId, accel).then((res) => {
        if (!res.ok) {
          setHotkeyError(res.error ?? "修改快捷键失败");
        }
      });
    };

    window.addEventListener("keydown", handleCaptureKeyDown, true);
    return () => window.removeEventListener("keydown", handleCaptureKeyDown, true);
  }, [recordingActionId, setGlobalHotkeyBinding]);

  if (!isOpen) return null;

  const selectedDeviceValue = pipeline.requestedDevice ?? "__default__";

  const handleSelectProxyMode = async (mode: NetworkProxyMode) => {
    setProxyModeDraft(mode);
    setProxyError(null);
    if (mode === "custom") {
      return;
    }
    setProxySaving(true);
    const res = await setNetworkProxy({
      mode,
      customUrl: proxyUrlDraft.trim(),
    });
    setProxySaving(false);
    if (!res.ok) {
      setProxyError(res.error ?? "切换网络代理失败");
    }
  };

  const handleApplyCustomProxy = async () => {
    const trimmed = proxyUrlDraft.trim();
    if (!trimmed) {
      setProxyError("请输入代理地址（如 http://127.0.0.1:7890 或 socks5://127.0.0.1:7891）");
      return;
    }
    if (!/^(https?|socks5h?):\/\/\S+$/i.test(trimmed)) {
      setProxyError("代理格式无效，请以 http://、https:// 或 socks5:// 开头");
      return;
    }
    setProxyError(null);
    setProxySaving(true);
    const res = await setNetworkProxy({
      mode: "custom",
      customUrl: trimmed,
    });
    setProxySaving(false);
    if (!res.ok) {
      setProxyError(res.error ?? "保存自定义代理失败");
    }
  };

  const proxyStatusLabel =
    networkProxy.mode === "system"
      ? "当前：跟随系统代理"
      : networkProxy.mode === "direct"
        ? "当前：直连（绕过系统代理）"
        : `当前：${networkProxy.customUrl || "自定义代理"}`;

  const normBadge = formatNormBadge(pipeline);

  return (
    <>
      <div className="audio-modal-scrim" aria-hidden="true" onClick={() => setOpen(false)} />

      <section className="audio-settings-popover settings-center-modal" role="dialog" aria-label="设置">
        <div className="audio-modal-header">
          <div className="audio-modal-title-row">
            <Settings size={16} strokeWidth={1.9} />
            <h2 className="audio-modal-title">设置</h2>
          </div>
          <button
            type="button"
            className="icon-btn"
            onClick={() => setOpen(false)}
            title="关闭"
            aria-label="关闭设置"
          >
            <X size={16} strokeWidth={1.85} />
          </button>
        </div>

        {/* 统一三分页导航 */}
        <div className="settings-tabs-bar" role="tablist" aria-label="设置分类">
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "audio"}
            className={`settings-tab-btn ${activeTab === "audio" ? "active" : ""}`}
            onClick={() => {
              setRecordingActionId(null);
              setActiveTab("audio");
            }}
          >
            <SlidersHorizontal size={13.5} strokeWidth={1.9} />
            <span>音频与播放</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "hotkeys"}
            className={`settings-tab-btn ${activeTab === "hotkeys" ? "active" : ""}`}
            onClick={() => setActiveTab("hotkeys")}
          >
            <Keyboard size={13.5} strokeWidth={1.9} />
            <span>快捷键与漫游</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "network"}
            className={`settings-tab-btn ${activeTab === "network" ? "active" : ""}`}
            onClick={() => {
              setRecordingActionId(null);
              setActiveTab("network");
            }}
          >
            <Globe size={13.5} strokeWidth={1.9} />
            <span>网络与存储</span>
          </button>
        </div>

        <div className="settings-tab-body">
          {/* Tab 1：音频与播放 */}
          {activeTab === "audio" && (
            <>
              {/* 实时音频管线信息徽章 */}
              <div className="pipeline-status-card">
                <div className="pipeline-badge-line">
                  <span
                    className={`pipeline-mode-dot ${pipeline.isExclusiveActive ? "exclusive" : ""}`}
                  />
                  <span className="pipeline-summary-text">{buildPipelineSummary(pipeline)}</span>
                </div>
                <div className="pipeline-device-row">
                  <div className="pipeline-device-sub">
                    当前设备：{pipeline.activeDevice}
                    {pipeline.formatLabel && pipeline.formatLabel !== "待机"
                      ? ` · ${pipeline.formatLabel}`
                      : ""}
                  </div>
                  {normBadge && (
                    <span className="pipeline-norm-pill" title={normBadge.title}>
                      {normBadge.text}
                    </span>
                  )}
                </div>
              </div>

              {/* 输出设备选择 */}
              <div className="audio-field">
                <div className="audio-field-head">
                  <label htmlFor="audio-device-select" className="audio-field-label">
                    输出设备
                  </label>
                  <button
                    type="button"
                    className="icon-btn-sm"
                    onClick={() => void refreshDevices()}
                    title="刷新本机音频设备列表"
                    aria-label="刷新设备列表"
                  >
                    <RefreshCw size={13} strokeWidth={1.9} />
                  </button>
                </div>
                <select
                  id="audio-device-select"
                  className="audio-device-select"
                  value={selectedDeviceValue}
                  onChange={(e) => {
                    const nextName = e.target.value === "__default__" ? null : e.target.value;
                    void setOutputConfig({
                      deviceName: nextName,
                      exclusiveMode: pipeline.exclusiveRequested,
                    });
                  }}
                >
                  <option value="__default__">跟随系统默认</option>
                  {devices.map((dev) => (
                    <option key={dev.name} value={dev.name}>
                      {dev.isDefault ? `${dev.name}（系统默认）` : dev.name}
                    </option>
                  ))}
                </select>
              </div>

              {/* WASAPI 独占模式开关（Bit-Perfect） */}
              <div className="audio-toggle-row">
                <div className="audio-toggle-copy">
                  <div className="audio-field-label">WASAPI 独占模式（Bit-Perfect）</div>
                  <p className="audio-field-desc">
                    绕过系统混音器直通声卡，蓝牙设备不支持时将自动回退共享模式
                  </p>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={pipeline.exclusiveRequested}
                  className={`ios-switch ${pipeline.exclusiveRequested ? "checked" : ""}`}
                  onClick={() =>
                    void setOutputConfig({
                      deviceName: pipeline.requestedDevice,
                      exclusiveMode: !pipeline.exclusiveRequested,
                    })
                  }
                >
                  <span className="ios-switch-thumb" />
                </button>
              </div>

              <div className="settings-section-divider" />

              {/* 音量平衡（官方响度 + EBU R128 + 防削波软限幅） */}
              <div className="loudness-section">
                <div className="audio-toggle-row">
                  <div className="audio-toggle-copy">
                    <div className="audio-field-label">音量平衡（响度均衡）</div>
                    <p className="audio-field-desc">
                      优先按官方全曲响度从 00:00 精准平衡不同歌曲音量并启用防削波保护；关闭保持独占直通
                    </p>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={loudnessNorm.enabled}
                    className={`ios-switch ${loudnessNorm.enabled ? "checked" : ""}`}
                    onClick={() =>
                      void setLoudnessNormConfig({
                        enabled: !loudnessNorm.enabled,
                        targetLufs: loudnessNorm.targetLufs,
                      })
                    }
                  >
                    <span className="ios-switch-thumb" />
                  </button>
                </div>

                {loudnessNorm.enabled && (
                  <div className="loudness-preset-block">
                    <div
                      className="proxy-mode-segment"
                      role="radiogroup"
                      aria-label="音量平衡目标响度预设"
                    >
                      {LOUDNESS_PRESETS.map((preset) => {
                        const active = Math.abs(loudnessNorm.targetLufs - preset.lufs) < 0.25;
                        return (
                          <button
                            key={preset.lufs}
                            type="button"
                            role="radio"
                            aria-checked={active}
                            className={`proxy-mode-btn ${active ? "active" : ""}`}
                            onClick={() =>
                              void setLoudnessNormConfig({
                                enabled: true,
                                targetLufs: preset.lufs,
                              })
                            }
                          >
                            {preset.label}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>

              {/* 音乐渐进渐出（Fade-in / Fade-out） */}
              <div className="loudness-section">
                <div className="audio-toggle-row">
                  <div className="audio-toggle-copy">
                    <div className="audio-field-label">音乐渐进渐出</div>
                    <p className="audio-field-desc">
                      曲尾平滑收尾、切歌柔滑淡出与微渐入，配合硬件缓冲排空防止吞开头和吞结尾
                    </p>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={trackFade.enabled}
                    className={`ios-switch ${trackFade.enabled ? "checked" : ""}`}
                    onClick={() =>
                      void setTrackFadeConfig({
                        enabled: !trackFade.enabled,
                        durationMs: trackFade.durationMs,
                      })
                    }
                  >
                    <span className="ios-switch-thumb" />
                  </button>
                </div>

                {trackFade.enabled && (
                  <div className="loudness-preset-block">
                    <div
                      className="proxy-mode-segment"
                      role="radiogroup"
                      aria-label="音乐渐进渐出过渡时长"
                    >
                      {TRACK_FADE_PRESETS.map((preset) => {
                        const active = Math.abs(trackFade.durationMs - preset.durationMs) <= 150;
                        return (
                          <button
                            key={preset.durationMs}
                            type="button"
                            role="radio"
                            aria-checked={active}
                            className={`proxy-mode-btn ${active ? "active" : ""}`}
                            onClick={() =>
                              void setTrackFadeConfig({
                                enabled: true,
                                durationMs: preset.durationMs,
                              })
                            }
                          >
                            {preset.label}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>

              {/* 进度条高潮点标记 */}
              <div className="audio-toggle-row">
                <div className="audio-toggle-copy">
                  <div className="audio-field-label">进度条显示高潮点</div>
                  <p className="audio-field-desc">
                    在底栏与全屏进度条标注副歌高潮起始小圆点，点击可直接跳转高潮
                  </p>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={showChorusMarker}
                  className={`ios-switch ${showChorusMarker ? "checked" : ""}`}
                  onClick={() => void setShowChorusMarker(!showChorusMarker)}
                >
                  <span className="ios-switch-thumb" />
                </button>
              </div>

              {pipeline.fallbackReason && (
                <div className="audio-notice-banner">{pipeline.fallbackReason}</div>
              )}

              {pipeline.lastError && (
                <div className="audio-notice-banner error">{pipeline.lastError}</div>
              )}

              <div className="settings-section-divider" />

              <div className="audio-engine-footer-row">
                <span className="audio-field-desc">
                  拔插声卡/蓝牙耳机异常或无声时，可一键重建输出流
                </span>
                <button
                  type="button"
                  className="hotkey-mini-btn"
                  disabled={resettingEngine}
                  onClick={() => {
                    setResettingEngine(true);
                    void resetAudioEngine()
                      .then(() => refreshDevices())
                      .finally(() => setResettingEngine(false));
                  }}
                >
                  <RotateCcw
                    size={12}
                    strokeWidth={2}
                    className={resettingEngine ? "spin-icon" : ""}
                  />
                  <span>{resettingEngine ? "重置中…" : "重置音频引擎"}</span>
                </button>
              </div>
            </>
          )}

          {/* Tab 2：快捷键与漫游 */}
          {activeTab === "hotkeys" && (
            <>
              {/* 系统级全局媒体快捷键 */}
              <div className="audio-field">
                <div className="audio-toggle-row">
                  <div className="audio-toggle-copy">
                    <div className="audio-field-label inline-icon-label">
                      <Keyboard size={13.5} strokeWidth={1.9} />
                      全局快捷键
                    </div>
                    <p className="audio-field-desc">
                      关闭主窗口到托盘后依然可用；点击快捷键胶囊可自定义，按 Esc 取消录制
                    </p>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={globalHotkeys.enabled}
                    aria-label="全局快捷键总开关"
                    className={`ios-switch ${globalHotkeys.enabled ? "checked" : ""}`}
                    onClick={() => {
                      setRecordingActionId(null);
                      setHotkeyError(null);
                      void setGlobalHotkeysEnabled(!globalHotkeys.enabled);
                    }}
                  >
                    <span className="ios-switch-thumb" />
                  </button>
                </div>

                <div className="hotkey-status-list" role="list" aria-label="全局快捷键状态">
                  {globalHotkeys.items.map((item) => {
                    const isRecording = recordingActionId === item.id;
                    return (
                      <div key={item.id} className="hotkey-status-row" role="listitem">
                        <span className="hotkey-action-label">{item.label}</span>
                        <button
                          type="button"
                          className={`hotkey-keycap editable ${isRecording ? "recording" : ""}`}
                          title={isRecording ? "请按下新的组合键，或按 Esc 取消" : "点击自定义组合键"}
                          onClick={() => {
                            setHotkeyError(null);
                            setRecordingActionId(isRecording ? null : item.id);
                          }}
                        >
                          {isRecording ? "按下组合键…" : item.shortcut}
                        </button>
                        <span className={`hotkey-state-pill ${item.status}`}>
                          {formatHotkeyStatusLabel(item.status)}
                        </span>
                      </div>
                    );
                  })}
                </div>

                {hotkeyError && <div className="audio-notice-banner error">{hotkeyError}</div>}

                <div className="hotkey-footer-actions">
                  <button
                    type="button"
                    className="hotkey-mini-btn"
                    disabled={!globalHotkeys.enabled || reregistering}
                    title="关闭占用热键的软件（如官方 QQ 音乐）后，点此一键抢回热键"
                    onClick={() => {
                      setRecordingActionId(null);
                      setHotkeyError(null);
                      setReregistering(true);
                      void reregisterGlobalHotkeys().finally(() => setReregistering(false));
                    }}
                  >
                    <RefreshCw
                      size={12}
                      strokeWidth={2}
                      className={reregistering ? "spin-icon" : ""}
                    />
                    <span>{reregistering ? "注册中…" : "重新注册"}</span>
                  </button>

                  {(globalHotkeys.bindings.togglePlay !== "Ctrl+Alt+F5" ||
                    globalHotkeys.bindings.nextTrack !== "Ctrl+Alt+ArrowRight" ||
                    globalHotkeys.bindings.prevTrack !== "Ctrl+Alt+ArrowLeft") && (
                    <button
                      type="button"
                      className="hotkey-mini-btn subtle"
                      onClick={() => {
                        setRecordingActionId(null);
                        setHotkeyError(null);
                        void resetGlobalHotkeys();
                      }}
                    >
                      恢复默认
                    </button>
                  )}
                </div>
              </div>

              <div className="settings-section-divider" />

              {/* 私人漫游行为反馈与屏蔽清单管理 */}
              <div className="audio-field">
                <div className="audio-field-head">
                  <span className="audio-field-label inline-icon-label">
                    <HeartOff size={13.5} strokeWidth={1.9} />
                    漫游行为反馈
                  </span>
                  <button
                    type="button"
                    className={`hotkey-mini-btn ${confirmResetFeedback ? "danger-confirm" : "subtle"}`}
                    onClick={() => {
                      if (!confirmResetFeedback) {
                        setConfirmResetFeedback(true);
                        return;
                      }
                      setConfirmResetFeedback(false);
                      void resetRadioFeedback().then(() => {
                        setDislikedList([]);
                      });
                    }}
                  >
                    {confirmResetFeedback ? "确认重置？" : "重置漫游偏好"}
                  </button>
                </div>

                <p className="audio-field-desc">
                  已学习 {radioFeedbackStats.completeCount} 次完整聆听
                  {radioFeedbackStats.likeCount > 0 ? ` · ${radioFeedbackStats.likeCount} 次红心` : ""}
                  {" · "}已屏蔽 {radioFeedbackStats.dislikedCount} 首歌曲
                </p>

                <button
                  type="button"
                  className="feedback-expand-toggle"
                  onClick={() => setDislikedExpanded((v) => !v)}
                >
                  {dislikedExpanded ? (
                    <ChevronDown size={13.5} strokeWidth={2} />
                  ) : (
                    <ChevronRight size={13.5} strokeWidth={2} />
                  )}
                  <span>查看已屏蔽歌曲（{radioFeedbackStats.dislikedCount}）</span>
                </button>

                {dislikedExpanded && (
                  <div className="disliked-list-box">
                    {loadingDisliked ? (
                      <div className="disliked-empty-hint">正在加载屏蔽清单…</div>
                    ) : dislikedList.length === 0 ? (
                      <div className="disliked-empty-hint">暂无屏蔽歌曲</div>
                    ) : (
                      dislikedList.map((item) => (
                        <div key={item.songMid} className="disliked-list-row">
                          <div className="disliked-track-info">
                            <span className="disliked-track-title">{item.title}</span>
                            <span className="disliked-track-artist">{item.artist}</span>
                          </div>
                          <button
                            type="button"
                            className="hotkey-mini-btn subtle"
                            onClick={() => {
                              void undislikeTrack(item.songMid).then(() => {
                                setDislikedList((prev) =>
                                  prev.filter((row) => row.songMid !== item.songMid),
                                );
                              });
                            }}
                          >
                            移除
                          </button>
                        </div>
                      ))
                    )}
                  </div>
                )}
              </div>
            </>
          )}

          {/* Tab 3：网络与存储 */}
          {activeTab === "network" && (
            <>
              {/* 网络代理配置 */}
              <div className="audio-field">
                <div className="audio-field-head">
                  <span className="audio-field-label inline-icon-label">
                    <Globe size={13.5} strokeWidth={1.9} />
                    网络代理
                  </span>
                  <span className="proxy-status-caption">{proxyStatusLabel}</span>
                </div>

                <div className="proxy-mode-segment" role="radiogroup" aria-label="网络代理模式">
                  <button
                    type="button"
                    role="radio"
                    aria-checked={proxyModeDraft === "system"}
                    disabled={proxySaving}
                    className={`proxy-mode-btn ${proxyModeDraft === "system" ? "active" : ""}`}
                    onClick={() => void handleSelectProxyMode("system")}
                  >
                    跟随系统代理
                  </button>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={proxyModeDraft === "direct"}
                    disabled={proxySaving}
                    className={`proxy-mode-btn ${proxyModeDraft === "direct" ? "active" : ""}`}
                    onClick={() => void handleSelectProxyMode("direct")}
                  >
                    直连
                  </button>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={proxyModeDraft === "custom"}
                    disabled={proxySaving}
                    className={`proxy-mode-btn ${proxyModeDraft === "custom" ? "active" : ""}`}
                    onClick={() => void handleSelectProxyMode("custom")}
                  >
                    自定义代理
                  </button>
                </div>

                {proxyModeDraft === "custom" && (
                  <form
                    className="proxy-custom-row"
                    onSubmit={(e) => {
                      e.preventDefault();
                      void handleApplyCustomProxy();
                    }}
                  >
                    <input
                      type="text"
                      className="proxy-url-input"
                      value={proxyUrlDraft}
                      placeholder="http://127.0.0.1:7890 或 socks5://127.0.0.1:7891"
                      onChange={(e) => {
                        setProxyUrlDraft(e.target.value);
                        if (proxyError) setProxyError(null);
                      }}
                    />
                    <button type="submit" className="proxy-apply-btn" disabled={proxySaving}>
                      {proxySaving ? "应用中…" : "应用"}
                    </button>
                  </form>
                )}

                {proxyError ? (
                  <div className="audio-notice-banner error">{proxyError}</div>
                ) : (
                  <p className="audio-field-desc">
                    仅用于对齐地区/分流网络出口，保存后热更新网络客户端立即生效
                  </p>
                )}
              </div>

              <div className="settings-section-divider" />

              {/* 本地缓存与下载目录便捷入口 */}
              <div className="audio-field">
                <div className="audio-field-head">
                  <span className="audio-field-label inline-icon-label">
                    <HardDrive size={13.5} strokeWidth={1.9} />
                    缓存与下载
                  </span>
                  {cacheStats && (
                    <span className="proxy-status-caption">
                      配额上限 {cacheStats.maxCacheMb} MB
                    </span>
                  )}
                </div>

                <div className="settings-storage-card">
                  <div className="settings-storage-metrics">
                    <div className="settings-storage-item">
                      <span className="settings-storage-label">音频缓存</span>
                      <span className="settings-storage-val">
                        {cacheStats
                          ? `${formatBytesMb(cacheStats.audioBytes)} · ${cacheStats.audioCount} 首`
                          : "读取中…"}
                      </span>
                    </div>
                    <div className="settings-storage-item">
                      <span className="settings-storage-label">封面缓存</span>
                      <span className="settings-storage-val">
                        {cacheStats
                          ? `${formatBytesMb(cacheStats.coverBytes)} · ${cacheStats.coverCount} 项`
                          : "读取中…"}
                      </span>
                    </div>
                  </div>

                  <div className="settings-storage-actions">
                    <button
                      type="button"
                      className="hotkey-mini-btn"
                      onClick={() => {
                        setOpen(false);
                        void navigateTo({ kind: "localCache" });
                      }}
                    >
                      <HardDrive size={12} strokeWidth={1.9} />
                      <span>管理本地与缓存</span>
                    </button>
                    <button
                      type="button"
                      className="hotkey-mini-btn subtle"
                      onClick={() => void openDownloadFolder(null)}
                    >
                      <FolderOpen size={12} strokeWidth={1.9} />
                      <span>打开下载目录</span>
                    </button>
                  </div>
                </div>
              </div>
            </>
          )}
        </div>
      </section>
    </>
  );
}

import { useEffect } from "react";

import { backendBridge, isTauriRuntime } from "../services/bridge";
import { spectrumBus } from "../stores/spectrumBus";
import { useAppStore } from "../stores/useAppStore";
import { useLyricStore } from "../stores/useLyricStore";
import { usePlaybackTickStore } from "../stores/usePlaybackTickStore";

/**
 * 挂载在应用根部的统一前后端状态同步 Hook：
 * 1. 启动/WebView 重建时第一时间调用 `get_app_snapshot()` 一次性恢复全部状态；
 * 2. 分别订阅低频 `app://state-changed` / `app://toast` 与高频 `app://playback-tick` / `app://spectrum-frame`，
 *    确保高频数据只落入独立通道，不波及主 React 组件树。
 */
export function useBackendSync(): void {
  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];

    const setup = async () => {
      await useAppStore.getState().hydrateFromBackend();
      if (disposed || !isTauriRuntime()) return;
      void useLyricStore.getState().hydrateCurrentLyric();

      const unlistenState = await backendBridge.listenStateChanged((snapshot) => {
        const prev = useAppStore.getState();
        const tickState = usePlaybackTickStore.getState();
        const trackChanged = prev.currentTrackId !== snapshot.currentTrackId;
        const statusChanged = prev.status !== snapshot.status;
        const seqAdvanced = snapshot.positionSeq > tickState.lastSeq;
        useAppStore
          .getState()
          .applySnapshot(snapshot, trackChanged || statusChanged || seqAdvanced);
      });

      const unlistenTick = await backendBridge.listenPlaybackTick((tick) => {
        usePlaybackTickStore.getState().updateTick(tick);
      });

      const unlistenSpectrum = await backendBridge.listenSpectrumFrame((frame) => {
        spectrumBus.publish(frame);
      });

      const unlistenLyric = await backendBridge.listenLyricChanged((doc) => {
        useLyricStore.getState().setLyric(doc);
      });

      const unlistenToast = await backendBridge.listenAppToast((toast) => {
        const action =
          toast.actionLabel && toast.actionType && toast.actionPayload
            ? {
                label: toast.actionLabel,
                type: toast.actionType,
                payload: toast.actionPayload,
              }
            : null;
        useAppStore
          .getState()
          .pushToast(toast.kind, toast.message, toast.durationMs ?? 3800, action);
      });

      const unlistenDownload = await backendBridge.listenDownloadStatus((event) => {
        useAppStore.getState().handleDownloadStatusEvent(event);
      });

      if (disposed) {
        unlistenState();
        unlistenTick();
        unlistenSpectrum();
        unlistenLyric();
        unlistenToast();
        unlistenDownload();
        return;
      }

      unlisteners.push(
        unlistenState,
        unlistenTick,
        unlistenSpectrum,
        unlistenLyric,
        unlistenToast,
        unlistenDownload,
      );
    };

    void setup();

    return () => {
      disposed = true;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, []);
}

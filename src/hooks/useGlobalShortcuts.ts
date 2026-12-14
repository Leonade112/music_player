import { useEffect } from "react";

import { useAppStore } from "../stores/useAppStore";

export const FOCUS_SEARCH_EVENT = "app:focus-search";

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
    return true;
  }
  return target.isContentEditable || Boolean(target.closest("[contenteditable='true']"));
}

/**
 * 应用内全局快捷键（仅在窗口获焦且非输入状态下生效，绝不干扰搜索框或弹窗输入）：
 * - `Space`：播放 / 暂停
 * - `Ctrl + ArrowRight` / `Ctrl + ArrowLeft`：下一首 / 上一首
 * - `Ctrl + ArrowUp` / `Ctrl + ArrowDown`：音量 +5% / -5%
 * - `Ctrl + F`：快速聚焦顶部搜索框
 * - `Esc`：按顶层优先级逐层关闭菜单/弹窗/队列抽屉/全屏沉浸播放页
 */
export function useGlobalShortcuts(): void {
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing || event.defaultPrevented) return;

      const store = useAppStore.getState();

      // Ctrl + F：快速聚焦顶部搜索框（若当前在全屏沉浸页则先平滑收起）
      if (
        (event.ctrlKey || event.metaKey) &&
        !event.altKey &&
        !event.shiftKey &&
        event.key.toLowerCase() === "f"
      ) {
        event.preventDefault();
        if (store.nowPlayingOpen) {
          store.setNowPlayingOpen(false);
        }
        window.dispatchEvent(new CustomEvent(FOCUS_SEARCH_EVENT));
        return;
      }

      // Esc：严格按层级优先级逐层关闭最顶层浮层
      if (event.key === "Escape") {
        if (store.trackMenu.open) {
          event.preventDefault();
          store.closeTrackMenu();
          return;
        }
        if (store.createPlaylistModal.open) {
          event.preventDefault();
          store.closeCreatePlaylistModal();
          return;
        }
        if (store.loginModalOpen) {
          event.preventDefault();
          store.setLoginModalOpen(false);
          return;
        }
        if (store.audioSettingsOpen) {
          event.preventDefault();
          store.setAudioSettingsOpen(false);
          return;
        }
        if (store.queueDrawerOpen) {
          event.preventDefault();
          store.setQueueDrawerOpen(false);
          return;
        }
        if (store.nowPlayingOpen) {
          event.preventDefault();
          store.setNowPlayingOpen(false);
        }
        return;
      }

      // 焦点在输入框或可编辑区域内时，跳过播放与音量快捷键
      if (isEditableElement(event.target)) {
        return;
      }

      // Space：播放 / 暂停
      if (
        event.code === "Space" &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.altKey &&
        !event.shiftKey
      ) {
        event.preventDefault();
        void store.togglePlay();
        return;
      }

      // Ctrl + 方向键：切歌与音量微调
      if ((event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey) {
        if (event.key === "ArrowRight") {
          event.preventDefault();
          void store.nextTrack();
        } else if (event.key === "ArrowLeft") {
          event.preventDefault();
          void store.prevTrack();
        } else if (event.key === "ArrowUp") {
          event.preventDefault();
          const nextVol = Math.min(1, Math.round((store.volume + 0.05) * 100) / 100);
          void store.setVolume(nextVol);
        } else if (event.key === "ArrowDown") {
          event.preventDefault();
          const nextVol = Math.max(0, Math.round((store.volume - 0.05) * 100) / 100);
          void store.setVolume(nextVol);
        }
      }
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, []);
}

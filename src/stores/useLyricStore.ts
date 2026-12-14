import { create } from "zustand";

import { backendBridge, isTauriRuntime } from "../services/bridge";
import type { LyricDocument } from "../types/protocol";

/**
 * 独立的歌词文档 Store：
 * 与主 `useAppStore` 隔离，确保歌词文档到达/切换仅触发 `KaraokeLyricView` 更新，
 * 绝不波及侧边栏、发现页或虚拟歌曲列表的重渲染。
 */
interface LyricStoreState {
  lyric: LyricDocument | null;
  loading: boolean;
  setLyric: (doc: LyricDocument | null) => void;
  hydrateCurrentLyric: () => Promise<void>;
}

export const useLyricStore = create<LyricStoreState>((set) => ({
  lyric: null,
  loading: false,

  setLyric: (doc) =>
    set({
      lyric: doc,
      loading: doc === null,
    }),

  hydrateCurrentLyric: async () => {
    if (!isTauriRuntime()) return;
    try {
      const doc = await backendBridge.lyricGetCurrent();
      set({
        lyric: doc,
        loading: doc === null,
      });
    } catch {
      set({ loading: false });
    }
  },
}));

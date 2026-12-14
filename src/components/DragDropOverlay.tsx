import { useEffect, useRef, useState } from "react";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { Upload } from "lucide-react";

import { isTauriRuntime } from "../services/bridge";
import { useAppStore } from "../stores/useAppStore";

/**
 * Tauri v2 原生文件/文件夹拖放监听与柔和悬浮提示层：
 * - 监听 `getCurrentWebview().onDragDropEvent`（`enter` / `over` / `drop` / `leave`）；
 * - 对同一批路径在 500ms 内的重复 drop 做幂等去重，避免个别环境下重复触发；
 * - 松开鼠标后由 Rust 侧 `local_import_paths` 递归扫描标准开放音频并持久化到 SQLite。
 */
export function DragDropOverlay() {
  const [dragging, setDragging] = useState(false);
  const lastDropRef = useRef<{ sig: string; at: number }>({ sig: "", at: 0 });

  useEffect(() => {
    if (!isTauriRuntime()) return;

    let disposed = false;
    let unlisten: (() => void) | null = null;

    const bind = async () => {
      try {
        const fn = await getCurrentWebview().onDragDropEvent((event) => {
          const payload = event.payload;
          if (payload.type === "enter" || payload.type === "over") {
            setDragging(true);
            return;
          }
          if (payload.type === "leave") {
            setDragging(false);
            return;
          }
          if (payload.type === "drop") {
            setDragging(false);
            const paths = payload.paths ?? [];
            if (paths.length === 0) return;

            const sig = paths.slice().sort().join("|");
            const now = Date.now();
            if (sig === lastDropRef.current.sig && now - lastDropRef.current.at < 500) {
              return;
            }
            lastDropRef.current = { sig, at: now };
            void useAppStore.getState().importLocalPaths(paths);
          }
        });

        if (disposed) {
          fn();
        } else {
          unlisten = fn;
        }
      } catch {
        // 非桌面 WebView 环境静默忽略
      }
    };

    void bind();

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  if (!dragging) return null;

  return (
    <div className="drag-drop-overlay" aria-live="polite">
      <div className="drag-drop-card">
        <div className="drag-drop-icon">
          <Upload size={26} strokeWidth={1.8} />
        </div>
        <div className="drag-drop-title">松开鼠标即可导入本地音频</div>
        <div className="drag-drop-sub">
          支持拖入 FLAC / WAV / ALAC / MP3 / M4A / OGG / AIFF 文件或整个文件夹
        </div>
      </div>
    </div>
  );
}

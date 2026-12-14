import { useEffect, useRef } from "react";
import {
  ChevronLeft,
  ChevronRight,
  Copy,
  Minus,
  Search,
  Square,
  X,
} from "lucide-react";

import { FOCUS_SEARCH_EVENT } from "../hooks/useGlobalShortcuts";
import { backendBridge } from "../services/bridge";
import { useAppStore } from "../stores/useAppStore";

export function TitleBar() {
  const isMaximized = useAppStore((s) => s.isMaximized);
  const searchQuery = useAppStore((s) => s.searchQuery);
  const historyIndex = useAppStore((s) => s.historyIndex);
  const historyLength = useAppStore((s) => s.routeHistory.length);
  const localSubView = useAppStore((s) => s.localSubView);

  const navigateTo = useAppStore((s) => s.navigateTo);
  const navigateBack = useAppStore((s) => s.navigateBack);
  const navigateForward = useAppStore((s) => s.navigateForward);
  const setSearchQuery = useAppStore((s) => s.setSearchQuery);
  const submitSearch = useAppStore((s) => s.submitSearch);
  const clearSearch = useAppStore((s) => s.clearSearch);

  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    const handleFocusSearch = () => {
      window.requestAnimationFrame(() => {
        inputRef.current?.focus();
        inputRef.current?.select();
      });
    };
    window.addEventListener(FOCUS_SEARCH_EVENT, handleFocusSearch);
    return () => window.removeEventListener(FOCUS_SEARCH_EVENT, handleFocusSearch);
  }, []);

  const canGoBack = historyIndex > 0 || localSubView !== null;
  const canGoForward = historyIndex < historyLength - 1;

  return (
    <header className="island-header" data-tauri-drag-region>
      <div className="island-header-left">
        <div className="nav-history-group">
          <button
            type="button"
            className="icon-btn"
            onClick={() => void navigateBack()}
            disabled={!canGoBack}
            title="后退"
            aria-label="后退"
          >
            <ChevronLeft size={18} strokeWidth={1.8} />
          </button>
          <button
            type="button"
            className="icon-btn"
            onClick={() => void navigateForward()}
            disabled={!canGoForward}
            title="前进"
            aria-label="前进"
          >
            <ChevronRight size={18} strokeWidth={1.8} />
          </button>
        </div>

        <form
          className="search-capsule"
          onSubmit={(e) => {
            e.preventDefault();
            const currentVal = inputRef.current?.value ?? searchQuery;
            void submitSearch(currentVal);
          }}
        >
          <button
            type="submit"
            className="search-submit-icon-btn"
            onMouseDown={(e) => {
              e.preventDefault();
              const currentVal = inputRef.current?.value ?? searchQuery;
              if (currentVal.trim()) {
                void submitSearch(currentVal);
              } else {
                inputRef.current?.focus();
              }
            }}
            title="搜索"
            aria-label="执行搜索"
          >
            <Search size={14} strokeWidth={1.9} className="search-capsule-icon" />
          </button>

          <input
            ref={inputRef}
            type="text"
            className="search-capsule-input"
            value={searchQuery}
            placeholder="搜索音乐"
            onFocus={() => void navigateTo({ kind: "search" })}
            onChange={(e) => {
              setSearchQuery(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void submitSearch(e.currentTarget.value);
              } else if (e.key === "Escape" && searchQuery) {
                e.preventDefault();
                clearSearch();
              }
            }}
          />

          {searchQuery && (
            <button
              type="button"
              className="search-clear-btn"
              onMouseDown={(e) => {
                // 阻止获焦位移与事件冒泡，确保单次点击 × 立即清空并返回搜索初始态
                e.preventDefault();
                e.stopPropagation();
                clearSearch();
              }}
              onClick={(e) => {
                e.preventDefault();
                e.stopPropagation();
              }}
              title="清空搜索"
              aria-label="清空搜索"
            >
              <X size={13} />
            </button>
          )}
        </form>
      </div>

      <div className="island-header-spacer" data-tauri-drag-region />

      <div className="window-controls">
        <button
          type="button"
          className="win-ctrl-btn"
          onClick={() => void backendBridge.windowMinimize()}
          title="最小化"
          aria-label="最小化"
        >
          <Minus size={15} strokeWidth={1.8} />
        </button>
        <button
          type="button"
          className="win-ctrl-btn"
          onClick={() => void backendBridge.windowToggleMaximize()}
          title={isMaximized ? "还原" : "最大化"}
          aria-label={isMaximized ? "还原" : "最大化"}
        >
          {isMaximized ? (
            <Copy size={12.5} strokeWidth={1.85} />
          ) : (
            <Square size={12.5} strokeWidth={1.85} />
          )}
        </button>
        <button
          type="button"
          className="win-ctrl-btn close"
          onClick={() => void backendBridge.windowCloseToTray()}
          title="关闭到托盘"
          aria-label="关闭到托盘"
        >
          <X size={16} strokeWidth={1.8} />
        </button>
      </div>
    </header>
  );
}

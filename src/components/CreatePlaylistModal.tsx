import { useEffect, useRef, useState } from "react";
import { ListPlus, X } from "lucide-react";

import { useAppStore } from "../stores/useAppStore";

export function CreatePlaylistModal() {
  const modal = useAppStore((s) => s.createPlaylistModal);
  const authLoggedIn = useAppStore((s) => s.auth.loggedIn);
  const closeCreatePlaylistModal = useAppStore((s) => s.closeCreatePlaylistModal);
  const createPlaylist = useAppStore((s) => s.createPlaylist);
  const setLoginModalOpen = useAppStore((s) => s.setLoginModalOpen);

  const [name, setName] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!modal.open) {
      setName("");
      setSubmitting(false);
      return;
    }
    const timer = window.setTimeout(() => {
      inputRef.current?.focus();
    }, 30);

    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopImmediatePropagation();
        closeCreatePlaylistModal();
      }
    };
    window.addEventListener("keydown", handleKeyDown, true);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("keydown", handleKeyDown, true);
    };
  }, [modal.open, closeCreatePlaylistModal]);

  if (!modal.open) return null;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = name.trim();
    if (!trimmed || submitting) return;

    if (!authLoggedIn) {
      closeCreatePlaylistModal();
      setLoginModalOpen(true);
      return;
    }

    setSubmitting(true);
    const ok = await createPlaylist(trimmed, modal.initialTrack);
    setSubmitting(false);
    if (ok) {
      closeCreatePlaylistModal();
    }
  };

  return (
    <>
      <div
        className="login-modal-scrim"
        aria-hidden="true"
        onClick={closeCreatePlaylistModal}
      />
      <div
        className="create-playlist-modal"
        role="dialog"
        aria-modal="true"
        aria-label="新建歌单"
      >
        <div className="create-playlist-header">
          <div className="create-playlist-title">
            <ListPlus size={17} strokeWidth={1.9} />
            <span>新建自建歌单</span>
          </div>
          <button
            type="button"
            className="icon-btn"
            onClick={closeCreatePlaylistModal}
            aria-label="关闭"
          >
            <X size={16} strokeWidth={1.85} />
          </button>
        </div>

        {modal.initialTrack && (
          <div className="create-playlist-hint">
            创建成功后将自动添加《{modal.initialTrack.title}》
          </div>
        )}

        <form onSubmit={(e) => void handleSubmit(e)} className="create-playlist-form">
          <input
            ref={inputRef}
            type="text"
            className="create-playlist-input"
            value={name}
            maxLength={40}
            placeholder="输入歌单名称（例如：深夜纯音乐）"
            onChange={(e) => setName(e.target.value)}
          />

          <div className="create-playlist-actions">
            <button
              type="button"
              className="soft-capsule-btn"
              onClick={closeCreatePlaylistModal}
            >
              取消
            </button>
            <button
              type="submit"
              className="primary-capsule-btn"
              disabled={!name.trim() || submitting}
            >
              {submitting ? "正在创建…" : modal.initialTrack ? "新建并添加" : "创建歌单"}
            </button>
          </div>
        </form>
      </div>
    </>
  );
}

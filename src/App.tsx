import { AudioSettingsModal } from "./components/AudioSettingsModal";
import { CreatePlaylistModal } from "./components/CreatePlaylistModal";
import { DragDropOverlay } from "./components/DragDropOverlay";
import { LoginModal } from "./components/LoginModal";
import { MainContent } from "./components/MainContent";
import { NowPlayingOverlay } from "./components/NowPlayingOverlay";
import { PlayerBar } from "./components/PlayerBar";
import { QueueDrawer } from "./components/QueueDrawer";
import { Sidebar } from "./components/Sidebar";
import { TitleBar } from "./components/TitleBar";
import { ToastHost } from "./components/ToastHost";
import { TrackActionMenu } from "./components/TrackActionMenu";
import { useBackendSync } from "./hooks/useBackendSync";
import { useGlobalShortcuts } from "./hooks/useGlobalShortcuts";

export function App() {
  useBackendSync();
  useGlobalShortcuts();

  return (
    <div className="app-shell">
      <Sidebar />
      <div className="right-stage">
        <div className="main-island">
          <TitleBar />
          <MainContent />
        </div>
        <PlayerBar />
      </div>

      {/* 顶层全屏沉浸播放页、悬浮播放队列、音频设置、扫码登录、新建歌单、歌曲右键/二级菜单、Toast 与拖拽浮层 */}
      <NowPlayingOverlay />
      <QueueDrawer />
      <AudioSettingsModal />
      <LoginModal />
      <CreatePlaylistModal />
      <TrackActionMenu />
      <ToastHost />
      <DragDropOverlay />
    </div>
  );
}

export default App;

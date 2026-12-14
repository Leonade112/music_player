//! Windows 10/11 原生 System Media Transport Controls (SMTC) 驱动。
//!
//! 实现细节：
//! - 独立 Win32 消息线程创建不可见的顶层窗口（无 `WS_VISIBLE`，不出现在任务栏与 Alt+Tab），
//!   彻底与 Tauri WebView2 主窗口生命周期解耦；
//! - 通过 `ISystemMediaTransportControlsInterop::GetForWindow(hwnd)` 获取原生 WinRT SMTC 实例；
//! - 支持歌名/歌手/专辑、高清本地封面缩略图（`StorageFile::GetFileFromPathAsync` + `InMemoryRandomAccessStream` 双重容错）、
//!   播放状态、时间轴进度同步，以及物理媒体键与系统音量面板进度拖拽回调；
//! - 通过 `PostMessageW(hwnd, WM_APP_SYNC, ...)` 事件驱动唤醒，空闲时 0 轮询、0 CPU 占用。

use std::fs;
use std::path::Path;
use std::sync::{
    atomic::{AtomicIsize, Ordering},
    mpsc::{self, Receiver, Sender},
    Arc, Mutex,
};
use std::thread::{self, JoinHandle};

use tauri::{AppHandle, Manager};
use windows::core::{w, HSTRING};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
    SystemMediaTransportControls, SystemMediaTransportControlsButton,
    SystemMediaTransportControlsButtonPressedEventArgs,
    SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::StorageFile;
use windows::Storage::Streams::{
    DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::{
    ISystemMediaTransportControlsInterop, RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassExW, TranslateMessage, MSG, WINDOW_EX_STYLE, WM_APP, WM_CLOSE,
    WM_DESTROY, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};

use crate::core::state::{AppState, PlayerStatus};
use crate::media_controls::{clean_win32_path, SmtcTrackMeta};

const WM_APP_SYNC: u32 = WM_APP + 1;
const TICKS_PER_MS: i64 = 10_000;

enum SmtcCommand {
    UpdateTrack(SmtcTrackMeta),
    UpdateCover {
        track_id: String,
        cover_path: std::path::PathBuf,
    },
    UpdatePlayback {
        status: PlayerStatus,
        position_ms: u64,
        duration_ms: u64,
        can_prev: bool,
        can_next: bool,
    },
    UpdateTimeline {
        position_ms: u64,
        duration_ms: u64,
    },
    Shutdown,
}

#[derive(Clone)]
pub struct WindowsSmtcHandle {
    tx: Sender<SmtcCommand>,
    hwnd_raw: Arc<AtomicIsize>,
    last_track_id: Arc<Mutex<Option<String>>>,
    join_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl WindowsSmtcHandle {
    pub fn start(app: AppHandle) -> Self {
        let (tx, rx) = mpsc::channel::<SmtcCommand>();
        let hwnd_raw = Arc::new(AtomicIsize::new(0));
        let hwnd_for_thread = hwnd_raw.clone();

        let join = thread::Builder::new()
            .name("smtc-win32-pump".into())
            .spawn(move || {
                if let Err(err) = run_smtc_thread(app, rx, hwnd_for_thread) {
                    eprintln!("[smtc] Windows SMTC disabled (graceful fallback): {err}");
                }
            })
            .ok();

        Self {
            tx,
            hwnd_raw,
            last_track_id: Arc::new(Mutex::new(None)),
            join_handle: Arc::new(Mutex::new(join)),
        }
    }

    fn send_and_wake(&self, cmd: SmtcCommand) {
        if self.tx.send(cmd).is_err() {
            return;
        }
        let raw = self.hwnd_raw.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut core::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_SYNC, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn update_track(&self, meta: SmtcTrackMeta) {
        if let Ok(mut guard) = self.last_track_id.lock() {
            *guard = Some(meta.track_id.clone());
        }
        self.send_and_wake(SmtcCommand::UpdateTrack(meta));
    }

    pub fn update_cover(&self, track_id: String, cover_path: std::path::PathBuf) {
        self.send_and_wake(SmtcCommand::UpdateCover {
            track_id,
            cover_path,
        });
    }

    pub fn update_playback(
        &self,
        status: PlayerStatus,
        position_ms: u64,
        duration_ms: u64,
        can_prev: bool,
        can_next: bool,
    ) {
        self.send_and_wake(SmtcCommand::UpdatePlayback {
            status,
            position_ms,
            duration_ms,
            can_prev,
            can_next,
        });
    }

    pub fn update_timeline(&self, position_ms: u64, duration_ms: u64) {
        self.send_and_wake(SmtcCommand::UpdateTimeline {
            position_ms,
            duration_ms,
        });
    }

    pub fn shutdown(&self) {
        self.send_and_wake(SmtcCommand::Shutdown);
        if let Ok(mut guard) = self.join_handle.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

unsafe extern "system" fn smtc_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_smtc_thread(
    app: AppHandle,
    rx: Receiver<SmtcCommand>,
    hwnd_slot: Arc<AtomicIsize>,
) -> Result<(), String> {
    // 使用 MTA 初始化 WinRT，既支持 GetForWindow(hwnd)，也避免调用异步封面加载 .get() 时 STA 死锁
    let ro_inited = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
    struct RoGuard(bool);
    impl Drop for RoGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { RoUninitialize() };
            }
        }
    }
    let _ro_guard = RoGuard(ro_inited);

    let hmodule = unsafe {
        GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW failed: {e}"))?
    };
    let hinstance: HINSTANCE = hmodule.into();
    let class_name = w!("QqMusicLiteSmtcHiddenWindow");

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(smtc_wnd_proc),
        hInstance: hinstance,
        lpszClassName: class_name,
        ..Default::default()
    };

    // 若类已注册（极少见的重启场景），忽略重复注册返回值，继续创建窗口
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    // 创建无 WS_VISIBLE 的隐藏顶层窗口：不占任务栏/Alt+Tab，但完全满足 Windows SMTC 对顶层 HWND 的要求
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("QQ音乐 Lite"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("CreateWindowExW failed: {e}"))?
    };

    let interop: ISystemMediaTransportControlsInterop = windows::core::factory::<
        SystemMediaTransportControls,
        ISystemMediaTransportControlsInterop,
    >()
    .map_err(|e| format!("SMTC interop factory failed: {e}"))?;

    let smtc: SystemMediaTransportControls = unsafe {
        interop
            .GetForWindow(hwnd)
            .map_err(|e| format!("ISystemMediaTransportControlsInterop::GetForWindow failed: {e}"))?
    };

    let _ = smtc.SetIsEnabled(true);
    let _ = smtc.SetIsPlayEnabled(true);
    let _ = smtc.SetIsPauseEnabled(true);
    let _ = smtc.SetIsStopEnabled(true);
    let _ = smtc.SetIsNextEnabled(true);
    let _ = smtc.SetIsPreviousEnabled(true);
    let _ = smtc.SetPlaybackStatus(MediaPlaybackStatus::Stopped);

    // 绑定物理媒体键与系统音量面板按钮事件（独立于主 WebView 生命周期）
    let app_for_btn = app.clone();
    let button_token = smtc
        .ButtonPressed(&TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_sender, args| {
            let Some(args) = args.as_ref() else {
                return Ok(());
            };
            let Ok(button) = args.Button() else {
                return Ok(());
            };
            let app_handle = app_for_btn.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let state = app_handle.state::<AppState>();
                if state.is_quitting() {
                    return;
                }
                match button {
                    SystemMediaTransportControlsButton::Play => {
                        state.play_if_paused(&app_handle);
                    }
                    SystemMediaTransportControlsButton::Pause => {
                        state.pause_if_playing(&app_handle);
                    }
                    SystemMediaTransportControlsButton::Stop => {
                        state.stop_playback(&app_handle);
                    }
                    SystemMediaTransportControlsButton::Next => {
                        state.next_track(&app_handle, false);
                    }
                    SystemMediaTransportControlsButton::Previous => {
                        state.prev_track(&app_handle);
                    }
                    _ => {}
                }
            });
            Ok(())
        }))
        .ok();

    // 绑定系统媒体面板进度条拖拽 Seek 回调
    let app_for_seek = app;
    let seek_token = smtc
        .PlaybackPositionChangeRequested(&TypedEventHandler::<
            SystemMediaTransportControls,
            PlaybackPositionChangeRequestedEventArgs,
        >::new(move |_sender, args| {
            let Some(args) = args.as_ref() else {
                return Ok(());
            };
            let Ok(ts) = args.RequestedPlaybackPosition() else {
                return Ok(());
            };
            let target_ms = (ts.Duration.max(0) as u64) / (TICKS_PER_MS as u64);
            let app_handle = app_for_seek.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let state = app_handle.state::<AppState>();
                if !state.is_quitting() {
                    state.seek(target_ms, &app_handle);
                }
            });
            Ok(())
        }))
        .ok();

    hwnd_slot.store(hwnd.0 as isize, Ordering::Release);
    // 若启动前已有待处理命令，立即自投递一次唤醒消息
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP_SYNC, WPARAM(0), LPARAM(0));
    }

    let mut active_track_id: Option<String> = None;
    let mut msg = MSG::default();

    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }

        if msg.message == WM_APP_SYNC {
            let mut should_exit = false;
            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    SmtcCommand::UpdateTrack(meta) => {
                        active_track_id = Some(meta.track_id.clone());
                        apply_track_metadata(&smtc, &meta);
                    }
                    SmtcCommand::UpdateCover {
                        track_id,
                        cover_path,
                    } => {
                        if active_track_id.as_deref() == Some(track_id.as_str()) {
                            apply_cover_thumbnail(&smtc, &cover_path);
                        }
                    }
                    SmtcCommand::UpdatePlayback {
                        status,
                        position_ms,
                        duration_ms,
                        can_prev,
                        can_next,
                    } => {
                        apply_playback_state(
                            &smtc,
                            status,
                            position_ms,
                            duration_ms,
                            can_prev,
                            can_next,
                        );
                    }
                    SmtcCommand::UpdateTimeline {
                        position_ms,
                        duration_ms,
                    } => {
                        apply_timeline(&smtc, position_ms, duration_ms);
                    }
                    SmtcCommand::Shutdown => {
                        should_exit = true;
                        break;
                    }
                }
            }

            if should_exit {
                break;
            }
            continue;
        }

        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // 优雅退出清理：移除幽灵卡片与事件监听，并销毁常驻隐藏窗口
    hwnd_slot.store(0, Ordering::Release);
    if let Ok(updater) = smtc.DisplayUpdater() {
        let _ = updater.ClearAll();
        let _ = updater.Update();
    }
    let _ = smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed);
    let _ = smtc.SetIsEnabled(false);
    if let Some(tok) = button_token {
        let _ = smtc.RemoveButtonPressed(tok);
    }
    if let Some(tok) = seek_token {
        let _ = smtc.RemovePlaybackPositionChangeRequested(tok);
    }
    unsafe {
        let _ = DestroyWindow(hwnd);
    }

    Ok(())
}

fn apply_track_metadata(smtc: &SystemMediaTransportControls, meta: &SmtcTrackMeta) {
    let Ok(updater) = smtc.DisplayUpdater() else {
        return;
    };
    let _ = updater.ClearAll();
    let _ = updater.SetType(MediaPlaybackType::Music);

    if let Ok(music) = updater.MusicProperties() {
        let _ = music.SetTitle(&HSTRING::from(meta.title.as_str()));
        let _ = music.SetArtist(&HSTRING::from(meta.artist.as_str()));
        let _ = music.SetAlbumTitle(&HSTRING::from(meta.album.as_str()));
    }

    if let Some(ref cover_path) = meta.cover_path {
        if let Some(thumb) = load_thumbnail_reference(cover_path) {
            let _ = updater.SetThumbnail(&thumb);
        }
    }

    let _ = updater.Update();
    apply_timeline(smtc, 0, meta.duration_ms);
}

fn apply_cover_thumbnail(smtc: &SystemMediaTransportControls, cover_path: &Path) {
    let Some(thumb) = load_thumbnail_reference(cover_path) else {
        return;
    };
    let Ok(updater) = smtc.DisplayUpdater() else {
        return;
    };
    let _ = updater.SetThumbnail(&thumb);
    let _ = updater.Update();
}

fn apply_playback_state(
    smtc: &SystemMediaTransportControls,
    status: PlayerStatus,
    position_ms: u64,
    duration_ms: u64,
    can_prev: bool,
    can_next: bool,
) {
    let win_status = match status {
        PlayerStatus::Playing => MediaPlaybackStatus::Playing,
        PlayerStatus::Paused => MediaPlaybackStatus::Paused,
        PlayerStatus::Stopped => MediaPlaybackStatus::Stopped,
    };
    let _ = smtc.SetPlaybackStatus(win_status);
    let _ = smtc.SetIsPreviousEnabled(can_prev);
    let _ = smtc.SetIsNextEnabled(can_next);
    apply_timeline(smtc, position_ms, duration_ms);
}

fn apply_timeline(smtc: &SystemMediaTransportControls, position_ms: u64, duration_ms: u64) {
    let Ok(timeline) = SystemMediaTransportControlsTimelineProperties::new() else {
        return;
    };
    let end_ms = duration_ms.max(position_ms);
    let _ = timeline.SetStartTime(ms_to_timespan(0));
    let _ = timeline.SetMinSeekTime(ms_to_timespan(0));
    let _ = timeline.SetEndTime(ms_to_timespan(end_ms));
    let _ = timeline.SetMaxSeekTime(ms_to_timespan(end_ms));
    let _ = timeline.SetPosition(ms_to_timespan(position_ms.min(end_ms)));
    let _ = smtc.UpdateTimelineProperties(&timeline);
}

fn ms_to_timespan(ms: u64) -> TimeSpan {
    let ticks = (ms as i64).saturating_mul(TICKS_PER_MS);
    TimeSpan { Duration: ticks }
}

/// 优先从本地磁盘文件创建 WinRT 封面缩略图，失败时优雅回退至内存流（彻底规避中文路径或 URI 限制）
fn load_thumbnail_reference(path: &Path) -> Option<RandomAccessStreamReference> {
    let clean = clean_win32_path(path);
    if let Ok(op) = StorageFile::GetFileFromPathAsync(&HSTRING::from(clean.as_str())) {
        if let Ok(file) = op.join() {
            if let Ok(stream_ref) = RandomAccessStreamReference::CreateFromFile(&file) {
                return Some(stream_ref);
            }
        }
    }

    // 回退方案：读取字节写入 InMemoryRandomAccessStream，不依赖路径权限
    let bytes = fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let stream = InMemoryRandomAccessStream::new().ok()?;
    let writer = DataWriter::CreateDataWriter(&stream).ok()?;
    writer.WriteBytes(&bytes).ok()?;
    let _ = writer.StoreAsync().ok()?.join().ok()?;
    let _ = writer.FlushAsync().ok()?.join().ok()?;
    let _ = writer.DetachStream();
    stream.Seek(0).ok()?;
    RandomAccessStreamReference::CreateFromStream(&stream).ok()
}

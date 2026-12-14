use tauri::{
    image::Image,
    menu::{
        CheckMenuItem, CheckMenuItemBuilder, MenuBuilder, MenuItem, MenuItemBuilder,
        PredefinedMenuItem, SubmenuBuilder,
    },
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    App, AppHandle, Manager, Wry,
};

use crate::core::state::{AppSnapshot, AppState, PlayMode, PlayerStatus};
use crate::platform::window;

pub const TRAY_ID: &str = "main-tray";

const MENU_ID_NOW_PLAYING: &str = "tray_now_playing";
const MENU_ID_SHOW: &str = "tray_show_main";
const MENU_ID_TOGGLE_PLAY: &str = "tray_toggle_play";
const MENU_ID_PREV: &str = "tray_prev_track";
const MENU_ID_NEXT: &str = "tray_next_track";
const MENU_ID_MODE_SEQUENTIAL: &str = "tray_mode_sequential";
const MENU_ID_MODE_REPEAT_ALL: &str = "tray_mode_repeat_all";
const MENU_ID_MODE_REPEAT_ONE: &str = "tray_mode_repeat_one";
const MENU_ID_MODE_SHUFFLE: &str = "tray_mode_shuffle";
const MENU_ID_QUIT: &str = "tray_quit_app";

struct TrayMenuHandles {
    now_playing: MenuItem<Wry>,
    toggle_play: MenuItem<Wry>,
    mode_sequential: CheckMenuItem<Wry>,
    mode_repeat_all: CheckMenuItem<Wry>,
    mode_repeat_one: CheckMenuItem<Wry>,
    mode_shuffle: CheckMenuItem<Wry>,
}

pub fn setup_tray(app: &App) -> tauri::Result<()> {
    let snapshot = app.state::<AppState>().snapshot();

    let now_playing = MenuItemBuilder::with_id(MENU_ID_NOW_PLAYING, format_now_playing(&snapshot))
        .enabled(false)
        .build(app)?;
    let show_item = MenuItemBuilder::with_id(MENU_ID_SHOW, "显示主窗口").build(app)?;
    let sep_top = PredefinedMenuItem::separator(app)?;
    let toggle_play =
        MenuItemBuilder::with_id(MENU_ID_TOGGLE_PLAY, format_toggle_label(&snapshot)).build(app)?;
    let prev_item = MenuItemBuilder::with_id(MENU_ID_PREV, "上一首").build(app)?;
    let next_item = MenuItemBuilder::with_id(MENU_ID_NEXT, "下一首").build(app)?;

    let mode_sequential = CheckMenuItemBuilder::with_id(MENU_ID_MODE_SEQUENTIAL, "顺序播放")
        .checked(snapshot.play_mode == PlayMode::Sequential)
        .build(app)?;
    let mode_repeat_all = CheckMenuItemBuilder::with_id(MENU_ID_MODE_REPEAT_ALL, "列表循环")
        .checked(snapshot.play_mode == PlayMode::RepeatAll)
        .build(app)?;
    let mode_repeat_one = CheckMenuItemBuilder::with_id(MENU_ID_MODE_REPEAT_ONE, "单曲循环")
        .checked(snapshot.play_mode == PlayMode::RepeatOne)
        .build(app)?;
    let mode_shuffle = CheckMenuItemBuilder::with_id(MENU_ID_MODE_SHUFFLE, "随机播放")
        .checked(snapshot.play_mode == PlayMode::Shuffle)
        .build(app)?;

    let play_mode_submenu = SubmenuBuilder::new(app, "播放模式")
        .items(&[
            &mode_sequential,
            &mode_repeat_all,
            &mode_repeat_one,
            &mode_shuffle,
        ])
        .build()?;

    let sep_bottom = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItemBuilder::with_id(MENU_ID_QUIT, "退出 QQ音乐 Lite").build(app)?;

    let menu = MenuBuilder::new(app)
        .items(&[
            &now_playing,
            &show_item,
            &sep_top,
            &toggle_play,
            &prev_item,
            &next_item,
            &play_mode_submenu,
            &sep_bottom,
            &quit_item,
        ])
        .build()?;

    app.manage(TrayMenuHandles {
        now_playing,
        toggle_play,
        mode_sequential,
        mode_repeat_all,
        mode_repeat_one,
        mode_shuffle,
    });

    let icon = app
        .default_window_icon()
        .cloned()
        .or_else(|| Image::from_bytes(include_bytes!("../../icons/32x32.png")).ok());

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(format_tooltip(&snapshot))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app_handle, event| match event.id().as_ref() {
            MENU_ID_SHOW => {
                // 独立线程重建/唤醒窗口，避免 Windows WebView2 COM 死锁
                window::spawn_ensure_main_window(app_handle.clone());
            }
            MENU_ID_TOGGLE_PLAY => {
                let state = app_handle.state::<AppState>();
                state.toggle_play(app_handle);
            }
            MENU_ID_PREV => {
                let state = app_handle.state::<AppState>();
                state.prev_track(app_handle);
            }
            MENU_ID_NEXT => {
                let state = app_handle.state::<AppState>();
                state.next_track(app_handle, false);
            }
            MENU_ID_MODE_SEQUENTIAL => {
                let state = app_handle.state::<AppState>();
                state.set_play_mode(PlayMode::Sequential, app_handle);
            }
            MENU_ID_MODE_REPEAT_ALL => {
                let state = app_handle.state::<AppState>();
                state.set_play_mode(PlayMode::RepeatAll, app_handle);
            }
            MENU_ID_MODE_REPEAT_ONE => {
                let state = app_handle.state::<AppState>();
                state.set_play_mode(PlayMode::RepeatOne, app_handle);
            }
            MENU_ID_MODE_SHUFFLE => {
                let state = app_handle.state::<AppState>();
                state.set_play_mode(PlayMode::Shuffle, app_handle);
            }
            MENU_ID_QUIT => {
                crate::perform_graceful_shutdown(app_handle);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                window::spawn_ensure_main_window(tray.app_handle().clone());
            }
        });

    if let Some(tray_icon) = icon {
        builder = builder.icon(tray_icon);
    }

    builder.build(app)?;
    Ok(())
}

/// 当 Rust 状态变化时同步更新托盘右键菜单文案、播放模式勾选态与悬浮提示
pub fn sync_tray_state(app: &AppHandle, snapshot: &AppSnapshot) {
    if let Some(handles) = app.try_state::<TrayMenuHandles>() {
        let _ = handles.now_playing.set_text(format_now_playing(snapshot));
        let _ = handles.toggle_play.set_text(format_toggle_label(snapshot));
        let _ = handles
            .mode_sequential
            .set_checked(snapshot.play_mode == PlayMode::Sequential);
        let _ = handles
            .mode_repeat_all
            .set_checked(snapshot.play_mode == PlayMode::RepeatAll);
        let _ = handles
            .mode_repeat_one
            .set_checked(snapshot.play_mode == PlayMode::RepeatOne);
        let _ = handles
            .mode_shuffle
            .set_checked(snapshot.play_mode == PlayMode::Shuffle);
    }

    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(format_tooltip(snapshot)));
    }
}

fn format_toggle_label(snapshot: &AppSnapshot) -> &'static str {
    match snapshot.status {
        PlayerStatus::Playing => "暂停播放",
        PlayerStatus::Paused | PlayerStatus::Stopped => "继续播放",
    }
}

fn format_now_playing(snapshot: &AppSnapshot) -> String {
    if let Some(track) = snapshot
        .current_index
        .and_then(|idx| snapshot.queue.get(idx))
    {
        format!("{} - {}", track.title, track.artist)
    } else {
        "QQ音乐 Lite · 未播放".to_string()
    }
}

fn format_tooltip(snapshot: &AppSnapshot) -> String {
    if let Some(track) = snapshot
        .current_index
        .and_then(|idx| snapshot.queue.get(idx))
    {
        match snapshot.status {
            PlayerStatus::Playing => {
                format!("QQ音乐 Lite · 正在播放: {} - {}", track.title, track.artist)
            }
            PlayerStatus::Paused => {
                format!("QQ音乐 Lite · 已暂停: {} - {}", track.title, track.artist)
            }
            PlayerStatus::Stopped => "QQ音乐 Lite".to_string(),
        }
    } else {
        "QQ音乐 Lite".to_string()
    }
}

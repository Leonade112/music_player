use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use crate::api::auth::QrAuthManager;
use crate::core::state::{AppState, WindowGeometry};
use crate::platform::win_memory;

pub const MAIN_WINDOW_LABEL: &str = "main";
const DEFAULT_WIDTH: f64 = 1080.0;
const DEFAULT_HEIGHT: f64 = 720.0;
const MIN_WIDTH: f64 = 880.0;
const MIN_HEIGHT: f64 = 600.0;

struct WindowCreationGuard {
    state: AppState,
}

impl Drop for WindowCreationGuard {
    fn drop(&mut self) {
        self.state.end_window_creation();
    }
}

/// 在独立线程中唤醒或重建主窗口。
///
/// Windows WebView2 防死锁关键说明：
/// 在托盘回调、单实例回调等同步事件上下文中直接调用 `WebviewWindowBuilder::build()`
/// 极易触发 WebView2 COM 死锁，因此必须通过独立线程执行重建流程。
pub fn spawn_ensure_main_window(app: AppHandle) {
    std::thread::Builder::new()
        .name("ensure-main-window".into())
        .spawn(move || {
            if let Err(err) = ensure_main_window(&app) {
                eprintln!("[window] failed to ensure main window: {err}");
            }
        })
        .ok();
}

/// 确保主窗口存在并处于可见聚焦状态：
/// - 若窗口存活（包括最小化低内存态）：恢复 WebView2 正常模式、取消最小化并聚焦；
/// - 若窗口已被销毁释放内存：按上次记录的窗口位置与尺寸动态重建 WebView 窗口。
pub fn ensure_main_window(app: &AppHandle) -> tauri::Result<()> {
    let state = app.state::<AppState>().inner().clone();

    if let Some(existing) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        restore_existing_window(&existing, &state);
        return Ok(());
    }

    if !state.try_begin_window_creation() {
        return Ok(());
    }
    let _guard = WindowCreationGuard {
        state: state.clone(),
    };

    // 双重检查，避免并发唤醒重复构建
    if let Some(existing) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        restore_existing_window(&existing, &state);
        return Ok(());
    }

    state.reset_minimized_low_mem();

    let saved_geo = state.window_geometry();
    let mut builder =
        WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
            .title("QQ音乐 Lite")
            .decorations(false)
            .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
            .resizable(true)
            .visible(true);

    if let Some(geo) = saved_geo {
        let width = (geo.width as f64).max(MIN_WIDTH);
        let height = (geo.height as f64).max(MIN_HEIGHT);
        builder = builder.inner_size(width, height);
        if is_sane_position(geo.x, geo.y) {
            builder = builder.position(geo.x as f64, geo.y as f64);
        } else {
            builder = builder.center();
        }
    } else {
        builder = builder.inner_size(DEFAULT_WIDTH, DEFAULT_HEIGHT).center();
    }

    let window = builder.build()?;

    if saved_geo.is_some_and(|geo| geo.maximized) {
        let _ = window.maximize();
        state.set_is_maximized(true, app);
    } else {
        state.set_is_maximized(false, app);
    }

    attach_window_event_handlers(&window, app.clone());
    let _ = window.set_focus();
    Ok(())
}

/// 捕获当前窗口几何信息并显式销毁 WebView 窗口（释放 WebView2 渲染与 GPU 进程内存）
pub fn destroy_main_window_to_tray(app: &AppHandle) {
    if let Some(qr_mgr) = app.try_state::<QrAuthManager>() {
        qr_mgr.cancel_active(None);
    }

    let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        return;
    };

    let state = app.state::<AppState>().inner().clone();
    capture_window_geometry(&window, &state);
    state.reset_minimized_low_mem();

    // 在独立线程中调用 destroy，避免在 WM_CLOSE / 命令回调栈内同步重入销毁
    std::thread::Builder::new()
        .name("destroy-main-window".into())
        .spawn(move || {
            if let Err(err) = window.destroy() {
                eprintln!("[window] failed to destroy main window: {err}");
            }
        })
        .ok();
}

fn restore_existing_window(window: &WebviewWindow, state: &AppState) {
    let was_low_mem = state.set_minimized_low_mem(false);
    if was_low_mem {
        win_memory::exit_low_memory_mode(window);
    }
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}

fn attach_window_event_handlers(window: &WebviewWindow, app_handle: AppHandle) {
    let win_clone = window.clone();
    window.on_window_event(move |event| {
        let state = app_handle.state::<AppState>().inner().clone();

        match event {
            WindowEvent::CloseRequested { api, .. } => {
                // 拦截默认退出，取消扫码轮询并销毁 WebView 释放内存，进程继续常驻托盘
                api.prevent_close();
                if let Some(qr_mgr) = app_handle.try_state::<QrAuthManager>() {
                    qr_mgr.cancel_active(None);
                }
                if !state.is_quitting() {
                    capture_window_geometry(&win_clone, &state);
                    state.reset_minimized_low_mem();
                    let win_to_destroy = win_clone.clone();
                    std::thread::Builder::new()
                        .name("destroy-on-close".into())
                        .spawn(move || {
                            if let Err(err) = win_to_destroy.destroy() {
                                eprintln!("[window] destroy on close failed: {err}");
                            }
                        })
                        .ok();
                }
            }
            WindowEvent::Resized(_) | WindowEvent::Focused(_) => {
                let minimized = win_clone.is_minimized().unwrap_or(false);
                if minimized {
                    let was_low_mem = state.set_minimized_low_mem(true);
                    if !was_low_mem {
                        win_memory::enter_low_memory_mode(&win_clone);
                    }
                } else {
                    let was_low_mem = state.set_minimized_low_mem(false);
                    if was_low_mem {
                        win_memory::exit_low_memory_mode(&win_clone);
                    }
                    if let Ok(maximized) = win_clone.is_maximized() {
                        state.set_is_maximized(maximized, &app_handle);
                    }
                }
            }
            _ => {}
        }
    });
}

fn capture_window_geometry(window: &WebviewWindow, state: &AppState) {
    if window.is_minimized().unwrap_or(false) {
        return;
    }

    let maximized = window.is_maximized().unwrap_or(false);
    let scale = window.scale_factor().unwrap_or(1.0);

    if maximized {
        // 最大化状态关闭时保留先前的常规尺寸，仅更新 maximized 标记
        if let Some(mut prev) = state.window_geometry() {
            prev.maximized = true;
            state.save_window_geometry(prev);
            return;
        }
    }

    if let (Ok(inner_size), Ok(outer_pos)) = (window.inner_size(), window.outer_position()) {
        let logical_size = inner_size.to_logical::<f64>(scale);
        let logical_pos = outer_pos.to_logical::<f64>(scale);
        let width = logical_size.width.round().max(MIN_WIDTH) as u32;
        let height = logical_size.height.round().max(MIN_HEIGHT) as u32;
        let x = logical_pos.x.round() as i32;
        let y = logical_pos.y.round() as i32;

        if is_sane_position(x, y) {
            state.save_window_geometry(WindowGeometry {
                x,
                y,
                width,
                height,
                maximized,
            });
        }
    }
}

fn is_sane_position(x: i32, y: i32) -> bool {
    // 过滤 Windows 最小化时的 -32000 哨兵坐标与异常越界值
    (-8_000..=16_000).contains(&x) && (-8_000..=16_000).contains(&y)
}

//! Windows WebView2 低内存优化模块。
//!
//! 当主窗口最小化（尚未销毁）时，通过底层 `ICoreWebView2Controller` 隐藏视图并尝试设置
//! `ICoreWebView2_19::SetMemoryUsageTargetLevel(LOW)`；窗口恢复时切回 `NORMAL` 并重新显示。
//! 若系统 WebView2 运行时版本过低不支持 `ICoreWebView2_19`，将记录日志并优雅降级，不会 panic。

use tauri::WebviewWindow;

pub fn enter_low_memory_mode(window: &WebviewWindow) {
    imp::enter_low_memory_mode(window);
}

pub fn exit_low_memory_mode(window: &WebviewWindow) {
    imp::exit_low_memory_mode(window);
}

#[cfg(target_os = "windows")]
mod imp {
    use tauri::WebviewWindow;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    };
    use windows_core::Interface;

    pub fn enter_low_memory_mode(window: &WebviewWindow) {
        let result = window.with_webview(|webview| unsafe {
            let controller = webview.controller();

            if let Err(err) = controller.SetIsVisible(false) {
                eprintln!("[win_memory] SetIsVisible(false) failed: {err}");
            }

            match controller.CoreWebView2() {
                Ok(core) => match core.cast::<ICoreWebView2_19>() {
                    Ok(core19) => {
                        if let Err(err) = core19.SetMemoryUsageTargetLevel(
                            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
                        ) {
                            eprintln!(
                                "[win_memory] SetMemoryUsageTargetLevel(LOW) failed: {err}"
                            );
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[win_memory] ICoreWebView2_19 unavailable (runtime too old), degraded gracefully: {err}"
                        );
                    }
                },
                Err(err) => {
                    eprintln!("[win_memory] failed to acquire CoreWebView2: {err}");
                }
            }
        });

        if let Err(err) = result {
            eprintln!("[win_memory] with_webview (enter_low_memory_mode) failed: {err}");
        }
    }

    pub fn exit_low_memory_mode(window: &WebviewWindow) {
        let result = window.with_webview(|webview| unsafe {
            let controller = webview.controller();

            match controller.CoreWebView2() {
                Ok(core) => match core.cast::<ICoreWebView2_19>() {
                    Ok(core19) => {
                        if let Err(err) = core19.SetMemoryUsageTargetLevel(
                            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
                        ) {
                            eprintln!(
                                "[win_memory] SetMemoryUsageTargetLevel(NORMAL) failed: {err}"
                            );
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[win_memory] ICoreWebView2_19 unavailable (runtime too old), degraded gracefully: {err}"
                        );
                    }
                },
                Err(err) => {
                    eprintln!("[win_memory] failed to acquire CoreWebView2: {err}");
                }
            }

            if let Err(err) = controller.SetIsVisible(true) {
                eprintln!("[win_memory] SetIsVisible(true) failed: {err}");
            }
        });

        if let Err(err) = result {
            eprintln!("[win_memory] with_webview (exit_low_memory_mode) failed: {err}");
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use tauri::WebviewWindow;

    pub fn enter_low_memory_mode(_window: &WebviewWindow) {}

    pub fn exit_low_memory_mode(_window: &WebviewWindow) {}
}

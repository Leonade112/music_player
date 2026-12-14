//! 操作系统级全局媒体快捷键（纯 Rust Win32 `RegisterHotKey` 托管）。
//!
//! 关键实现规范：
//! - 默认组合键对齐 QQ 音乐习惯：`Ctrl + Alt + F5`（播放/暂停）、`Ctrl + Alt + →`（下一首）、
//!   `Ctrl + Alt + ←`（上一首），默认修饰键为 `MOD_CONTROL | MOD_ALT | MOD_NOREPEAT`；
//! - 所有 `RegisterHotKey`、`UnregisterHotKey` 与 `GetMessageW` 均运行在**同一条专用常驻 Win32 消息循环线程**
//!   （`global-hotkey-pump`，使用 `HWND_MESSAGE` 纯消息窗口），绝不在 `tokio` 线程注册，
//!   主窗口关闭销毁至系统托盘后依然 100% 稳定触发；
//! - 3 组热键逐条独立注册并输出清晰日志（`[hotkey] register ... -> Ok / Err(code=...)`、`[hotkey] fired ...`），
//!   某条被其他软件（如官方 QQ 音乐）占用时标记为 `Occupied` 不影响其余热键，并支持设置面板一键“重新注册”与自定义改键。

use serde::{Deserialize, Serialize};
use tauri::AppHandle;

pub const DEFAULT_TOGGLE_PLAY_ACCEL: &str = "Ctrl+Alt+F5";
pub const DEFAULT_NEXT_TRACK_ACCEL: &str = "Ctrl+Alt+ArrowRight";
pub const DEFAULT_PREV_TRACK_ACCEL: &str = "Ctrl+Alt+ArrowLeft";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum GlobalHotkeyStatus {
    Active,
    Occupied,
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GlobalHotkeyItemState {
    pub id: String,
    pub label: String,
    /// 规范按键串（如 `Ctrl+Alt+F5`、`Ctrl+Alt+ArrowRight`，供持久化与编辑对比）
    pub accelerator: String,
    /// 面向 UI 展示的格式化按键文本（如 `Ctrl + Alt + F5`、`Ctrl + Alt + →`）
    pub shortcut: String,
    pub status: GlobalHotkeyStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GlobalHotkeyBindings {
    pub toggle_play: String,
    pub next_track: String,
    pub prev_track: String,
    /// 标记是否已完成从旧默认 `Ctrl+Shift` 向 `Ctrl+Alt` 的平滑迁移
    #[serde(default)]
    pub ctrl_alt_migrated: bool,
}

impl Default for GlobalHotkeyBindings {
    fn default() -> Self {
        Self {
            toggle_play: DEFAULT_TOGGLE_PLAY_ACCEL.to_string(),
            next_track: DEFAULT_NEXT_TRACK_ACCEL.to_string(),
            prev_track: DEFAULT_PREV_TRACK_ACCEL.to_string(),
            ctrl_alt_migrated: true,
        }
    }
}

impl GlobalHotkeyBindings {
    /// 将旧版本 SQLite 中保存的默认 `Ctrl+Shift` 快捷键记录平滑迁移为 `Ctrl+Alt`（仅执行一次，不覆盖用户主动改键）
    pub fn migrate_legacy_defaults_if_needed(&mut self) -> bool {
        if self.ctrl_alt_migrated {
            return false;
        }
        if is_legacy_default(&self.toggle_play, "ctrl+shift+f5") {
            self.toggle_play = DEFAULT_TOGGLE_PLAY_ACCEL.to_string();
        }
        if is_legacy_default(&self.next_track, "ctrl+shift+arrowright")
            || is_legacy_default(&self.next_track, "ctrl+shift+→")
        {
            self.next_track = DEFAULT_NEXT_TRACK_ACCEL.to_string();
        }
        if is_legacy_default(&self.prev_track, "ctrl+shift+arrowleft")
            || is_legacy_default(&self.prev_track, "ctrl+shift+←")
        {
            self.prev_track = DEFAULT_PREV_TRACK_ACCEL.to_string();
        }
        self.ctrl_alt_migrated = true;
        true
    }

    pub fn get_by_action_id(&self, action_id: &str) -> Option<&str> {
        match action_id {
            "togglePlay" => Some(&self.toggle_play),
            "nextTrack" => Some(&self.next_track),
            "prevTrack" => Some(&self.prev_track),
            _ => None,
        }
    }

    pub fn update_action_binding(
        &self,
        action_id: &str,
        raw_accelerator: &str,
    ) -> Result<Self, String> {
        let parsed = parse_shortcut_combo(raw_accelerator)?;
        let mut next = self.clone();
        next.ctrl_alt_migrated = true;

        match action_id {
            "togglePlay" => next.toggle_play = parsed.canonical.clone(),
            "nextTrack" => next.next_track = parsed.canonical.clone(),
            "prevTrack" => next.prev_track = parsed.canonical.clone(),
            _ => return Err(format!("未知的快捷键动作: {action_id}")),
        }

        // 防止 3 个动作绑定到完全相同的组合键
        let all = [
            ("togglePlay", &next.toggle_play),
            ("nextTrack", &next.next_track),
            ("prevTrack", &next.prev_track),
        ];
        for (other_id, other_val) in all {
            if other_id != action_id && other_val.eq_ignore_ascii_case(&parsed.canonical) {
                return Err(format!("快捷键 {} 已被其他播控动作占用", parsed.display));
            }
        }

        Ok(next)
    }
}

fn is_legacy_default(raw: &str, expected_compact_lower: &str) -> bool {
    let compact: String = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    compact == expected_compact_lower
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GlobalHotkeysState {
    pub enabled: bool,
    pub bindings: GlobalHotkeyBindings,
    pub items: Vec<GlobalHotkeyItemState>,
}

impl Default for GlobalHotkeysState {
    fn default() -> Self {
        build_state(
            true,
            GlobalHotkeyBindings::default(),
            [GlobalHotkeyStatus::Disabled; 3],
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShortcut {
    /// Win32 `MOD_*` 修饰键位掩码（不含 `MOD_NOREPEAT`）
    pub mod_bits: u32,
    /// Win32 虚拟键码（`VK_*`）
    pub vk: u32,
    /// 规范字符串（如 `Ctrl+Alt+ArrowRight`）
    pub canonical: String,
    /// UI 展示文本（如 `Ctrl + Alt + →`）
    pub display: String,
}

const MOD_BIT_ALT: u32 = 0x0001;
const MOD_BIT_CONTROL: u32 = 0x0002;
const MOD_BIT_SHIFT: u32 = 0x0004;
const MOD_BIT_WIN: u32 = 0x0008;

/// 纯 Rust 快捷键组合解析与校验（至少包含 1 个修饰键 + 1 个有效主键）
pub fn parse_shortcut_combo(raw: &str) -> Result<ParsedShortcut, String> {
    let mut has_ctrl = false;
    let mut has_alt = false;
    let mut has_shift = false;
    let mut has_win = false;
    let mut key_info: Option<(u32, &'static str, &'static str)> = None;

    for token in raw.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "commandorcontrol" => has_ctrl = true,
            "alt" | "option" => has_alt = true,
            "shift" => has_shift = true,
            "win" | "meta" | "super" => has_win = true,
            other => {
                if key_info.is_some() {
                    return Err("组合键只能包含一个主键".to_string());
                }
                key_info = Some(parse_primary_key(other)?);
            }
        }
    }

    let (vk, key_canonical, key_display) =
        key_info.ok_or_else(|| "请按下包含主按键的完整组合键".to_string())?;

    let mut mod_bits = 0u32;
    let mut canonical_parts: Vec<&str> = Vec::new();
    let mut display_parts: Vec<&str> = Vec::new();

    if has_ctrl {
        mod_bits |= MOD_BIT_CONTROL;
        canonical_parts.push("Ctrl");
        display_parts.push("Ctrl");
    }
    if has_alt {
        mod_bits |= MOD_BIT_ALT;
        canonical_parts.push("Alt");
        display_parts.push("Alt");
    }
    if has_shift {
        mod_bits |= MOD_BIT_SHIFT;
        canonical_parts.push("Shift");
        display_parts.push("Shift");
    }
    if has_win {
        mod_bits |= MOD_BIT_WIN;
        canonical_parts.push("Win");
        display_parts.push("Win");
    }

    if mod_bits == 0 {
        return Err("全局快捷键至少需要包含 Ctrl / Alt / Shift 之一，避免干扰日常打字".to_string());
    }

    canonical_parts.push(key_canonical);
    display_parts.push(key_display);

    Ok(ParsedShortcut {
        mod_bits,
        vk,
        canonical: canonical_parts.join("+"),
        display: display_parts.join(" + "),
    })
}

fn parse_primary_key(lower: &str) -> Result<(u32, &'static str, &'static str), String> {
    let parsed = match lower {
        "f1" => (0x70, "F1", "F1"),
        "f2" => (0x71, "F2", "F2"),
        "f3" => (0x72, "F3", "F3"),
        "f4" => (0x73, "F4", "F4"),
        "f5" => (0x74, "F5", "F5"),
        "f6" => (0x75, "F6", "F6"),
        "f7" => (0x76, "F7", "F7"),
        "f8" => (0x77, "F8", "F8"),
        "f9" => (0x78, "F9", "F9"),
        "f10" => (0x79, "F10", "F10"),
        "f11" => (0x7A, "F11", "F11"),
        "f12" => (0x7B, "F12", "F12"),
        "arrowleft" | "left" | "←" => (0x25, "ArrowLeft", "←"),
        "arrowup" | "up" | "↑" => (0x26, "ArrowUp", "↑"),
        "arrowright" | "right" | "→" => (0x27, "ArrowRight", "→"),
        "arrowdown" | "down" | "↓" => (0x28, "ArrowDown", "↓"),
        "space" => (0x20, "Space", "Space"),
        "home" => (0x24, "Home", "Home"),
        "end" => (0x23, "End", "End"),
        "pageup" => (0x21, "PageUp", "PageUp"),
        "pagedown" => (0x22, "PageDown", "PageDown"),
        "a" | "keya" => (0x41, "A", "A"),
        "b" | "keyb" => (0x42, "B", "B"),
        "c" | "keyc" => (0x43, "C", "C"),
        "d" | "keyd" => (0x44, "D", "D"),
        "e" | "keye" => (0x45, "E", "E"),
        "f" | "keyf" => (0x46, "F", "F"),
        "g" | "keyg" => (0x47, "G", "G"),
        "h" | "keyh" => (0x48, "H", "H"),
        "i" | "keyi" => (0x49, "I", "I"),
        "j" | "keyj" => (0x4A, "J", "J"),
        "k" | "keyk" => (0x4B, "K", "K"),
        "l" | "keyl" => (0x4C, "L", "L"),
        "m" | "keym" => (0x4D, "M", "M"),
        "n" | "keyn" => (0x4E, "N", "N"),
        "o" | "keyo" => (0x4F, "O", "O"),
        "p" | "keyp" => (0x50, "P", "P"),
        "q" | "keyq" => (0x51, "Q", "Q"),
        "r" | "keyr" => (0x52, "R", "R"),
        "s" | "keys" => (0x53, "S", "S"),
        "t" | "keyt" => (0x54, "T", "T"),
        "u" | "keyu" => (0x55, "U", "U"),
        "v" | "keyv" => (0x56, "V", "V"),
        "w" | "keyw" => (0x57, "W", "W"),
        "x" | "keyx" => (0x58, "X", "X"),
        "y" | "keyy" => (0x59, "Y", "Y"),
        "z" | "keyz" => (0x5A, "Z", "Z"),
        "0" | "digit0" => (0x30, "0", "0"),
        "1" | "digit1" => (0x31, "1", "1"),
        "2" | "digit2" => (0x32, "2", "2"),
        "3" | "digit3" => (0x33, "3", "3"),
        "4" | "digit4" => (0x34, "4", "4"),
        "5" | "digit5" => (0x35, "5", "5"),
        "6" | "digit6" => (0x36, "6", "6"),
        "7" | "digit7" => (0x37, "7", "7"),
        "8" | "digit8" => (0x38, "8", "8"),
        "9" | "digit9" => (0x39, "9", "9"),
        "minus" | "-" => (0xBD, "Minus", "-"),
        "equal" | "=" => (0xBB, "Equal", "="),
        "bracketleft" | "[" => (0xDB, "BracketLeft", "["),
        "bracketright" | "]" => (0xDD, "BracketRight", "]"),
        "comma" | "," => (0xBC, "Comma", ","),
        "period" | "." => (0xBE, "Period", "."),
        "slash" | "/" => (0xBF, "Slash", "/"),
        _ => return Err(format!("暂不支持该按键: {lower}")),
    };
    Ok(parsed)
}

fn format_display_shortcut(accel: &str) -> String {
    parse_shortcut_combo(accel)
        .map(|p| p.display)
        .unwrap_or_else(|_| accel.to_string())
}

pub(crate) fn build_state(
    enabled: bool,
    bindings: GlobalHotkeyBindings,
    statuses: [GlobalHotkeyStatus; 3],
) -> GlobalHotkeysState {
    let items = vec![
        GlobalHotkeyItemState {
            id: "togglePlay".to_string(),
            label: "播放 / 暂停".to_string(),
            accelerator: bindings.toggle_play.clone(),
            shortcut: format_display_shortcut(&bindings.toggle_play),
            status: statuses[0],
        },
        GlobalHotkeyItemState {
            id: "nextTrack".to_string(),
            label: "下一首".to_string(),
            accelerator: bindings.next_track.clone(),
            shortcut: format_display_shortcut(&bindings.next_track),
            status: statuses[1],
        },
        GlobalHotkeyItemState {
            id: "prevTrack".to_string(),
            label: "上一首".to_string(),
            accelerator: bindings.prev_track.clone(),
            shortcut: format_display_shortcut(&bindings.prev_track),
            status: statuses[2],
        },
    ];
    GlobalHotkeysState {
        enabled,
        bindings,
        items,
    }
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::sync::{
        atomic::{AtomicIsize, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
        Arc, Mutex,
    };
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use tauri::{AppHandle, Manager};
    use windows::core::w;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
        MOD_SHIFT, MOD_WIN,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        PostMessageW, PostQuitMessage, RegisterClassExW, TranslateMessage, HWND_MESSAGE, MSG,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_HOTKEY, WNDCLASSEXW,
    };

    use super::{
        build_state, parse_shortcut_combo, GlobalHotkeyBindings, GlobalHotkeyStatus,
        GlobalHotkeysState, MOD_BIT_ALT, MOD_BIT_CONTROL, MOD_BIT_SHIFT, MOD_BIT_WIN,
    };
    use crate::core::state::AppState;

    const WM_APP_HOTKEY_CMD: u32 = WM_APP + 2;

    const HOTKEY_ID_TOGGLE_PLAY: i32 = 1;
    const HOTKEY_ID_NEXT_TRACK: i32 = 2;
    const HOTKEY_ID_PREV_TRACK: i32 = 3;

    const HOTKEY_IDS: [i32; 3] = [
        HOTKEY_ID_TOGGLE_PLAY,
        HOTKEY_ID_NEXT_TRACK,
        HOTKEY_ID_PREV_TRACK,
    ];

    enum HotkeyCommand {
        Apply {
            enabled: bool,
            bindings: GlobalHotkeyBindings,
            reply_tx: SyncSender<GlobalHotkeysState>,
        },
        Shutdown,
    }

    #[derive(Clone)]
    pub struct PlatformHotkeyManager {
        tx: Sender<HotkeyCommand>,
        hwnd_raw: Arc<AtomicIsize>,
        state: Arc<Mutex<GlobalHotkeysState>>,
        join_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    }

    impl PlatformHotkeyManager {
        pub fn start(
            app: AppHandle,
            initial_enabled: bool,
            initial_bindings: GlobalHotkeyBindings,
        ) -> Self {
            let (tx, rx) = mpsc::channel::<HotkeyCommand>();
            let (ready_tx, ready_rx) = mpsc::sync_channel::<GlobalHotkeysState>(1);
            let hwnd_raw = Arc::new(AtomicIsize::new(0));
            let hwnd_for_thread = hwnd_raw.clone();
            let bindings_for_thread = initial_bindings.clone();

            let join = thread::Builder::new()
                .name("global-hotkey-pump".into())
                .spawn(move || {
                    if let Err(err) = run_hotkey_thread(
                        app,
                        initial_enabled,
                        bindings_for_thread,
                        rx,
                        ready_tx,
                        hwnd_for_thread,
                    ) {
                        eprintln!("[hotkey] global hotkey thread exited with error: {err}");
                    }
                })
                .ok();

            let initial_state = ready_rx
                .recv_timeout(Duration::from_millis(1500))
                .unwrap_or_else(|_| {
                    build_state(
                        initial_enabled,
                        initial_bindings,
                        [GlobalHotkeyStatus::Disabled; 3],
                    )
                });

            Self {
                tx,
                hwnd_raw,
                state: Arc::new(Mutex::new(initial_state)),
                join_handle: Arc::new(Mutex::new(join)),
            }
        }

        pub fn current_state(&self) -> GlobalHotkeysState {
            self.state.lock().map(|g| g.clone()).unwrap_or_default()
        }

        pub fn apply(&self, enabled: bool, bindings: GlobalHotkeyBindings) -> GlobalHotkeysState {
            let (reply_tx, reply_rx) = mpsc::sync_channel::<GlobalHotkeysState>(1);
            if self.send_and_wake(HotkeyCommand::Apply {
                enabled,
                bindings: bindings.clone(),
                reply_tx,
            }) {
                if let Ok(updated) = reply_rx.recv_timeout(Duration::from_millis(1500)) {
                    if let Ok(mut guard) = self.state.lock() {
                        *guard = updated.clone();
                    }
                    return updated;
                }
            }

            let fallback = build_state(enabled, bindings, [GlobalHotkeyStatus::Disabled; 3]);
            if let Ok(mut guard) = self.state.lock() {
                *guard = fallback.clone();
            }
            fallback
        }

        pub fn shutdown(&self) {
            let _ = self.send_and_wake(HotkeyCommand::Shutdown);
            if let Ok(mut guard) = self.join_handle.lock() {
                if let Some(handle) = guard.take() {
                    let _ = handle.join();
                }
            }
        }

        fn send_and_wake(&self, cmd: HotkeyCommand) -> bool {
            if self.tx.send(cmd).is_err() {
                return false;
            }
            let raw = self.hwnd_raw.load(Ordering::Acquire);
            if raw != 0 {
                let hwnd = HWND(raw as *mut core::ffi::c_void);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_HOTKEY_CMD, WPARAM(0), LPARAM(0));
                }
            }
            true
        }
    }

    unsafe extern "system" fn hotkey_wnd_proc(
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

    fn to_win32_modifiers(mod_bits: u32) -> HOT_KEY_MODIFIERS {
        let mut mods = MOD_NOREPEAT;
        if mod_bits & MOD_BIT_CONTROL != 0 {
            mods |= MOD_CONTROL;
        }
        if mod_bits & MOD_BIT_ALT != 0 {
            mods |= MOD_ALT;
        }
        if mod_bits & MOD_BIT_SHIFT != 0 {
            mods |= MOD_SHIFT;
        }
        if mod_bits & MOD_BIT_WIN != 0 {
            mods |= MOD_WIN;
        }
        mods
    }

    fn apply_registrations(
        hwnd: HWND,
        enabled: bool,
        bindings: &GlobalHotkeyBindings,
        registered_flags: &mut [bool; 3],
        active_labels: &mut [String; 3],
    ) -> GlobalHotkeysState {
        // 先在当前专用 Win32 消息线程上彻底注销全部已有热键，再按最新绑定逐条重新注册
        unregister_all(hwnd, registered_flags);

        if !enabled {
            eprintln!("[hotkey] global hotkeys disabled (all unregistered)");
            return build_state(false, bindings.clone(), [GlobalHotkeyStatus::Disabled; 3]);
        }

        let accels = [
            bindings.toggle_play.as_str(),
            bindings.next_track.as_str(),
            bindings.prev_track.as_str(),
        ];
        let mut statuses = [GlobalHotkeyStatus::Disabled; 3];

        for idx in 0..3 {
            let accel = accels[idx];
            let Ok(parsed) = parse_shortcut_combo(accel) else {
                registered_flags[idx] = false;
                statuses[idx] = GlobalHotkeyStatus::Disabled;
                eprintln!("[hotkey] register {accel} -> Err(invalid shortcut format)");
                continue;
            };

            active_labels[idx] = parsed.canonical.clone();
            let modifiers = to_win32_modifiers(parsed.mod_bits);
            let res = unsafe { RegisterHotKey(Some(hwnd), HOTKEY_IDS[idx], modifiers, parsed.vk) };
            match res {
                Ok(()) => {
                    registered_flags[idx] = true;
                    statuses[idx] = GlobalHotkeyStatus::Active;
                    eprintln!("[hotkey] register {} -> Ok", parsed.canonical);
                }
                Err(err) => {
                    registered_flags[idx] = false;
                    statuses[idx] = GlobalHotkeyStatus::Occupied;
                    eprintln!(
                        "[hotkey] register {} -> Err(code=0x{:08X}, {err})",
                        parsed.canonical,
                        err.code().0 as u32
                    );
                }
            }
        }

        build_state(true, bindings.clone(), statuses)
    }

    fn unregister_all(hwnd: HWND, registered_flags: &mut [bool; 3]) {
        for idx in 0..3 {
            if registered_flags[idx] {
                unsafe {
                    let _ = UnregisterHotKey(Some(hwnd), HOTKEY_IDS[idx]);
                }
                registered_flags[idx] = false;
            }
        }
    }

    fn run_hotkey_thread(
        app: AppHandle,
        initial_enabled: bool,
        initial_bindings: GlobalHotkeyBindings,
        rx: Receiver<HotkeyCommand>,
        ready_tx: SyncSender<GlobalHotkeysState>,
        hwnd_slot: Arc<AtomicIsize>,
    ) -> Result<(), String> {
        let hmodule = unsafe {
            GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW failed: {e}"))?
        };
        let hinstance: HINSTANCE = hmodule.into();
        let class_name = w!("QqMusicLiteGlobalHotkeyWindow");

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(hotkey_wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }

        // 在当前专用线程上创建纯消息隐藏窗口（HWND_MESSAGE），0 视觉占用、完全独立于 WebView 生命周期
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("QQMusicLiteHotkeys"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance),
                None,
            )
            .map_err(|e| format!("CreateWindowExW(HWND_MESSAGE) failed: {e}"))?
        };

        let mut registered_flags = [false; 3];
        let mut active_labels = [
            initial_bindings.toggle_play.clone(),
            initial_bindings.next_track.clone(),
            initial_bindings.prev_track.clone(),
        ];

        let initial_state = apply_registrations(
            hwnd,
            initial_enabled,
            &initial_bindings,
            &mut registered_flags,
            &mut active_labels,
        );
        hwnd_slot.store(hwnd.0 as isize, Ordering::Release);
        let _ = ready_tx.try_send(initial_state);

        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_HOTKEY_CMD, WPARAM(0), LPARAM(0));
        }

        let mut msg = MSG::default();
        loop {
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if ret.0 <= 0 {
                break;
            }

            if msg.message == WM_HOTKEY {
                let hotkey_id = msg.wParam.0 as i32;
                let (action_name, shortcut_name) = match hotkey_id {
                    HOTKEY_ID_TOGGLE_PLAY => ("togglePlay", active_labels[0].clone()),
                    HOTKEY_ID_NEXT_TRACK => ("nextTrack", active_labels[1].clone()),
                    HOTKEY_ID_PREV_TRACK => ("prevTrack", active_labels[2].clone()),
                    _ => continue,
                };
                eprintln!("[hotkey] fired {shortcut_name} ({action_name})");

                let app_handle = app.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let state = app_handle.state::<AppState>();
                    if state.is_quitting() {
                        return;
                    }
                    match hotkey_id {
                        HOTKEY_ID_TOGGLE_PLAY => {
                            state.toggle_play(&app_handle);
                        }
                        HOTKEY_ID_NEXT_TRACK => {
                            state.next_track(&app_handle, false);
                        }
                        HOTKEY_ID_PREV_TRACK => {
                            state.prev_track(&app_handle);
                        }
                        _ => {}
                    }
                });
                continue;
            }

            if msg.message == WM_APP_HOTKEY_CMD {
                let mut should_exit = false;
                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        HotkeyCommand::Apply {
                            enabled,
                            bindings,
                            reply_tx,
                        } => {
                            let updated = apply_registrations(
                                hwnd,
                                enabled,
                                &bindings,
                                &mut registered_flags,
                                &mut active_labels,
                            );
                            let _ = reply_tx.try_send(updated);
                        }
                        HotkeyCommand::Shutdown => {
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

        hwnd_slot.store(0, Ordering::Release);
        unregister_all(hwnd, &mut registered_flags);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }

        Ok(())
    }
}

#[cfg(not(target_os = "windows"))]
mod non_win_impl {
    use std::sync::{Arc, Mutex};
    use tauri::AppHandle;

    use super::{build_state, GlobalHotkeyBindings, GlobalHotkeyStatus, GlobalHotkeysState};

    #[derive(Clone)]
    pub struct PlatformHotkeyManager {
        state: Arc<Mutex<GlobalHotkeysState>>,
    }

    impl PlatformHotkeyManager {
        pub fn start(
            _app: AppHandle,
            initial_enabled: bool,
            initial_bindings: GlobalHotkeyBindings,
        ) -> Self {
            Self {
                state: Arc::new(Mutex::new(build_state(
                    initial_enabled,
                    initial_bindings,
                    [GlobalHotkeyStatus::Disabled; 3],
                ))),
            }
        }

        pub fn current_state(&self) -> GlobalHotkeysState {
            self.state.lock().map(|g| g.clone()).unwrap_or_default()
        }

        pub fn apply(&self, enabled: bool, bindings: GlobalHotkeyBindings) -> GlobalHotkeysState {
            let next = build_state(enabled, bindings, [GlobalHotkeyStatus::Disabled; 3]);
            if let Ok(mut g) = self.state.lock() {
                *g = next.clone();
            }
            next
        }

        pub fn shutdown(&self) {}
    }
}

#[derive(Clone)]
pub struct GlobalHotkeyManager {
    #[cfg(target_os = "windows")]
    inner: win_impl::PlatformHotkeyManager,
    #[cfg(not(target_os = "windows"))]
    inner: non_win_impl::PlatformHotkeyManager,
}

impl GlobalHotkeyManager {
    pub fn start(
        app: AppHandle,
        initial_enabled: bool,
        initial_bindings: GlobalHotkeyBindings,
    ) -> Self {
        #[cfg(target_os = "windows")]
        let inner = win_impl::PlatformHotkeyManager::start(app, initial_enabled, initial_bindings);
        #[cfg(not(target_os = "windows"))]
        let inner =
            non_win_impl::PlatformHotkeyManager::start(app, initial_enabled, initial_bindings);
        Self { inner }
    }

    pub fn current_state(&self) -> GlobalHotkeysState {
        self.inner.current_state()
    }

    pub fn set_enabled(&self, enabled: bool) -> GlobalHotkeysState {
        let bindings = self.current_state().bindings;
        self.inner.apply(enabled, bindings)
    }

    pub fn reregister(&self) -> GlobalHotkeysState {
        let current = self.current_state();
        self.inner.apply(current.enabled, current.bindings)
    }

    pub fn update_binding(
        &self,
        action_id: &str,
        raw_accelerator: &str,
    ) -> Result<GlobalHotkeysState, String> {
        let current = self.current_state();
        let next_bindings = current
            .bindings
            .update_action_binding(action_id, raw_accelerator)?;
        Ok(self.inner.apply(current.enabled, next_bindings))
    }

    pub fn reset_defaults(&self) -> GlobalHotkeysState {
        let enabled = self.current_state().enabled;
        self.inner.apply(enabled, GlobalHotkeyBindings::default())
    }

    pub fn shutdown(&self) {
        self.inner.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_hotkeys_use_ctrl_alt_qqmusic_conventions() {
        let state = build_state(
            true,
            GlobalHotkeyBindings::default(),
            [
                GlobalHotkeyStatus::Active,
                GlobalHotkeyStatus::Occupied,
                GlobalHotkeyStatus::Active,
            ],
        );
        assert!(state.enabled);
        assert_eq!(state.items.len(), 3);
        assert_eq!(state.items[0].accelerator, "Ctrl+Alt+F5");
        assert_eq!(state.items[0].shortcut, "Ctrl + Alt + F5");
        assert_eq!(state.items[0].status, GlobalHotkeyStatus::Active);
        assert_eq!(state.items[1].accelerator, "Ctrl+Alt+ArrowRight");
        assert_eq!(state.items[1].shortcut, "Ctrl + Alt + →");
        assert_eq!(state.items[1].status, GlobalHotkeyStatus::Occupied);
        assert_eq!(state.items[2].accelerator, "Ctrl+Alt+ArrowLeft");
        assert_eq!(state.items[2].shortcut, "Ctrl + Alt + ←");
        assert_eq!(state.items[2].status, GlobalHotkeyStatus::Active);
    }

    #[test]
    fn migrates_legacy_ctrl_shift_defaults_smoothly_without_overwriting_custom() {
        let mut legacy = GlobalHotkeyBindings {
            toggle_play: "Ctrl+Shift+F5".into(),
            next_track: "Ctrl+Shift+ArrowRight".into(),
            prev_track: "Ctrl+Shift+ArrowLeft".into(),
            ctrl_alt_migrated: false,
        };
        assert!(legacy.migrate_legacy_defaults_if_needed());
        assert_eq!(legacy.toggle_play, "Ctrl+Alt+F5");
        assert_eq!(legacy.next_track, "Ctrl+Alt+ArrowRight");
        assert_eq!(legacy.prev_track, "Ctrl+Alt+ArrowLeft");
        assert!(legacy.ctrl_alt_migrated);
        // 再次调用为幂等 no-op
        assert!(!legacy.migrate_legacy_defaults_if_needed());

        // 用户主动自定义改键后不再被覆盖
        let mut user_custom = GlobalHotkeyBindings {
            toggle_play: "Ctrl+Shift+F5".into(),
            next_track: "Alt+F8".into(),
            prev_track: "Ctrl+Alt+ArrowLeft".into(),
            ctrl_alt_migrated: true,
        };
        assert!(!user_custom.migrate_legacy_defaults_if_needed());
        assert_eq!(user_custom.toggle_play, "Ctrl+Shift+F5");
    }

    #[test]
    fn parses_valid_shortcuts_and_rejects_unmodified_or_duplicate_combos() {
        let f5 = parse_shortcut_combo("Ctrl+Alt+F5").expect("ctrl+alt+f5");
        assert_eq!(f5.mod_bits, MOD_BIT_CONTROL | MOD_BIT_ALT);
        assert_eq!(f5.vk, 0x74);
        assert_eq!(f5.display, "Ctrl + Alt + F5");

        let right = parse_shortcut_combo("ctrl + alt + arrowright").expect("ctrl+alt+right");
        assert_eq!(right.mod_bits, MOD_BIT_CONTROL | MOD_BIT_ALT);
        assert_eq!(right.vk, 0x27);
        assert_eq!(right.canonical, "Ctrl+Alt+ArrowRight");
        assert_eq!(right.display, "Ctrl + Alt + →");

        assert!(parse_shortcut_combo("F5").is_err());
        assert!(parse_shortcut_combo("Ctrl+Alt").is_err());

        let defaults = GlobalHotkeyBindings::default();
        assert!(defaults
            .update_action_binding("nextTrack", "Ctrl+Alt+F5")
            .is_err());
        let updated = defaults
            .update_action_binding("togglePlay", "Ctrl+Alt+P")
            .expect("custom rebind");
        assert_eq!(updated.toggle_play, "Ctrl+Alt+P");
    }
}

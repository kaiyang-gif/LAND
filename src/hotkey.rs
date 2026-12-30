use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, WM_HOTKEY,
};

use crate::state::{HotkeyAction, SharedState};

const HK_TOGGLE_RECORD: i32 = 1;
const HK_TOGGLE_PAUSE: i32 = 2;
const HK_TOGGLE_MIC: i32 = 3;
const HK_SAVE_REPLAY: i32 = 4;
const HK_CLIPBOARD: i32 = 5;
const HK_TOGGLE_ISLAND: i32 = 6;
const HK_PASSTHROUGH: i32 = 7;

pub fn run_hotkey_worker(
    shared: Arc<Mutex<SharedState>>,
    tx: Sender<HotkeyAction>,
    hotkey_tid: Arc<AtomicU32>,
    ctx: egui::Context,
) {
    let mut dummy = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut dummy, None, 0, 0, PM_NOREMOVE);
    }
    let tid = unsafe { GetCurrentThreadId() };
    hotkey_tid.store(tid, Ordering::Relaxed);

    let mods = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
    let bindings: &[(i32, u32, &str)] = &[
        (HK_TOGGLE_RECORD, b'R' as u32, "R"),
        (HK_TOGGLE_PAUSE, b'P' as u32, "P"),
        (HK_TOGGLE_MIC, b'M' as u32, "M"),
        (HK_SAVE_REPLAY, b'S' as u32, "S"),
        (HK_CLIPBOARD, b'V' as u32, "V"),
        (HK_TOGGLE_ISLAND, b'I' as u32, "I"),
        (HK_PASSTHROUGH, b'T' as u32, "T"),
    ];

    let mut registered = Vec::new();
    let mut conflicts = Vec::new();
    for &(id, vk, key_name) in bindings {
        if unsafe { RegisterHotKey(None, id, mods, vk) }.is_ok() {
            registered.push(id);
        } else {
            conflicts.push(format!("Ctrl+Shift+{key_name}"));
        }
    }

    let status = if conflicts.is_empty() {
        "全局热键已全部就绪 (Ctrl+Shift+R/P/M/S/V/I/T)".to_string()
    } else {
        format!("已注册 {} 项，冲突: {}", registered.len(), conflicts.join(", "))
    };
    if let Ok(mut s) = shared.lock() {
        s.hotkey_status = status;
    }
    ctx.request_repaint();

    if registered.is_empty() {
        hotkey_tid.store(0, Ordering::Relaxed);
        return;
    }

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        if msg.message == WM_HOTKEY {
            let action = match msg.wParam.0 as i32 {
                HK_TOGGLE_RECORD => Some(HotkeyAction::ToggleRecord),
                HK_TOGGLE_PAUSE => Some(HotkeyAction::TogglePauseRecord),
                HK_TOGGLE_MIC => Some(HotkeyAction::ToggleMicMute),
                HK_SAVE_REPLAY => Some(HotkeyAction::SaveReplay),
                HK_CLIPBOARD => Some(HotkeyAction::OpenClipboardPanel),
                HK_TOGGLE_ISLAND => Some(HotkeyAction::ToggleIslandVisibility),
                HK_PASSTHROUGH => Some(HotkeyAction::ToggleMousePassthrough),
                _ => None,
            };
            if let Some(a) = action {
                let _ = tx.send(a);
                ctx.request_repaint();
            }
        }
    }

    for id in registered {
        unsafe {
            let _ = UnregisterHotKey(None, id);
        }
    }
    hotkey_tid.store(0, Ordering::Relaxed);
}

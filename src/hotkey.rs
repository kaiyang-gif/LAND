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

use crate::recorder::build_output_path;
use crate::state::{RecorderCmd, SharedState};

const HOTKEY_TOGGLE_RECORD: i32 = 1;
const HOTKEY_TOGGLE_PAUSE: i32 = 2;

pub fn run_hotkey_worker(
    shared: Arc<Mutex<SharedState>>,
    recorder_tx: Sender<RecorderCmd>,
    hotkey_tid: Arc<AtomicU32>,
    ctx: egui::Context,
) {
    // 强制创建线程消息队列，确保 RegisterHotKey 与 WM_QUIT 投递稳定
    let mut dummy = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut dummy, None, 0, 0, PM_NOREMOVE);
    }

    let tid = unsafe { GetCurrentThreadId() };
    hotkey_tid.store(tid, Ordering::Relaxed);

    let mods = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
    let ok_toggle = unsafe { RegisterHotKey(None, HOTKEY_TOGGLE_RECORD, mods, b'R' as u32) }.is_ok();
    let ok_pause = unsafe { RegisterHotKey(None, HOTKEY_TOGGLE_PAUSE, mods, b'P' as u32) }.is_ok();

    let status = match (ok_toggle, ok_pause) {
        (true, true) => "全局热键: Ctrl+Shift+R 启停 · Ctrl+Shift+P 暂停".to_string(),
        (true, false) => "Ctrl+Shift+R 已就绪（Ctrl+Shift+P 已被其他程序占用）".to_string(),
        (false, true) => "Ctrl+Shift+P 已就绪（Ctrl+Shift+R 已被其他程序占用）".to_string(),
        (false, false) => "全局热键注册失败：组合键已被其他程序占用".to_string(),
    };

    if let Ok(mut s) = shared.lock() {
        s.hotkey_status = status;
    }
    ctx.request_repaint();

    if !ok_toggle && !ok_pause {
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
            match msg.wParam.0 as i32 {
                HOTKEY_TOGGLE_RECORD => {
                    let _ = recorder_tx.send(RecorderCmd::Toggle {
                        output_path: build_output_path(),
                    });
                    ctx.request_repaint();
                }
                HOTKEY_TOGGLE_PAUSE => {
                    let _ = recorder_tx.send(RecorderCmd::TogglePause);
                    ctx.request_repaint();
                }
                _ => {}
            }
        }
    }

    if ok_toggle {
        unsafe {
            let _ = UnregisterHotKey(None, HOTKEY_TOGGLE_RECORD);
        }
    }
    if ok_pause {
        unsafe {
            let _ = UnregisterHotKey(None, HOTKEY_TOGGLE_PAUSE);
        }
    }
    hotkey_tid.store(0, Ordering::Relaxed);
}

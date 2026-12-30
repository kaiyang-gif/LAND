use std::collections::HashSet;
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM,
    LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_CONTROL, VK_V,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
    SHQueryUserNotificationState, Shell_NotifyIconW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    EnumWindows, GWL_EXSTYLE, GWL_STYLE, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, HWND_MESSAGE,
    HWND_TOPMOST, IDI_APPLICATION, IsIconic, IsWindowVisible, LoadIconW, MF_SEPARATOR, MF_STRING,
    MSG, RegisterClassW, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WNDCLASSW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_DESTROY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

use crate::config::SnapAnchor;
use crate::state::TrayAction;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WM_TRAY: u32 = WM_APP + 101;

const TRAY_SHOW: usize = 1001;
const TRAY_CLIPBOARD: usize = 1002;
const TRAY_PASSTHROUGH: usize = 1003;
const TRAY_RECORD: usize = 1004;
const TRAY_REPLAY: usize = 1005;
const TRAY_OPEN_DATA: usize = 1006;
const TRAY_QUIT: usize = 1007;

static TRAY_TX: OnceLock<Mutex<Option<Sender<TrayAction>>>> = OnceLock::new();

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn wide_slice_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// 6.8 单实例互斥锁
pub struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub fn acquire_single_instance(name: &str) -> Option<SingleInstanceGuard> {
    let wname = to_wide(name);
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(wname.as_ptr())) }.ok()?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return None;
    }
    Some(SingleInstanceGuard(handle))
}

#[derive(Debug, Clone)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub work_left: i32,
    pub work_top: i32,
    pub work_right: i32,
    pub work_bottom: i32,
    pub dpi: u32,
}

impl MonitorRect {
    pub fn scale(&self) -> f32 {
        (self.dpi as f32 / 96.0).max(0.5)
    }

    /// 计算 9 个吸附点（逻辑坐标，对应 egui OuterPosition）
    pub fn snap_position(
        &self,
        anchor: SnapAnchor,
        win_w_logical: f32,
        win_h_logical: f32,
        docked_to_edge: bool,
    ) -> [f32; 2] {
        let s = self.scale();
        let margin = if docked_to_edge { 0.0 } else { 12.0 };
        let wl = self.work_left as f32 / s;
        let wt = self.work_top as f32 / s;
        let wr = self.work_right as f32 / s;
        let wb = self.work_bottom as f32 / s;

        let cx = wl + (wr - wl - win_w_logical) * 0.5;
        let cy = wt + (wb - wt - win_h_logical) * 0.5;

        let x = match anchor {
            SnapAnchor::TopLeft | SnapAnchor::MiddleLeft | SnapAnchor::BottomLeft => wl + margin,
            SnapAnchor::TopCenter | SnapAnchor::Center | SnapAnchor::BottomCenter => cx,
            SnapAnchor::TopRight | SnapAnchor::MiddleRight | SnapAnchor::BottomRight => {
                wr - win_w_logical - margin
            }
        };
        let y = match anchor {
            SnapAnchor::TopLeft | SnapAnchor::TopCenter | SnapAnchor::TopRight => {
                if docked_to_edge {
                    self.top as f32 / s
                } else {
                    wt + margin
                }
            }
            SnapAnchor::MiddleLeft | SnapAnchor::Center | SnapAnchor::MiddleRight => cy,
            SnapAnchor::BottomLeft | SnapAnchor::BottomCenter | SnapAnchor::BottomRight => {
                wb - win_h_logical - margin
            }
        };
        [x, y]
    }
}

unsafe extern "system" fn enum_monitor_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _lprect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = unsafe { &mut *(lparam.0 as *mut Vec<MonitorRect>) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        list.push(MonitorRect {
            left: info.rcMonitor.left,
            top: info.rcMonitor.top,
            right: info.rcMonitor.right,
            bottom: info.rcMonitor.bottom,
            work_left: info.rcWork.left,
            work_top: info.rcWork.top,
            work_right: info.rcWork.right,
            work_bottom: info.rcWork.bottom,
            dpi: dpi_x.max(96),
        });
    }
    BOOL(1)
}

pub fn list_monitors() -> Vec<MonitorRect> {
    let mut list: Vec<MonitorRect> = Vec::new();
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_cb),
            LPARAM(&mut list as *mut Vec<MonitorRect> as isize),
        )
    };
    list
}

/// 根据标题定位本进程的主窗口句柄
struct FindWindowCtx {
    target_pid: u32,
    title_needle: Vec<u16>,
    found: isize,
}

unsafe extern "system" fn enum_own_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut FindWindowCtx) };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid != ctx.target_pid {
        return BOOL(1);
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len > 0 {
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        let needle = wide_slice_to_string(&ctx.title_needle);
        if title.contains(&needle) {
            ctx.found = hwnd.0 as isize;
            return BOOL(0);
        }
    }
    BOOL(1)
}

pub fn find_self_hwnd(title_contains: &str) -> Option<isize> {
    let mut ctx = FindWindowCtx {
        target_pid: std::process::id(),
        title_needle: to_wide(title_contains),
        found: 0,
    };
    let _ = unsafe {
        EnumWindows(
            Some(enum_own_window_cb),
            LPARAM(&mut ctx as *mut FindWindowCtx as isize),
        )
    };
    if ctx.found != 0 {
        Some(ctx.found)
    } else {
        None
    }
}

/// 6.6 / 6.7：置顶但不抢焦点（WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST）+ 可选鼠标穿透
pub fn apply_overlay_window_styles(hwnd_raw: isize, mouse_passthrough: bool) {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    let mut ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    ex |= WS_EX_NOACTIVATE.0 as isize | WS_EX_TOOLWINDOW.0 as isize | WS_EX_TOPMOST.0 as isize;
    if mouse_passthrough {
        ex |= WS_EX_LAYERED.0 as isize | WS_EX_TRANSPARENT.0 as isize;
    } else {
        ex &= !(WS_EX_TRANSPARENT.0 as isize);
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

pub fn get_foreground_hwnd_raw() -> isize {
    unsafe { GetForegroundWindow() }.0 as isize
}

pub fn get_process_exe_by_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 520];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(handle);
    }
    if !ok || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    let exe = full.rsplit(['\\', '/']).next().unwrap_or(&full);
    Some(exe.to_lowercase())
}

pub fn get_foreground_process_exe() -> Option<String> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    get_process_exe_by_pid(pid)
}

#[derive(Debug, Clone)]
pub struct ForegroundInfo {
    pub pid: u32,
    pub exe_name: String,
    pub is_borderless: bool,
    pub covers_monitor: bool,
    pub is_iconic: bool,
    pub is_self: bool,
}

pub fn inspect_foreground_window() -> Option<ForegroundInfo> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let is_self = pid == std::process::id();
    let is_iconic = unsafe { IsIconic(hwnd) }.as_bool();
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    let is_borderless = (style & WS_CAPTION.0 as isize) == 0;

    let mut rect = RECT::default();
    let mut covers_monitor = false;
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
            let m = info.rcMonitor;
            covers_monitor = rect.left <= m.left + 2
                && rect.top <= m.top + 2
                && rect.right >= m.right - 2
                && rect.bottom >= m.bottom - 2;
        }
    }

    let exe_name = get_process_exe_by_pid(pid).unwrap_or_default();
    Some(ForegroundInfo {
        pid,
        exe_name,
        is_borderless,
        covers_monitor,
        is_iconic,
        is_self,
    })
}

pub fn is_system_fullscreen_notification_state() -> Option<&'static str> {
    let state = unsafe { SHQueryUserNotificationState() }.ok()?;
    if state == QUNS_RUNNING_D3D_FULL_SCREEN {
        Some("独占全屏 (D3D)")
    } else if state == QUNS_PRESENTATION_MODE {
        Some("演示模式")
    } else if state == QUNS_BUSY {
        Some("全屏/忙碌状态")
    } else {
        None
    }
}

pub fn list_running_process_names() -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return out;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let name = wide_slice_to_string(&entry.szExeFile).to_lowercase();
            if !name.is_empty() {
                out.insert(name);
            }
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    out
}

pub fn open_shell_target(target: &str) {
    let open = to_wide("open");
    let tgt = to_wide(target);
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(open.as_ptr()),
            PCWSTR(tgt.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

/// 通过 reg.exe 读写深浅主题与开机自启，规避不同 windows-rs 小版本的 Reg* 参数变更
pub fn system_uses_dark_theme() -> bool {
    let out = Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    if let Ok(o) = out {
        let s = String::from_utf8_lossy(&o.stdout);
        // 0x0 = 深色；0x1 = 浅色
        return !s.contains("0x1");
    }
    true
}

pub fn set_autostart_registry(enable: bool) -> Result<(), String> {
    if enable {
        let exe = std::env::current_exe().map_err(|e| format!("获取程序路径失败: {e}"))?;
        let val = format!("\"{}\"", exe.display());
        let st = Command::new("reg")
            .args([
                "add",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "WinIsland",
                "/t",
                "REG_SZ",
                "/d",
                &val,
                "/f",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| format!("执行 reg add 失败: {e}"))?;
        if st.success() {
            Ok(())
        } else {
            Err("写入开机自启注册表失败".to_string())
        }
    } else {
        let _ = Command::new("reg")
            .args([
                "delete",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "WinIsland",
                "/f",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        Ok(())
    }
}

/// 5.3：向目标窗口发送 Ctrl+V 实现数字键直接粘贴
pub fn send_ctrl_v_to_window(target_hwnd_raw: isize) {
    if target_hwnd_raw != 0 {
        unsafe {
            let _ = SetForegroundWindow(HWND(target_hwnd_raw as *mut c_void));
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
    let make_key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        make_key(VK_CONTROL, false),
        make_key(VK_V, false),
        make_key(VK_V, true),
        make_key(VK_CONTROL, true),
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = lparam.0 as u32;
            if ev == WM_LBUTTONDBLCLK {
                send_tray_action(TrayAction::ToggleShow);
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn send_tray_action(action: TrayAction) {
    if let Some(m) = TRAY_TX.get()
        && let Ok(g) = m.lock()
        && let Some(tx) = g.as_ref()
    {
        let _ = tx.send(action);
    }
}

fn show_tray_menu(hwnd: HWND) {
    let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let items: &[(usize, &str)] = &[
        (TRAY_SHOW, "显示 / 隐藏灵动岛"),
        (TRAY_CLIPBOARD, "暂停 / 恢复剪贴板记录"),
        (TRAY_PASSTHROUGH, "切换鼠标穿透"),
        (0, "---"),
        (TRAY_RECORD, "开始 / 停止录屏"),
        (TRAY_REPLAY, "即时回放存盘"),
        (0, "---"),
        (TRAY_OPEN_DATA, "打开数据与配置目录"),
        (TRAY_QUIT, "退出 WinIsland"),
    ];
    for (id, label) in items {
        if *id == 0 {
            let _ = unsafe { AppendMenuW(hmenu, MF_SEPARATOR, 0, None) };
        } else {
            let w = to_wide(label);
            let _ = unsafe { AppendMenuW(hmenu, MF_STRING, *id, PCWSTR(w.as_ptr())) };
        }
    }
    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
    let cmd = unsafe {
        TrackPopupMenu(
            hmenu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        )
    };
    unsafe {
        let _ = DestroyMenu(hmenu);
    }
    let action = match cmd.0 as usize {
        TRAY_SHOW => Some(TrayAction::ToggleShow),
        TRAY_CLIPBOARD => Some(TrayAction::ToggleClipboard),
        TRAY_PASSTHROUGH => Some(TrayAction::TogglePassthrough),
        TRAY_RECORD => Some(TrayAction::ToggleRecord),
        TRAY_REPLAY => Some(TrayAction::SaveReplay),
        TRAY_OPEN_DATA => Some(TrayAction::OpenDataDir),
        TRAY_QUIT => Some(TrayAction::Quit),
        _ => None,
    };
    if let Some(a) = action {
        send_tray_action(a);
    }
}

/// 6.8 系统托盘图标独立线程
pub fn run_tray_worker(tx: Sender<TrayAction>) {
    let _ = TRAY_TX.set(Mutex::new(Some(tx)));

    let class_name = to_wide("WinIslandTrayWndClass");
    let hmod = match unsafe { GetModuleHandleW(None) } {
        Ok(m) => m,
        Err(_) => return,
    };
    let hinst = HINSTANCE(hmod.0);
    let wc = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinst,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    let _ = unsafe { RegisterClassW(&wc) };

    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(class_name.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst),
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => return,
    };

    let hicon = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default();
    let mut tip = [0u16; 128];
    let tip_w = to_wide("WinIsland 灵动岛 v0.3");
    let copy_len = tip_w.len().min(128);
    tip[..copy_len].copy_from_slice(&tip_w[..copy_len]);

    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: hicon,
        szTip: tip,
        ..Default::default()
    };
    let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
}

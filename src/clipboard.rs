use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use regex::Regex;
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    IsClipboardFormatAvailable, OpenClipboard, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
    RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE,
    WNDCLASSW,
};
use windows::core::PCWSTR;

use crate::config::{ClipboardConfig, data_dir};
use crate::state::{ClipEntry, ClipKind, ClipboardCmd, SharedState};
use crate::win_util::{get_foreground_process_exe, send_ctrl_v_to_window, to_wide};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;

static IGNORE_NEXT_UPDATE: AtomicBool = AtomicBool::new(false);
static CLIP_STATE: OnceLock<(Arc<Mutex<SharedState>>, egui::Context)> = OnceLock::new();

fn enc_store_path() -> PathBuf {
    data_dir().join("clipboard.enc")
}

fn key_path() -> PathBuf {
    data_dir().join("clipboard.key")
}

/// 5.4 获取或生成本地随机 256-bit 加密密钥（ChaCha20-Poly1305）
fn load_or_create_key() -> [u8; 32] {
    let kp = key_path();
    if let Ok(bytes) = std::fs::read(&kp)
        && bytes.len() == 32
    {
        let mut key = [0u8; 32];
        key.copy_from_slice(&bytes);
        return key;
    }
    let mut key = [0u8; 32];
    let _ = getrandom::getrandom(&mut key);
    let _ = std::fs::write(&kp, key);
    key
}

fn save_encrypted_items(items: &[ClipEntry]) {
    let Ok(plain) = serde_json::to_vec(items) else {
        return;
    };
    let key = load_or_create_key();
    let cipher = ChaCha20Poly1305::new((&key).into());
    let mut nonce_bytes = [0u8; 12];
    let _ = getrandom::getrandom(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    if let Ok(ciphertext) = cipher.encrypt(nonce, plain.as_ref()) {
        let mut blob = Vec::with_capacity(12 + ciphertext.len());
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&ciphertext);
        let p = enc_store_path();
        let tmp = p.with_extension("enc.tmp");
        if std::fs::write(&tmp, blob).is_ok() {
            let _ = std::fs::rename(tmp, p);
        }
    }
}

fn load_encrypted_items() -> Vec<ClipEntry> {
    let Ok(blob) = std::fs::read(enc_store_path()) else {
        return Vec::new();
    };
    if blob.len() <= 12 {
        return Vec::new();
    }
    let key = load_or_create_key();
    let cipher = ChaCha20Poly1305::new((&key).into());
    let nonce = Nonce::from_slice(&blob[..12]);
    let Ok(plain) = cipher.decrypt(nonce, &blob[12..]) else {
        return Vec::new();
    };
    serde_json::from_slice(&plain).unwrap_or_default()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

/// 5.4 正则屏蔽身份证、银行卡、手机号、密钥类敏感内容
fn mask_sensitive_text(text: &str) -> (String, bool) {
    let mut out = text.to_string();
    let mut masked = false;

    let rules: &[(&str, &str)] = &[
        (r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----", "[私钥已屏蔽]"),
        (r"\b(sk-[A-Za-z0-9_-]{20,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{20,})\b", "[密钥已屏蔽]"),
        (r"\b[1-9]\d{5}(19|20)\d{2}(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])\d{3}[\dXx]\b", "[身份证号已屏蔽]"),
        (r"\b(?:\d{4}[ -]?){3,4}\d{1,4}\b", "[疑似银行卡号已屏蔽]"),
        (r"\b1[3-9]\d{9}\b", "[手机号已屏蔽]"),
    ];

    for &(pat, rep) in rules {
        if let Ok(re) = Regex::new(pat)
            && re.is_match(&out)
        {
            out = re.replace_all(&out, rep).to_string();
            masked = true;
        }
    }
    (out, masked)
}

fn apply_retention_and_cap(items: &mut Vec<ClipEntry>, cfg: &ClipboardConfig) {
    if let Some(days) = cfg.retention.days() {
        let cutoff = chrono::Utc::now().timestamp() - days * 86_400;
        items.retain(|e| e.pinned || e.created_unix >= cutoff);
    }
    let cap = cfg.max_items.max(10);
    if items.len() > cap {
        let mut kept = Vec::with_capacity(cap);
        for item in items.iter().filter(|e| e.pinned) {
            kept.push(item.clone());
        }
        for item in items.iter().filter(|e| !e.pinned) {
            if kept.len() >= cap {
                break;
            }
            kept.push(item.clone());
        }
        *items = kept;
    }
}

fn read_clipboard_snapshot(hwnd: HWND, cfg: &ClipboardConfig) -> Option<ClipEntry> {
    let source_app = get_foreground_process_exe().unwrap_or_default();
    if cfg
        .excluded_apps
        .iter()
        .any(|p| !p.trim().is_empty() && source_app == p.trim().to_lowercase())
    {
        return None;
    }

    if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
        return None;
    }

    let result = (|| -> Option<ClipEntry> {
        let now_unix = chrono::Utc::now().timestamp();
        let id = format!("{}_{}", now_unix, chrono::Utc::now().timestamp_subsec_micros());

        // 1) 文件路径 (CF_HDROP)
        if unsafe { IsClipboardFormatAvailable(CF_HDROP) }.is_ok()
            && let Ok(handle) = unsafe { GetClipboardData(CF_HDROP) }
        {
            let hdrop = HDROP(handle.0);
            let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, None) };
            let mut paths = Vec::new();
            for i in 0..count.min(100) {
                let mut buf = [0u16; 520];
                let len = unsafe { DragQueryFileW(hdrop, i, Some(&mut buf)) };
                if len > 0 {
                    paths.push(String::from_utf16_lossy(&buf[..len as usize]));
                }
            }
            if !paths.is_empty() {
                let payload = paths.join("\n");
                let preview = if paths.len() == 1 {
                    format!("文件: {}", paths[0].rsplit(['\\', '/']).next().unwrap_or(&paths[0]))
                } else {
                    format!("{} 个文件: {} ...", paths.len(), paths[0].rsplit(['\\', '/']).next().unwrap_or(""))
                };
                return Some(ClipEntry {
                    id,
                    kind: ClipKind::Files,
                    hash: sha256_hex(payload.as_bytes()),
                    pinned: false,
                    masked: false,
                    source_app: source_app.clone(),
                    created_unix: now_unix,
                    preview,
                    payload,
                    image_dims: None,
                });
            }
        }

        // 2) 文本 (CF_UNICODETEXT)
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_ok()
            && let Ok(handle) = unsafe { GetClipboardData(CF_UNICODETEXT) }
        {
            let hmem = HGLOBAL(handle.0);
            let size = unsafe { GlobalSize(hmem) };
            if size > 0 && size <= cfg.max_text_bytes {
                let ptr = unsafe { GlobalLock(hmem) } as *const u16;
                if !ptr.is_null() {
                    let u16_len = size / 2;
                    let slice = unsafe { std::slice::from_raw_parts(ptr, u16_len) };
                    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                    let raw_text = String::from_utf16_lossy(&slice[..end]);
                    let _ = unsafe { GlobalUnlock(hmem) };
                    if !raw_text.trim().is_empty() {
                        let (stored, masked) = if cfg.mask_sensitive {
                            mask_sensitive_text(&raw_text)
                        } else {
                            (raw_text, false)
                        };
                        let preview_single: String = stored
                            .replace(['\r', '\n'], " ")
                            .chars()
                            .take(36)
                            .collect();
                        return Some(ClipEntry {
                            id,
                            kind: ClipKind::Text,
                            hash: sha256_hex(stored.as_bytes()),
                            pinned: false,
                            masked,
                            source_app: source_app.clone(),
                            created_unix: now_unix,
                            preview: preview_single,
                            payload: stored,
                            image_dims: None,
                        });
                    }
                }
            }
        }

        // 3) 图片 (CF_DIB → BMP → PNG base64)
        if unsafe { IsClipboardFormatAvailable(CF_DIB) }.is_ok()
            && let Ok(handle) = unsafe { GetClipboardData(CF_DIB) }
        {
            let hmem = HGLOBAL(handle.0);
            let size = unsafe { GlobalSize(hmem) };
            if size > 40 && size <= cfg.max_image_bytes {
                let ptr = unsafe { GlobalLock(hmem) } as *const u8;
                if !ptr.is_null() {
                    let dib = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
                    let _ = unsafe { GlobalUnlock(hmem) };
                    if let Some((png_bytes, dims)) = dib_to_png(&dib) {
                        return Some(ClipEntry {
                            id,
                            kind: ClipKind::Image,
                            hash: sha256_hex(&png_bytes),
                            pinned: false,
                            masked: false,
                            source_app,
                            created_unix: now_unix,
                            preview: format!("图片 {}x{} ({:.0} KB)", dims.0, dims.1, png_bytes.len() as f64 / 1024.0),
                            payload: BASE64.encode(&png_bytes),
                            image_dims: Some(dims),
                        });
                    }
                }
            }
        }

        None
    })();

    let _ = unsafe { CloseClipboard() };
    result
}

fn dib_to_png(dib: &[u8]) -> Option<(Vec<u8>, (u32, u32))> {
    if dib.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]);
    let bit_count = u16::from_le_bytes([dib[14], dib[15]]);
    let compression = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);
    let colors_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]);
    let palette_bytes = if colors_used > 0 {
        colors_used * 4
    } else if bit_count <= 8 {
        (1u32 << bit_count) * 4
    } else if compression == 3 && header_size == 40 {
        12
    } else {
        0
    };
    let offset = 14u32.saturating_add(header_size).saturating_add(palette_bytes);
    let total = 14u32.saturating_add(dib.len() as u32);
    let mut bmp = Vec::with_capacity(total as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&total.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&offset.to_le_bytes());
    bmp.extend_from_slice(dib);

    let img = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp).ok()?;
    let dims = (img.width(), img.height());
    let mut png = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut png);
    img.write_to(&mut cursor, image::ImageFormat::Png).ok()?;
    Some((png, dims))
}

fn write_text_to_clipboard(text: &str) -> bool {
    let w = to_wide(text);
    let byte_len = w.len() * 2;
    let Ok(hmem) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) }) else {
        return false;
    };
    let dst = unsafe { GlobalLock(hmem) } as *mut u16;
    if dst.is_null() {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
        let _ = GlobalUnlock(hmem);
    }
    if unsafe { OpenClipboard(None) }.is_err() {
        return false;
    }
    IGNORE_NEXT_UPDATE.store(true, Ordering::Relaxed);
    let _ = unsafe { EmptyClipboard() };
    let ok = unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0))) }.is_ok();
    let _ = unsafe { CloseClipboard() };
    ok
}


fn write_files_to_clipboard(joined_paths: &str) -> bool {
    let paths: Vec<&str> = joined_paths.lines().filter(|l| !l.trim().is_empty()).collect();
    if paths.is_empty() {
        return false;
    }
    // DROPFILES 固定 20 字节头: pFiles=20, pt=(0,0), fNC=0, fWide=1
    let mut buf: Vec<u8> = Vec::with_capacity(20 + 256);
    buf.extend_from_slice(&20u32.to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    for p in paths {
        for u in p.encode_utf16() {
            buf.extend_from_slice(&u.to_le_bytes());
        }
        buf.extend_from_slice(&0u16.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());

    let Ok(hmem) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, buf.len()) }) else {
        return false;
    };
    let dst = unsafe { GlobalLock(hmem) } as *mut u8;
    if dst.is_null() {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(buf.as_ptr(), dst, buf.len());
        let _ = GlobalUnlock(hmem);
    }
    if unsafe { OpenClipboard(None) }.is_err() {
        return false;
    }
    IGNORE_NEXT_UPDATE.store(true, Ordering::Relaxed);
    let _ = unsafe { EmptyClipboard() };
    let ok = unsafe { SetClipboardData(CF_HDROP, Some(HANDLE(hmem.0))) }.is_ok();
    let _ = unsafe { CloseClipboard() };
    ok
}

fn write_image_b64_to_clipboard(b64: &str) -> bool {
    let Ok(png) = BASE64.decode(b64) else {
        return false;
    };
    let Ok(img) = image::load_from_memory(&png) else {
        return false;
    };
    let mut bmp = Vec::new();
    if img
        .write_to(&mut std::io::Cursor::new(&mut bmp), image::ImageFormat::Bmp)
        .is_err()
        || bmp.len() <= 14
    {
        return false;
    }
    let dib = &bmp[14..];
    let Ok(hmem) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, dib.len()) }) else {
        return false;
    };
    let dst = unsafe { GlobalLock(hmem) } as *mut u8;
    if dst.is_null() {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(dib.as_ptr(), dst, dib.len());
        let _ = GlobalUnlock(hmem);
    }
    if unsafe { OpenClipboard(None) }.is_err() {
        return false;
    }
    IGNORE_NEXT_UPDATE.store(true, Ordering::Relaxed);
    let _ = unsafe { EmptyClipboard() };
    let ok = unsafe { SetClipboardData(CF_DIB, Some(HANDLE(hmem.0))) }.is_ok();
    let _ = unsafe { CloseClipboard() };
    ok
}

unsafe extern "system" fn clip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        if IGNORE_NEXT_UPDATE.swap(false, Ordering::Relaxed) {
            return LRESULT(0);
        }
        if let Some((shared, ctx)) = CLIP_STATE.get() {
            let cfg = shared
                .lock()
                .map(|s| s.config.clipboard.clone())
                .unwrap_or_default();
            if cfg.enabled
                && let Some(entry) = read_clipboard_snapshot(hwnd, &cfg)
            {
                let toast: String = entry.preview.chars().take(24).collect();
                if let Ok(mut s) = shared.lock() {
                    s.clipboard_items.retain(|e| e.hash != entry.hash || e.pinned);
                    s.clipboard_items.insert(0, entry);
                    apply_retention_and_cap(&mut s.clipboard_items, &cfg);
                    s.clipboard_toast = Some((toast, Instant::now()));
                    save_encrypted_items(&s.clipboard_items);
                }
                ctx.request_repaint();
            }
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub fn run_clipboard_listener(shared: Arc<Mutex<SharedState>>, ctx: egui::Context) {
    let mut items = load_encrypted_items();
    if let Ok(mut s) = shared.lock() {
        let cfg = s.config.clipboard.clone();
        apply_retention_and_cap(&mut items, &cfg);
        s.clipboard_items = items;
        s.clipboard_status = if cfg.enabled {
            "监听中（ChaCha20-Poly1305 本地加密）".to_string()
        } else {
            "已暂停记录".to_string()
        };
    }
    ctx.request_repaint();

    let _ = CLIP_STATE.set((shared, ctx));

    let class_name = to_wide("WinIslandClipWndClass");
    let Ok(hmod) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    let hinst = HINSTANCE(hmod.0);
    let wc = WNDCLASSW {
        lpfnWndProc: Some(clip_wnd_proc),
        hInstance: hinst,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    let _ = unsafe { RegisterClassW(&wc) };

    let Ok(hwnd) = (unsafe {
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
    }) else {
        return;
    };

    let _ = unsafe { AddClipboardFormatListener(hwnd) };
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
    let _ = unsafe { RemoveClipboardFormatListener(hwnd) };
    let _ = hwnd.0 as *mut c_void;
}

pub fn run_clipboard_cmd_worker(
    shared: Arc<Mutex<SharedState>>,
    cmd_rx: Receiver<ClipboardCmd>,
    ctx: egui::Context,
) {
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            ClipboardCmd::PasteIndex {
                entry_id,
                target_hwnd,
            } => {
                let entry_opt = shared
                    .lock()
                    .ok()
                    .and_then(|s| s.clipboard_items.iter().find(|e| e.id == entry_id).cloned());
                if let Some(entry) = entry_opt {
                    let ok = match entry.kind {
                        ClipKind::Text => write_text_to_clipboard(&entry.payload),
                        ClipKind::Files => write_files_to_clipboard(&entry.payload),
                        ClipKind::Image => write_image_b64_to_clipboard(&entry.payload),
                    };
                    if ok {
                        send_ctrl_v_to_window(target_hwnd);
                    }
                }
            }
            ClipboardCmd::TogglePin(id) => {
                if let Ok(mut s) = shared.lock() {
                    if let Some(e) = s.clipboard_items.iter_mut().find(|e| e.id == id) {
                        e.pinned = !e.pinned;
                    }
                    s.clipboard_items.sort_by(|a, b| {
                        b.pinned.cmp(&a.pinned).then(b.created_unix.cmp(&a.created_unix))
                    });
                    save_encrypted_items(&s.clipboard_items);
                }
                ctx.request_repaint();
            }
            ClipboardCmd::Delete(id) => {
                if let Ok(mut s) = shared.lock() {
                    s.clipboard_items.retain(|e| e.id != id);
                    save_encrypted_items(&s.clipboard_items);
                }
                ctx.request_repaint();
            }
            ClipboardCmd::ClearAll => {
                if let Ok(mut s) = shared.lock() {
                    s.clipboard_items.clear();
                    save_encrypted_items(&s.clipboard_items);
                }
                ctx.request_repaint();
            }
            ClipboardCmd::ToggleEnabled => {
                if let Ok(mut s) = shared.lock() {
                    s.config.clipboard.enabled = !s.config.clipboard.enabled;
                    s.clipboard_status = if s.config.clipboard.enabled {
                        "监听中（ChaCha20-Poly1305 本地加密）".to_string()
                    } else {
                        "已暂停记录".to_string()
                    };
                    let _ = crate::config::save_config(&s.config);
                }
                ctx.request_repaint();
            }
            ClipboardCmd::ApplyRetention => {
                if let Ok(mut s) = shared.lock() {
                    let cfg = s.config.clipboard.clone();
                    apply_retention_and_cap(&mut s.clipboard_items, &cfg);
                    save_encrypted_items(&s.clipboard_items);
                }
                ctx.request_repaint();
            }
        }
    }
}

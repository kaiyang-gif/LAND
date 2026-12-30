#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod clipboard;
mod config;
mod fx;
mod hotkey;
mod lyrics;
mod media;
mod notifications;
mod recorder;
mod scene;
mod state;
mod ui;
mod win_util;

use std::sync::atomic::AtomicU32;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use egui::{FontData, FontDefinitions, FontFamily, ViewportBuilder};
use tokio::sync::Notify;

use crate::state::SharedState;
use crate::ui::{DynamicIslandApp, OVERLAY_TITLE};

fn install_chinese_font(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\Deng.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = FontDefinitions::default();
            fonts
                .font_data
                .insert("cjk_win".to_owned(), FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "cjk_win".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("cjk_win".to_owned());
            ctx.set_fonts(fonts);
            return;
        }
    }
}

fn main() -> eframe::Result<()> {
    // 6.8 单实例互斥锁
    let Some(_instance_guard) = win_util::acquire_single_instance("Global\\WinIsland_v3_Singleton")
    else {
        return Ok(());
    };

    let cfg = config::load_config();
    let shared = Arc::new(Mutex::new(SharedState::new(cfg)));

    let (media_tx, media_rx) = mpsc::channel();
    let (notif_tx, notif_rx) = mpsc::channel();
    let (recorder_tx, recorder_rx) = mpsc::channel();
    let (clip_tx, clip_rx) = mpsc::channel();
    let (hotkey_tx, hotkey_rx) = mpsc::channel();
    let (tray_tx, tray_rx) = mpsc::channel();
    let fx_refresh = Arc::new(Notify::new());
    let hotkey_tid = Arc::new(AtomicU32::new(0));

    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(OVERLAY_TITLE)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false)
            .with_taskbar(false)
            .with_inner_size([216.0, 42.0])
            .with_position([852.0, 0.0]),
        ..Default::default()
    };

    eframe::run_native(
        OVERLAY_TITLE,
        options,
        Box::new(move |cc| {
            install_chinese_font(&cc.egui_ctx);

            // 1. 音乐会话 + 歌词 + 打断/退出续播
            let s_m = Arc::clone(&shared);
            let c_m = cc.egui_ctx.clone();
            thread::spawn(move || media::run_media_worker(s_m, media_rx, c_m));

            // 2. 微信/QQ/钉钉 系统通知监听
            let s_n = Arc::clone(&shared);
            let c_n = cc.egui_ctx.clone();
            thread::spawn(move || notifications::run_notification_worker(s_n, notif_rx, c_n));

            // 3. 汇率与十进制表达式引擎
            let s_fx = Arc::clone(&shared);
            let n_fx = Arc::clone(&fx_refresh);
            let c_fx = cc.egui_ctx.clone();
            thread::spawn(move || {
                let rt = tokio::runtime::Runtime::new().expect("创建 Tokio 运行时失败");
                rt.block_on(fx::run_fx_worker(s_fx, n_fx, c_fx));
            });

            // 4. 4K/2K/1080p 录制 + 双路 WASAPI + 即时回放
            let s_r = Arc::clone(&shared);
            let c_r = cc.egui_ctx.clone();
            thread::spawn(move || recorder::run_recorder_worker(s_r, recorder_rx, c_r));

            // 5. 剪贴板事件监听 + 加密存储指令线程
            let s_cl = Arc::clone(&shared);
            let c_cl = cc.egui_ctx.clone();
            thread::spawn(move || clipboard::run_clipboard_listener(s_cl, c_cl));

            let s_cc = Arc::clone(&shared);
            let c_cc = cc.egui_ctx.clone();
            thread::spawn(move || clipboard::run_clipboard_cmd_worker(s_cc, clip_rx, c_cc));

            // 6. 全屏游戏场景判定 + 系统主题同步
            let s_sc = Arc::clone(&shared);
            let c_sc = cc.egui_ctx.clone();
            thread::spawn(move || scene::run_scene_watcher(s_sc, c_sc));

            // 7. 全局热键线程
            let s_hk = Arc::clone(&shared);
            let tid_hk = Arc::clone(&hotkey_tid);
            let c_hk = cc.egui_ctx.clone();
            thread::spawn(move || hotkey::run_hotkey_worker(s_hk, hotkey_tx, tid_hk, c_hk));

            // 8. 系统托盘线程
            thread::spawn(move || win_util::run_tray_worker(tray_tx));

            Ok(Box::new(DynamicIslandApp::new(
                shared,
                media_tx,
                notif_tx,
                recorder_tx,
                clip_tx,
                hotkey_rx,
                tray_rx,
                fx_refresh,
                hotkey_tid,
            )))
        }),
    )
}

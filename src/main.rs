#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod fx;
mod hotkey;
mod media;
mod notifications;
mod recorder;
mod state;
mod ui;

use std::sync::atomic::AtomicU32;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use egui::{FontData, FontDefinitions, FontFamily, ViewportBuilder};
use tokio::sync::Notify;

use crate::state::SharedState;
use crate::ui::DynamicIslandApp;

fn install_chinese_font(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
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
    let shared = Arc::new(Mutex::new(SharedState::default()));
    let (media_tx, media_rx) = mpsc::channel();
    let (recorder_tx, recorder_rx) = mpsc::channel();
    let fx_refresh = Arc::new(Notify::new());
    let hotkey_tid = Arc::new(AtomicU32::new(0));

    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("WinIsland")
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false)
            .with_inner_size([290.0, 48.0])
            .with_position([640.0, 12.0]),
        ..Default::default()
    };

    eframe::run_native(
        "WinIsland",
        options,
        Box::new(move |cc| {
            install_chinese_font(&cc.egui_ctx);

            // 1. 系统媒体联动线程
            let s_media = Arc::clone(&shared);
            let ctx_media = cc.egui_ctx.clone();
            thread::spawn(move || media::run_media_worker(s_media, media_rx, ctx_media));

            // 2. 微信 / QQ 通知监听线程
            let s_notif = Arc::clone(&shared);
            let ctx_notif = cc.egui_ctx.clone();
            thread::spawn(move || notifications::run_notification_worker(s_notif, ctx_notif));

            // 3. 4K 录屏 + WASAPI 内录调度线程
            let s_rec = Arc::clone(&shared);
            let ctx_rec = cc.egui_ctx.clone();
            thread::spawn(move || recorder::run_recorder_worker(s_rec, recorder_rx, ctx_rec));

            // 4. 全局快捷键线程（Ctrl+Shift+R / Ctrl+Shift+P）
            let s_hk = Arc::clone(&shared);
            let tx_hk = recorder_tx.clone();
            let tid_hk = Arc::clone(&hotkey_tid);
            let ctx_hk = cc.egui_ctx.clone();
            thread::spawn(move || hotkey::run_hotkey_worker(s_hk, tx_hk, tid_hk, ctx_hk));

            // 5. 实时汇率异步任务
            let s_fx = Arc::clone(&shared);
            let n_fx = Arc::clone(&fx_refresh);
            let ctx_fx = cc.egui_ctx.clone();
            thread::spawn(move || {
                let rt = tokio::runtime::Runtime::new().expect("创建 Tokio 运行时失败");
                rt.block_on(fx::run_fx_worker(s_fx, n_fx, ctx_fx));
            });

            Ok(Box::new(DynamicIslandApp::new(
                shared,
                media_tx,
                recorder_tx,
                fx_refresh,
                hotkey_tid,
            )))
        }),
    )
}

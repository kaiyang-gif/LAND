use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui::{
    Align, Color32, ComboBox, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Ui,
    ViewportCommand,
};
use tokio::sync::Notify;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

use crate::recorder::build_output_path;
use crate::state::{IslandTab, MediaCmd, RecorderCmd, RecorderStatus, SharedState};

const CURRENCIES: &[&str] = &["CNY", "USD", "EUR", "JPY", "GBP", "HKD", "SGD", "KRW", "AUD", "CAD"];

pub struct DynamicIslandApp {
    shared: Arc<Mutex<SharedState>>,
    media_tx: Sender<MediaCmd>,
    recorder_tx: Sender<RecorderCmd>,
    fx_refresh: Arc<Notify>,
    hotkey_tid: Arc<AtomicU32>,

    expanded: bool,
    positioned: bool,
    active_tab: IslandTab,
    cur_size: [f32; 2],

    fx_amount: String,
    fx_from: String,
    fx_to: String,
    last_toast_seen_id: Option<u32>,
}

impl DynamicIslandApp {
    pub fn new(
        shared: Arc<Mutex<SharedState>>,
        media_tx: Sender<MediaCmd>,
        recorder_tx: Sender<RecorderCmd>,
        fx_refresh: Arc<Notify>,
        hotkey_tid: Arc<AtomicU32>,
    ) -> Self {
        Self {
            shared,
            media_tx,
            recorder_tx,
            fx_refresh,
            hotkey_tid,
            expanded: false,
            positioned: false,
            active_tab: IslandTab::Media,
            cur_size: [290.0, 48.0],
            fx_amount: "100".to_string(),
            fx_from: "USD".to_string(),
            fx_to: "CNY".to_string(),
            last_toast_seen_id: None,
        }
    }

    fn shutdown_hotkey_thread(&self) {
        let tid = self.hotkey_tid.load(Ordering::Relaxed);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl eframe::App for DynamicIslandApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // 首次启动按主显示器逻辑宽度自动顶部居中
        if !self.positioned
            && let Some(mon) = ctx.input(|i| i.viewport().monitor_size)
        {
            let x = ((mon.x - self.cur_size[0]) * 0.5).max(0.0);
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(egui::pos2(x, 12.0)));
            self.positioned = true;
        }

        let (
            media,
            latest_toast,
            history,
            notif_status,
            recorder,
            recorder_config,
            hotkey_status,
            fx,
        ) = {
            let s = self.shared.lock().unwrap();
            (
                s.media.clone(),
                s.latest_toast.clone(),
                s.toast_history.clone(),
                s.notification_status.clone(),
                s.recorder.clone(),
                s.recorder_config.clone(),
                s.hotkey_status.clone(),
                s.fx.clone(),
            )
        };

        let active_toast = latest_toast.filter(|t| t.received_at.elapsed() < Duration::from_secs(6));
        if let Some(t) = &active_toast
            && self.last_toast_seen_id != Some(t.id)
        {
            self.last_toast_seen_id = Some(t.id);
        }

        let target_size = if self.expanded {
            [440.0, 260.0]
        } else if active_toast.is_some() {
            [360.0, 76.0]
        } else {
            [290.0, 48.0]
        };

        let alpha = 0.25;
        let dx = target_size[0] - self.cur_size[0];
        let dy = target_size[1] - self.cur_size[1];
        let animating = dx.abs() > 0.6 || dy.abs() > 0.6;
        if animating {
            self.cur_size[0] += dx * alpha;
            self.cur_size[1] += dy * alpha;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(egui::vec2(
                self.cur_size[0],
                self.cur_size[1],
            )));
        } else {
            self.cur_size = target_size;
        }

        let is_recording = matches!(recorder, RecorderStatus::Recording { .. });
        let corner = if self.expanded { 22 } else { 24 };

        Frame::new()
            .fill(Color32::from_rgba_unmultiplied(14, 14, 18, 242))
            .stroke(Stroke::new(
                1.0,
                Color32::from_rgba_unmultiplied(255, 255, 255, 36),
            ))
            .corner_radius(CornerRadius::same(corner))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                // 顶部胶囊状态栏（中间区域可按住拖动）
                let top_resp = ui.horizontal(|ui| {
                    let dot_color = if let RecorderStatus::Recording {
                        started_at, paused, ..
                    } = &recorder
                    {
                        if *paused {
                            Color32::from_rgb(250, 204, 21)
                        } else if (started_at.elapsed().as_millis() / 500) % 2 == 0 {
                            Color32::from_rgb(255, 70, 70)
                        } else {
                            Color32::from_rgb(160, 40, 40)
                        }
                    } else if matches!(recorder, RecorderStatus::Muxing { .. }) {
                        Color32::from_rgb(96, 165, 250)
                    } else if let Some(t) = &active_toast {
                        if t.app == "微信" {
                            Color32::from_rgb(7, 193, 96)
                        } else {
                            Color32::from_rgb(18, 183, 245)
                        }
                    } else if media.as_ref().is_some_and(|m| m.is_playing) {
                        Color32::from_rgb(56, 189, 248)
                    } else {
                        Color32::from_rgb(120, 120, 130)
                    };

                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 4.5, dot_color);

                    let summary = if let RecorderStatus::Recording {
                        started_at, paused, ..
                    } = &recorder
                    {
                        let secs = started_at.elapsed().as_secs();
                        let tag = if *paused { "已暂停" } else { "录制中" };
                        format!("{tag} {:02}:{:02}", secs / 60, secs % 60)
                    } else if matches!(recorder, RecorderStatus::Muxing { .. }) {
                        "正在封装 MP4...".to_string()
                    } else if let Some(t) = &active_toast {
                        format!("[{}] {}", t.app, t.sender)
                    } else if let Some(m) = &media {
                        if m.title.is_empty() {
                            "WinIsland".to_string()
                        } else {
                            truncate_chars(&m.title, 18)
                        }
                    } else {
                        "WinIsland".to_string()
                    };

                    ui.label(RichText::new(summary).color(Color32::WHITE).size(13.5));

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let toggle_label = if self.expanded { "收起" } else { "展开" };
                        if ui
                            .small_button(RichText::new(toggle_label).color(Color32::LIGHT_GRAY))
                            .clicked()
                        {
                            self.expanded = !self.expanded;
                        }

                        if !self.expanded && let Some(m) = &media {
                            let icon = if m.is_playing { "⏸" } else { "▶" };
                            if ui.small_button(icon).clicked() {
                                let _ = self.media_tx.send(MediaCmd::PlayPause);
                            }
                        }
                    });
                });

                let drag_rect = top_resp.response.rect.shrink2(egui::vec2(80.0, 0.0));
                if drag_rect.is_positive() {
                    let drag = ui.interact(
                        drag_rect,
                        ui.scope_id().with("island_drag_bar"),
                        egui::Sense::drag(),
                    );
                    if drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                }

                if !self.expanded {
                    if let Some(t) = &active_toast {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(truncate_chars(&t.body, 32))
                                .color(Color32::from_gray(205))
                                .size(12.0),
                        );
                    }
                    if animating || is_recording || active_toast.is_some() {
                        ctx.request_repaint_after(Duration::from_millis(20));
                    } else {
                        ctx.request_repaint_after(Duration::from_millis(250));
                    }
                    return;
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.active_tab, IslandTab::Media, "音乐");
                    ui.selectable_value(&mut self.active_tab, IslandTab::Chat, "微信 / QQ");
                    ui.selectable_value(&mut self.active_tab, IslandTab::Recorder, "4K 录屏");
                    ui.selectable_value(&mut self.active_tab, IslandTab::Fx, "实时汇率");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("退出").clicked() {
                            self.shutdown_hotkey_thread();
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                    });
                });
                ui.separator();
                ui.add_space(6.0);

                match self.active_tab {
                    IslandTab::Media => {
                        if let Some(m) = media {
                            ui.label(
                                RichText::new(if m.title.is_empty() {
                                    "未知曲目"
                                } else {
                                    &m.title
                                })
                                .color(Color32::WHITE)
                                .size(16.0),
                            );
                            ui.label(
                                RichText::new(format!("{}  ·  {}", m.artist, m.source_app))
                                    .color(Color32::from_gray(170))
                                    .size(12.0),
                            );
                        } else {
                            ui.label(
                                RichText::new("当前未检测到系统媒体播放")
                                    .color(Color32::from_gray(165)),
                            );
                        }
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui.button("上一首").clicked() {
                                let _ = self.media_tx.send(MediaCmd::Prev);
                            }
                            if ui.button("播放 / 暂停").clicked() {
                                let _ = self.media_tx.send(MediaCmd::PlayPause);
                            }
                            if ui.button("下一首").clicked() {
                                let _ = self.media_tx.send(MediaCmd::Next);
                            }
                        });
                    }
                    IslandTab::Chat => {
                        ui.label(
                            RichText::new(notif_status)
                                .color(Color32::from_gray(165))
                                .size(11.5),
                        );
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                            if history.is_empty() {
                                ui.label(
                                    RichText::new("暂无新消息（需在微信/QQ 开启系统通知）")
                                        .color(Color32::from_gray(145)),
                                );
                            } else {
                                for item in &history {
                                    let badge_color = if item.app == "微信" {
                                        Color32::from_rgb(7, 193, 96)
                                    } else {
                                        Color32::from_rgb(18, 183, 245)
                                    };
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format!("[{}]", item.app))
                                                .color(badge_color)
                                                .size(12.0),
                                        );
                                        ui.label(
                                            RichText::new(&item.sender)
                                                .color(Color32::WHITE)
                                                .size(12.5),
                                        );
                                        ui.label(
                                            RichText::new(&item.body)
                                                .color(Color32::from_gray(200))
                                                .size(12.0),
                                        );
                                    });
                                }
                            }
                        });
                    }
                    IslandTab::Recorder => {
                        ui.label(
                            RichText::new(&hotkey_status)
                                .color(Color32::from_gray(150))
                                .size(11.0),
                        );
                        ui.add_space(4.0);

                        match &recorder {
                            RecorderStatus::Idle => {
                                let mut cfg = recorder_config.clone();
                                let mut changed = false;
                                ui.horizontal(|ui| {
                                    changed |= ui.checkbox(&mut cfg.hevc, "H.265/HEVC 硬编").changed();
                                    changed |=
                                        ui.checkbox(&mut cfg.system_audio, "系统音频内录").changed();
                                });
                                if changed && let Ok(mut s) = self.shared.lock() {
                                    s.recorder_config = cfg;
                                }
                                ui.add_space(6.0);
                                if ui.button("开始 4K 录屏 (Ctrl+Shift+R)").clicked() {
                                    let _ = self.recorder_tx.send(RecorderCmd::Start {
                                        output_path: build_output_path(),
                                    });
                                }
                            }
                            RecorderStatus::Picking => {
                                ui.label(
                                    RichText::new("等待选择录制目标...").color(Color32::YELLOW),
                                );
                            }
                            RecorderStatus::Recording {
                                started_at,
                                width,
                                height,
                                paused,
                                codec_label,
                                audio_active,
                                ..
                            } => {
                                let secs = started_at.elapsed().as_secs();
                                let state_text = if *paused { "已暂停" } else { "录制中" };
                                let audio_text = if *audio_active { "含内录" } else { "仅画面" };
                                ui.label(
                                    RichText::new(format!(
                                        "{state_text} {}x{} · {} · {audio_text} · {:02}:{:02}",
                                        width, height, codec_label, secs / 60, secs % 60
                                    ))
                                    .color(if *paused {
                                        Color32::from_rgb(250, 204, 21)
                                    } else {
                                        Color32::from_rgb(255, 100, 100)
                                    })
                                    .size(13.0),
                                );
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    if ui
                                        .button(if *paused {
                                            "继续 (Ctrl+Shift+P)"
                                        } else {
                                            "暂停 (Ctrl+Shift+P)"
                                        })
                                        .clicked()
                                    {
                                        let _ = self.recorder_tx.send(RecorderCmd::TogglePause);
                                    }
                                    if ui.button("停止并保存 (Ctrl+Shift+R)").clicked() {
                                        let _ = self.recorder_tx.send(RecorderCmd::Stop);
                                    }
                                });
                            }
                            RecorderStatus::Muxing { .. } => {
                                ui.label(
                                    RichText::new("正在封装音视频 MP4...")
                                        .color(Color32::LIGHT_BLUE),
                                );
                            }
                            RecorderStatus::Saved { output_path, note } => {
                                ui.label(
                                    RichText::new("录屏已保存")
                                        .color(Color32::from_rgb(90, 220, 140)),
                                );
                                ui.label(
                                    RichText::new(output_path)
                                        .color(Color32::from_gray(175))
                                        .size(11.0),
                                );
                                if let Some(n) = note {
                                    ui.label(
                                        RichText::new(n).color(Color32::from_gray(155)).size(11.0),
                                    );
                                }
                                ui.add_space(6.0);
                                if ui.button("重新开始录制").clicked() {
                                    let _ = self.recorder_tx.send(RecorderCmd::Start {
                                        output_path: build_output_path(),
                                    });
                                }
                            }
                            RecorderStatus::Error(err) => {
                                ui.label(
                                    RichText::new(format!("录屏错误: {err}"))
                                        .color(Color32::from_rgb(255, 100, 100))
                                        .size(12.0),
                                );
                                if ui.button("重试").clicked() {
                                    let _ = self.recorder_tx.send(RecorderCmd::Start {
                                        output_path: build_output_path(),
                                    });
                                }
                            }
                        }
                    }
                    IslandTab::Fx => {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.fx_amount)
                                    .desired_width(90.0),
                            );
                            ComboBox::from_id_salt("fx_from")
                                .selected_text(&self.fx_from)
                                .width(64.0)
                                .show_ui(ui, |ui| {
                                    for c in CURRENCIES {
                                        ui.selectable_value(
                                            &mut self.fx_from,
                                            (*c).to_string(),
                                            *c,
                                        );
                                    }
                                });
                            if ui.small_button("⇄").clicked() {
                                std::mem::swap(&mut self.fx_from, &mut self.fx_to);
                            }
                            ComboBox::from_id_salt("fx_to")
                                .selected_text(&self.fx_to)
                                .width(64.0)
                                .show_ui(ui, |ui| {
                                    for c in CURRENCIES {
                                        ui.selectable_value(&mut self.fx_to, (*c).to_string(), *c);
                                    }
                                });
                            if ui.small_button("刷新").clicked() {
                                self.fx_refresh.notify_one();
                            }
                        });

                        ui.add_space(10.0);
                        let amount: f64 = self.fx_amount.trim().parse().unwrap_or(0.0);
                        if let (Some(&r_from), Some(&r_to)) =
                            (fx.rates.get(&self.fx_from), fx.rates.get(&self.fx_to))
                        {
                            let converted = amount * (r_to / r_from);
                            let unit = r_to / r_from;
                            ui.label(
                                RichText::new(format!(
                                    "{:.2} {} = {:.4} {}",
                                    amount, self.fx_from, converted, self.fx_to
                                ))
                                .color(Color32::WHITE)
                                .size(17.0),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "参考汇率: 1 {} = {:.5} {} · 更新: {}",
                                    self.fx_from, unit, self.fx_to, fx.last_updated
                                ))
                                .color(Color32::from_gray(165))
                                .size(11.0),
                            );
                        } else if let Some(err) = fx.error {
                            ui.label(RichText::new(err).color(Color32::from_rgb(255, 110, 110)));
                        } else {
                            ui.label(
                                RichText::new("正在获取实时汇率...").color(Color32::from_gray(165)),
                            );
                        }
                    }
                }
            });

        if animating || is_recording {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

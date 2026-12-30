use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align, Color32, ColorImage, ComboBox, CornerRadius, FontId, Frame, Key, Layout, Margin,
    PointerButton, RichText, Sense, Shadow, Slider, Stroke, TextureHandle, TextureOptions, Ui,
    ViewportCommand,
};
use tokio::sync::Notify;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

use crate::config::{
    ClipRetention, FxSourceKind, LyricDisplayMode, RecordResolution, RecordSourceKind, SnapAnchor,
    ThemeMode, data_dir, export_config, hotkey_table, import_config, save_config,
};
use crate::fx;
use crate::lyrics;
use crate::state::{
    ClipKind, ClipboardCmd, HotkeyAction, IslandTab, MediaCmd, NotificationCmd, RecorderCmd,
    RecorderStatus, SharedState, TrayAction,
};
use crate::win_util::{
    MonitorRect, apply_overlay_window_styles, find_self_hwnd, get_foreground_hwnd_raw,
    list_monitors, open_shell_target, set_autostart_registry,
};

pub const OVERLAY_TITLE: &str = "WinIsland_Overlay";

pub struct DynamicIslandApp {
    shared: Arc<Mutex<SharedState>>,
    media_tx: Sender<MediaCmd>,
    notif_tx: Sender<NotificationCmd>,
    recorder_tx: Sender<RecorderCmd>,
    clip_tx: Sender<ClipboardCmd>,
    hotkey_rx: Receiver<HotkeyAction>,
    tray_rx: Receiver<TrayAction>,
    fx_refresh: Arc<Notify>,
    hotkey_tid: Arc<AtomicU32>,

    hwnd_raw: Option<isize>,
    last_passthrough: bool,
    positioned: bool,
    currently_hidden_vis: bool,
    currently_dot_mode: bool,

    expanded: bool,
    tall_panel: bool,
    active_tab: IslandTab,
    cur_size: [f32; 2],
    last_scroll_switch: Instant,
    show_context_menu: bool,
    context_menu_pos: egui::Pos2,
    prev_foreground_hwnd: isize,

    // 音乐 & 歌词 UI 状态
    cover_tex: Option<(u64, TextureHandle)>,
    seek_dragging: bool,
    seek_draft_ms: f64,
    show_lyric_editor: bool,
    lyric_paste_buf: String,
    lyric_search_artist: String,
    lyric_search_title: String,

    // 通知 UI 状态
    expanded_notif_ids: HashSet<u32>,
    notif_search: String,
    show_notif_history: bool,
    whitelist_draft: String,
    blacklist_draft: String,
    keyword_draft: String,

    // 汇率 UI 状态
    fx_input: String,
    fx_from: String,
    fx_to: String,
    fx_lock_code: String,
    fx_lock_val: String,
    fx_new_currency: String,
    fx_copy_tip: Option<(String, Instant)>,

    // 剪贴板 UI 状态
    clip_search: String,
    clip_filter: Option<ClipKind>,
    clip_thumbs: HashMap<String, TextureHandle>,

    // 设置 UI 状态
    monitors: Vec<MonitorRect>,
    config_io_path: String,
    config_io_msg: String,
    game_proc_draft: String,
    interrupt_proc_draft: String,
    clip_excl_draft: String,
    lrc_dir_draft: String,
}

impl DynamicIslandApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        shared: Arc<Mutex<SharedState>>,
        media_tx: Sender<MediaCmd>,
        notif_tx: Sender<NotificationCmd>,
        recorder_tx: Sender<RecorderCmd>,
        clip_tx: Sender<ClipboardCmd>,
        hotkey_rx: Receiver<HotkeyAction>,
        tray_rx: Receiver<TrayAction>,
        fx_refresh: Arc<Notify>,
        hotkey_tid: Arc<AtomicU32>,
    ) -> Self {
        let default_io = data_dir().join("export_config.json").to_string_lossy().to_string();
        Self {
            shared,
            media_tx,
            notif_tx,
            recorder_tx,
            clip_tx,
            hotkey_rx,
            tray_rx,
            fx_refresh,
            hotkey_tid,
            hwnd_raw: None,
            last_passthrough: false,
            positioned: false,
            currently_hidden_vis: false,
            currently_dot_mode: false,
            expanded: false,
            tall_panel: false,
            active_tab: IslandTab::Media,
            cur_size: [210.0, 42.0],
            last_scroll_switch: Instant::now() - Duration::from_secs(1),
            show_context_menu: false,
            context_menu_pos: egui::pos2(20.0, 20.0),
            prev_foreground_hwnd: 0,
            cover_tex: None,
            seek_dragging: false,
            seek_draft_ms: 0.0,
            show_lyric_editor: false,
            lyric_paste_buf: String::new(),
            lyric_search_artist: String::new(),
            lyric_search_title: String::new(),
            expanded_notif_ids: HashSet::new(),
            notif_search: String::new(),
            show_notif_history: false,
            whitelist_draft: String::new(),
            blacklist_draft: String::new(),
            keyword_draft: String::new(),
            fx_input: "1000 usd to cny".to_string(),
            fx_from: "USD".to_string(),
            fx_to: "CNY".to_string(),
            fx_lock_code: "USD".to_string(),
            fx_lock_val: String::new(),
            fx_new_currency: String::new(),
            fx_copy_tip: None,
            clip_search: String::new(),
            clip_filter: None,
            clip_thumbs: HashMap::new(),
            monitors: list_monitors(),
            config_io_path: default_io,
            config_io_msg: String::new(),
            game_proc_draft: String::new(),
            interrupt_proc_draft: String::new(),
            clip_excl_draft: String::new(),
            lrc_dir_draft: String::new(),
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

    fn ensure_hwnd_and_styles(&mut self, passthrough: bool) {
        if self.hwnd_raw.is_none() {
            self.hwnd_raw = find_self_hwnd(OVERLAY_TITLE);
            if let Some(h) = self.hwnd_raw {
                apply_overlay_window_styles(h, passthrough);
                self.last_passthrough = passthrough;
            }
        } else if self.last_passthrough != passthrough
            && let Some(h) = self.hwnd_raw
        {
            apply_overlay_window_styles(h, passthrough);
            self.last_passthrough = passthrough;
        }
    }

    fn snap_to_anchor(&mut self, ctx: &egui::Context, w: f32, h: f32) {
        if self.monitors.is_empty() {
            self.monitors = list_monitors();
        }
        let (mon_idx, anchor, docked) = self
            .shared
            .lock()
            .map(|s| {
                (
                    s.config.appearance.monitor_index,
                    s.config.appearance.anchor,
                    s.config.appearance.docked_to_edge,
                )
            })
            .unwrap_or((0, SnapAnchor::TopCenter, true));
        if let Some(mon) = self.monitors.get(mon_idx).or_else(|| self.monitors.first()) {
            let pos = mon.snap_position(anchor, w, h, docked);
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(egui::pos2(pos[0], pos[1])));
        }
    }

    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(hk) = self.hotkey_rx.try_recv() {
            match hk {
                HotkeyAction::ToggleRecord => {
                    let _ = self.recorder_tx.send(RecorderCmd::Toggle);
                }
                HotkeyAction::TogglePauseRecord => {
                    let _ = self.recorder_tx.send(RecorderCmd::TogglePause);
                }
                HotkeyAction::ToggleMicMute => {
                    let _ = self.recorder_tx.send(RecorderCmd::ToggleMicMute);
                }
                HotkeyAction::SaveReplay => {
                    let _ = self.recorder_tx.send(RecorderCmd::SaveInstantReplay);
                }
                HotkeyAction::OpenClipboardPanel => {
                    self.prev_foreground_hwnd = get_foreground_hwnd_raw();
                    if let Ok(mut s) = self.shared.lock() {
                        s.manually_hidden = false;
                        if s.scene.is_fullscreen_or_game {
                            s.scene.peek_until = Some(Instant::now() + Duration::from_secs(12));
                        }
                    }
                    self.expanded = true;
                    self.tall_panel = true;
                    self.active_tab = IslandTab::Clipboard;
                }
                HotkeyAction::ToggleIslandVisibility => {
                    if let Ok(mut s) = self.shared.lock() {
                        if s.scene.is_fullscreen_or_game {
                            // 7.3 全屏期间支持快捷键临时唤出
                            if s.scene.peek_until.is_some_and(|t| t > Instant::now()) {
                                s.scene.peek_until = None;
                            } else {
                                s.scene.peek_until = Some(Instant::now() + Duration::from_secs(8));
                            }
                        } else {
                            s.manually_hidden = !s.manually_hidden;
                        }
                    }
                }
                HotkeyAction::ToggleMousePassthrough => {
                    if let Ok(mut s) = self.shared.lock() {
                        s.config.appearance.mouse_passthrough =
                            !s.config.appearance.mouse_passthrough;
                        let pt = s.config.appearance.mouse_passthrough;
                        let _ = save_config(&s.config);
                        ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(pt));
                    }
                }
            }
        }

        while let Ok(tr) = self.tray_rx.try_recv() {
            match tr {
                TrayAction::ToggleShow => {
                    if let Ok(mut s) = self.shared.lock() {
                        s.manually_hidden = !s.manually_hidden;
                    }
                }
                TrayAction::ToggleClipboard => {
                    let _ = self.clip_tx.send(ClipboardCmd::ToggleEnabled);
                }
                TrayAction::TogglePassthrough => {
                    if let Ok(mut s) = self.shared.lock() {
                        s.config.appearance.mouse_passthrough =
                            !s.config.appearance.mouse_passthrough;
                        let pt = s.config.appearance.mouse_passthrough;
                        let _ = save_config(&s.config);
                        ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(pt));
                    }
                }
                TrayAction::ToggleRecord => {
                    let _ = self.recorder_tx.send(RecorderCmd::Toggle);
                }
                TrayAction::SaveReplay => {
                    let _ = self.recorder_tx.send(RecorderCmd::SaveInstantReplay);
                }
                TrayAction::OpenDataDir => {
                    open_shell_target(&data_dir().to_string_lossy());
                }
                TrayAction::Quit => {
                    self.shutdown_hotkey_thread();
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
    }

    fn ensure_cover_texture(&mut self, ctx: &egui::Context, bytes: &[u8], hash: u64) {
        if self.cover_tex.as_ref().is_some_and(|(h, _)| *h == hash) {
            return;
        }
        if let Ok(img) = image::load_from_memory(bytes) {
            let rgba = img.thumbnail(128, 128).to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let ci = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            let tex = ctx.load_texture("album_cover", ci, TextureOptions::LINEAR);
            self.cover_tex = Some((hash, tex));
        }
    }

    fn ensure_clip_thumb(&mut self, ctx: &egui::Context, id: &str, b64: &str) -> Option<&TextureHandle> {
        if !self.clip_thumbs.contains_key(id) {
            if let Ok(png) = BASE64.decode(b64)
                && let Ok(img) = image::load_from_memory(&png)
            {
                let rgba = img.thumbnail(96, 64).to_rgba8();
                let ci = ColorImage::from_rgba_unmultiplied(
                    [rgba.width() as usize, rgba.height() as usize],
                    rgba.as_raw(),
                );
                let tex = ctx.load_texture(format!("clip_{id}"), ci, TextureOptions::LINEAR);
                self.clip_thumbs.insert(id.to_string(), tex);
            }
        }
        self.clip_thumbs.get(id)
    }

    fn palette(dark: bool) -> (Color32, Color32, Color32, Color32, Color32) {
        if dark {
            (
                Color32::from_rgba_unmultiplied(16, 16, 20, 242), // bg
                Color32::from_rgba_unmultiplied(255, 255, 255, 34), // stroke
                Color32::from_gray(242),                            // text primary
                Color32::from_gray(165),                            // text secondary
                Color32::from_rgb(56, 189, 248),                    // accent
            )
        } else {
            (
                Color32::from_rgba_unmultiplied(246, 246, 250, 244),
                Color32::from_rgba_unmultiplied(0, 0, 0, 32),
                Color32::from_gray(24),
                Color32::from_gray(95),
                Color32::from_rgb(2, 132, 199),
            )
        }
    }
}

impl eframe::App for DynamicIslandApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_events(&ctx);

        let (
            cfg,
            media,
            lyrics_data,
            lyric_status,
            interrupted_by,
            notif_status,
            active_toast_ids,
            notifications,
            fx_state,
            recorder,
            replay_active,
            replay_status,
            rec_engine_note,
            clip_items,
            clip_toast,
            clip_status,
            hotkey_status,
            scene,
            sys_dark,
            manually_hidden,
        ) = {
            let s = self.shared.lock().unwrap();
            (
                s.config.clone(),
                s.media.clone(),
                s.lyrics.clone(),
                s.lyric_status.clone(),
                s.interrupted_by.clone(),
                s.notification_status.clone(),
                s.active_toast_ids.clone(),
                s.notifications.clone(),
                s.fx.clone(),
                s.recorder.clone(),
                s.replay_active,
                s.replay_status.clone(),
                s.recorder_engine_note.clone(),
                s.clipboard_items.clone(),
                s.clipboard_toast.clone(),
                s.clipboard_status.clone(),
                s.hotkey_status.clone(),
                s.scene.clone(),
                s.system_dark_theme,
                s.manually_hidden,
            )
        };

        let is_dark = match cfg.appearance.theme {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => sys_dark,
        };
        ctx.set_visuals(if is_dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        });
        let (bg, border, fg, fg_dim, accent) = Self::palette(is_dark);

        let is_recording = matches!(recorder, RecorderStatus::Recording { .. });
        let peeking = scene.peek_until.is_some_and(|t| t > Instant::now());
        let should_hide_capsule = (scene.is_fullscreen_or_game && !peeking) || manually_hidden;

        // 7.1 / 4.6：隐藏期间不抢焦点、不弹提示、不播动画；若录制正在进行则缩小为角落指示点
        if should_hide_capsule {
            if is_recording {
                self.ensure_hwnd_and_styles(true);
                if self.currently_hidden_vis {
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    self.currently_hidden_vis = false;
                }
                if !self.currently_dot_mode {
                    ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(true));
                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(egui::vec2(22.0, 22.0)));
                    if let Some(mon) = self.monitors.first() {
                        let s = mon.scale();
                        let px = mon.right as f32 / s - 36.0;
                        let py = mon.top as f32 / s + 16.0;
                        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(egui::pos2(px, py)));
                    }
                    self.currently_dot_mode = true;
                }
                let paused = matches!(recorder, RecorderStatus::Recording { paused: true, .. });
                let dot_color = if paused {
                    Color32::from_rgb(250, 204, 21)
                } else {
                    Color32::from_rgb(239, 68, 68)
                };
                let (r, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 7.0, dot_color);
                ctx.request_repaint_after(Duration::from_millis(500));
                return;
            }
            if !self.currently_hidden_vis {
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
                self.currently_hidden_vis = true;
            }
            ctx.request_repaint_after(Duration::from_millis(500));
            return;
        }

        if self.currently_hidden_vis {
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            self.currently_hidden_vis = false;
        }
        if self.currently_dot_mode {
            self.currently_dot_mode = false;
            ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(
                cfg.appearance.mouse_passthrough,
            ));
            self.positioned = false;
        }

        self.ensure_hwnd_and_styles(cfg.appearance.mouse_passthrough);

        // 计算目标尺寸（6.1：收起 180-220×40-44；展开 400-560×120-200；高面板态按需增高）
        let active_toasts: Vec<_> = active_toast_ids
            .iter()
            .filter_map(|id| notifications.iter().find(|n| n.id == *id))
            .collect();
        let has_toasts = !active_toasts.is_empty() && interrupted_by.is_none();
        let active_clip_toast = clip_toast
            .filter(|(_, t)| t.elapsed() < Duration::from_secs(3))
            .filter(|_| interrupted_by.is_none() && !has_toasts);

        let target_size = if self.expanded {
            if self.tall_panel
                || (self.active_tab == IslandTab::Media
                    && cfg.media.lyric_mode == LyricDisplayMode::FullPanel)
                || self.active_tab == IslandTab::Settings
                || self.active_tab == IslandTab::Clipboard
                || (self.active_tab == IslandTab::Notifications && self.show_notif_history)
                || (self.active_tab == IslandTab::Recorder && !is_recording)
            {
                [540.0, 320.0]
            } else {
                [500.0, 188.0]
            }
        } else if has_toasts {
            let shown = active_toasts.len().min(3) as f32;
            [420.0, (44.0 + shown * 58.0 + if active_toasts.len() > 3 { 24.0 } else { 0.0 }).min(260.0)]
        } else if active_clip_toast.is_some() {
            [320.0, 44.0]
        } else if interrupted_by.is_some() {
            // 1.8 被打断时精简态，不弹提示不播放动画
            [210.0, 42.0]
        } else {
            [216.0, 42.0]
        };

        let dx = target_size[0] - self.cur_size[0];
        let dy = target_size[1] - self.cur_size[1];
        let animating = (dx.abs() > 0.6 || dy.abs() > 0.6) && interrupted_by.is_none();
        if interrupted_by.is_some() && !self.expanded {
            self.cur_size = target_size;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(egui::vec2(
                target_size[0],
                target_size[1],
            )));
        } else if animating {
            let alpha = match cfg.appearance.target_hz {
                144 => 0.22,
                120 => 0.25,
                _ => 0.34,
            };
            self.cur_size[0] += dx * alpha;
            self.cur_size[1] += dy * alpha;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(egui::vec2(
                self.cur_size[0],
                self.cur_size[1],
            )));
        } else {
            self.cur_size = target_size;
        }

        if !self.positioned {
            self.snap_to_anchor(&ctx, self.cur_size[0], self.cur_size[1]);
            self.positioned = true;
        } else if cfg.appearance.docked_to_edge && animating {
            self.snap_to_anchor(&ctx, self.cur_size[0], self.cur_size[1]);
        }

        let corner = if self.expanded {
            cfg.appearance.corner_radius
        } else {
            cfg.appearance.corner_radius.max(20)
        };
        let shadow = Shadow {
            offset: [0, 4],
            blur: cfg.appearance.shadow_blur,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(0, 0, 0, if is_dark { 110 } else { 55 }),
        };

        // 5.3：剪贴板面板打开时，数字键 1-9 直接粘贴到唤起前的目标窗口
        if self.expanded && self.active_tab == IslandTab::Clipboard {
            let digits = [
                Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5,
                Key::Num6, Key::Num7, Key::Num8, Key::Num9,
            ];
            let filtered_ids: Vec<String> = clip_items
                .iter()
                .filter(|e| self.clip_filter.is_none_or(|k| e.kind == k))
                .filter(|e| {
                    self.clip_search.trim().is_empty()
                        || e.preview.to_lowercase().contains(&self.clip_search.trim().to_lowercase())
                        || e.payload.to_lowercase().contains(&self.clip_search.trim().to_lowercase())
                })
                .take(9)
                .map(|e| e.id.clone())
                .collect();
            for (idx, key) in digits.iter().enumerate() {
                if ctx.input(|i| i.key_pressed(*key) && i.modifiers.is_none())
                    && let Some(entry_id) = filtered_ids.get(idx)
                {
                    let _ = self.clip_tx.send(ClipboardCmd::PasteIndex {
                        entry_id: entry_id.clone(),
                        target_hwnd: self.prev_foreground_hwnd,
                    });
                    self.expanded = false;
                    self.tall_panel = false;
                    break;
                }
            }
        }

        // 6.6 滚轮切换模块（展开态且指针位于胶囊顶部栏）
        let frame_resp = Frame::new()
            .fill(bg)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(CornerRadius::same(corner))
            .shadow(shadow)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                // ===== 顶部胶囊状态栏 =====
                let top_resp = ui.horizontal(|ui| {
                    let dot_color = if let RecorderStatus::Recording { paused, .. } = &recorder {
                        if *paused {
                            Color32::from_rgb(250, 204, 21)
                        } else {
                            Color32::from_rgb(239, 68, 68)
                        }
                    } else if let RecorderStatus::Countdown { .. } = &recorder {
                        Color32::from_rgb(251, 146, 60)
                    } else if interrupted_by.is_some() {
                        Color32::from_rgb(156, 163, 175)
                    } else if media.as_ref().is_some_and(|m| m.is_playing) {
                        accent
                    } else {
                        fg_dim
                    };

                    let (dr, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), Sense::hover());
                    ui.painter().circle_filled(dr.center(), 4.0, dot_color);

                    let summary = if let RecorderStatus::Countdown { remaining_secs } = &recorder {
                        format!("倒计时 {remaining_secs}s")
                    } else if let RecorderStatus::Recording {
                        started_at, paused, ..
                    } = &recorder
                    {
                        let s = started_at.elapsed().as_secs();
                        let tag = if *paused { "暂停" } else { "录制" };
                        format!("{tag} {:02}:{:02}", s / 60, s % 60)
                    } else if let Some(app) = &interrupted_by {
                        format!("占用: {}", truncate_chars(app, 14))
                    } else if let Some((txt, _)) = &active_clip_toast {
                        format!("已复制: {}", truncate_chars(txt, 20))
                    } else if let Some(m) = &media {
                        if m.title.is_empty() {
                            "WinIsland".to_string()
                        } else {
                            truncate_chars(&m.title, 15)
                        }
                    } else {
                        "WinIsland".to_string()
                    };

                    let title_lbl = ui.add(
                        egui::Label::new(RichText::new(summary).color(fg).size(12.5))
                            .sense(Sense::click()),
                    );
                    if title_lbl.clicked() {
                        self.expanded = !self.expanded;
                        if !self.expanded {
                            self.tall_panel = false;
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let toggle = if self.expanded { "▾" } else { "▸" };
                        if ui.small_button(RichText::new(toggle).color(fg_dim)).clicked() {
                            self.expanded = !self.expanded;
                            if !self.expanded {
                                self.tall_panel = false;
                            }
                        }
                        if !self.expanded && interrupted_by.is_none() && let Some(m) = &media {
                            let icon = if m.is_playing { "⏸" } else { "▶" };
                            if ui.small_button(icon).clicked() {
                                let _ = self.media_tx.send(MediaCmd::PlayPause);
                            }
                        }
                    });
                });

                // 滚轮切模块
                let scroll_y = ctx.input(|i| i.smooth_scroll_delta.y);
                if self.expanded
                    && top_resp.response.hovered()
                    && scroll_y.abs() > 8.0
                    && self.last_scroll_switch.elapsed() > Duration::from_millis(160)
                {
                    self.last_scroll_switch = Instant::now();
                    let cur = IslandTab::ALL
                        .iter()
                        .position(|&t| t == self.active_tab)
                        .unwrap_or(0);
                    let next = if scroll_y < 0.0 {
                        (cur + 1) % IslandTab::ALL.len()
                    } else {
                        (cur + IslandTab::ALL.len() - 1) % IslandTab::ALL.len()
                    };
                    self.active_tab = IslandTab::ALL[next];
                }

                // 拖拽区域（移动胶囊并自动脱离贴边）
                let drag_rect = top_resp.response.rect.shrink2(egui::vec2(52.0, 0.0));
                if drag_rect.is_positive() {
                    let drag = ui.interact(
                        drag_rect,
                        ui.scope_id().with("island_drag_bar"),
                        Sense::drag(),
                    );
                    if drag.drag_started() {
                        if let Ok(mut s) = self.shared.lock() {
                            s.config.appearance.docked_to_edge = false;
                            let _ = save_config(&s.config);
                        }
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                }

                // 折叠态下的微信/QQ/钉钉弹窗（同屏最多 3 条 + "+N 条"）
                if !self.expanded {
                    if has_toasts {
                        ui.add_space(4.0);
                        let overflow = active_toasts.len().saturating_sub(3);
                        for item in active_toasts.iter().take(3) {
                            self.render_notification_card(ui, item, &cfg.notifications, is_dark, true);
                            ui.add_space(3.0);
                        }
                        if overflow > 0 {
                            ui.label(
                                RichText::new(format!("+{overflow} 条通知（展开查看全部）"))
                                    .color(accent)
                                    .size(11.0),
                            );
                        }
                    }
                    return;
                }

                // ===== 展开态模块导航 =====
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    for tab in IslandTab::ALL {
                        let resp = ui.selectable_value(&mut self.active_tab, tab, tab.label());
                        if resp.clicked() {
                            self.tall_panel = false;
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("×").clicked() {
                            self.shutdown_hotkey_thread();
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                    });
                });
                ui.separator();

                match self.active_tab {
                    IslandTab::Media => {
                        self.render_media_tab(
                            ui,
                            &ctx,
                            media.as_ref(),
                            &lyrics_data,
                            &lyric_status,
                            interrupted_by.as_deref(),
                            &cfg.media,
                            fg,
                            fg_dim,
                            accent,
                        );
                    }
                    IslandTab::Notifications => {
                        self.render_notifications_tab(
                            ui,
                            &notif_status,
                            &notifications,
                            &cfg.notifications,
                            is_dark,
                            fg,
                            fg_dim,
                            accent,
                        );
                    }
                    IslandTab::Fx => {
                        self.render_fx_tab(ui, &ctx, &fx_state, &cfg.fx, fg, fg_dim, accent);
                    }
                    IslandTab::Recorder => {
                        self.render_recorder_tab(
                            ui,
                            &recorder,
                            &cfg.recorder,
                            replay_active,
                            &replay_status,
                            &rec_engine_note,
                            &hotkey_status,
                            fg,
                            fg_dim,
                            accent,
                        );
                    }
                    IslandTab::Clipboard => {
                        self.render_clipboard_tab(
                            ui,
                            &ctx,
                            &clip_items,
                            &cfg.clipboard,
                            &clip_status,
                            fg,
                            fg_dim,
                            accent,
                        );
                    }
                    IslandTab::Settings => {
                        self.render_settings_tab(ui, &ctx, &cfg, &hotkey_status, fg, fg_dim);
                    }
                }
            });

        // 悬停展开（可选）
        if cfg.appearance.hover_expand && !self.expanded && frame_resp.response.hovered() {
            self.expanded = true;
        }
        // 右键菜单
        if ctx.input(|i| i.pointer.button_clicked(PointerButton::Secondary))
            && frame_resp.response.hovered()
        {
            self.show_context_menu = !self.show_context_menu;
            if let Some(p) = ctx.input(|i| i.pointer.hover_pos()) {
                self.context_menu_pos = p;
            }
        }
        if self.show_context_menu {
            egui::Area::new(ui.scope_id().with("island_ctx_menu"))
                .fixed_pos(self.context_menu_pos)
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    Frame::popup(ui.style()).show(ui, |ui| {
                        if ui.button(if self.expanded { "收起胶囊" } else { "展开胶囊" }).clicked() {
                            self.expanded = !self.expanded;
                            self.show_context_menu = false;
                        }
                        if ui.button(if cfg.appearance.mouse_passthrough { "关闭鼠标穿透" } else { "开启鼠标穿透" }).clicked() {
                            if let Ok(mut s) = self.shared.lock() {
                                s.config.appearance.mouse_passthrough = !s.config.appearance.mouse_passthrough;
                                let pt = s.config.appearance.mouse_passthrough;
                                let _ = save_config(&s.config);
                                ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(pt));
                            }
                            self.show_context_menu = false;
                        }
                        if ui.button("贴顶居中").clicked() {
                            if let Ok(mut s) = self.shared.lock() {
                                s.config.appearance.docked_to_edge = true;
                                s.config.appearance.anchor = SnapAnchor::TopCenter;
                                let _ = save_config(&s.config);
                            }
                            self.positioned = false;
                            self.show_context_menu = false;
                        }
                        if ui.button("打开数据目录").clicked() {
                            open_shell_target(&data_dir().to_string_lossy());
                            self.show_context_menu = false;
                        }
                        if ui.button("退出").clicked() {
                            self.shutdown_hotkey_thread();
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                    });
                });
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.show_context_menu = false;
            }
        }

        // 6.5 自适应 60/120/144Hz 与空闲降帧
        let music_active = media.as_ref().is_some_and(|m| m.is_playing) && interrupted_by.is_none();
        let refresh_ms = if interrupted_by.is_some() && !self.expanded {
            500
        } else if animating || (self.expanded && music_active && self.active_tab == IslandTab::Media) {
            match cfg.appearance.target_hz {
                144 => 7,
                120 => 8,
                _ => 16,
            }
        } else if is_recording || has_toasts || active_clip_toast.is_some() {
            100
        } else {
            400
        };
        ctx.request_repaint_after(Duration::from_millis(refresh_ms));
    }
}

impl DynamicIslandApp {
    #[allow(clippy::too_many_arguments)]
    fn render_media_tab(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        media: Option<&crate::state::MediaInfo>,
        lyrics_data: &crate::state::LyricsData,
        lyric_status: &str,
        interrupted_by: Option<&str>,
        media_cfg: &crate::config::MediaConfig,
        fg: Color32,
        fg_dim: Color32,
        accent: Color32,
    ) {
        if let Some(app) = interrupted_by {
            ui.label(
                RichText::new(format!("音频被 {app} 占用，音乐已自动暂停（退出后自动续播）"))
                    .color(fg_dim)
                    .size(11.5),
            );
            ui.add_space(4.0);
        }

        let Some(m) = media else {
            ui.label(
                RichText::new("未检测到系统媒体会话（支持网易云 / QQ音乐 / 酷狗 / Spotify / Apple Music / foobar / 网页音频）")
                    .color(fg_dim)
                    .size(11.5),
            );
            return;
        };

        let tk = m.track_key();
        let offset_ms = media_cfg.lyric_offsets_ms.get(&tk).copied().unwrap_or(0);
        let pos_ms = m.interpolated_position_ms();

        if let Some(bytes) = &m.cover_bytes {
            self.ensure_cover_texture(ctx, bytes, m.cover_hash);
        }

        ui.horizontal(|ui| {
            // 封面
            if let Some((_, tex)) = &self.cover_tex {
                ui.add(egui::Image::new(tex).fit_to_exact_size(egui::vec2(48.0, 48.0)).corner_radius(CornerRadius::same(8)));
            } else {
                let (r, _) = ui.allocate_exact_size(egui::vec2(48.0, 48.0), Sense::hover());
                ui.painter().rect_filled(r, CornerRadius::same(8), Color32::from_gray(45));
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "♪", FontId::proportional(20.0), fg_dim);
            }

            ui.vertical(|ui| {
                ui.label(
                    RichText::new(if m.title.is_empty() { "未知曲目" } else { &m.title })
                        .color(fg)
                        .size(13.5),
                );
                let sub = if m.album.is_empty() {
                    format!("{} · {}", m.artist, m.player_display)
                } else {
                    format!("{} · {} · {}", m.artist, m.album, m.player_display)
                };
                ui.label(RichText::new(truncate_chars(&sub, 42)).color(fg_dim).size(11.0));

                // 进度条拖动
                if m.duration_ms > 0 {
                    let mut val = if self.seek_dragging {
                        self.seek_draft_ms
                    } else {
                        pos_ms as f64
                    };
                    let sl = ui.add(
                        Slider::new(&mut val, 0.0..=m.duration_ms as f64)
                            .show_value(false)
                            .trailing_fill(true),
                    );
                    if sl.dragged() {
                        self.seek_dragging = true;
                        self.seek_draft_ms = val;
                    }
                    if sl.drag_stopped() {
                        self.seek_dragging = false;
                        let _ = self.media_tx.send(MediaCmd::SeekMs(val as i64));
                    }
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(fmt_ms(val as i64)).color(fg_dim).size(10.0));
                        ui.label(RichText::new(format!("/ {}", fmt_ms(m.duration_ms))).color(fg_dim).size(10.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("下一首").clicked() {
                                let _ = self.media_tx.send(MediaCmd::Next);
                            }
                            if ui.small_button(if m.is_playing { "暂停" } else { "播放" }).clicked() {
                                let _ = self.media_tx.send(MediaCmd::PlayPause);
                            }
                            if ui.small_button("上一首").clicked() {
                                let _ = self.media_tx.send(MediaCmd::Prev);
                            }
                        });
                    });
                } else {
                    ui.horizontal(|ui| {
                        if ui.small_button("上一首").clicked() {
                            let _ = self.media_tx.send(MediaCmd::Prev);
                        }
                        if ui.small_button(if m.is_playing { "暂停" } else { "播放" }).clicked() {
                            let _ = self.media_tx.send(MediaCmd::PlayPause);
                        }
                        if ui.small_button("下一首").clicked() {
                            let _ = self.media_tx.send(MediaCmd::Next);
                        }
                    });
                }
            });
        });

        // 1.3 - 1.5 歌词模式与偏移校准
        ui.horizontal(|ui| {
            let mut mode = media_cfg.lyric_mode;
            let mut changed = false;
            changed |= ui.selectable_value(&mut mode, LyricDisplayMode::SingleLine, "单行").changed();
            changed |= ui.selectable_value(&mut mode, LyricDisplayMode::DoubleLine, "双行").changed();
            changed |= ui.selectable_value(&mut mode, LyricDisplayMode::FullPanel, "全屏面板").changed();
            if changed && let Ok(mut s) = self.shared.lock() {
                s.config.media.lyric_mode = mode;
                let _ = save_config(&s.config);
            }
            ui.label(RichText::new(format!("偏移 {}ms", offset_ms)).color(fg_dim).size(10.0));
            if ui.small_button("-0.5s").clicked() {
                let _ = self.media_tx.send(MediaCmd::SetLyricOffset { track_key: tk.clone(), offset_ms: offset_ms - 500 });
            }
            if ui.small_button("+0.5s").clicked() {
                let _ = self.media_tx.send(MediaCmd::SetLyricOffset { track_key: tk.clone(), offset_ms: offset_ms + 500 });
            }
            if ui.small_button("词").clicked() {
                self.show_lyric_editor = !self.show_lyric_editor;
                self.tall_panel = self.show_lyric_editor;
                self.lyric_search_artist = m.artist.clone();
                self.lyric_search_title = m.title.clone();
            }
        });

        let (idx_opt, _frac) = lyrics::current_lyric_index(&lyrics_data.lines, pos_ms, offset_ms);
        if lyrics_data.lines.is_empty() {
            ui.label(RichText::new(lyric_status).color(fg_dim).size(11.0));
        } else if let Some(idx) = idx_opt {
            match media_cfg.lyric_mode {
                LyricDisplayMode::SingleLine => {
                    ui.label(RichText::new(&lyrics_data.lines[idx].text).color(accent).size(13.0));
                }
                LyricDisplayMode::DoubleLine => {
                    ui.label(RichText::new(&lyrics_data.lines[idx].text).color(accent).size(12.5));
                    if let Some(next) = lyrics_data.lines.get(idx + 1) {
                        ui.label(RichText::new(&next.text).color(fg_dim).size(11.0));
                    }
                }
                LyricDisplayMode::FullPanel => {
                    egui::ScrollArea::vertical().max_height(145.0).show(ui, |ui| {
                        for (i, line) in lyrics_data.lines.iter().enumerate() {
                            let is_cur = i == idx;
                            let lbl = ui.label(
                                RichText::new(&line.text)
                                    .color(if is_cur { accent } else { fg_dim })
                                    .size(if is_cur { 13.5 } else { 11.5 }),
                            );
                            if is_cur {
                                lbl.scroll_to_me(Some(Align::Center));
                            }
                        }
                    });
                }
            }
        }

        if self.show_lyric_editor {
            ui.separator();
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.lyric_search_artist).hint_text("歌手").desired_width(110.0));
                ui.add(egui::TextEdit::singleline(&mut self.lyric_search_title).hint_text("歌名").desired_width(140.0));
                if ui.small_button("手动匹配").clicked() {
                    let _ = self.media_tx.send(MediaCmd::ManualLyricSearch {
                        artist: self.lyric_search_artist.clone(),
                        title: self.lyric_search_title.clone(),
                        duration_secs: (m.duration_ms / 1000).max(0) as u64,
                    });
                }
            });
            ui.add(
                egui::TextEdit::multiline(&mut self.lyric_paste_buf)
                    .hint_text("粘贴 .lrc 歌词文本...")
                    .desired_rows(3)
                    .desired_width(f32::INFINITY),
            );
            if ui.small_button("保存并应用粘贴歌词").clicked() && !self.lyric_paste_buf.trim().is_empty() {
                let _ = self.media_tx.send(MediaCmd::ManualLyricPaste {
                    track_key: tk,
                    lrc_text: self.lyric_paste_buf.clone(),
                });
                self.lyric_paste_buf.clear();
                self.show_lyric_editor = false;
            }
        }
    }

    fn render_notification_card(
        &mut self,
        ui: &mut Ui,
        item: &crate::state::NotificationItem,
        ncfg: &crate::config::NotificationConfig,
        is_dark: bool,
        compact: bool,
    ) {
        let (badge_bg, badge_char) = match item.app_key.as_str() {
            "wechat" => (Color32::from_rgb(7, 193, 96), "微"),
            "qq" => (Color32::from_rgb(18, 183, 245), "Q"),
            "dingtalk" => (Color32::from_rgb(0, 127, 255), "钉"),
            _ => (Color32::from_rgb(110, 118, 129), "•"),
        };
        let card_bg = if is_dark {
            Color32::from_rgba_unmultiplied(34, 36, 44, 235)
        } else {
            Color32::from_rgba_unmultiplied(232, 235, 242, 235)
        };
        let fg = if is_dark { Color32::from_gray(240) } else { Color32::from_gray(25) };
        let fg_dim = if is_dark { Color32::from_gray(165) } else { Color32::from_gray(95) };

        // 2.5：隐私模式默认关闭；仅当用户单独勾选该应用后才隐藏正文
        let is_private = ncfg.privacy_apps.contains(&item.app_key);
        let expanded = self.expanded_notif_ids.contains(&item.id);

        Frame::new()
            .fill(card_bg)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (br, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), Sense::hover());
                    ui.painter().circle_filled(br.center(), 9.0, badge_bg);
                    ui.painter().text(
                        br.center(),
                        egui::Align2::CENTER_CENTER,
                        badge_char,
                        FontId::proportional(10.0),
                        Color32::WHITE,
                    );
                    let title_txt = if item.title.is_empty() { &item.app_name } else { &item.title };
                    let title_resp = ui.add(
                        egui::Label::new(
                            RichText::new(format!("[{}] {}", item.app_name, title_txt))
                                .color(fg)
                                .size(11.5),
                        )
                        .sense(Sense::click()),
                    );
                    if title_resp.clicked() {
                        let _ = self.notif_tx.send(NotificationCmd::OpenClient {
                            aumid: item.aumid.clone(),
                            app_key: item.app_key.clone(),
                        });
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("清").on_hover_text("从通知中心移除").clicked() {
                            let _ = self.notif_tx.send(NotificationCmd::RemoveFromActionCenter(item.id));
                        }
                        ui.label(RichText::new(&item.time_label).color(fg_dim).size(10.0));
                    });
                });

                // 2.3 默认直接显示正文；2.4 最多 2 行截断，点击展开/收起；无正文则按原文标题显示
                if !item.body.trim().is_empty() {
                    let raw_body = if is_private {
                        "收到一条新消息（隐私模式已隐藏正文）".to_string()
                    } else if expanded || !compact {
                        item.body.clone()
                    } else {
                        clamp_two_lines(&item.body, 42)
                    };
                    let job = build_highlighted_job(&raw_body, &ncfg.highlight_keywords, fg, is_dark);
                    let body_resp = ui.add(egui::Label::new(job).sense(Sense::click()).wrap());
                    if body_resp.clicked() {
                        if expanded {
                            self.expanded_notif_ids.remove(&item.id);
                        } else {
                            self.expanded_notif_ids.insert(item.id);
                        }
                        if let Ok(mut s) = self.shared.lock() {
                            s.last_toast_activity = Some(Instant::now());
                        }
                    }
                }
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_notifications_tab(
        &mut self,
        ui: &mut Ui,
        status: &str,
        items: &[crate::state::NotificationItem],
        ncfg: &crate::config::NotificationConfig,
        is_dark: bool,
        _fg: Color32,
        fg_dim: Color32,
        _accent: Color32,
    ) {
        ui.label(RichText::new(status).color(fg_dim).size(10.5));
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.notif_search)
                    .hint_text("搜索历史通知...")
                    .desired_width(180.0),
            );
            if ui.small_button(if self.show_notif_history { "收起过滤" } else { "过滤/隐私" }).clicked() {
                self.show_notif_history = !self.show_notif_history;
                self.tall_panel = self.show_notif_history;
            }
            if ui.small_button("清空").clicked() {
                let _ = self.notif_tx.send(NotificationCmd::ClearHistory);
            }
        });

        if self.show_notif_history {
            ui.horizontal(|ui| {
                ui.label(RichText::new("隐私模式(默认关):").color(fg_dim).size(10.5));
                for (key, label) in [("wechat", "微信"), ("qq", "QQ"), ("dingtalk", "钉钉"), ("bank", "银行")] {
                    let mut checked = ncfg.privacy_apps.contains(key);
                    if ui.checkbox(&mut checked, label).changed()
                        && let Ok(mut s) = self.shared.lock()
                    {
                        if checked {
                            s.config.notifications.privacy_apps.insert(key.to_string());
                        } else {
                            s.config.notifications.privacy_apps.remove(key);
                        }
                        let _ = save_config(&s.config);
                    }
                }
            });
            ui.horizontal(|ui| {
                let mut dnd = ncfg.dnd_enabled;
                if ui.checkbox(&mut dnd, "免打扰").changed()
                    && let Ok(mut s) = self.shared.lock()
                {
                    s.config.notifications.dnd_enabled = dnd;
                    let _ = save_config(&s.config);
                }
                ui.label(RichText::new(format!("{} - {}", ncfg.dnd_start, ncfg.dnd_end)).color(fg_dim).size(10.5));
                ui.add(egui::TextEdit::singleline(&mut self.keyword_draft).hint_text("高亮词").desired_width(72.0));
                if ui.small_button("+词").clicked() && !self.keyword_draft.trim().is_empty() {
                    if let Ok(mut s) = self.shared.lock() {
                        s.config.notifications.highlight_keywords.push(self.keyword_draft.trim().to_string());
                        let _ = save_config(&s.config);
                    }
                    self.keyword_draft.clear();
                }
            });
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.whitelist_draft).hint_text("白名单应用").desired_width(90.0));
                if ui.small_button("+白").clicked() && !self.whitelist_draft.trim().is_empty() {
                    if let Ok(mut s) = self.shared.lock() {
                        s.config.notifications.whitelist_apps.push(self.whitelist_draft.trim().to_string());
                        let _ = save_config(&s.config);
                    }
                    self.whitelist_draft.clear();
                }
                ui.add(egui::TextEdit::singleline(&mut self.blacklist_draft).hint_text("黑名单应用").desired_width(90.0));
                if ui.small_button("+黑").clicked() && !self.blacklist_draft.trim().is_empty() {
                    if let Ok(mut s) = self.shared.lock() {
                        s.config.notifications.blacklist_apps.push(self.blacklist_draft.trim().to_string());
                        let _ = save_config(&s.config);
                    }
                    self.blacklist_draft.clear();
                }
            });
        }

        let q = self.notif_search.trim().to_lowercase();
        let filtered: Vec<_> = items
            .iter()
            .filter(|n| {
                q.is_empty()
                    || n.app_name.to_lowercase().contains(&q)
                    || n.title.to_lowercase().contains(&q)
                    || n.body.to_lowercase().contains(&q)
            })
            .take(50)
            .collect();

        egui::ScrollArea::vertical()
            .max_height(if self.show_notif_history { 170.0 } else { 95.0 })
            .show(ui, |ui| {
                if filtered.is_empty() {
                    ui.label(RichText::new("暂无匹配通知（客户端需开启“在通知中心显示”）").color(fg_dim).size(11.0));
                } else {
                    for item in filtered {
                        self.render_notification_card(ui, item, ncfg, is_dark, true);
                        ui.add_space(3.0);
                    }
                }
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_fx_tab(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        fx_state: &crate::state::FxState,
        fx_cfg: &crate::config::FxConfig,
        fg: Color32,
        fg_dim: Color32,
        accent: Color32,
    ) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.fx_input)
                    .hint_text("1000 usd to cny 或 12.5*3.2")
                    .desired_width(210.0),
            );
            ComboBox::from_id_salt("fx_from")
                .selected_text(&self.fx_from)
                .width(56.0)
                .show_ui(ui, |ui| {
                    for c in &fx_cfg.currencies {
                        ui.selectable_value(&mut self.fx_from, c.clone(), c);
                    }
                });
            if ui.small_button("⇄").clicked() {
                std::mem::swap(&mut self.fx_from, &mut self.fx_to);
            }
            ComboBox::from_id_salt("fx_to")
                .selected_text(&self.fx_to)
                .width(56.0)
                .show_ui(ui, |ui| {
                    for c in &fx_cfg.currencies {
                        ui.selectable_value(&mut self.fx_to, c.clone(), c);
                    }
                });
            if ui.small_button("刷新").clicked() {
                self.fx_refresh.notify_one();
            }
        });

        match fx::evaluate_fx_expression(
            &self.fx_input,
            &self.fx_from,
            &self.fx_to,
            &fx_state.rates,
            &fx_cfg.locked_rates,
        ) {
            Ok(res) => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&res.summary).color(fg).size(15.5));
                    if ui.small_button("复制").clicked() {
                        ctx.copy_text(res.value_text.clone());
                        self.fx_copy_tip = Some(("已复制".to_string(), Instant::now()));
                    }
                    if let Some((tip, t)) = &self.fx_copy_tip
                        && t.elapsed() < Duration::from_secs(2)
                    {
                        ui.label(RichText::new(tip).color(accent).size(10.5));
                    }
                });
                ui.label(RichText::new(&res.inverse_text).color(fg_dim).size(10.5));
            }
            Err(e) => {
                ui.label(RichText::new(e).color(Color32::from_rgb(248, 113, 113)).size(11.0));
            }
        }

        let src_tag = if fx_state.is_offline_cache {
            format!("{} [离线缓存]", fx_state.source_label)
        } else {
            fx_state.source_label.clone()
        };
        ui.label(
            RichText::new(format!("来源: {src_tag} · 更新: {}", fx_state.last_updated))
                .color(fg_dim)
                .size(10.0),
        );
        if let Some(err) = &fx_state.error {
            ui.label(RichText::new(err).color(Color32::from_rgb(251, 191, 36)).size(10.0));
        }

        ui.horizontal(|ui| {
            let mut src = fx_cfg.source;
            let mut ch = false;
            ch |= ui.selectable_value(&mut src, FxSourceKind::FreeDaily, "日更").changed();
            ch |= ui.selectable_value(&mut src, FxSourceKind::BocSpot, "中行现汇").changed();
            ch |= ui.selectable_value(&mut src, FxSourceKind::BocCash, "中行现钞").changed();
            ch |= ui.selectable_value(&mut src, FxSourceKind::CustomPaid, "付费源").changed();
            if ch && let Ok(mut s) = self.shared.lock() {
                s.config.fx.source = src;
                let _ = save_config(&s.config);
                self.fx_refresh.notify_one();
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_recorder_tab(
        &mut self,
        ui: &mut Ui,
        recorder: &RecorderStatus,
        rcfg: &crate::config::RecorderConfig,
        replay_active: bool,
        replay_status: &str,
        engine_note: &str,
        hotkey_status: &str,
        fg: Color32,
        fg_dim: Color32,
        accent: Color32,
    ) {
        ui.label(RichText::new(format!("{engine_note} · {hotkey_status}")).color(fg_dim).size(10.0));
        ui.label(
            RichText::new("提示：仅手动开启；受 DRM 保护的内容（如受保护流媒体）录屏可能显示黑屏。")
                .color(Color32::from_rgb(251, 191, 36))
                .size(10.0),
        );

        match recorder {
            RecorderStatus::Idle | RecorderStatus::Saved { .. } | RecorderStatus::Error(_) => {
                if let RecorderStatus::Saved { output_path, note } = recorder {
                    ui.label(RichText::new(format!("已保存: {output_path}")).color(Color32::from_rgb(74, 222, 128)).size(10.5));
                    if let Some(n) = note {
                        ui.label(RichText::new(n).color(fg_dim).size(10.0));
                    }
                } else if let RecorderStatus::Error(err) = recorder {
                    ui.label(RichText::new(format!("错误: {err}")).color(Color32::from_rgb(248, 113, 113)).size(10.5));
                }

                let mut cfg = rcfg.clone();
                let mut ch = false;
                ui.horizontal(|ui| {
                    ch |= ui.selectable_value(&mut cfg.source, RecordSourceKind::Picker, "选窗口/屏").changed();
                    ch |= ui.selectable_value(&mut cfg.source, RecordSourceKind::PrimaryMonitor, "主屏").changed();
                    ch |= ui.selectable_value(&mut cfg.source, RecordSourceKind::CustomRegion, "区域").changed();
                    ComboBox::from_id_salt("rec_res")
                        .selected_text(cfg.resolution.label())
                        .width(105.0)
                        .show_ui(ui, |ui| {
                            for r in [RecordResolution::Native, RecordResolution::Uhd4k, RecordResolution::Qhd2k, RecordResolution::Fhd1080p] {
                                ch |= ui.selectable_value(&mut cfg.resolution, r, r.label()).changed();
                            }
                        });
                    ch |= ui.selectable_value(&mut cfg.fps, 30, "30fps").changed();
                    ch |= ui.selectable_value(&mut cfg.fps, 60, "60fps").changed();
                });

                if cfg.source == RecordSourceKind::CustomRegion {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("X/Y/W/H:").color(fg_dim).size(10.0));
                        ch |= ui.add(egui::DragValue::new(&mut cfg.region_x).prefix("x:")).changed();
                        ch |= ui.add(egui::DragValue::new(&mut cfg.region_y).prefix("y:")).changed();
                        ch |= ui.add(egui::DragValue::new(&mut cfg.region_w).range(64..=7680).prefix("w:")).changed();
                        ch |= ui.add(egui::DragValue::new(&mut cfg.region_h).range(64..=4320).prefix("h:")).changed();
                    });
                }

                ui.horizontal(|ui| {
                    ch |= ui.checkbox(&mut cfg.prefer_hevc, "HEVC").changed();
                    ch |= ui.checkbox(&mut cfg.record_system_audio, "系统声").changed();
                    ch |= ui.checkbox(&mut cfg.record_mic, "麦克风").changed();
                    ch |= ui.checkbox(&mut cfg.mix_audio_tracks, "混音").changed();
                    ui.label(RichText::new("码率:").color(fg_dim).size(10.0));
                    ch |= ui.add(egui::DragValue::new(&mut cfg.bitrate_mbps).range(4..=120).suffix("M")).changed();
                });

                ui.horizontal(|ui| {
                    ui.label(RichText::new("倒计时:").color(fg_dim).size(10.0));
                    ch |= ui.add(egui::DragValue::new(&mut cfg.countdown_secs).range(0..=10).suffix("s")).changed();
                    ui.label(RichText::new("分段:").color(fg_dim).size(10.0));
                    ch |= ui.add(egui::DragValue::new(&mut cfg.split_minutes).range(0..=120).suffix("m")).changed();
                    ch |= ui.add(egui::DragValue::new(&mut cfg.split_max_mb).range(0..=10240).suffix("MB")).changed();
                    ui.label(RichText::new("回放:").color(fg_dim).size(10.0));
                    ch |= ui.add(egui::DragValue::new(&mut cfg.replay_buffer_secs).range(30..=60).suffix("s")).changed();
                });

                if ch && let Ok(mut s) = self.shared.lock() {
                    s.config.recorder = cfg;
                    let _ = save_config(&s.config);
                }

                ui.horizontal(|ui| {
                    if ui.button("开始录制 (Ctrl+Shift+R)").clicked() {
                        let _ = self.recorder_tx.send(RecorderCmd::Start);
                    }
                    if ui.small_button(if replay_active { "停回放" } else { "开即时回放" }).clicked() {
                        let _ = self.recorder_tx.send(RecorderCmd::ToggleReplayBuffer);
                    }
                    if replay_active && ui.small_button("存回放 (Ctrl+Shift+S)").clicked() {
                        let _ = self.recorder_tx.send(RecorderCmd::SaveInstantReplay);
                    }
                });
                ui.label(RichText::new(replay_status).color(fg_dim).size(10.0));
            }
            RecorderStatus::Picking => {
                ui.label(RichText::new("请在系统选择器中挑选屏幕或窗口...").color(accent));
            }
            RecorderStatus::Countdown { remaining_secs } => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("录制倒计时: {remaining_secs} 秒...")).color(fg).size(14.0));
                    if ui.small_button("取消").clicked() {
                        let _ = self.recorder_tx.send(RecorderCmd::Stop);
                    }
                });
            }
            RecorderStatus::Recording {
                started_at,
                width,
                height,
                fps,
                bitrate_mbps,
                paused,
                codec_label,
                audio_summary,
                mic_muted,
                segments_done,
                estimated_mb,
                ..
            } => {
                let s = started_at.elapsed().as_secs();
                ui.label(
                    RichText::new(format!(
                        "{} {:02}:{:02} · {}x{}@{} · {bitrate_mbps}Mbps · {:.1} MB · 分片 {segments_done}",
                        if *paused { "已暂停" } else { "录制中" },
                        s / 60,
                        s % 60,
                        width,
                        height,
                        fps,
                        estimated_mb
                    ))
                    .color(if *paused { Color32::from_rgb(250, 204, 21) } else { Color32::from_rgb(248, 113, 113) })
                    .size(12.0),
                );
                ui.label(RichText::new(format!("{codec_label} · {audio_summary}")).color(fg_dim).size(10.5));
                ui.horizontal(|ui| {
                    if ui.button(if *paused { "继续 (P)" } else { "暂停 (P)" }).clicked() {
                        let _ = self.recorder_tx.send(RecorderCmd::TogglePause);
                    }
                    if ui.button(if *mic_muted { "解除静音 (M)" } else { "静音麦 (M)" }).clicked() {
                        let _ = self.recorder_tx.send(RecorderCmd::ToggleMicMute);
                    }
                    if ui.button("停止 (R)").clicked() {
                        let _ = self.recorder_tx.send(RecorderCmd::Stop);
                    }
                });
            }
            RecorderStatus::Muxing { .. } => {
                ui.label(RichText::new("正在合并分片与音轨 MP4...").color(accent));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_clipboard_tab(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        items: &[crate::state::ClipEntry],
        ccfg: &crate::config::ClipboardConfig,
        status: &str,
        fg: Color32,
        fg_dim: Color32,
        accent: Color32,
    ) {
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.clip_search).hint_text("搜索剪贴板...").desired_width(135.0));
            ui.selectable_value(&mut self.clip_filter, None, "全部");
            ui.selectable_value(&mut self.clip_filter, Some(ClipKind::Text), "文本");
            ui.selectable_value(&mut self.clip_filter, Some(ClipKind::Image), "图片");
            ui.selectable_value(&mut self.clip_filter, Some(ClipKind::Files), "文件");
            if ui.small_button(if ccfg.enabled { "暂停" } else { "恢复" }).clicked() {
                let _ = self.clip_tx.send(ClipboardCmd::ToggleEnabled);
            }
            if ui.small_button("清空").clicked() {
                let _ = self.clip_tx.send(ClipboardCmd::ClearAll);
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{status} · 按数字键 1-9 直接粘贴 · 共 {} 条", items.len())).color(fg_dim).size(10.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut ret = ccfg.retention;
                let mut ch = false;
                ch |= ui.selectable_value(&mut ret, ClipRetention::Forever, "永久").changed();
                ch |= ui.selectable_value(&mut ret, ClipRetention::Days30, "30天").changed();
                ch |= ui.selectable_value(&mut ret, ClipRetention::Days7, "7天").changed();
                if ch && let Ok(mut s) = self.shared.lock() {
                    s.config.clipboard.retention = ret;
                    let _ = save_config(&s.config);
                    let _ = self.clip_tx.send(ClipboardCmd::ApplyRetention);
                }
            });
        });

        let q = self.clip_search.trim().to_lowercase();
        let filtered: Vec<_> = items
            .iter()
            .filter(|e| self.clip_filter.is_none_or(|k| e.kind == k))
            .filter(|e| {
                q.is_empty()
                    || e.preview.to_lowercase().contains(&q)
                    || e.payload.to_lowercase().contains(&q)
            })
            .take(50)
            .cloned()
            .collect();

        egui::ScrollArea::vertical().max_height(215.0).show(ui, |ui| {
            for (idx, item) in filtered.iter().enumerate() {
                ui.horizontal(|ui| {
                    let key_hint = if idx < 9 { format!("[{}]", idx + 1) } else { "   ".to_string() };
                    ui.label(RichText::new(key_hint).color(accent).size(10.5));
                    if item.kind == ClipKind::Image
                        && let Some(tex) = self.ensure_clip_thumb(ctx, &item.id, &item.payload)
                    {
                        ui.add(egui::Image::new(tex).fit_to_exact_size(egui::vec2(42.0, 28.0)));
                    }
                    let prefix = if item.pinned { "📌 " } else { "" };
                    let mask_tag = if item.masked { " [已脱敏]" } else { "" };
                    let resp = ui.add(
                        egui::Label::new(
                            RichText::new(format!("{prefix}{}{mask_tag}", truncate_chars(&item.preview, 44)))
                                .color(fg)
                                .size(11.5),
                        )
                        .sense(Sense::click()),
                    );
                    if resp.clicked() {
                        let _ = self.clip_tx.send(ClipboardCmd::PasteIndex {
                            entry_id: item.id.clone(),
                            target_hwnd: self.prev_foreground_hwnd,
                        });
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("删").clicked() {
                            let _ = self.clip_tx.send(ClipboardCmd::Delete(item.id.clone()));
                        }
                        if ui.small_button(if item.pinned { "取消顶" } else { "置顶" }).clicked() {
                            let _ = self.clip_tx.send(ClipboardCmd::TogglePin(item.id.clone()));
                        }
                    });
                });
                ui.separator();
            }
        });
    }

    fn render_settings_tab(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        cfg: &crate::config::AppConfig,
        hotkey_status: &str,
        fg: Color32,
        fg_dim: Color32,
    ) {
        let mut next = cfg.clone();
        let mut changed = false;

        egui::ScrollArea::vertical().max_height(255.0).show(ui, |ui| {
            ui.label(RichText::new("外观与交互").color(fg).size(12.0));
            ui.horizontal(|ui| {
                changed |= ui.selectable_value(&mut next.appearance.theme, ThemeMode::Dark, "深色").changed();
                changed |= ui.selectable_value(&mut next.appearance.theme, ThemeMode::Light, "浅色").changed();
                changed |= ui.selectable_value(&mut next.appearance.theme, ThemeMode::System, "跟随系统").changed();
                ui.label(RichText::new("帧率:").color(fg_dim).size(10.5));
                changed |= ui.selectable_value(&mut next.appearance.target_hz, 60, "60Hz").changed();
                changed |= ui.selectable_value(&mut next.appearance.target_hz, 120, "120Hz").changed();
                changed |= ui.selectable_value(&mut next.appearance.target_hz, 144, "144Hz").changed();
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("圆角").color(fg_dim).size(10.5));
                changed |= ui.add(Slider::new(&mut next.appearance.corner_radius, 8..=24)).changed();
                ui.label(RichText::new("阴影").color(fg_dim).size(10.5));
                changed |= ui.add(Slider::new(&mut next.appearance.shadow_blur, 0..=32)).changed();
            });
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut next.appearance.docked_to_edge, "贴边吸附").changed();
                changed |= ui.checkbox(&mut next.appearance.hover_expand, "悬停展开").changed();
                changed |= ui.checkbox(&mut next.appearance.pin_on_hover, "悬停置顶").changed();
                if ui.checkbox(&mut next.appearance.mouse_passthrough, "鼠标穿透").changed() {
                    changed = true;
                    ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(next.appearance.mouse_passthrough));
                }
            });

            // 6.2 & 6.3 九点吸附与多屏切换
            ui.horizontal(|ui| {
                if ui.small_button("刷新显示器").clicked() {
                    self.monitors = list_monitors();
                }
                let mc = self.monitors.len().max(1);
                for idx in 0..mc {
                    let dpi = self.monitors.get(idx).map(|m| m.dpi).unwrap_or(96);
                    if ui.selectable_value(&mut next.appearance.monitor_index, idx, format!("屏{}({dpi}DPI)", idx + 1)).changed() {
                        changed = true;
                        self.positioned = false;
                    }
                }
            });
            ui.horizontal(|ui| {
                for (a, lbl) in [
                    (SnapAnchor::TopLeft, "左上"), (SnapAnchor::TopCenter, "中上"), (SnapAnchor::TopRight, "右上"),
                    (SnapAnchor::MiddleLeft, "左中"), (SnapAnchor::Center, "居中"), (SnapAnchor::MiddleRight, "右中"),
                    (SnapAnchor::BottomLeft, "左下"), (SnapAnchor::BottomCenter, "中下"), (SnapAnchor::BottomRight, "右下"),
                ] {
                    if ui.selectable_value(&mut next.appearance.anchor, a, lbl).changed() {
                        changed = true;
                        self.positioned = false;
                    }
                }
            });

            ui.separator();
            ui.label(RichText::new("场景、续播与隐私").color(fg).size(12.0));
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut next.media.auto_resume_on_exit, "退出游戏/剪辑自动续播").changed();
                changed |= ui.checkbox(&mut next.scene.auto_hide_in_fullscreen, "全屏游戏隐藏胶囊").changed();
                changed |= ui.checkbox(&mut next.clipboard.mask_sensitive, "剪贴板脱敏").changed();
                if ui.checkbox(&mut next.appearance.autostart, "开机自启").changed() {
                    changed = true;
                    let _ = set_autostart_registry(next.appearance.autostart);
                }
            });

            // 高级白名单添加
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.game_proc_draft).hint_text("游戏进程.exe").desired_width(110.0));
                if ui.small_button("+游戏").clicked() && !self.game_proc_draft.trim().is_empty() {
                    next.scene.game_processes.push(self.game_proc_draft.trim().to_lowercase());
                    self.game_proc_draft.clear();
                    changed = true;
                }
                ui.add(egui::TextEdit::singleline(&mut self.interrupt_proc_draft).hint_text("打断进程.exe").desired_width(110.0));
                if ui.small_button("+打断").clicked() && !self.interrupt_proc_draft.trim().is_empty() {
                    next.media.interrupt_processes.push(self.interrupt_proc_draft.trim().to_lowercase());
                    self.interrupt_proc_draft.clear();
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.clip_excl_draft).hint_text("排除剪贴板.exe").desired_width(110.0));
                if ui.small_button("+排除").clicked() && !self.clip_excl_draft.trim().is_empty() {
                    next.clipboard.excluded_apps.push(self.clip_excl_draft.trim().to_lowercase());
                    self.clip_excl_draft.clear();
                    changed = true;
                }
                ui.add(egui::TextEdit::singleline(&mut self.lrc_dir_draft).hint_text("本地.lrc目录").desired_width(110.0));
                if ui.small_button("+歌词目录").clicked() && !self.lrc_dir_draft.trim().is_empty() {
                    next.media.local_lrc_dirs.push(self.lrc_dir_draft.trim().to_string());
                    self.lrc_dir_draft.clear();
                    changed = true;
                    let _ = self.media_tx.send(MediaCmd::ReloadConfig);
                }
            });

            // 汇率锁定与付费源扩展位
            ui.separator();
            ui.label(RichText::new("汇率锁定 / 付费实时源 / 币种").color(fg).size(12.0));
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.fx_lock_code).hint_text("币种").desired_width(50.0));
                ui.add(egui::TextEdit::singleline(&mut self.fx_lock_val).hint_text("1 USD = ?").desired_width(70.0));
                if ui.small_button("锁定").clicked() && !self.fx_lock_val.trim().is_empty() {
                    next.fx.locked_rates.insert(self.fx_lock_code.trim().to_uppercase(), self.fx_lock_val.trim().to_string());
                    changed = true;
                }
                if ui.small_button("解锁").clicked() {
                    next.fx.locked_rates.remove(&self.fx_lock_code.trim().to_uppercase());
                    changed = true;
                }
                ui.add(egui::TextEdit::singleline(&mut self.fx_new_currency).hint_text("新币种如TWD").desired_width(75.0));
                if ui.small_button("+币种").clicked() && !self.fx_new_currency.trim().is_empty() {
                    let c = self.fx_new_currency.trim().to_uppercase();
                    if !next.fx.currencies.contains(&c) {
                        next.fx.currencies.push(c);
                        changed = true;
                    }
                    self.fx_new_currency.clear();
                }
            });
            ui.horizontal(|ui| {
                changed |= ui.add(egui::TextEdit::singleline(&mut next.fx.paid_endpoint).hint_text("付费汇率 Endpoint").desired_width(210.0)).changed();
                changed |= ui.add(egui::TextEdit::singleline(&mut next.fx.paid_api_key).hint_text("API Key").password(true).desired_width(120.0)).changed();
            });

            ui.horizontal(|ui| {
                ui.label(RichText::new("ffmpeg路径(可选):").color(fg_dim).size(10.5));
                changed |= ui.add(egui::TextEdit::singleline(&mut next.recorder.ffmpeg_path).hint_text("留空则使用 PATH 中的 ffmpeg").desired_width(240.0)).changed();
            });

            // 6.8 快捷键总表
            ui.separator();
            ui.label(RichText::new(format!("快捷键总表 · {hotkey_status}")).color(fg).size(12.0));
            for &(k, desc) in hotkey_table() {
                ui.label(RichText::new(format!("{k:<18}  {desc}")).color(fg_dim).size(10.5));
            }

            // 6.8 配置导入导出
            ui.separator();
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.config_io_path).desired_width(280.0));
                if ui.small_button("导出").clicked() {
                    self.config_io_msg = match export_config(&next, &self.config_io_path) {
                        Ok(()) => "配置已导出".to_string(),
                        Err(e) => e,
                    };
                }
                if ui.small_button("导入").clicked() {
                    match import_config(&self.config_io_path) {
                        Ok(imported) => {
                            next = imported;
                            changed = true;
                            self.positioned = false;
                            self.config_io_msg = "配置已导入".to_string();
                        }
                        Err(e) => self.config_io_msg = e,
                    }
                }
            });
            if !self.config_io_msg.is_empty() {
                ui.label(RichText::new(&self.config_io_msg).color(fg_dim).size(10.5));
            }
        });

        if changed && let Ok(mut s) = self.shared.lock() {
            s.config = next;
            let _ = save_config(&s.config);
        }
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

fn clamp_two_lines(text: &str, chars_per_line: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > 2 {
        format!("{}\n{}…", truncate_chars(lines[0], chars_per_line), truncate_chars(lines[1], chars_per_line))
    } else {
        truncate_chars(text, chars_per_line * 2)
    }
}

fn fmt_ms(ms: i64) -> String {
    let secs = (ms.max(0) / 1000) as u64;
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// 2.7 安全关键词高亮（无 HTML 注入）
fn build_highlighted_job(text: &str, keywords: &[String], fg: Color32, is_dark: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal = TextFormat {
        font_id: FontId::proportional(11.0),
        color: fg,
        ..Default::default()
    };
    let hi = TextFormat {
        font_id: FontId::proportional(11.0),
        color: if is_dark { Color32::from_rgb(254, 240, 138) } else { Color32::from_rgb(146, 64, 14) },
        background: if is_dark {
            Color32::from_rgba_unmultiplied(161, 98, 7, 130)
        } else {
            Color32::from_rgb(254, 240, 138)
        },
        ..Default::default()
    };

    let active_kws: Vec<&str> = keywords
        .iter()
        .map(|k| k.trim())
        .filter(|k| !k.is_empty())
        .collect();
    if active_kws.is_empty() {
        job.append(text, 0.0, normal);
        return job;
    }

    let mut pos = 0;
    while pos < text.len() {
        let slice = &text[pos..];
        let mut best: Option<(usize, usize)> = None;
        for kw in &active_kws {
            if let Some(rel) = slice.find(kw) {
                if best.is_none_or(|(b_start, _)| rel < b_start) {
                    best = Some((rel, kw.len()));
                }
            }
        }
        if let Some((start, len)) = best {
            if start > 0 {
                job.append(&slice[..start], 0.0, normal.clone());
            }
            job.append(&slice[start..start + len], 0.0, hi.clone());
            pos += start + len;
        } else {
            job.append(slice, 0.0, normal.clone());
            break;
        }
    }
    job
}

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::state::SharedState;
use crate::win_util::{
    inspect_foreground_window, is_system_fullscreen_notification_state, system_uses_dark_theme,
};

/// 7.1 - 7.5 场景判定：500ms 内隐藏胶囊，全屏退出后 1 秒内恢复，后台进程与录制绝不中断
pub fn run_scene_watcher(shared: Arc<Mutex<SharedState>>, ctx: egui::Context) {
    let mut last_theme_check = Instant::now() - Duration::from_secs(10);

    loop {
        if last_theme_check.elapsed() >= Duration::from_secs(5) {
            last_theme_check = Instant::now();
            let dark = system_uses_dark_theme();
            if let Ok(mut s) = shared.lock()
                && s.system_dark_theme != dark
            {
                s.system_dark_theme = dark;
                ctx.request_repaint();
            }
        }

        let (enabled, game_list) = shared
            .lock()
            .map(|s| {
                (
                    s.config.scene.auto_hide_in_fullscreen,
                    s.config.scene.game_processes.clone(),
                )
            })
            .unwrap_or((true, Vec::new()));

        let mut detected_reason: Option<String> = None;

        if enabled {
            if let Some(sys_reason) = is_system_fullscreen_notification_state() {
                detected_reason = Some(sys_reason.to_string());
            } else if let Some(fg) = inspect_foreground_window()
                && !fg.is_self
                && !fg.is_iconic
            {
                let in_whitelist = game_list.iter().any(|g| {
                    let gl = g.trim().to_lowercase();
                    !gl.is_empty() && fg.exe_name == gl
                });
                if in_whitelist && fg.covers_monitor {
                    detected_reason = Some(format!("游戏全屏 ({})", fg.exe_name));
                } else if fg.is_borderless && fg.covers_monitor {
                    detected_reason = Some(format!("无边框全屏 ({})", fg.exe_name));
                }
            }
        }

        let mut should_repaint = false;
        if let Ok(mut s) = shared.lock() {
            let now = Instant::now();
            if let Some(reason) = detected_reason {
                s.scene.cleared_since = None;
                let since = *s.scene.detected_since.get_or_insert(now);
                // 要求：触发后 500ms 内隐藏（这里 >= 250ms 确认防瞬切抖动）
                if !s.scene.is_fullscreen_or_game && since.elapsed() >= Duration::from_millis(250) {
                    s.scene.is_fullscreen_or_game = true;
                    s.scene.reason = reason;
                    should_repaint = true;
                }
            } else {
                s.scene.detected_since = None;
                let since = *s.scene.cleared_since.get_or_insert(now);
                // 要求：全屏结束后 1 秒内自动恢复（这里 >= 750ms）
                if s.scene.is_fullscreen_or_game && since.elapsed() >= Duration::from_millis(750) {
                    s.scene.is_fullscreen_or_game = false;
                    s.scene.reason.clear();
                    s.scene.peek_until = None;
                    should_repaint = true;
                }
            }
        }

        if should_repaint {
            ctx.request_repaint();
        }
        thread::sleep(Duration::from_millis(200));
    }
}

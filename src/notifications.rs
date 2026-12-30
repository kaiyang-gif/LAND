use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{Local, NaiveTime, Timelike};
use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use crate::config::{NotificationConfig, data_dir};
use crate::state::{NotificationCmd, NotificationItem, SharedState};
use crate::win_util::open_shell_target;

fn history_path() -> PathBuf {
    data_dir().join("notifications.json")
}

fn load_history() -> Vec<NotificationItem> {
    std::fs::read_to_string(history_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_history(items: &[NotificationItem]) {
    let slice = if items.len() > 500 {
        &items[..500]
    } else {
        items
    };
    if let Ok(json) = serde_json::to_string_pretty(slice) {
        let p = history_path();
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(tmp, p);
        }
    }
}

/// 2.1 实时识别微信、QQ、钉钉，也保留其余系统通知以支持过滤与隐私勾选
fn classify_app(display_name: &str, aumid: &str) -> (String, String) {
    let low = format!("{display_name} {aumid}").to_lowercase();
    if low.contains("wechat") || low.contains("weixin") || display_name.contains("微信") {
        ("wechat".to_string(), "微信".to_string())
    } else if low.contains("qq") || low.contains("tim") {
        ("qq".to_string(), "QQ".to_string())
    } else if low.contains("dingtalk") || low.contains("dingding") || display_name.contains("钉钉") {
        ("dingtalk".to_string(), "钉钉".to_string())
    } else {
        let clean = if display_name.trim().is_empty() {
            aumid.to_string()
        } else {
            display_name.to_string()
        };
        (clean.to_lowercase(), clean)
    }
}

fn in_dnd_window(cfg: &NotificationConfig) -> bool {
    if !cfg.dnd_enabled {
        return false;
    }
    let Ok(start) = NaiveTime::parse_from_str(cfg.dnd_start.trim(), "%H:%M") else {
        return false;
    };
    let Ok(end) = NaiveTime::parse_from_str(cfg.dnd_end.trim(), "%H:%M") else {
        return false;
    };
    let now_t = Local::now().time();
    let cur = NaiveTime::from_hms_opt(now_t.hour(), now_t.minute(), 0).unwrap_or(start);
    if start <= end {
        cur >= start && cur <= end
    } else {
        cur >= start || cur <= end
    }
}

fn passes_filters(app_key: &str, app_name: &str, cfg: &NotificationConfig) -> bool {
    let key_l = app_key.to_lowercase();
    let name_l = app_name.to_lowercase();
    for b in &cfg.blacklist_apps {
        let bl = b.trim().to_lowercase();
        if !bl.is_empty() && (key_l.contains(&bl) || name_l.contains(&bl)) {
            return false;
        }
    }
    if !cfg.whitelist_apps.is_empty() {
        let matched = cfg.whitelist_apps.iter().any(|w| {
            let wl = w.trim().to_lowercase();
            !wl.is_empty() && (key_l.contains(&wl) || name_l.contains(&wl))
        });
        if !matched {
            return false;
        }
    }
    true
}

fn launch_client(aumid: &str, app_key: &str) {
    if !aumid.trim().is_empty() {
        open_shell_target(&format!("shell:AppsFolder\\{aumid}"));
        return;
    }
    match app_key {
        "wechat" => open_shell_target("weixin://"),
        "qq" => open_shell_target("tencent://"),
        "dingtalk" => open_shell_target("dingtalk://"),
        _ => {}
    }
}

pub fn run_notification_worker(
    shared: Arc<Mutex<SharedState>>,
    cmd_rx: Receiver<NotificationCmd>,
    ctx: egui::Context,
) {
    let hist = load_history();
    if let Ok(mut s) = shared.lock() {
        s.notifications = hist;
    }

    let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let should_uninit = com_hr.is_ok();

    run_inner(&shared, &cmd_rx, &ctx);

    if should_uninit {
        unsafe { CoUninitialize() };
    }
}

fn run_inner(
    shared: &Arc<Mutex<SharedState>>,
    cmd_rx: &Receiver<NotificationCmd>,
    ctx: &egui::Context,
) {
    let listener = match UserNotificationListener::Current() {
        Ok(l) => l,
        Err(e) => {
            if let Ok(mut s) = shared.lock() {
                s.notification_status = format!("无法获取通知监听器 (需签名打包/MSIX): {e}");
            }
            ctx.request_repaint();
            while let Ok(cmd) = cmd_rx.recv() {
                handle_cmd_without_listener(shared, cmd);
                ctx.request_repaint();
            }
            return;
        }
    };

    match listener.RequestAccessAsync().and_then(|op| op.join()) {
        Ok(UserNotificationListenerAccessStatus::Allowed) => {
            if let Ok(mut s) = shared.lock() {
                s.notification_status = "已连接系统通知（微信 / QQ / 钉钉）".to_string();
            }
        }
        Ok(other) => {
            if let Ok(mut s) = shared.lock() {
                s.notification_status = format!(
                    "未获通知访问授权 ({other:?})：请在系统设置手动放行，或完成 MSIX Sparse Package 签名注册"
                );
            }
            ctx.request_repaint();
            while let Ok(cmd) = cmd_rx.recv() {
                handle_cmd_without_listener(shared, cmd);
                ctx.request_repaint();
            }
            return;
        }
        Err(e) => {
            if let Ok(mut s) = shared.lock() {
                s.notification_status =
                    format!("请求通知权限失败 (请确认已签名打包并允许访问): {e}");
            }
            ctx.request_repaint();
            while let Ok(cmd) = cmd_rx.recv() {
                handle_cmd_without_listener(shared, cmd);
                ctx.request_repaint();
            }
            return;
        }
    }
    ctx.request_repaint();

    let Ok(toast_binding_name) = KnownNotificationBindings::ToastGeneric() else {
        return;
    };

    let mut seen_ids: HashSet<u32> = HashSet::new();
    let mut first_poll = true;

    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                NotificationCmd::RemoveFromActionCenter(id) => {
                    let _ = listener.RemoveNotification(id);
                    if let Ok(mut s) = shared.lock() {
                        s.active_toast_ids.retain(|&x| x != id);
                        if let Some(n) = s.notifications.iter_mut().find(|n| n.id == id) {
                            n.dismissed = true;
                        }
                        save_history(&s.notifications);
                    }
                    ctx.request_repaint();
                }
                NotificationCmd::OpenClient { aumid, app_key } => {
                    launch_client(&aumid, &app_key);
                }
                NotificationCmd::ClearHistory => {
                    if let Ok(mut s) = shared.lock() {
                        s.notifications.clear();
                        s.active_toast_ids.clear();
                        save_history(&s.notifications);
                    }
                    ctx.request_repaint();
                }
            }
        }

        if let Ok(op) = listener.GetNotificationsAsync(NotificationKinds::Toast)
            && let Ok(notifs) = op.join()
        {
            let count = notifs.Size().unwrap_or(0);
            let mut new_items = Vec::new();
            let cfg = shared
                .lock()
                .map(|s| s.config.notifications.clone())
                .unwrap_or_default();

            for i in 0..count {
                let Ok(notif) = notifs.GetAt(i) else { continue };
                let Ok(id) = notif.Id() else { continue };
                if seen_ids.contains(&id) {
                    continue;
                }
                seen_ids.insert(id);
                if first_poll {
                    continue;
                }

                let app_info = notif.AppInfo().ok();
                let app_display = app_info
                    .as_ref()
                    .and_then(|a| a.DisplayInfo().ok())
                    .and_then(|d| d.DisplayName().ok())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let aumid = app_info
                    .as_ref()
                    .and_then(|a| a.AppUserModelId().ok())
                    .map(|s| s.to_string())
                    .unwrap_or_default();

                let (app_key, app_name) = classify_app(&app_display, &aumid);
                if !passes_filters(&app_key, &app_name, &cfg) {
                    continue;
                }

                let Ok(visual) = notif.Notification().and_then(|n| n.Visual()) else {
                    continue;
                };
                let Ok(binding) = visual.GetBinding(&toast_binding_name) else {
                    continue;
                };
                let Ok(elements) = binding.GetTextElements() else {
                    continue;
                };

                let len = elements.Size().unwrap_or(0);
                if len == 0 {
                    continue;
                }
                let title = elements
                    .GetAt(0)
                    .and_then(|e| e.Text())
                    .map(|t| t.to_string())
                    .unwrap_or_default();

                let mut body_parts = Vec::new();
                for j in 1..len {
                    if let Ok(t) = elements.GetAt(j).and_then(|e| e.Text()) {
                        let txt = t.to_string();
                        if !txt.trim().is_empty() {
                            body_parts.push(txt);
                        }
                    }
                }
                let body = body_parts.join("\n");

                let ts_unix = notif
                    .CreationTime()
                    .map(|dt| (dt.UniversalTime / 10_000_000) - 11_644_473_600)
                    .unwrap_or_else(|_| chrono::Utc::now().timestamp());
                let time_label = chrono::DateTime::from_timestamp(ts_unix, 0)
                    .map(|u| u.with_timezone(&Local).format("%H:%M").to_string())
                    .unwrap_or_else(|| Local::now().format("%H:%M").to_string());

                new_items.push(NotificationItem {
                    id,
                    app_key,
                    app_name,
                    aumid,
                    title,
                    body,
                    timestamp_unix: ts_unix,
                    time_label,
                    dismissed: false,
                });
            }

            first_poll = false;
            if !new_items.is_empty() {
                let dnd = in_dnd_window(&cfg);
                if let Ok(mut s) = shared.lock() {
                    for item in new_items {
                        if !dnd {
                            s.active_toast_ids.insert(0, item.id);
                        }
                        s.notifications.insert(0, item);
                    }
                    s.notifications.truncate(500);
                    if !dnd {
                        s.last_toast_activity = Some(Instant::now());
                    }
                    save_history(&s.notifications);
                }
                ctx.request_repaint();
            }
        }

        if let Ok(mut s) = shared.lock() {
            let timeout = Duration::from_secs(s.config.notifications.auto_hide_secs.max(3));
            if !s.active_toast_ids.is_empty()
                && s.last_toast_activity
                    .map(|t| t.elapsed() >= timeout)
                    .unwrap_or(false)
            {
                s.active_toast_ids.clear();
                ctx.request_repaint();
            }
        }

        thread::sleep(Duration::from_secs(1));
    }
}

fn handle_cmd_without_listener(shared: &Arc<Mutex<SharedState>>, cmd: NotificationCmd) {
    match cmd {
        NotificationCmd::RemoveFromActionCenter(id) => {
            if let Ok(mut s) = shared.lock() {
                s.active_toast_ids.retain(|&x| x != id);
                if let Some(n) = s.notifications.iter_mut().find(|n| n.id == id) {
                    n.dismissed = true;
                }
                save_history(&s.notifications);
            }
        }
        NotificationCmd::OpenClient { aumid, app_key } => {
            launch_client(&aumid, &app_key);
        }
        NotificationCmd::ClearHistory => {
            if let Ok(mut s) = shared.lock() {
                s.notifications.clear();
                s.active_toast_ids.clear();
                save_history(&s.notifications);
            }
        }
    }
}

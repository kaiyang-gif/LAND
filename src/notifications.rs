use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use crate::state::{ChatToast, SharedState};

fn detect_chat_app(display_name: &str) -> Option<&'static str> {
    let lower = display_name.to_lowercase();
    if lower.contains("wechat") || lower.contains("weixin") || display_name.contains("微信") {
        Some("微信")
    } else if lower.contains("qq") || lower.contains("tim") {
        Some("QQ")
    } else {
        None
    }
}

pub fn run_notification_worker(shared: Arc<Mutex<SharedState>>, ctx: egui::Context) {
    let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let should_uninit = com_hr.is_ok();

    let result = run_notification_inner(&shared, &ctx);
    let _ = result;

    if should_uninit {
        unsafe { CoUninitialize() };
    }
}

fn run_notification_inner(shared: &Arc<Mutex<SharedState>>, ctx: &egui::Context) -> Result<(), ()> {
    let listener = match UserNotificationListener::Current() {
        Ok(l) => l,
        Err(e) => {
            if let Ok(mut s) = shared.lock() {
                s.notification_status = format!("无法获取通知监听器: {e}");
            }
            ctx.request_repaint();
            return Err(());
        }
    };

    let status = listener.RequestAccessAsync().and_then(|op| op.join());
    match status {
        Ok(UserNotificationListenerAccessStatus::Allowed) => {
            if let Ok(mut s) = shared.lock() {
                s.notification_status = "已连接系统通知（微信 / QQ）".to_string();
            }
            ctx.request_repaint();
        }
        Ok(other) => {
            if let Ok(mut s) = shared.lock() {
                s.notification_status = format!(
                    "未授予通知读取权限 ({other:?})，请在 Windows 隐私设置中允许通知访问，或打包 MSIX Sparse Package 签名运行"
                );
            }
            ctx.request_repaint();
            return Err(());
        }
        Err(e) => {
            if let Ok(mut s) = shared.lock() {
                s.notification_status = format!("请求通知权限失败: {e}");
            }
            ctx.request_repaint();
            return Err(());
        }
    }

    let toast_binding_name = match KnownNotificationBindings::ToastGeneric() {
        Ok(name) => name,
        Err(_) => return Err(()),
    };

    let mut seen_ids: HashSet<u32> = HashSet::new();
    let mut first_poll = true;

    loop {
        if let Ok(op) = listener.GetNotificationsAsync(NotificationKinds::Toast)
            && let Ok(notifs) = op.join()
        {
            let count = notifs.Size().unwrap_or(0);
            let mut new_toasts = Vec::new();

            for i in 0..count {
                let Ok(notif) = notifs.GetAt(i) else { continue };
                let Ok(id) = notif.Id() else { continue };

                if seen_ids.contains(&id) {
                    continue;
                }
                seen_ids.insert(id);

                // 首次轮询仅建立历史去重集合
                if first_poll {
                    continue;
                }

                let app_display = notif
                    .AppInfo()
                    .and_then(|a| a.DisplayInfo())
                    .and_then(|d| d.DisplayName())
                    .map(|s| s.to_string())
                    .unwrap_or_default();

                let Some(app_label) = detect_chat_app(&app_display) else {
                    continue;
                };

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

                let sender = elements
                    .GetAt(0)
                    .and_then(|e| e.Text())
                    .map(|t| t.to_string())
                    .unwrap_or_else(|_| app_label.to_string());

                let mut body_parts = Vec::new();
                for j in 1..len {
                    if let Ok(t) = elements.GetAt(j).and_then(|e| e.Text()) {
                        let s = t.to_string();
                        if !s.is_empty() {
                            body_parts.push(s);
                        }
                    }
                }
                let body = body_parts.join(" · ");

                new_toasts.push(ChatToast {
                    id,
                    app: app_label.to_string(),
                    sender,
                    body,
                    received_at: Instant::now(),
                });
            }

            first_poll = false;

            if !new_toasts.is_empty() {
                if let Ok(mut s) = shared.lock() {
                    for t in new_toasts {
                        s.latest_toast = Some(t.clone());
                        s.toast_history.insert(0, t);
                    }
                    s.toast_history.truncate(20);
                }
                ctx.request_repaint();
            }
        }

        thread::sleep(Duration::from_secs(1));
    }
}

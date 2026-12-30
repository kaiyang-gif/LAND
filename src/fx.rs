use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::Notify;

use crate::state::SharedState;

#[derive(Debug, Deserialize)]
struct ErApiResponse {
    result: String,
    #[serde(default)]
    time_last_update_utc: String,
    rates: HashMap<String, f64>,
}

pub async fn run_fx_worker(
    shared: Arc<Mutex<SharedState>>,
    refresh_notify: Arc<Notify>,
    ctx: egui::Context,
) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    loop {
        match client
            .get("https://open.er-api.com/v6/latest/USD")
            .send()
            .await
        {
            Ok(resp) => match resp.json::<ErApiResponse>().await {
                Ok(data) if data.result == "success" => {
                    if let Ok(mut s) = shared.lock() {
                        s.fx.rates = data.rates;
                        s.fx.last_updated = if data.time_last_update_utc.is_empty() {
                            "刚刚更新".to_string()
                        } else {
                            data.time_last_update_utc
                        };
                        s.fx.error = None;
                    }
                }
                Ok(_) => {
                    if let Ok(mut s) = shared.lock() {
                        s.fx.error = Some("汇率接口返回异常状态".to_string());
                    }
                }
                Err(e) => {
                    if let Ok(mut s) = shared.lock() {
                        s.fx.error = Some(format!("解析汇率失败: {e}"));
                    }
                }
            },
            Err(e) => {
                if let Ok(mut s) = shared.lock() {
                    s.fx.error = Some(format!("网络请求失败: {e}"));
                }
            }
        }
        ctx.request_repaint();

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(600)) => {}
            _ = refresh_notify.notified() => {}
        }
    }
}

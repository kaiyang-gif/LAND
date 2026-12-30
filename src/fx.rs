use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Local;
use regex::Regex;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Notify;

use crate::config::{FxConfig, FxSourceKind, data_dir};
use crate::state::{FxState, SharedState};

/// 3.4 可插拔汇率数据源接口（付费实时源等均可实现此 trait 接入）
pub trait FxProvider: Send + Sync {
    fn label(&self) -> &'static str;
    fn fetch_rates_usd_base<'a>(
        &'a self,
        client: &'a reqwest::Client,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(HashMap<String, Decimal>, String), String>>
                + Send
                + 'a,
        >,
    >;
}

pub struct FreeDailyProvider;

impl FxProvider for FreeDailyProvider {
    fn label(&self) -> &'static str {
        "免费日更源 (open.er-api.com)"
    }

    fn fetch_rates_usd_base<'a>(
        &'a self,
        client: &'a reqwest::Client,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(HashMap<String, Decimal>, String), String>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let resp = client
                .get("https://open.er-api.com/v6/latest/USD")
                .send()
                .await
                .map_err(|e| format!("请求失败: {e}"))?;
            let text = resp.text().await.map_err(|e| format!("读取失败: {e}"))?;
            let val: Value =
                serde_json::from_str(&text).map_err(|e| format!("JSON解析失败: {e}"))?;
            if val.get("result").and_then(|v| v.as_str()) != Some("success") {
                return Err("接口返回异常状态".to_string());
            }
            let updated = val
                .get("time_last_update_utc")
                .and_then(|v| v.as_str())
                .unwrap_or("刚刚")
                .to_string();
            let mut rates = HashMap::new();
            if let Some(obj) = val.get("rates").and_then(|v| v.as_object()) {
                for (k, v) in obj {
                    if let Some(d) = value_to_decimal(v) {
                        rates.insert(k.to_uppercase(), d);
                    }
                }
            }
            rates.insert("USD".to_string(), Decimal::ONE);
            Ok((rates, updated))
        })
    }
}

/// 3.4 中国银行牌价解析器（现汇 / 现钞，以 100 外币折合人民币公布）
pub struct BocProvider {
    pub is_cash: bool,
}

impl FxProvider for BocProvider {
    fn label(&self) -> &'static str {
        if self.is_cash {
            "中国银行现钞卖出价 (boc.cn)"
        } else {
            "中国银行现汇卖出价 (boc.cn)"
        }
    }

    fn fetch_rates_usd_base<'a>(
        &'a self,
        client: &'a reqwest::Client,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(HashMap<String, Decimal>, String), String>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let resp = client
                .get("https://www.boc.cn/sourcedb/whpj/")
                .header("User-Agent", "Mozilla/5.0 WinIsland/0.3")
                .send()
                .await
                .map_err(|e| format!("中行牌价请求失败: {e}"))?;
            let html = resp
                .text()
                .await
                .map_err(|e| format!("读取中行页面失败: {e}"))?;

            let name_map = [
                ("美元", "USD"),
                ("日元", "JPY"),
                ("欧元", "EUR"),
                ("港币", "HKD"),
                ("英镑", "GBP"),
                ("新加坡元", "SGD"),
                ("澳大利亚元", "AUD"),
                ("加拿大元", "CAD"),
                ("瑞士法郎", "CHF"),
                ("韩国元", "KRW"),
                ("新台币", "TWD"),
            ];
            let tr_re = Regex::new(r"(?s)<tr[^>]*>(.*?)</tr>").unwrap();
            let td_re = Regex::new(r"(?s)<td[^>]*>(.*?)</td>").unwrap();
            let tag_re = Regex::new(r"<[^>]+>").unwrap();

            let mut cny_per_unit: HashMap<String, Decimal> = HashMap::new();
            let mut updated = Local::now().format("%Y-%m-%d %H:%M").to_string();
            let hundred = Decimal::from(100);
            let col_idx = if self.is_cash { 4 } else { 3 };

            for tr in tr_re.captures_iter(&html) {
                let row = &tr[1];
                let cells: Vec<String> = td_re
                    .captures_iter(row)
                    .map(|c| tag_re.replace_all(&c[1], "").trim().to_string())
                    .collect();
                if cells.len() < 7 {
                    continue;
                }
                for &(cn, code) in &name_map {
                    if cells[0].contains(cn)
                        && let Ok(val_100) = Decimal::from_str(&cells[col_idx])
                        && val_100 > Decimal::ZERO
                    {
                        cny_per_unit.insert(code.to_string(), val_100 / hundred);
                        if !cells[6].is_empty() {
                            updated = if cells.len() > 7 {
                                format!("{} {}", cells[6], cells[7])
                            } else {
                                cells[6].clone()
                            };
                        }
                    }
                }
            }

            let Some(&cny_per_usd) = cny_per_unit.get("USD") else {
                return Err("未能从中行页面解析到美元牌价（页面结构可能已变更）".to_string());
            };
            let mut usd_base = HashMap::new();
            usd_base.insert("USD".to_string(), Decimal::ONE);
            usd_base.insert("CNY".to_string(), cny_per_usd);
            for (code, per_unit_cny) in cny_per_unit {
                if code != "USD" && per_unit_cny > Decimal::ZERO {
                    usd_base.insert(code, cny_per_usd / per_unit_cny);
                }
            }
            Ok((usd_base, updated))
        })
    }
}

/// 3.4 付费实时源可插拔槽位
pub struct CustomPaidProvider {
    pub endpoint: String,
    pub api_key: String,
}

impl FxProvider for CustomPaidProvider {
    fn label(&self) -> &'static str {
        "自定义付费实时源"
    }

    fn fetch_rates_usd_base<'a>(
        &'a self,
        client: &'a reqwest::Client,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(HashMap<String, Decimal>, String), String>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            if self.endpoint.trim().is_empty() {
                return Err("尚未在设置中填写付费实时源 Endpoint".to_string());
            }
            let mut req = client.get(self.endpoint.trim());
            if !self.api_key.trim().is_empty() {
                req = req.bearer_auth(self.api_key.trim());
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("付费源请求失败: {e}"))?;
            let text = resp.text().await.map_err(|e| format!("读取响应失败: {e}"))?;
            let val: Value =
                serde_json::from_str(&text).map_err(|e| format!("JSON解析失败: {e}"))?;
            let rates_obj = val
                .get("rates")
                .or_else(|| val.get("conversion_rates"))
                .and_then(|v| v.as_object())
                .ok_or_else(|| "响应 JSON 中未找到 rates / conversion_rates 字段".to_string())?;
            let mut rates = HashMap::new();
            for (k, v) in rates_obj {
                if let Some(d) = value_to_decimal(v) {
                    rates.insert(k.to_uppercase(), d);
                }
            }
            rates.insert("USD".to_string(), Decimal::ONE);
            let ts = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
            Ok((rates, ts))
        })
    }
}

fn value_to_decimal(v: &Value) -> Option<Decimal> {
    match v {
        Value::Number(n) => Decimal::from_str(&n.to_string()).ok(),
        Value::String(s) => Decimal::from_str(s.trim()).ok(),
        _ => None,
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct FxCacheFile {
    source_label: String,
    last_updated: String,
    rates: HashMap<String, String>,
}

fn cache_path() -> PathBuf {
    data_dir().join("fx_cache.json")
}

fn load_fx_cache() -> Option<FxState> {
    let raw = std::fs::read_to_string(cache_path()).ok()?;
    let c: FxCacheFile = serde_json::from_str(&raw).ok()?;
    let mut rates = HashMap::new();
    for (k, v) in c.rates {
        if let Ok(d) = Decimal::from_str(&v) {
            rates.insert(k, d);
        }
    }
    if rates.is_empty() {
        return None;
    }
    Some(FxState {
        rates,
        source_label: format!("{} [离线缓存]", c.source_label),
        last_updated: c.last_updated,
        is_offline_cache: true,
        error: None,
    })
}

fn save_fx_cache(source_label: &str, last_updated: &str, rates: &HashMap<String, Decimal>) {
    let map: HashMap<String, String> = rates
        .iter()
        .map(|(k, v)| (k.clone(), v.to_string()))
        .collect();
    let payload = FxCacheFile {
        source_label: source_label.to_string(),
        last_updated: last_updated.to_string(),
        rates: map,
    };
    if let Ok(json) = serde_json::to_string_pretty(&payload) {
        let _ = std::fs::write(cache_path(), json);
    }
}

pub fn effective_rate(
    rates: &HashMap<String, Decimal>,
    locked: &HashMap<String, String>,
    code: &str,
) -> Option<Decimal> {
    let key = code.to_uppercase();
    if key == "USD" {
        return Some(Decimal::ONE);
    }
    if let Some(s) = locked.get(&key)
        && let Ok(d) = Decimal::from_str(s.trim())
        && d > Decimal::ZERO
    {
        return Some(d);
    }
    rates.get(&key).copied()
}

pub async fn run_fx_worker(
    shared: Arc<Mutex<SharedState>>,
    refresh_notify: Arc<Notify>,
    ctx: egui::Context,
) {
    if let Some(cached) = load_fx_cache()
        && let Ok(mut s) = shared.lock()
    {
        s.fx = cached;
    }
    ctx.request_repaint();

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    loop {
        let fx_cfg: FxConfig = shared
            .lock()
            .map(|s| s.config.fx.clone())
            .unwrap_or_default();

        let provider: Box<dyn FxProvider> = match fx_cfg.source {
            FxSourceKind::FreeDaily => Box::new(FreeDailyProvider),
            FxSourceKind::BocSpot => Box::new(BocProvider { is_cash: false }),
            FxSourceKind::BocCash => Box::new(BocProvider { is_cash: true }),
            FxSourceKind::CustomPaid => Box::new(CustomPaidProvider {
                endpoint: fx_cfg.paid_endpoint,
                api_key: fx_cfg.paid_api_key,
            }),
        };

        let label = provider.label().to_string();
        match provider.fetch_rates_usd_base(&client).await {
            Ok((rates, updated)) => {
                save_fx_cache(&label, &updated, &rates);
                if let Ok(mut s) = shared.lock() {
                    s.fx = FxState {
                        rates,
                        source_label: label,
                        last_updated: updated,
                        is_offline_cache: false,
                        error: None,
                    };
                }
            }
            Err(err) => {
                if let Ok(mut s) = shared.lock() {
                    if !s.fx.rates.is_empty() {
                        s.fx.is_offline_cache = true;
                        s.fx.error = Some(format!("拉取失败，已回退离线缓存 ({err})"));
                    } else {
                        s.fx.error = Some(format!("{label} 拉取失败: {err}"));
                    }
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

fn alias_to_currency(tok: &str) -> Option<&'static str> {
    match tok.to_lowercase().as_str() {
        "cny" | "rmb" | "人民币" | "元" | "块" => Some("CNY"),
        "usd" | "美元" | "美金" | "刀" => Some("USD"),
        "jpy" | "日元" | "円" => Some("JPY"),
        "eur" | "欧元" => Some("EUR"),
        "hkd" | "港币" | "港元" => Some("HKD"),
        "gbp" | "英镑" => Some("GBP"),
        "krw" | "韩元" => Some("KRW"),
        "sgd" | "新币" | "新加坡元" => Some("SGD"),
        "aud" | "澳元" => Some("AUD"),
        "cad" | "加元" => Some("CAD"),
        "chf" | "瑞郎" => Some("CHF"),
        "twd" | "台币" | "新台币" => Some("TWD"),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct FxEvalResult {
    pub summary: String,
    pub value_text: String,
    pub inverse_text: String,
}

#[derive(Debug, Clone)]
enum ExprTok {
    Num(Decimal),
    Currency(String),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
}

pub fn evaluate_fx_expression(
    input: &str,
    default_from: &str,
    default_to: &str,
    rates: &HashMap<String, Decimal>,
    locked: &HashMap<String, String>,
) -> Result<FxEvalResult, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("请输入金额、货币自然语言或算术表达式".to_string());
    }

    let split_re = Regex::new(r"(?i)\s+(?:to|in|as|->|换|兑|转)\s+([a-z\p{Han}]+)\s*$").unwrap();
    let (expr_part, target_currency) = if let Some(cap) = split_re.captures(trimmed) {
        let tgt_raw = cap[1].trim();
        let tgt = alias_to_currency(tgt_raw)
            .map(|s| s.to_string())
            .unwrap_or_else(|| tgt_raw.to_uppercase());
        let start = cap.get(0).unwrap().start();
        (&trimmed[..start], tgt)
    } else {
        (trimmed, default_to.to_uppercase())
    };

    let mut tokens = Vec::new();
    let chars: Vec<char> = expr_part.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() || c == ',' {
            i += 1;
            continue;
        }
        match c {
            '+' => { tokens.push(ExprTok::Plus); i += 1; }
            '-' => { tokens.push(ExprTok::Minus); i += 1; }
            '*' | '×' => { tokens.push(ExprTok::Star); i += 1; }
            '/' | '÷' => { tokens.push(ExprTok::Slash); i += 1; }
            '(' | '（' => { tokens.push(ExprTok::LParen); i += 1; }
            ')' | '）' => { tokens.push(ExprTok::RParen); i += 1; }
            '0'..='9' | '.' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                let s: String = chars[start..i].iter().collect();
                let d = Decimal::from_str(&s).map_err(|_| format!("无效数字: {s}"))?;
                tokens.push(ExprTok::Num(d));
            }
            _ => {
                let start = i;
                while i < chars.len()
                    && !chars[i].is_whitespace()
                    && !"+-*/×÷()（）0123456789.,".contains(chars[i])
                {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                if let Some(code) = alias_to_currency(&word) {
                    tokens.push(ExprTok::Currency(code.to_string()));
                } else {
                    return Err(format!("无法识别的货币或符号: {word}"));
                }
            }
        }
    }

    let detected_currencies: Vec<String> = tokens
        .iter()
        .filter_map(|t| match t {
            ExprTok::Currency(c) => Some(c.clone()),
            _ => None,
        })
        .collect();

    if detected_currencies.is_empty() {
        let mut p = Parser {
            tokens: &tokens,
            pos: 0,
            rates,
            locked,
            currency_mode: false,
        };
        let amount = p.parse_expr()?;
        if p.pos != tokens.len() {
            return Err("表达式语法不完整".to_string());
        }
        let r_from = effective_rate(rates, locked, default_from);
        let r_to = effective_rate(rates, locked, &target_currency);
        if let (Some(rf), Some(rt)) = (r_from, r_to)
            && rf > Decimal::ZERO
            && rt > Decimal::ZERO
        {
            let converted = (amount * rt / rf).round_dp(4);
            let inv = (rf / rt).round_dp(6);
            return Ok(FxEvalResult {
                summary: format!(
                    "{} {} = {} {}",
                    amount.normalize(),
                    default_from,
                    converted.normalize(),
                    target_currency
                ),
                value_text: converted.normalize().to_string(),
                inverse_text: format!(
                    "1 {} = {} {}  |  1 {} = {} {}",
                    default_from,
                    (rt / rf).round_dp(6).normalize(),
                    target_currency,
                    target_currency,
                    inv.normalize(),
                    default_from
                ),
            });
        }
        return Ok(FxEvalResult {
            summary: format!("= {}", amount.round_dp(6).normalize()),
            value_text: amount.round_dp(6).normalize().to_string(),
            inverse_text: "纯十进制算术结果（无浮点误差）".to_string(),
        });
    }

    let mut p = Parser {
        tokens: &tokens,
        pos: 0,
        rates,
        locked,
        currency_mode: true,
    };
    let usd_total = p.parse_expr()?;
    if p.pos != tokens.len() {
        return Err("货币表达式语法不完整".to_string());
    }
    let rt = effective_rate(rates, locked, &target_currency)
        .ok_or_else(|| format!("暂无 {target_currency} 汇率"))?;
    let converted = (usd_total * rt).round_dp(4);
    let primary_from = detected_currencies
        .first()
        .cloned()
        .unwrap_or_else(|| default_from.to_string());
    let inv_text = if let Some(rf) = effective_rate(rates, locked, &primary_from)
        && rf > Decimal::ZERO
        && rt > Decimal::ZERO
    {
        format!(
            "1 {} = {} {}  |  1 {} = {} {}",
            primary_from,
            (rt / rf).round_dp(6).normalize(),
            target_currency,
            target_currency,
            (rf / rt).round_dp(6).normalize(),
            primary_from
        )
    } else {
        format!("目标币种: {target_currency}")
    };

    Ok(FxEvalResult {
        summary: format!("{} {}", converted.normalize(), target_currency),
        value_text: converted.normalize().to_string(),
        inverse_text: inv_text,
    })
}

struct Parser<'a> {
    tokens: &'a [ExprTok],
    pos: usize,
    rates: &'a HashMap<String, Decimal>,
    locked: &'a HashMap<String, String>,
    currency_mode: bool,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&ExprTok> {
        self.tokens.get(self.pos)
    }

    fn parse_expr(&mut self) -> Result<Decimal, String> {
        let mut left = self.parse_term()?;
        while let Some(tok) = self.peek() {
            match tok {
                ExprTok::Plus => {
                    self.pos += 1;
                    left = left
                        .checked_add(self.parse_term()?)
                        .ok_or_else(|| "十进制加法溢出".to_string())?;
                }
                ExprTok::Minus => {
                    self.pos += 1;
                    left = left
                        .checked_sub(self.parse_term()?)
                        .ok_or_else(|| "十进制减法溢出".to_string())?;
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<Decimal, String> {
        let mut left = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            match tok {
                ExprTok::Star => {
                    self.pos += 1;
                    left = left
                        .checked_mul(self.parse_unary()?)
                        .ok_or_else(|| "十进制乘法溢出".to_string())?;
                }
                ExprTok::Slash => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    if rhs.is_zero() {
                        return Err("不能除以 0".to_string());
                    }
                    left = left
                        .checked_div(rhs)
                        .ok_or_else(|| "十进制除法溢出".to_string())?;
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Decimal, String> {
        if matches!(self.peek(), Some(ExprTok::Minus)) {
            self.pos += 1;
            return Ok(-self.parse_unary()?);
        }
        if matches!(self.peek(), Some(ExprTok::Plus)) {
            self.pos += 1;
            return self.parse_unary();
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Decimal, String> {
        let mut val = match self.peek().cloned() {
            Some(ExprTok::Num(d)) => {
                self.pos += 1;
                d
            }
            Some(ExprTok::LParen) => {
                self.pos += 1;
                let inner = self.parse_expr()?;
                if !matches!(self.peek(), Some(ExprTok::RParen)) {
                    return Err("缺少右括号 )".to_string());
                }
                self.pos += 1;
                inner
            }
            _ => return Err("预期数字或左括号".to_string()),
        };

        if self.currency_mode
            && let Some(ExprTok::Currency(code)) = self.peek().cloned()
        {
            self.pos += 1;
            let rate = effective_rate(self.rates, self.locked, &code)
                .ok_or_else(|| format!("缺少 {code} 汇率数据"))?;
            if rate.is_zero() {
                return Err(format!("{code} 汇率为 0"));
            }
            val /= rate;
        }
        Ok(val)
    }
}

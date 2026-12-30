use std::path::{Path, PathBuf};
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::data_dir;
use crate::state::{LyricLine, LyricsData};

fn lyrics_cache_dir() -> PathBuf {
    let dir = data_dir().join("lyrics_cache");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn cache_file_for_key(track_key: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(track_key.as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    lyrics_cache_dir().join(format!("{}.lrc", &hex[..24]))
}

pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let ts_re = Regex::new(r"\[(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?\]").unwrap();
    let offset_re = Regex::new(r"(?i)\[offset:\s*(-?\d+)\s*\]").unwrap();

    let mut global_offset_ms: i64 = 0;
    for line in raw.lines() {
        if let Some(cap) = offset_re.captures(line)
            && let Ok(v) = cap[1].parse::<i64>()
        {
            global_offset_ms = v;
        }
    }

    let mut out = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let matches: Vec<_> = ts_re.captures_iter(line).collect();
        if matches.is_empty() {
            continue;
        }
        let text = ts_re.replace_all(line, "").trim().to_string();
        if text.is_empty() {
            continue;
        }
        for cap in matches {
            let mins: i64 = cap[1].parse().unwrap_or(0);
            let secs: i64 = cap[2].parse().unwrap_or(0);
            let frac_ms: i64 = if let Some(m) = cap.get(3) {
                let s = m.as_str();
                match s.len() {
                    1 => s.parse::<i64>().unwrap_or(0) * 100,
                    2 => s.parse::<i64>().unwrap_or(0) * 10,
                    _ => s[..3].parse::<i64>().unwrap_or(0),
                }
            } else {
                0
            };
            let t = (mins * 60_000 + secs * 1_000 + frac_ms + global_offset_ms).max(0);
            out.push(LyricLine {
                time_ms: t,
                text: text.clone(),
            });
        }
    }
    out.sort_by_key(|l| l.time_ms);
    out
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_lowercase()
}

/// 优先级 1：本地 .lrc 目录搜索
pub fn try_load_local_lrc(
    dirs: &[String],
    artist: &str,
    title: &str,
    track_key: &str,
) -> Option<LyricsData> {
    let t_clean = sanitize_filename(title);
    let a_clean = sanitize_filename(artist);
    if t_clean.is_empty() {
        return None;
    }

    let candidates = [
        format!("{a_clean} - {t_clean}.lrc"),
        format!("{t_clean} - {a_clean}.lrc"),
        format!("{t_clean}.lrc"),
    ];

    for dir_str in dirs {
        let dir = Path::new(dir_str);
        if !dir.exists() {
            continue;
        }
        for name in &candidates {
            let p = dir.join(name);
            if p.is_file()
                && let Ok(text) = std::fs::read_to_string(&p)
            {
                let lines = parse_lrc(&text);
                if !lines.is_empty() {
                    return Some(LyricsData {
                        track_key: track_key.to_string(),
                        source: "local".to_string(),
                        lines,
                    });
                }
            }
        }
        if let Ok(rd) = std::fs::read_dir(dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case("lrc"))
                    == Some(true)
                {
                    let stem = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_lowercase();
                    if stem.contains(&t_clean)
                        && (a_clean.is_empty() || stem.contains(&a_clean))
                        && let Ok(text) = std::fs::read_to_string(&p)
                    {
                        let lines = parse_lrc(&text);
                        if !lines.is_empty() {
                            return Some(LyricsData {
                                track_key: track_key.to_string(),
                                source: "local".to_string(),
                                lines,
                            });
                        }
                    }
                }
            }
        }
    }
    None
}

/// 优先级 2：本地缓存
pub fn try_load_cached_lrc(track_key: &str) -> Option<LyricsData> {
    let path = cache_file_for_key(track_key);
    let raw = std::fs::read_to_string(path).ok()?;
    let lines = parse_lrc(&raw);
    if lines.is_empty() {
        return None;
    }
    Some(LyricsData {
        track_key: track_key.to_string(),
        source: "cache".to_string(),
        lines,
    })
}

pub fn save_lrc_to_cache(track_key: &str, raw_lrc: &str) -> Result<(), String> {
    let path = cache_file_for_key(track_key);
    std::fs::write(path, raw_lrc).map_err(|e| format!("写入歌词缓存失败: {e}"))
}

#[derive(Debug, Deserialize)]
struct LrcLibItem {
    #[serde(rename = "syncedLyrics")]
    synced_lyrics: Option<String>,
    #[serde(rename = "plainLyrics")]
    plain_lyrics: Option<String>,
}

/// 优先级 3：在线歌词库（LRCLIB 免费开放接口，无需 Key）
pub fn fetch_online_lyrics_blocking(
    artist: &str,
    title: &str,
    duration_secs: u64,
    track_key: &str,
) -> Result<LyricsData, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("创建临时运行时失败: {e}"))?;

    rt.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .user_agent("WinIsland/0.3")
            .build()
            .map_err(|e| format!("构建 HTTP 客户端失败: {e}"))?;

        let mut get_url = format!(
            "https://lrclib.net/api/get?artist_name={}&track_name={}",
            url_encode(artist),
            url_encode(title),
        );
        if duration_secs > 0 {
            get_url.push_str(&format!("&duration={duration_secs}"));
        }

        if let Ok(resp) = client.get(&get_url).send().await
            && resp.status().is_success()
            && let Ok(item) = resp.json::<LrcLibItem>().await
            && let Some(synced) = item.synced_lyrics.filter(|s| !s.trim().is_empty())
        {
            let lines = parse_lrc(&synced);
            if !lines.is_empty() {
                let _ = save_lrc_to_cache(track_key, &synced);
                return Ok(LyricsData {
                    track_key: track_key.to_string(),
                    source: "online".to_string(),
                    lines,
                });
            }
        }

        let q = format!("{artist} {title}").trim().to_string();
        let search_url = format!("https://lrclib.net/api/search?q={}", url_encode(&q));
        let resp = client
            .get(&search_url)
            .send()
            .await
            .map_err(|e| format!("在线歌词搜索失败: {e}"))?;

        let list = resp
            .json::<Vec<LrcLibItem>>()
            .await
            .map_err(|e| format!("解析在线歌词响应失败: {e}"))?;

        for item in &list {
            if let Some(synced) = &item.synced_lyrics {
                let lines = parse_lrc(synced);
                if !lines.is_empty() {
                    let _ = save_lrc_to_cache(track_key, synced);
                    return Ok(LyricsData {
                        track_key: track_key.to_string(),
                        source: "online".to_string(),
                        lines,
                    });
                }
            }
        }

        for item in list {
            if let Some(plain) = item.plain_lyrics.filter(|s| !s.trim().is_empty()) {
                let lines = plain
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .enumerate()
                    .map(|(i, l)| LyricLine {
                        time_ms: i as i64 * 4000,
                        text: l.trim().to_string(),
                    })
                    .collect::<Vec<_>>();
                return Ok(LyricsData {
                    track_key: track_key.to_string(),
                    source: "online".to_string(),
                    lines,
                });
            }
        }

        Err("未找到匹配歌词，可手动搜索或粘贴 .lrc".to_string())
    })
}

/// 根据当前播放位置（含曲目偏移量）计算高亮行索引与行内平滑进度
pub fn current_lyric_index(
    lines: &[LyricLine],
    pos_ms: i64,
    offset_ms: i64,
) -> (Option<usize>, f32) {
    if lines.is_empty() {
        return (None, 0.0);
    }
    let adjusted = pos_ms + offset_ms;
    let mut idx = None;
    for (i, line) in lines.iter().enumerate() {
        if line.time_ms <= adjusted {
            idx = Some(i);
        } else {
            break;
        }
    }
    let Some(i) = idx else {
        return (Some(0), 0.0);
    };
    let start = lines[i].time_ms;
    let end = lines.get(i + 1).map(|l| l.time_ms).unwrap_or(start + 4000);
    let span = (end - start).max(1) as f32;
    let frac = ((adjusted - start) as f32 / span).clamp(0.0, 1.0);
    (Some(i), frac)
}

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use crate::lyrics;
use crate::state::{LyricsData, MediaCmd, MediaInfo, SharedState};
use crate::win_util::list_running_process_names;

/// 1.1 识别常见桌面音乐播放器与浏览器网页音频
fn identify_player_name(aumid: &str) -> String {
    let l = aumid.to_lowercase();
    if l.contains("cloudmusic") || l.contains("netease") {
        "网易云音乐".to_string()
    } else if l.contains("qqmusic") {
        "QQ 音乐".to_string()
    } else if l.contains("kugou") {
        "酷狗音乐".to_string()
    } else if l.contains("spotify") {
        "Spotify".to_string()
    } else if l.contains("applemusic") || l.contains("appleinc.applemusic") || l.contains("itunes") {
        "Apple Music".to_string()
    } else if l.contains("foobar") {
        "foobar2000".to_string()
    } else if l.contains("msedge") {
        "Edge 网页音频".to_string()
    } else if l.contains("chrome") {
        "Chrome 网页音频".to_string()
    } else if l.contains("firefox") {
        "Firefox 网页音频".to_string()
    } else if l.contains("brave") || l.contains("opera") || l.contains("vivaldi") {
        "浏览器音频".to_string()
    } else if aumid.is_empty() {
        "系统媒体".to_string()
    } else {
        aumid.rsplit(['\\', '!']).next().unwrap_or(aumid).to_string()
    }
}

fn read_thumbnail_bytes(
    props: &GlobalSystemMediaTransportControlsSessionMediaProperties,
) -> Option<Vec<u8>> {
    let thumb_ref = props.Thumbnail().ok()?;
    let stream = thumb_ref.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > 4 * 1024 * 1024 {
        return None;
    }
    let input = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    let loaded = reader.LoadAsync(size as u32).ok()?.join().ok()?;
    if loaded == 0 {
        return None;
    }
    let mut buf = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut buf).ok()?;
    Some(buf)
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// 1.6 / 1.7 音乐打断与进程退出续播状态机
#[derive(Default)]
struct ResumeState {
    interrupted_by: Option<String>,
    saved_aumid: String,
    saved_track_key: String,
    saved_position_ms: i64,
    was_playing_before_interrupt: bool,
    user_interacted_during_interrupt: bool,
    /// 同一个应用 30 秒内反复启动/结束只触发一次
    last_trigger_by_app: HashMap<String, Instant>,
    last_running_interrupters: HashSet<String>,
}

pub fn run_media_worker(
    shared: Arc<Mutex<SharedState>>,
    cmd_rx: Receiver<MediaCmd>,
    ctx: egui::Context,
) {
    let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let should_uninit = com_hr.is_ok();

    let manager = match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .and_then(|op| op.join())
    {
        Ok(m) => m,
        Err(_) => {
            if should_uninit {
                unsafe { CoUninitialize() };
            }
            return;
        }
    };

    let mut resume = ResumeState::default();
    let mut last_track_key = String::new();
    let mut last_cover_bytes: Option<Vec<u8>> = None;
    let mut last_cover_hash: u64 = 0;
    let mut last_lyric_fetch_key = String::new();
    let mut last_proc_scan = Instant::now() - Duration::from_secs(10);
    let mut was_playing = false;

    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                MediaCmd::Prev => {
                    if resume.interrupted_by.is_some() {
                        resume.user_interacted_during_interrupt = true;
                    }
                    if let Ok(session) = manager.GetCurrentSession() {
                        let _ = session.TrySkipPreviousAsync().and_then(|op| op.join());
                    }
                }
                MediaCmd::PlayPause => {
                    if resume.interrupted_by.is_some() {
                        resume.user_interacted_during_interrupt = true;
                    }
                    if let Ok(session) = manager.GetCurrentSession() {
                        let _ = session.TryTogglePlayPauseAsync().and_then(|op| op.join());
                    }
                }
                MediaCmd::Next => {
                    if resume.interrupted_by.is_some() {
                        resume.user_interacted_during_interrupt = true;
                    }
                    if let Ok(session) = manager.GetCurrentSession() {
                        let _ = session.TrySkipNextAsync().and_then(|op| op.join());
                    }
                }
                MediaCmd::SeekMs(ms) => {
                    if resume.interrupted_by.is_some() {
                        resume.user_interacted_during_interrupt = true;
                    }
                    if let Ok(session) = manager.GetCurrentSession() {
                        let ticks = ms.max(0) * 10_000;
                        let _ = session
                            .TryChangePlaybackPositionAsync(ticks)
                            .and_then(|op| op.join());
                    }
                }
                MediaCmd::ManualLyricPaste { track_key, lrc_text } => {
                    let lines = lyrics::parse_lrc(&lrc_text);
                    let _ = lyrics::save_lrc_to_cache(&track_key, &lrc_text);
                    if let Ok(mut s) = shared.lock() {
                        s.lyrics = LyricsData {
                            track_key,
                            source: "manual".to_string(),
                            lines,
                        };
                        s.lyric_status = "已保存并应用手动粘贴歌词".to_string();
                    }
                    ctx.request_repaint();
                }
                MediaCmd::ManualLyricSearch {
                    artist,
                    title,
                    duration_secs,
                } => {
                    let key = format!(
                        "{}|{}",
                        artist.trim().to_lowercase(),
                        title.trim().to_lowercase()
                    );
                    let s_c = Arc::clone(&shared);
                    let ctx_c = ctx.clone();
                    thread::spawn(move || {
                        match lyrics::fetch_online_lyrics_blocking(
                            &artist,
                            &title,
                            duration_secs,
                            &key,
                        ) {
                            Ok(data) => {
                                if let Ok(mut s) = s_c.lock() {
                                    s.lyrics = data;
                                    s.lyric_status = "手动匹配歌词成功".to_string();
                                }
                            }
                            Err(e) => {
                                if let Ok(mut s) = s_c.lock() {
                                    s.lyric_status = e;
                                }
                            }
                        }
                        ctx_c.request_repaint();
                    });
                }
                MediaCmd::SetLyricOffset { track_key, offset_ms } => {
                    if let Ok(mut s) = shared.lock() {
                        s.config.media.lyric_offsets_ms.insert(track_key, offset_ms);
                        let _ = crate::config::save_config(&s.config);
                    }
                }
                MediaCmd::ReloadConfig => {
                    last_lyric_fetch_key.clear();
                }
            }
        }

        let (auto_resume_enabled, interrupt_list, local_dirs, enable_online) = {
            let s = shared.lock().unwrap();
            (
                s.config.media.auto_resume_on_exit,
                s.config.media.interrupt_processes.clone(),
                s.config.media.local_lrc_dirs.clone(),
                s.config.media.enable_online_lyrics,
            )
        };

        let current_media = manager.GetCurrentSession().ok().and_then(|session| {
            let props = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
            let playback = session.GetPlaybackInfo().ok()?;
            let status = playback.PlaybackStatus().ok()?;
            let aumid = session
                .SourceAppUserModelId()
                .map(|s| s.to_string())
                .unwrap_or_default();
            let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
            let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
            let album = props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default();
            let is_playing =
                status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;

            let (mut position_ms, mut duration_ms) = (0i64, 0i64);
            if let Ok(tl) = session.GetTimelineProperties() {
                let start = tl.StartTime().map(|t| t.Duration / 10_000).unwrap_or(0);
                let end = tl.EndTime().map(|t| t.Duration / 10_000).unwrap_or(0);
                let pos = tl.Position().map(|t| t.Duration / 10_000).unwrap_or(0);
                duration_ms = (end - start).max(0);
                position_ms = (pos - start).max(0);
                if let Ok(updated) = tl.LastUpdatedTime() {
                    let unix_100ns = updated.UniversalTime - 116_444_736_000_000_000;
                    if unix_100ns > 0 && is_playing {
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let updated_ms = unix_100ns / 10_000;
                        let drift = (now_ms - updated_ms).clamp(0, 600_000);
                        position_ms = position_ms.saturating_add(drift);
                        if duration_ms > 0 {
                            position_ms = position_ms.min(duration_ms);
                        }
                    }
                }
            }

            let track_key = format!(
                "{}|{}",
                artist.trim().to_lowercase(),
                title.trim().to_lowercase()
            );
            if track_key != last_track_key || last_cover_bytes.is_none() {
                if let Some(bytes) = read_thumbnail_bytes(&props) {
                    last_cover_hash = hash_bytes(&bytes);
                    last_cover_bytes = Some(bytes);
                } else if track_key != last_track_key {
                    last_cover_bytes = None;
                    last_cover_hash = 0;
                }
                last_track_key = track_key;
            }

            Some(MediaInfo {
                title,
                artist,
                album,
                player_display: identify_player_name(&aumid),
                source_app_id: aumid,
                is_playing,
                position_ms,
                duration_ms,
                sampled_at: Instant::now(),
                cover_bytes: last_cover_bytes.clone(),
                cover_hash: last_cover_hash,
            })
        });

        // 1.3 歌词优先级：本地 .lrc → 缓存 → 在线歌词库
        if let Some(ref m) = current_media {
            let tk = m.track_key();
            if !tk.is_empty() && tk != "|" && tk != last_lyric_fetch_key {
                last_lyric_fetch_key = tk.clone();
                if let Some(local) =
                    lyrics::try_load_local_lrc(&local_dirs, &m.artist, &m.title, &tk)
                {
                    if let Ok(mut s) = shared.lock() {
                        s.lyrics = local;
                        s.lyric_status = "本地 .lrc".to_string();
                    }
                } else if let Some(cached) = lyrics::try_load_cached_lrc(&tk) {
                    if let Ok(mut s) = shared.lock() {
                        s.lyrics = cached;
                        s.lyric_status = "本地缓存".to_string();
                    }
                } else if enable_online && !m.title.is_empty() {
                    let artist = m.artist.clone();
                    let title = m.title.clone();
                    let dur = (m.duration_ms / 1000).max(0) as u64;
                    let s_c = Arc::clone(&shared);
                    let ctx_c = ctx.clone();
                    if let Ok(mut s) = shared.lock() {
                        s.lyrics = LyricsData {
                            track_key: tk.clone(),
                            source: "none".to_string(),
                            lines: Vec::new(),
                        };
                        s.lyric_status = "正在检索在线歌词...".to_string();
                    }
                    thread::spawn(move || {
                        match lyrics::fetch_online_lyrics_blocking(&artist, &title, dur, &tk) {
                            Ok(data) => {
                                if let Ok(mut s) = s_c.lock()
                                    && s.media.as_ref().map(|mm| mm.track_key()) == Some(tk.clone())
                                {
                                    s.lyrics = data;
                                    s.lyric_status = "在线歌词库 (LRCLIB)".to_string();
                                }
                            }
                            Err(e) => {
                                if let Ok(mut s) = s_c.lock() {
                                    s.lyric_status = e;
                                }
                            }
                        }
                        ctx_c.request_repaint();
                    });
                } else if let Ok(mut s) = shared.lock() {
                    s.lyrics = LyricsData {
                        track_key: tk,
                        source: "none".to_string(),
                        lines: Vec::new(),
                    };
                    s.lyric_status = "未找到歌词".to_string();
                }
            }
        }

        // 1.6 & 1.7 打断与进程退出续播（最小化不触发；30 秒冷却去重；手动操作不覆盖）
        if last_proc_scan.elapsed() >= Duration::from_secs(1) {
            last_proc_scan = Instant::now();
            let running = list_running_process_names();
            let mut active_interrupters = HashSet::new();
            for pat in &interrupt_list {
                let low = pat.trim().to_lowercase();
                if !low.is_empty() && running.contains(&low) {
                    active_interrupters.insert(low);
                }
            }

            if let Some(app) = active_interrupters.iter().next().cloned() {
                if resume.interrupted_by.is_none() {
                    let cooled = resume
                        .last_trigger_by_app
                        .get(&app)
                        .map(|t| t.elapsed() >= Duration::from_secs(30))
                        .unwrap_or(true);
                    if cooled
                        && let Some(ref m) = current_media
                        && (was_playing || m.is_playing)
                    {
                        resume.interrupted_by = Some(app.clone());
                        resume.saved_aumid = m.source_app_id.clone();
                        resume.saved_track_key = m.track_key();
                        resume.saved_position_ms = m.interpolated_position_ms();
                        resume.was_playing_before_interrupt = true;
                        resume.user_interacted_during_interrupt = false;
                        resume.last_trigger_by_app.insert(app, Instant::now());
                    }
                }
            } else if let Some(prev_app) = resume.interrupted_by.take() {
                // 所有打断进程均已退出，且不在后台最小化
                if auto_resume_enabled
                    && resume.was_playing_before_interrupt
                    && !resume.user_interacted_during_interrupt
                    && !resume.saved_aumid.is_empty()
                    && resume.last_running_interrupters.contains(&prev_app)
                {
                    if let Ok(sessions) = manager.GetSessions() {
                        let n = sessions.Size().unwrap_or(0);
                        for i in 0..n {
                            let Ok(s) = sessions.GetAt(i) else { continue };
                            let aumid = s
                                .SourceAppUserModelId()
                                .map(|x| x.to_string())
                                .unwrap_or_default();
                            if aumid == resume.saved_aumid {
                                let same_track = s
                                    .TryGetMediaPropertiesAsync()
                                    .ok()
                                    .and_then(|op| op.join().ok())
                                    .map(|p| {
                                        let a = p.Artist().map(|x| x.to_string()).unwrap_or_default();
                                        let t = p.Title().map(|x| x.to_string()).unwrap_or_default();
                                        format!(
                                            "{}|{}",
                                            a.trim().to_lowercase(),
                                            t.trim().to_lowercase()
                                        ) == resume.saved_track_key
                                    })
                                    .unwrap_or(false);
                                if same_track {
                                    if resume.saved_position_ms > 0 {
                                        let _ = s
                                            .TryChangePlaybackPositionAsync(
                                                resume.saved_position_ms * 10_000,
                                            )
                                            .and_then(|op| op.join());
                                    }
                                    let _ = s.TryPlayAsync().and_then(|op| op.join());
                                }
                                break;
                            }
                        }
                    }
                }
                resume.was_playing_before_interrupt = false;
                resume.user_interacted_during_interrupt = false;
            }
            resume.last_running_interrupters = active_interrupters;
        }

        if resume.interrupted_by.is_some()
            && !was_playing
            && current_media.as_ref().is_some_and(|m| m.is_playing)
        {
            resume.user_interacted_during_interrupt = true;
        }
        was_playing = current_media.as_ref().is_some_and(|m| m.is_playing);

        let changed = {
            if let Ok(mut s) = shared.lock() {
                let prev_play = s.media.as_ref().map(|m| m.is_playing);
                let prev_title = s.media.as_ref().map(|m| m.title.clone());
                let prev_int = s.interrupted_by.clone();
                s.media = current_media;
                s.interrupted_by = resume.interrupted_by.clone();
                let cur_play = s.media.as_ref().map(|m| m.is_playing);
                let cur_title = s.media.as_ref().map(|m| m.title.clone());
                prev_play != cur_play || prev_title != cur_title || prev_int != s.interrupted_by
            } else {
                false
            }
        };

        if changed || was_playing {
            ctx.request_repaint();
        }
        thread::sleep(Duration::from_millis(500));
    }
}

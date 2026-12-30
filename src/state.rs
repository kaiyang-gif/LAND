use std::collections::HashMap;
use std::time::Instant;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandTab {
    Media,
    Notifications,
    Fx,
    Recorder,
    Clipboard,
    Settings,
}

impl IslandTab {
    pub const ALL: [IslandTab; 6] = [
        Self::Media,
        Self::Notifications,
        Self::Fx,
        Self::Recorder,
        Self::Clipboard,
        Self::Settings,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Media => "音乐",
            Self::Notifications => "通知",
            Self::Fx => "汇率",
            Self::Recorder => "录屏",
            Self::Clipboard => "剪贴板",
            Self::Settings => "设置",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LyricLine {
    pub time_ms: i64,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct LyricsData {
    pub track_key: String,
    pub source: String, // "local" / "cache" / "online" / "manual" / "none"
    pub lines: Vec<LyricLine>,
}

#[derive(Debug, Clone)]
pub struct MediaInfo {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source_app_id: String,
    pub player_display: String,
    pub is_playing: bool,
    pub position_ms: i64,
    pub duration_ms: i64,
    /// 对应 position_ms 的采样时刻，用于本地平滑插值
    pub sampled_at: Instant,
    /// 原始封面字节（PNG/JPEG/BMP）
    pub cover_bytes: Option<Vec<u8>>,
    /// 封面内容 hash，避免每帧重新解码上传纹理
    pub cover_hash: u64,
}

impl MediaInfo {
    pub fn track_key(&self) -> String {
        format!("{}|{}", self.artist.trim().to_lowercase(), self.title.trim().to_lowercase())
    }

    pub fn interpolated_position_ms(&self) -> i64 {
        let base = self.position_ms;
        let pos = if self.is_playing {
            base.saturating_add(self.sampled_at.elapsed().as_millis() as i64)
        } else {
            base
        };
        if self.duration_ms > 0 {
            pos.clamp(0, self.duration_ms)
        } else {
            pos.max(0)
        }
    }
}

#[derive(Debug, Clone)]
pub enum MediaCmd {
    Prev,
    PlayPause,
    Next,
    SeekMs(i64),
    ManualLyricPaste { track_key: String, lrc_text: String },
    ManualLyricSearch { artist: String, title: String, duration_secs: u64 },
    SetLyricOffset { track_key: String, offset_ms: i64 },
    ReloadConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationItem {
    pub id: u32,
    pub app_key: String,
    pub app_name: String,
    pub aumid: String,
    pub title: String,
    pub body: String,
    pub timestamp_unix: i64,
    pub time_label: String,
    pub dismissed: bool,
}

#[derive(Debug, Clone)]
pub enum NotificationCmd {
    RemoveFromActionCenter(u32),
    OpenClient { aumid: String, app_key: String },
    ClearHistory,
}

#[derive(Debug, Clone, Default)]
pub struct FxState {
    /// 均以 1 USD = rate 目标币种保存（十进制 Decimal，杜绝浮点误差）
    pub rates: HashMap<String, Decimal>,
    pub source_label: String,
    pub last_updated: String,
    pub is_offline_cache: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum RecorderCmd {
    Start,
    Toggle,
    TogglePause,
    Stop,
    ToggleMicMute,
    ToggleReplayBuffer,
    SaveInstantReplay,
}

#[derive(Debug, Clone)]
pub enum RecorderStatus {
    Idle,
    Picking,
    Countdown {
        remaining_secs: u32,
    },
    Recording {
        started_at: Instant,
        output_path: String,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_mbps: u32,
        paused: bool,
        codec_label: String,
        audio_summary: String,
        mic_muted: bool,
        segments_done: usize,
        estimated_mb: f64,
    },
    Muxing {
        output_path: String,
    },
    Saved {
        output_path: String,
        note: Option<String>,
    },
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipKind {
    Text,
    Image,
    Files,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipEntry {
    pub id: String,
    pub kind: ClipKind,
    pub hash: String,
    pub pinned: bool,
    pub masked: bool,
    pub source_app: String,
    pub created_unix: i64,
    pub preview: String,
    /// Text: 原文/脱敏文本；Files: 换行分隔路径；Image: base64 PNG 数据
    pub payload: String,
    #[serde(default)]
    pub image_dims: Option<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub enum ClipboardCmd {
    PasteIndex { entry_id: String, target_hwnd: isize },
    TogglePin(String),
    Delete(String),
    ClearAll,
    ToggleEnabled,
    ApplyRetention,
}

#[derive(Debug, Clone, Default)]
pub struct SceneState {
    pub is_fullscreen_or_game: bool,
    pub reason: String,
    pub active_interrupt_app: Option<String>,
    /// 用户按下临时唤出热键后的强制展示截止时间
    pub peek_until: Option<Instant>,
    pub detected_since: Option<Instant>,
    pub cleared_since: Option<Instant>,
}

#[derive(Debug, Clone)]
pub enum HotkeyAction {
    ToggleRecord,
    TogglePauseRecord,
    ToggleMicMute,
    SaveReplay,
    OpenClipboardPanel,
    ToggleIslandVisibility,
    ToggleMousePassthrough,
}

#[derive(Debug, Clone)]
pub enum TrayAction {
    ToggleShow,
    ToggleClipboard,
    TogglePassthrough,
    ToggleRecord,
    SaveReplay,
    OpenDataDir,
    Quit,
}

pub struct SharedState {
    pub config: AppConfig,

    // 模块 1：音乐与歌词
    pub media: Option<MediaInfo>,
    pub lyrics: LyricsData,
    pub lyric_status: String,
    pub interrupted_by: Option<String>,

    // 模块 2：通知
    pub notification_status: String,
    pub active_toast_ids: Vec<u32>,
    pub last_toast_activity: Option<Instant>,
    pub notifications: Vec<NotificationItem>,

    // 模块 3：汇率
    pub fx: FxState,

    // 模块 4：录屏
    pub recorder: RecorderStatus,
    pub replay_active: bool,
    pub replay_status: String,
    pub recorder_engine_note: String,

    // 模块 5：剪贴板
    pub clipboard_items: Vec<ClipEntry>,
    pub clipboard_toast: Option<(String, Instant)>,
    pub clipboard_status: String,

    // 模块 6/7：系统与场景
    pub hotkey_status: String,
    pub scene: SceneState,
    pub system_dark_theme: bool,
    pub manually_hidden: bool,
}

impl SharedState {
    pub fn new(config: AppConfig) -> Self {
        Self {
            config,
            media: None,
            lyrics: LyricsData::default(),
            lyric_status: String::new(),
            interrupted_by: None,
            notification_status: "正在初始化通知监听器...".to_string(),
            active_toast_ids: Vec::new(),
            last_toast_activity: None,
            notifications: Vec::new(),
            fx: FxState::default(),
            recorder: RecorderStatus::Idle,
            replay_active: false,
            replay_status: "即时回放未启动".to_string(),
            recorder_engine_note: "探测编码器...".to_string(),
            clipboard_items: Vec::new(),
            clipboard_toast: None,
            clipboard_status: "初始化剪贴板监听...".to_string(),
            hotkey_status: "正在注册全局快捷键...".to_string(),
            scene: SceneState::default(),
            system_dark_theme: true,
            manually_hidden: false,
        }
    }
}

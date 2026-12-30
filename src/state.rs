use std::collections::HashMap;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandTab {
    Media,
    Chat,
    Recorder,
    Fx,
}

#[derive(Debug, Clone)]
pub struct MediaInfo {
    pub title: String,
    pub artist: String,
    pub source_app: String,
    pub is_playing: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum MediaCmd {
    Prev,
    PlayPause,
    Next,
}

#[derive(Debug, Clone)]
pub struct ChatToast {
    pub id: u32,
    pub app: String,
    pub sender: String,
    pub body: String,
    pub received_at: Instant,
}

#[derive(Debug, Clone)]
pub struct RecorderConfig {
    /// true = H.265/HEVC 硬件编码；不可用时自动回退到 H.264
    pub hevc: bool,
    /// true = 同时通过 WASAPI Loopback 录制系统播放声音
    pub system_audio: bool,
    pub fps: u32,
    /// 4K60 HEVC 建议 28–35 Mbps
    pub bitrate_bps: u32,
}

impl Default for RecorderConfig {
    fn default() -> Self {
        Self {
            hevc: true,
            system_audio: true,
            fps: 60,
            bitrate_bps: 30_000_000,
        }
    }
}

#[derive(Debug, Clone)]
pub enum RecorderCmd {
    Start { output_path: String },
    Toggle { output_path: String },
    TogglePause,
    Stop,
}

#[derive(Debug, Clone)]
pub enum RecorderStatus {
    Idle,
    Picking,
    Recording {
        started_at: Instant,
        output_path: String,
        width: u32,
        height: u32,
        paused: bool,
        codec_label: String,
        audio_active: bool,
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

#[derive(Debug, Clone)]
pub struct FxState {
    /// 以 USD 为基准的汇率表（1 USD 可兑换目标币种数量）
    pub rates: HashMap<String, f64>,
    pub last_updated: String,
    pub error: Option<String>,
}

impl Default for FxState {
    fn default() -> Self {
        Self {
            rates: HashMap::new(),
            last_updated: "尚未拉取".to_string(),
            error: None,
        }
    }
}

pub struct SharedState {
    pub media: Option<MediaInfo>,
    pub latest_toast: Option<ChatToast>,
    pub toast_history: Vec<ChatToast>,
    pub notification_status: String,
    pub recorder: RecorderStatus,
    pub recorder_config: RecorderConfig,
    pub hotkey_status: String,
    pub fx: FxState,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            media: None,
            latest_toast: None,
            toast_history: Vec::new(),
            notification_status: "正在初始化通知监听...".to_string(),
            recorder: RecorderStatus::Idle,
            recorder_config: RecorderConfig::default(),
            hotkey_status: "正在注册全局快捷键...".to_string(),
            fx: FxState::default(),
        }
    }
}

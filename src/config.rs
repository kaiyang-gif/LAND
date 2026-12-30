use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LyricDisplayMode {
    SingleLine,
    DoubleLine,
    FullPanel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapAnchor {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FxSourceKind {
    FreeDaily,
    BocSpot,
    BocCash,
    CustomPaid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordResolution {
    Native,
    Uhd4k,
    Qhd2k,
    Fhd1080p,
}

impl RecordResolution {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Native => "原生尺寸",
            Self::Uhd4k => "4K (3840x2160)",
            Self::Qhd2k => "2K (2560x1440)",
            Self::Fhd1080p => "1080p (1920x1080)",
        }
    }

    pub fn dimensions(&self) -> Option<(u32, u32)> {
        match self {
            Self::Native => None,
            Self::Uhd4k => Some((3840, 2160)),
            Self::Qhd2k => Some((2560, 1440)),
            Self::Fhd1080p => Some((1920, 1080)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordSourceKind {
    Picker,
    PrimaryMonitor,
    CustomRegion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipRetention {
    Days7,
    Days30,
    Forever,
}

impl ClipRetention {
    pub fn days(&self) -> Option<i64> {
        match self {
            Self::Days7 => Some(7),
            Self::Days30 => Some(30),
            Self::Forever => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Days7 => "7 天",
            Self::Days30 => "30 天",
            Self::Forever => "永久",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaConfig {
    pub lyric_mode: LyricDisplayMode,
    /// 本地 .lrc 歌词搜索目录列表
    pub local_lrc_dirs: Vec<String>,
    /// 是否启用在线歌词库兜底（LRCLIB）
    pub enable_online_lyrics: bool,
    /// 每首曲目（key: "artist|title"）记忆的歌词偏移（毫秒）
    pub lyric_offsets_ms: HashMap<String, i64>,
    /// 1.7 打断后进程退出自动续播，默认开启
    pub auto_resume_on_exit: bool,
    /// 剪辑软件与游戏打断源进程名（小写，不含路径）
    pub interrupt_processes: Vec<String>,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            lyric_mode: LyricDisplayMode::DoubleLine,
            local_lrc_dirs: vec![
                default_music_dir(),
            ],
            enable_online_lyrics: true,
            lyric_offsets_ms: HashMap::new(),
            auto_resume_on_exit: true,
            interrupt_processes: vec![
                "resolve.exe".to_string(),
                "davinciresolve.exe".to_string(),
                "adobe premiere pro.exe".to_string(),
                "afterfx.exe".to_string(),
                "jianyingpro.exe".to_string(),
                "capcut.exe".to_string(),
                "vegas210.exe".to_string(),
                "obs64.exe".to_string(),
                "cyberpunk2077.exe".to_string(),
                "eldenring.exe".to_string(),
                "phantombladezero.exe".to_string(),
                "yuanshen.exe".to_string(),
                "genshinimpact.exe".to_string(),
                "blackmythwukong.exe".to_string(),
                "b1-win64-shipping.exe".to_string(),
                "valorant-win64-shipping.exe".to_string(),
                "cs2.exe".to_string(),
                "league of legends.exe".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationConfig {
    /// 2.5 隐私模式默认关闭；只有用户按应用名勾选后才隐藏正文
    pub privacy_apps: HashSet<String>,
    /// 非空时仅放行白名单应用
    pub whitelist_apps: Vec<String>,
    /// 始终屏蔽的黑名单应用
    pub blacklist_apps: Vec<String>,
    /// 正文/标题高亮关键词
    pub highlight_keywords: Vec<String>,
    /// 免打扰时段（HH:MM），支持跨零点（如 23:00 - 08:00）
    pub dnd_enabled: bool,
    pub dnd_start: String,
    pub dnd_end: String,
    /// 同屏自动收起秒数（要求默认 10 秒）
    pub auto_hide_secs: u64,
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            privacy_apps: HashSet::new(),
            whitelist_apps: Vec::new(),
            blacklist_apps: Vec::new(),
            highlight_keywords: vec!["验证码".to_string(), "紧急".to_string(), "会议".to_string()],
            dnd_enabled: false,
            dnd_start: "23:00".to_string(),
            dnd_end: "08:00".to_string(),
            auto_hide_secs: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FxConfig {
    pub currencies: Vec<String>,
    pub source: FxSourceKind,
    /// 手动锁定的汇率（1 USD = value 目标币种，以十进制字符串保存避免浮点误差）
    pub locked_rates: HashMap<String, String>,
    /// 可插拔付费实时数据源配置位
    pub paid_endpoint: String,
    pub paid_api_key: String,
}

impl Default for FxConfig {
    fn default() -> Self {
        Self {
            currencies: vec![
                "CNY".to_string(),
                "USD".to_string(),
                "JPY".to_string(),
                "EUR".to_string(),
                "HKD".to_string(),
                "GBP".to_string(),
                "KRW".to_string(),
                "SGD".to_string(),
                "AUD".to_string(),
                "CAD".to_string(),
            ],
            source: FxSourceKind::FreeDaily,
            locked_rates: HashMap::new(),
            paid_endpoint: String::new(),
            paid_api_key: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecorderConfig {
    pub source: RecordSourceKind,
    pub resolution: RecordResolution,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub prefer_hevc: bool,
    pub prefer_hw_encoder: bool,
    pub record_system_audio: bool,
    pub record_mic: bool,
    /// true = 系统声与麦克风软件混音为单轨；false = 双音轨分开封装
    pub mix_audio_tracks: bool,
    pub mic_muted: bool,
    pub countdown_secs: u32,
    /// 自动分段时长（分钟，0 = 不按时长分段）
    pub split_minutes: u32,
    /// 自动分段体积上限（MB，0 = 不按体积分段）
    pub split_max_mb: u64,
    /// 自定义区域（x, y, width, height，像素坐标）
    pub region_x: i32,
    pub region_y: i32,
    pub region_w: u32,
    pub region_h: u32,
    /// 4.7 即时回放秒数（30 - 60）
    pub replay_buffer_secs: u32,
    /// 自定义 ffmpeg 路径（留空则从 PATH 查找）
    pub ffmpeg_path: String,
}

impl Default for RecorderConfig {
    fn default() -> Self {
        Self {
            source: RecordSourceKind::Picker,
            resolution: RecordResolution::Uhd4k,
            fps: 60,
            bitrate_mbps: 30,
            prefer_hevc: true,
            prefer_hw_encoder: true,
            record_system_audio: true,
            record_mic: false,
            mix_audio_tracks: true,
            mic_muted: false,
            countdown_secs: 3,
            split_minutes: 0,
            split_max_mb: 0,
            region_x: 0,
            region_y: 0,
            region_w: 1920,
            region_h: 1080,
            replay_buffer_secs: 45,
            ffmpeg_path: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardConfig {
    pub enabled: bool,
    pub max_items: usize,
    pub max_text_bytes: usize,
    pub max_image_bytes: usize,
    pub retention: ClipRetention,
    /// 5.4 自动跳过的密码管理器与银行类进程
    pub excluded_apps: Vec<String>,
    /// 5.4 屏蔽敏感正文（身份证/银行卡/手机号/密钥）
    pub mask_sensitive: bool,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_items: 200,
            max_text_bytes: 512 * 1024,      // 512 KB
            max_image_bytes: 4 * 1024 * 1024, // 4 MB
            retention: ClipRetention::Days30,
            excluded_apps: vec![
                "keepass.exe".to_string(),
                "keepassxc.exe".to_string(),
                "1password.exe".to_string(),
                "bitwarden.exe".to_string(),
                "enpass.exe".to_string(),
                "lastpass.exe".to_string(),
                "dashlane.exe".to_string(),
                "cmb.exe".to_string(),
                "icbc.exe".to_string(),
                "ccb.exe".to_string(),
                "abc.exe".to_string(),
            ],
            mask_sensitive: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppearanceConfig {
    pub theme: ThemeMode,
    pub corner_radius: u8,
    pub shadow_blur: u8,
    pub docked_to_edge: bool,
    pub anchor: SnapAnchor,
    pub monitor_index: usize,
    /// 自由悬浮时的自定义逻辑坐标
    pub free_pos: Option<[f32; 2]>,
    pub hover_expand: bool,
    pub pin_on_hover: bool,
    pub mouse_passthrough: bool,
    /// 动画目标刷新率（60 / 120 / 144）
    pub target_hz: u32,
    pub autostart: bool,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            corner_radius: 22,
            shadow_blur: 18,
            docked_to_edge: true,
            anchor: SnapAnchor::TopCenter,
            monitor_index: 0,
            free_pos: None,
            hover_expand: false,
            pin_on_hover: true,
            mouse_passthrough: false,
            target_hz: 120,
            autostart: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneConfig {
    /// 7.1 游戏/全屏自动隐藏胶囊
    pub auto_hide_in_fullscreen: bool,
    /// 7.2 用户游戏进程白名单（小写）
    pub game_processes: Vec<String>,
}

impl Default for SceneConfig {
    fn default() -> Self {
        Self {
            auto_hide_in_fullscreen: true,
            game_processes: vec![
                "cyberpunk2077.exe".to_string(),
                "eldenring.exe".to_string(),
                "phantombladezero.exe".to_string(),
                "yuanshen.exe".to_string(),
                "genshinimpact.exe".to_string(),
                "blackmythwukong.exe".to_string(),
                "b1-win64-shipping.exe".to_string(),
                "valorant-win64-shipping.exe".to_string(),
                "cs2.exe".to_string(),
                "dota2.exe".to_string(),
                "starrail.exe".to_string(),
                "zenlesszonezero.exe".to_string(),
                "naraka.exe".to_string(),
                "league of legends.exe".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppConfig {
    pub media: MediaConfig,
    pub notifications: NotificationConfig,
    pub fx: FxConfig,
    pub recorder: RecorderConfig,
    pub clipboard: ClipboardConfig,
    pub appearance: AppearanceConfig,
    pub scene: SceneConfig,
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    let dir = base.join("WinIsland").join("data");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn videos_dir() -> PathBuf {
    let base = std::env::var("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    let dir = base.join("Videos").join("WinIsland");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn default_music_dir() -> String {
    std::env::var("USERPROFILE")
        .map(|p| format!(r"{p}\Music"))
        .unwrap_or_else(|_| ".".to_string())
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn load_config() -> AppConfig {
    let path = config_path();
    if let Ok(raw) = std::fs::read_to_string(&path)
        && let Ok(cfg) = serde_json::from_str::<AppConfig>(&raw)
    {
        return cfg;
    }
    AppConfig::default()
}

pub fn save_config(cfg: &AppConfig) -> Result<(), String> {
    let path = config_path();
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(cfg).map_err(|e| format!("序列化配置失败: {e}"))?;
    std::fs::write(&tmp, json).map_err(|e| format!("写入临时配置失败: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("保存配置失败: {e}"))?;
    Ok(())
}

pub fn export_config(cfg: &AppConfig, target: &str) -> Result<(), String> {
    let json = serde_json::to_string_pretty(cfg).map_err(|e| format!("序列化失败: {e}"))?;
    std::fs::write(target, json).map_err(|e| format!("导出失败: {e}"))
}

pub fn import_config(source: &str) -> Result<AppConfig, String> {
    let raw = std::fs::read_to_string(source).map_err(|e| format!("读取失败: {e}"))?;
    serde_json::from_str::<AppConfig>(&raw).map_err(|e| format!("配置格式错误: {e}"))
}

pub fn hotkey_table() -> &'static [(&'static str, &'static str)] {
    &[
        ("Ctrl + Shift + R", "开始 / 停止录屏"),
        ("Ctrl + Shift + P", "暂停 / 恢复录屏"),
        ("Ctrl + Shift + M", "录制中一键静音麦克风"),
        ("Ctrl + Shift + S", "即时回放存盘 (30-60s)"),
        ("Ctrl + Shift + V", "唤起剪贴板历史面板（数字 1-9 直贴）"),
        ("Ctrl + Shift + I", "显示 / 隐藏灵动岛（全屏时临时唤出）"),
        ("Ctrl + Shift + T", "切换鼠标穿透开关"),
    ]
}

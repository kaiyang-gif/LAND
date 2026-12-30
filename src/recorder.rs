use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
use windows_capture::encoder::{
    AudioSettingsBuilder, ContainerSettingsBuilder, VideoEncoder, VideoSettingsBuilder,
    VideoSettingsSubType,
};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::graphics_capture_picker::GraphicsCapturePicker;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};

use crate::audio::{self, AudioCaptureHandle};
use crate::config::{RecordSourceKind, RecorderConfig, videos_dir};
use crate::state::{RecorderCmd, RecorderStatus, SharedState};
use crate::win_util::{CREATE_NO_WINDOW, list_monitors};

pub fn build_output_path(prefix: &str, ext: &str) -> String {
    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
    videos_dir()
        .join(format!("{prefix}_{ts}.{ext}"))
        .to_string_lossy()
        .to_string()
}

fn resolve_ffmpeg(cfg: &RecorderConfig) -> Option<String> {
    let candidate = if !cfg.ffmpeg_path.trim().is_empty() {
        cfg.ffmpeg_path.trim().to_string()
    } else {
        "ffmpeg".to_string()
    };
    let ok = Command::new(&candidate)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok { Some(candidate) } else { None }
}

/// 探测 FFmpeg 硬件编码器优先级：HEVC NVENC/QSV/AMF → H264 NVENC/QSV/AMF → libx264
fn pick_ffmpeg_encoder(ffmpeg: &str, prefer_hevc: bool, prefer_hw: bool) -> &'static str {
    let out = Command::new(ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let text = out
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let order: &[&'static str] = if prefer_hw && prefer_hevc {
        &[
            "hevc_nvenc",
            "hevc_qsv",
            "hevc_amf",
            "h264_nvenc",
            "h264_qsv",
            "h264_amf",
            "libx264",
        ]
    } else if prefer_hw {
        &["h264_nvenc", "h264_qsv", "h264_amf", "libx264"]
    } else if prefer_hevc {
        &["libx265", "libx264"]
    } else {
        &["libx264"]
    };

    for enc in order {
        if text.contains(enc) {
            return enc;
        }
    }
    "libx264"
}

fn build_native_encoder(
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    output_path: &str,
    use_hevc: bool,
) -> Result<VideoEncoder, Box<dyn std::error::Error + Send + Sync>> {
    let sub_type = if use_hevc {
        VideoSettingsSubType::HEVC
    } else {
        VideoSettingsSubType::H264
    };
    let video_settings = VideoSettingsBuilder::new(width, height)
        .sub_type(sub_type)
        .frame_rate(fps)
        .bitrate(bitrate_bps);
    Ok(VideoEncoder::new(
        video_settings,
        AudioSettingsBuilder::default().disabled(true),
        ContainerSettingsBuilder::default(),
        output_path,
    )?)
}

fn even(v: u32) -> u32 {
    let x = v.max(2);
    x - (x % 2)
}

// ==================== 原生 windows-capture 2.0.1 分片录制处理器 ====================
struct CaptureFlags {
    width: u32,
    height: u32,
    session_dir: PathBuf,
    final_output_path: String,
    sys_wav: Option<String>,
    mic_wav: Option<String>,
    config: RecorderConfig,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    mic_muted_flag: Arc<AtomicBool>,
    sys_audio_slot: Arc<Mutex<Option<AudioCaptureHandle>>>,
    mic_audio_slot: Arc<Mutex<Option<AudioCaptureHandle>>>,
    segments_out: Arc<Mutex<Vec<PathBuf>>>,
    shared: Arc<Mutex<SharedState>>,
    ctx: egui::Context,
}

struct SegmentedWgcRecorder {
    encoder: Option<VideoEncoder>,
    use_hevc: bool,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    session_dir: PathBuf,
    segment_idx: usize,
    current_seg_path: PathBuf,
    segment_started_at: Instant,
    was_paused: bool,
    split_duration: Option<Duration>,
    split_bytes: Option<u64>,
    segments_out: Arc<Mutex<Vec<PathBuf>>>,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    mic_muted_flag: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedState>>,
    ctx: egui::Context,
    recording_started_at: Instant,
    last_ui_tick: Instant,
    codec_label: String,
    audio_summary: String,
}

impl SegmentedWgcRecorder {
    fn open_next_segment(&mut self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.segment_idx += 1;
        let path = self
            .session_dir
            .join(format!("seg_{:04}.mp4", self.segment_idx));
        let path_str = path.to_string_lossy().to_string();
        let enc = match build_native_encoder(
            self.width,
            self.height,
            self.fps,
            self.bitrate_bps,
            &path_str,
            self.use_hevc,
        ) {
            Ok(e) => e,
            Err(_) if self.use_hevc => {
                self.use_hevc = false;
                self.codec_label = "H.264 (HEVC回退)".to_string();
                build_native_encoder(
                    self.width,
                    self.height,
                    self.fps,
                    self.bitrate_bps,
                    &path_str,
                    false,
                )?
            }
            Err(e) => return Err(e),
        };
        self.current_seg_path = path;
        self.segment_started_at = Instant::now();
        self.encoder = Some(enc);
        Ok(())
    }

    fn close_current_segment(&mut self) {
        if let Some(enc) = self.encoder.take() {
            if enc.finish().is_ok()
                && let Ok(mut list) = self.segments_out.lock()
            {
                list.push(self.current_seg_path.clone());
            }
        }
    }
}

impl GraphicsCaptureApiHandler for SegmentedWgcRecorder {
    type Flags = CaptureFlags;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let f = ctx.flags;
        let mut use_hevc = f.config.prefer_hevc && f.config.prefer_hw_encoder;
        let first_path = f.session_dir.join("seg_0001.mp4");
        let first_str = first_path.to_string_lossy().to_string();
        let bitrate_bps = f.config.bitrate_mbps.max(4) * 1_000_000;

        let (encoder, codec_label) = match build_native_encoder(
            f.width,
            f.height,
            f.config.fps,
            bitrate_bps,
            &first_str,
            use_hevc,
        ) {
            Ok(enc) => (
                enc,
                if use_hevc {
                    "H.265/HEVC 硬编".to_string()
                } else {
                    "H.264".to_string()
                },
            ),
            Err(hevc_err) if use_hevc => {
                use_hevc = false;
                let enc = build_native_encoder(
                    f.width,
                    f.height,
                    f.config.fps,
                    bitrate_bps,
                    &first_str,
                    false,
                )
                .map_err(|h264_err| format!("HEVC 失败({hevc_err})，回退 H.264 亦失败({h264_err})"))?;
                (enc, "H.264 (HEVC回退)".to_string())
            }
            Err(e) => return Err(e),
        };

        let mut parts = Vec::new();
        if let Some(p) = f.sys_wav {
            let h = audio::start_wasapi_wav(
                p,
                false,
                Arc::clone(&f.paused_flag),
                Arc::new(AtomicBool::new(false)),
            );
            if let Ok(mut slot) = f.sys_audio_slot.lock() {
                *slot = Some(h);
            }
            parts.push("系统声");
        }
        if let Some(p) = f.mic_wav {
            let h = audio::start_wasapi_wav(
                p,
                true,
                Arc::clone(&f.paused_flag),
                Arc::clone(&f.mic_muted_flag),
            );
            if let Ok(mut slot) = f.mic_audio_slot.lock() {
                *slot = Some(h);
            }
            parts.push("麦克风");
        }
        let audio_summary = if parts.is_empty() {
            "仅画面".to_string()
        } else if f.config.mix_audio_tracks {
            format!("{} (混音)", parts.join("+"))
        } else {
            format!("{} (分轨)", parts.join("+"))
        };

        let now = Instant::now();
        if let Ok(mut s) = f.shared.lock() {
            s.recorder = RecorderStatus::Recording {
                started_at: now,
                output_path: f.final_output_path,
                width: f.width,
                height: f.height,
                fps: f.config.fps,
                bitrate_mbps: f.config.bitrate_mbps,
                paused: false,
                codec_label: codec_label.clone(),
                audio_summary: audio_summary.clone(),
                mic_muted: f.mic_muted_flag.load(Ordering::Relaxed),
                segments_done: 0,
                estimated_mb: 0.0,
            };
        }
        f.ctx.request_repaint();

        let split_duration = if f.config.split_minutes > 0 {
            Some(Duration::from_secs(f.config.split_minutes as u64 * 60))
        } else {
            None
        };
        let split_bytes = if f.config.split_max_mb > 0 {
            Some(f.config.split_max_mb * 1024 * 1024)
        } else {
            None
        };

        Ok(Self {
            encoder: Some(encoder),
            use_hevc,
            width: f.width,
            height: f.height,
            fps: f.config.fps,
            bitrate_bps,
            session_dir: f.session_dir,
            segment_idx: 1,
            current_seg_path: first_path,
            segment_started_at: now,
            was_paused: false,
            split_duration,
            split_bytes,
            segments_out: f.segments_out,
            stop_flag: f.stop_flag,
            paused_flag: f.paused_flag,
            mic_muted_flag: f.mic_muted_flag,
            shared: f.shared,
            ctx: f.ctx,
            recording_started_at: now,
            last_ui_tick: now,
            codec_label,
            audio_summary,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        capture_control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        if self.stop_flag.load(Ordering::Relaxed) {
            self.close_current_segment();
            capture_control.stop();
            return Ok(());
        }

        let paused = self.paused_flag.load(Ordering::Relaxed);
        if paused {
            // 暂停期间立即完成当前分片，恢复时另起新分片，彻底消除冻结帧时间戳跳变
            if !self.was_paused {
                self.close_current_segment();
                self.was_paused = true;
            }
            return Ok(());
        }
        if self.was_paused {
            self.open_next_segment()?;
            self.was_paused = false;
        }

        // 4.4 自动按时长或体积分段
        let mut need_rotate = false;
        if let Some(d) = self.split_duration
            && self.segment_started_at.elapsed() >= d
        {
            need_rotate = true;
        }
        if let Some(max_b) = self.split_bytes
            && let Ok(meta) = std::fs::metadata(&self.current_seg_path)
            && meta.len() >= max_b
        {
            need_rotate = true;
        }
        if need_rotate {
            self.close_current_segment();
            self.open_next_segment()?;
        }

        if let Some(enc) = self.encoder.as_mut() {
            enc.send_frame(frame)?;
        }

        if self.last_ui_tick.elapsed() >= Duration::from_millis(500) {
            self.last_ui_tick = Instant::now();
            let done = self.segments_out.lock().map(|v| v.len()).unwrap_or(0);
            let cur_bytes = std::fs::metadata(&self.current_seg_path)
                .map(|m| m.len())
                .unwrap_or(0);
            let est_mb = (cur_bytes as f64 / (1024.0 * 1024.0))
                + (done as f64 * (self.bitrate_bps as f64 / 8.0 / (1024.0 * 1024.0)) * 5.0).min(0.0);
            let total_done_bytes: u64 = self
                .segments_out
                .lock()
                .map(|v| {
                    v.iter()
                        .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
                        .sum()
                })
                .unwrap_or(0);
            let total_mb = (cur_bytes + total_done_bytes) as f64 / (1024.0 * 1024.0);
            let _ = est_mb;
            if let Ok(mut s) = self.shared.lock()
                && let RecorderStatus::Recording {
                    segments_done,
                    estimated_mb,
                    mic_muted,
                    ..
                } = &mut s.recorder
            {
                *segments_done = done;
                *estimated_mb = total_mb;
                *mic_muted = self.mic_muted_flag.load(Ordering::Relaxed);
                let _ = self.recording_started_at;
            }
            self.ctx.request_repaint();
        }
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.close_current_segment();
        self.stop_flag.store(true, Ordering::Relaxed);
        self.ctx.request_repaint();
        Ok(())
    }
}

fn concat_and_mux_ffmpeg(
    ffmpeg: &str,
    segments: &[PathBuf],
    sys_wav: Option<&str>,
    mic_wav: Option<&str>,
    mix_audio: bool,
    target_res: Option<(u32, u32)>,
    final_output: &str,
) -> Result<String, String> {
    if segments.is_empty() {
        return Err("没有可用的已完成视频分片".to_string());
    }

    let list_path = segments[0].parent().unwrap_or(Path::new(".")).join("concat.txt");
    let mut list_content = String::new();
    for seg in segments {
        let p = seg.to_string_lossy().replace('\'', "'\\''");
        list_content.push_str(&format!("file '{}'\n", p));
    }
    std::fs::write(&list_path, list_content).map_err(|e| format!("写入分片列表失败: {e}"))?;

    let mut args = vec![
        "-y".to_string(),
        "-f".to_string(),
        "concat".to_string(),
        "-safe".to_string(),
        "0".to_string(),
        "-i".to_string(),
        list_path.to_string_lossy().to_string(),
    ];

    let has_sys = sys_wav.is_some_and(|p| Path::new(p).exists());
    let has_mic = mic_wav.is_some_and(|p| Path::new(p).exists());
    if has_sys {
        args.push("-i".to_string());
        args.push(sys_wav.unwrap().to_string());
    }
    if has_mic {
        args.push("-i".to_string());
        args.push(mic_wav.unwrap().to_string());
    }

    if let Some((tw, th)) = target_res {
        args.push("-vf".to_string());
        args.push(format!("scale={tw}:{th}:flags=lanczos"));
        args.push("-c:v".to_string());
        args.push("libx264".to_string());
        args.push("-preset".to_string());
        args.push("veryfast".to_string());
    } else {
        args.push("-c:v".to_string());
        args.push("copy".to_string());
    }

    match (has_sys, has_mic, mix_audio) {
        (true, true, true) => {
            args.extend([
                "-filter_complex".to_string(),
                "[1:a][2:a]amix=inputs=2:duration=longest:dropout_transition=0[aout]".to_string(),
                "-map".to_string(),
                "0:v".to_string(),
                "-map".to_string(),
                "[aout]".to_string(),
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                "192k".to_string(),
                "-shortest".to_string(),
            ]);
        }
        (true, true, false) => {
            // 双独立音轨封装（便于后期剪辑软件单独调整麦克风）
            args.extend([
                "-map".to_string(),
                "0:v".to_string(),
                "-map".to_string(),
                "1:a".to_string(),
                "-map".to_string(),
                "2:a".to_string(),
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                "192k".to_string(),
                "-metadata:s:a:0".to_string(),
                "title=System".to_string(),
                "-metadata:s:a:1".to_string(),
                "title=Microphone".to_string(),
                "-shortest".to_string(),
            ]);
        }
        (true, false, _) | (false, true, _) => {
            args.extend([
                "-map".to_string(),
                "0:v".to_string(),
                "-map".to_string(),
                "1:a".to_string(),
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                "192k".to_string(),
                "-shortest".to_string(),
            ]);
        }
        _ => {}
    }

    args.push("-movflags".to_string());
    args.push("+faststart".to_string());
    args.push(final_output.to_string());

    let st = Command::new(ffmpeg)
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("调用 ffmpeg 封装失败: {e}"))?;

    let _ = std::fs::remove_file(&list_path);
    if !st.success() {
        return Err(format!("ffmpeg 退出码 {st:?}，所有已完成分片已保留于临时目录"));
    }
    Ok(if has_sys && has_mic && !mix_audio {
        "已封装为双音轨 MP4（系统声 + 麦克风）".to_string()
    } else if has_sys || has_mic {
        "已合并音视频 MP4 (AAC 192kbps)".to_string()
    } else {
        format!("已合并 {} 个视频分片", segments.len())
    })
}

/// 4.1 区域/主屏模式：直接通过 FFmpeg gdigrab + 硬件编码 + 崩溃安全 MKV 分片录制
fn run_ffmpeg_gdigrab_session(
    ffmpeg: String,
    cfg: RecorderConfig,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    mic_muted_flag: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedState>>,
    ctx: egui::Context,
) -> Result<(String, Option<String>), String> {
    let mons = list_monitors();
    let (ox, oy, cw, ch) = match cfg.source {
        RecordSourceKind::CustomRegion => (
            cfg.region_x,
            cfg.region_y,
            even(cfg.region_w),
            even(cfg.region_h),
        ),
        _ => {
            if let Some(m) = mons.first() {
                (
                    m.left,
                    m.top,
                    even((m.right - m.left).max(2) as u32),
                    even((m.bottom - m.top).max(2) as u32),
                )
            } else {
                (0, 0, 1920, 1080)
            }
        }
    };

    let enc = pick_ffmpeg_encoder(&ffmpeg, cfg.prefer_hevc, cfg.prefer_hw_encoder);
    let session_dir = videos_dir().join(format!("seg_{}", chrono::Local::now().format("%Y%m%d_%H%M%S")));
    let _ = std::fs::create_dir_all(&session_dir);
    let final_output = build_output_path("island_rec", "mp4");

    let sys_wav = if cfg.record_system_audio {
        Some(session_dir.join("system.wav").to_string_lossy().to_string())
    } else {
        None
    };
    let mic_wav = if cfg.record_mic {
        Some(session_dir.join("mic.wav").to_string_lossy().to_string())
    } else {
        None
    };

    let sys_h = sys_wav.clone().map(|p| {
        audio::start_wasapi_wav(
            p,
            false,
            Arc::clone(&paused_flag),
            Arc::new(AtomicBool::new(false)),
        )
    });
    let mic_h = mic_wav.clone().map(|p| {
        audio::start_wasapi_wav(p, true, Arc::clone(&paused_flag), Arc::clone(&mic_muted_flag))
    });

    let seg_pattern = session_dir
        .join("seg_%04d.mkv")
        .to_string_lossy()
        .to_string();
    let mut args = vec![
        "-y".to_string(),
        "-f".to_string(),
        "gdigrab".to_string(),
        "-framerate".to_string(),
        cfg.fps.to_string(),
        "-offset_x".to_string(),
        ox.to_string(),
        "-offset_y".to_string(),
        oy.to_string(),
        "-video_size".to_string(),
        format!("{cw}x{ch}"),
        "-draw_mouse".to_string(),
        "1".to_string(),
        "-i".to_string(),
        "desktop".to_string(),
    ];

    if let Some((tw, th)) = cfg.resolution.dimensions() {
        args.push("-vf".to_string());
        args.push(format!("scale={tw}:{th}"));
    }
    args.extend([
        "-c:v".to_string(),
        enc.to_string(),
        "-b:v".to_string(),
        format!("{}M", cfg.bitrate_mbps.max(4)),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
    ]);

    if cfg.split_minutes > 0 {
        args.extend([
            "-f".to_string(),
            "segment".to_string(),
            "-segment_time".to_string(),
            (cfg.split_minutes * 60).to_string(),
            "-reset_timestamps".to_string(),
            "1".to_string(),
            seg_pattern.clone(),
        ]);
    } else {
        args.push(session_dir.join("seg_0001.mkv").to_string_lossy().to_string());
    }

    let mut child: Child = Command::new(&ffmpeg)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("启动 ffmpeg 录制失败: {e}"))?;

    let started_at = Instant::now();
    if let Ok(mut s) = shared.lock() {
        s.recorder = RecorderStatus::Recording {
            started_at,
            output_path: final_output.clone(),
            width: cw,
            height: ch,
            fps: cfg.fps,
            bitrate_mbps: cfg.bitrate_mbps,
            paused: false,
            codec_label: enc.to_string(),
            audio_summary: format!(
                "{}{}",
                if cfg.record_system_audio { "系统声 " } else { "" },
                if cfg.record_mic { "麦克风" } else { "" }
            ),
            mic_muted: mic_muted_flag.load(Ordering::Relaxed),
            segments_done: 0,
            estimated_mb: 0.0,
        };
    }
    ctx.request_repaint();

    while !stop_flag.load(Ordering::Relaxed) {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        let mut total_bytes = 0u64;
        let mut seg_count = 0usize;
        if let Ok(rd) = std::fs::read_dir(&session_dir) {
            for ent in rd.flatten() {
                if ent.path().extension().and_then(|s| s.to_str()) == Some("mkv") {
                    seg_count += 1;
                    total_bytes += ent.metadata().map(|m| m.len()).unwrap_or(0);
                }
            }
        }
        if let Ok(mut s) = shared.lock()
            && let RecorderStatus::Recording {
                segments_done,
                estimated_mb,
                mic_muted,
                ..
            } = &mut s.recorder
        {
            *segments_done = seg_count;
            *estimated_mb = total_bytes as f64 / (1024.0 * 1024.0);
            *mic_muted = mic_muted_flag.load(Ordering::Relaxed);
        }
        ctx.request_repaint();
        thread::sleep(Duration::from_millis(500));
    }

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"q\n");
        let _ = stdin.flush();
    }
    let _ = child.wait();

    if let Some(h) = sys_h {
        let _ = h.stop_and_join();
    }
    if let Some(h) = mic_h {
        let _ = h.stop_and_join();
    }

    if let Ok(mut s) = shared.lock() {
        s.recorder = RecorderStatus::Muxing {
            output_path: final_output.clone(),
        };
    }
    ctx.request_repaint();

    let mut mkvs: Vec<PathBuf> = std::fs::read_dir(&session_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("mkv"))
        .collect();
    mkvs.sort();

    let note = concat_and_mux_ffmpeg(
        &ffmpeg,
        &mkvs,
        sys_wav.as_deref(),
        mic_wav.as_deref(),
        cfg.mix_audio_tracks,
        None,
        &final_output,
    )?;
    Ok((final_output, Some(note)))
}

struct ActiveSession {
    running: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    mic_muted_flag: Arc<AtomicBool>,
}

struct ReplayHandle {
    stop_flag: Arc<AtomicBool>,
    dir: PathBuf,
    ffmpeg: String,
}

fn spawn_instant_replay(
    ffmpeg: String,
    cfg: RecorderConfig,
    shared: Arc<Mutex<SharedState>>,
    ctx: egui::Context,
) -> ReplayHandle {
    let dir = videos_dir().join("replay_buffer");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop_flag);
    let dir_c = dir.clone();
    let ffmpeg_c = ffmpeg.clone();

    if let Ok(mut s) = shared.lock() {
        s.replay_active = true;
        s.replay_status = format!("即时回放缓冲中（保留最近 {} 秒）", cfg.replay_buffer_secs);
    }
    ctx.request_repaint();

    thread::spawn(move || {
        let mons = list_monitors();
        let (ox, oy, cw, ch) = mons
            .first()
            .map(|m| (m.left, m.top, even((m.right - m.left) as u32), even((m.bottom - m.top) as u32)))
            .unwrap_or((0, 0, 1920, 1080));
        let enc = pick_ffmpeg_encoder(&ffmpeg_c, cfg.prefer_hevc, cfg.prefer_hw_encoder);
        let chunk_secs = 5u32;
        let keep_chunks = ((cfg.replay_buffer_secs.clamp(30, 60) + chunk_secs - 1) / chunk_secs) as usize + 1;
        let pattern = dir_c.join("chunk_%05d.mkv").to_string_lossy().to_string();

        let child = Command::new(&ffmpeg_c)
            .args([
                "-y",
                "-f",
                "gdigrab",
                "-framerate",
                "30",
                "-offset_x",
                &ox.to_string(),
                "-offset_y",
                &oy.to_string(),
                "-video_size",
                &format!("{cw}x{ch}"),
                "-i",
                "desktop",
                "-c:v",
                enc,
                "-b:v",
                "12M",
                "-f",
                "segment",
                "-segment_time",
                &chunk_secs.to_string(),
                "-reset_timestamps",
                "1",
                &pattern,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();

        let Ok(mut proc) = child else {
            if let Ok(mut s) = shared.lock() {
                s.replay_active = false;
                s.replay_status = "启动即时回放失败（请检查 ffmpeg）".to_string();
            }
            ctx.request_repaint();
            return;
        };

        while !stop_c.load(Ordering::Relaxed) {
            if let Ok(Some(_)) = proc.try_wait() {
                break;
            }
            // 仅保留最近 N 个 5 秒分片
            if let Ok(rd) = std::fs::read_dir(&dir_c) {
                let mut chunks: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("mkv"))
                    .collect();
                chunks.sort();
                while chunks.len() > keep_chunks {
                    let old = chunks.remove(0);
                    let _ = std::fs::remove_file(old);
                }
            }
            thread::sleep(Duration::from_secs(2));
        }

        if let Some(mut stdin) = proc.stdin.take() {
            let _ = stdin.write_all(b"q\n");
        }
        let _ = proc.wait();
        if let Ok(mut s) = shared.lock() {
            s.replay_active = false;
            s.replay_status = "即时回放已停止".to_string();
        }
        ctx.request_repaint();
    });

    ReplayHandle {
        stop_flag,
        dir,
        ffmpeg,
    }
}

fn spawn_capture(
    shared: Arc<Mutex<SharedState>>,
    ctx: egui::Context,
) -> ActiveSession {
    let cfg = shared
        .lock()
        .map(|s| s.config.recorder.clone())
        .unwrap_or_default();

    let running = Arc::new(AtomicBool::new(true));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let paused_flag = Arc::new(AtomicBool::new(false));
    let mic_muted_flag = Arc::new(AtomicBool::new(cfg.mic_muted));

    let running_c = Arc::clone(&running);
    let stop_c = Arc::clone(&stop_flag);
    let paused_c = Arc::clone(&paused_flag);
    let mic_c = Arc::clone(&mic_muted_flag);

    thread::spawn(move || {
        let res = (|| -> Result<Option<(String, Option<String>)>, String> {
            // 4.4 倒计时
            if cfg.countdown_secs > 0 {
                for left in (1..=cfg.countdown_secs).rev() {
                    if stop_c.load(Ordering::Relaxed) {
                        if let Ok(mut s) = shared.lock() {
                            s.recorder = RecorderStatus::Idle;
                        }
                        ctx.request_repaint();
                        return Ok(None);
                    }
                    if let Ok(mut s) = shared.lock() {
                        s.recorder = RecorderStatus::Countdown {
                            remaining_secs: left,
                        };
                    }
                    ctx.request_repaint();
                    thread::sleep(Duration::from_secs(1));
                }
            }

            let ffmpeg_opt = resolve_ffmpeg(&cfg);

            // 若选择主屏/自定义区域且系统存在 ffmpeg，则走崩溃安全 MKV 分片 + gdigrab 路径
            if matches!(
                cfg.source,
                RecordSourceKind::PrimaryMonitor | RecordSourceKind::CustomRegion
            ) && let Some(ffmpeg) = ffmpeg_opt.clone()
            {
                return run_ffmpeg_gdigrab_session(
                    ffmpeg,
                    cfg,
                    stop_c,
                    paused_c,
                    mic_c,
                    Arc::clone(&shared),
                    ctx.clone(),
                )
                .map(Some);
            }

            // 默认走 windows-capture 2.0.1 原生 WGC 硬编分片路径（支持任意窗口/显示器，DRM 受保护内容会输出黑屏）
            if let Ok(mut s) = shared.lock() {
                s.recorder = RecorderStatus::Picking;
            }
            ctx.request_repaint();

            let Some(item) = GraphicsCapturePicker::pick_item().map_err(|e| format!("{e}"))? else {
                if let Ok(mut s) = shared.lock() {
                    s.recorder = RecorderStatus::Idle;
                }
                ctx.request_repaint();
                return Ok(None);
            };

            let (raw_w, raw_h) = item.size().map_err(|e| format!("{e}"))?;
            let width = even(raw_w.max(2) as u32);
            let height = even(raw_h.max(2) as u32);

            let session_dir = videos_dir().join(format!(
                "wgc_{}",
                chrono::Local::now().format("%Y%m%d_%H%M%S")
            ));
            std::fs::create_dir_all(&session_dir).map_err(|e| format!("创建目录失败: {e}"))?;
            let final_output = build_output_path("island_wgc", "mp4");

            let sys_wav = if cfg.record_system_audio {
                Some(session_dir.join("system.wav").to_string_lossy().to_string())
            } else {
                None
            };
            let mic_wav = if cfg.record_mic {
                Some(session_dir.join("mic.wav").to_string_lossy().to_string())
            } else {
                None
            };

            let sys_audio_slot = Arc::new(Mutex::new(None));
            let mic_audio_slot = Arc::new(Mutex::new(None));
            let segments_out = Arc::new(Mutex::new(Vec::<PathBuf>::new()));

            let flags = CaptureFlags {
                width,
                height,
                session_dir: session_dir.clone(),
                final_output_path: final_output.clone(),
                sys_wav: sys_wav.clone(),
                mic_wav: mic_wav.clone(),
                config: cfg.clone(),
                stop_flag: Arc::clone(&stop_c),
                paused_flag: Arc::clone(&paused_c),
                mic_muted_flag: Arc::clone(&mic_c),
                sys_audio_slot: Arc::clone(&sys_audio_slot),
                mic_audio_slot: Arc::clone(&mic_audio_slot),
                segments_out: Arc::clone(&segments_out),
                shared: Arc::clone(&shared),
                ctx: ctx.clone(),
            };

            let settings = Settings::new(
                item,
                CursorCaptureSettings::Default,
                DrawBorderSettings::Default,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Default,
                DirtyRegionSettings::Default,
                ColorFormat::Rgba8,
                flags,
            );

            SegmentedWgcRecorder::start(settings).map_err(|e| format!("{e}"))?;

            if let Some(h) = sys_audio_slot.lock().ok().and_then(|mut g| g.take()) {
                let _ = h.stop_and_join();
            }
            if let Some(h) = mic_audio_slot.lock().ok().and_then(|mut g| g.take()) {
                let _ = h.stop_and_join();
            }

            if let Ok(mut s) = shared.lock() {
                s.recorder = RecorderStatus::Muxing {
                    output_path: final_output.clone(),
                };
            }
            ctx.request_repaint();

            let segs = segments_out.lock().map(|v| v.clone()).unwrap_or_default();
            if let Some(ffmpeg) = ffmpeg_opt {
                let target_res = cfg.resolution.dimensions();
                let note = concat_and_mux_ffmpeg(
                    &ffmpeg,
                    &segs,
                    sys_wav.as_deref(),
                    mic_wav.as_deref(),
                    cfg.mix_audio_tracks,
                    target_res,
                    &final_output,
                )?;
                Ok(Some((final_output, Some(note))))
            } else if let Some(first) = segs.first() {
                let _ = std::fs::copy(first, &final_output);
                Ok(Some((
                    final_output,
                    Some(format!(
                        "未检测到 ffmpeg，共保留 {} 个分片与 WAV 音轨于: {}",
                        segs.len(),
                        session_dir.display()
                    )),
                )))
            } else {
                Err("未生成任何视频分片".to_string())
            }
        })();

        running_c.store(false, Ordering::Relaxed);

        match res {
            Ok(Some((path, note))) => {
                if let Ok(mut s) = shared.lock() {
                    s.recorder = RecorderStatus::Saved {
                        output_path: path,
                        note,
                    };
                }
            }
            Ok(None) => {}
            Err(e) => {
                if let Ok(mut s) = shared.lock() {
                    s.recorder = RecorderStatus::Error(e);
                }
            }
        }
        ctx.request_repaint();
    });

    ActiveSession {
        running,
        stop_flag,
        paused_flag,
        mic_muted_flag,
    }
}

pub fn run_recorder_worker(
    shared: Arc<Mutex<SharedState>>,
    cmd_rx: Receiver<RecorderCmd>,
    ctx: egui::Context,
) {
    let init_cfg = shared
        .lock()
        .map(|s| s.config.recorder.clone())
        .unwrap_or_default();
    let note = if let Some(ff) = resolve_ffmpeg(&init_cfg) {
        let enc = pick_ffmpeg_encoder(&ff, init_cfg.prefer_hevc, init_cfg.prefer_hw_encoder);
        format!("就绪 · WGC + FFmpeg ({enc})")
    } else {
        "就绪 · WGC 原生硬编（未检测到 ffmpeg：多轨/区域/即时回放需安装 ffmpeg）".to_string()
    };
    if let Ok(mut s) = shared.lock() {
        s.recorder_engine_note = note;
    }
    ctx.request_repaint();

    let mut session: Option<ActiveSession> = None;
    let mut replay: Option<ReplayHandle> = None;

    // 4.5 严禁任何自动录制：仅响应用户手动点击或全局热键指令
    while let Ok(cmd) = cmd_rx.recv() {
        if session
            .as_ref()
            .is_some_and(|s| !s.running.load(Ordering::Relaxed))
        {
            session = None;
        }

        match cmd {
            RecorderCmd::Start => {
                if session.is_none() {
                    session = Some(spawn_capture(Arc::clone(&shared), ctx.clone()));
                }
            }
            RecorderCmd::Stop => {
                if let Some(s) = &session {
                    s.stop_flag.store(true, Ordering::Relaxed);
                }
            }
            RecorderCmd::Toggle => {
                if let Some(s) = &session {
                    s.stop_flag.store(true, Ordering::Relaxed);
                } else {
                    session = Some(spawn_capture(Arc::clone(&shared), ctx.clone()));
                }
            }
            RecorderCmd::TogglePause => {
                if let Some(s) = &session {
                    let next = !s.paused_flag.load(Ordering::Relaxed);
                    s.paused_flag.store(next, Ordering::Relaxed);
                    if let Ok(mut st) = shared.lock()
                        && let RecorderStatus::Recording { paused, .. } = &mut st.recorder
                    {
                        *paused = next;
                    }
                    ctx.request_repaint();
                }
            }
            RecorderCmd::ToggleMicMute => {
                if let Ok(mut st) = shared.lock() {
                    st.config.recorder.mic_muted = !st.config.recorder.mic_muted;
                    let m = st.config.recorder.mic_muted;
                    if let RecorderStatus::Recording { mic_muted, .. } = &mut st.recorder {
                        *mic_muted = m;
                    }
                    if let Some(s) = &session {
                        s.mic_muted_flag.store(m, Ordering::Relaxed);
                    }
                }
                ctx.request_repaint();
            }
            RecorderCmd::ToggleReplayBuffer => {
                if let Some(r) = replay.take() {
                    r.stop_flag.store(true, Ordering::Relaxed);
                } else {
                    let cfg = shared
                        .lock()
                        .map(|s| s.config.recorder.clone())
                        .unwrap_or_default();
                    if let Some(ff) = resolve_ffmpeg(&cfg) {
                        replay = Some(spawn_instant_replay(ff, cfg, Arc::clone(&shared), ctx.clone()));
                    } else {
                        if let Ok(mut s) = shared.lock() {
                            s.replay_status = "未检测到 ffmpeg，无法开启即时回放".to_string();
                        }
                        ctx.request_repaint();
                    }
                }
            }
            RecorderCmd::SaveInstantReplay => {
                if let Some(ref r) = replay {
                    let dir = r.dir.clone();
                    let ff = r.ffmpeg.clone();
                    let s_c = Arc::clone(&shared);
                    let ctx_c = ctx.clone();
                    thread::spawn(move || {
                        let mut chunks: Vec<PathBuf> = std::fs::read_dir(&dir)
                            .ok()
                            .into_iter()
                            .flatten()
                            .flatten()
                            .map(|e| e.path())
                            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("mkv"))
                            .collect();
                        chunks.sort();
                        // 避开正在写入的最后一个分片
                        if chunks.len() > 1 {
                            chunks.pop();
                        }
                        let out = build_output_path("island_replay", "mp4");
                        let msg = match concat_and_mux_ffmpeg(&ff, &chunks, None, None, true, None, &out) {
                            Ok(_) => format!("回放已保存: {out}"),
                            Err(e) => format!("回放保存失败: {e}"),
                        };
                        if let Ok(mut s) = s_c.lock() {
                            s.replay_status = msg;
                        }
                        ctx_c.request_repaint();
                    });
                } else {
                    if let Ok(mut s) = shared.lock() {
                        s.replay_status = "请先手动开启即时回放缓冲".to_string();
                    }
                    ctx.request_repaint();
                }
            }
        }
    }
}

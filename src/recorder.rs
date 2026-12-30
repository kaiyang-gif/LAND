use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
use windows_capture::encoder::{
    AudioSettingsBuilder, ContainerSettingsBuilder, VideoEncoder, VideoSettingsBuilder,
    VideoSettingsSubType,
};
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_picker::GraphicsCapturePicker;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};

use crate::audio::{self, AudioCaptureHandle};
use crate::state::{RecorderCmd, RecorderConfig, RecorderStatus, SharedState};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn build_output_path() -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dir = std::env::var("USERPROFILE")
        .map(|p| format!(r"{p}\Videos"))
        .unwrap_or_else(|_| ".".to_string());
    format!(r"{dir}\island_4k_{ts}.mp4")
}

fn build_video_encoder(
    width: u32,
    height: u32,
    config: &RecorderConfig,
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
        .frame_rate(config.fps)
        .bitrate(config.bitrate_bps);

    let encoder = VideoEncoder::new(
        video_settings,
        AudioSettingsBuilder::default().disabled(true),
        ContainerSettingsBuilder::default(),
        output_path,
    )?;
    Ok(encoder)
}

struct CaptureFlags {
    width: u32,
    height: u32,
    video_output_path: String,
    final_output_path: String,
    audio_wav_path: Option<String>,
    config: RecorderConfig,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    audio_slot: Arc<Mutex<Option<AudioCaptureHandle>>>,
    shared: Arc<Mutex<SharedState>>,
    ctx: egui::Context,
}

struct ScreenRecorder {
    encoder: Option<VideoEncoder>,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    ctx: egui::Context,
}

impl GraphicsCaptureApiHandler for ScreenRecorder {
    type Flags = CaptureFlags;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let f = ctx.flags;

        let (encoder, codec_label) = match build_video_encoder(
            f.width,
            f.height,
            &f.config,
            &f.video_output_path,
            f.config.hevc,
        ) {
            Ok(enc) => (
                enc,
                if f.config.hevc {
                    "H.265/HEVC".to_string()
                } else {
                    "H.264".to_string()
                },
            ),
            Err(hevc_err) if f.config.hevc => {
                let enc = build_video_encoder(
                    f.width,
                    f.height,
                    &f.config,
                    &f.video_output_path,
                    false,
                )
                .map_err(|h264_err| {
                    format!("HEVC 失败({hevc_err})，回退 H.264 亦失败({h264_err})")
                })?;
                (enc, "H.264 (已回退)".to_string())
            }
            Err(e) => return Err(e),
        };

        let audio_active = if let Some(wav_path) = f.audio_wav_path {
            let handle = audio::start_loopback_wav(wav_path, Arc::clone(&f.paused_flag));
            if let Ok(mut slot) = f.audio_slot.lock() {
                *slot = Some(handle);
            }
            true
        } else {
            false
        };

        if let Ok(mut s) = f.shared.lock() {
            s.recorder = RecorderStatus::Recording {
                started_at: Instant::now(),
                output_path: f.final_output_path,
                width: f.width,
                height: f.height,
                paused: false,
                codec_label,
                audio_active,
            };
        }
        f.ctx.request_repaint();

        Ok(Self {
            encoder: Some(encoder),
            stop_flag: f.stop_flag,
            paused_flag: f.paused_flag,
            ctx: f.ctx,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        capture_control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        if self.stop_flag.load(Ordering::Relaxed) {
            if let Some(encoder) = self.encoder.take() {
                encoder.finish()?;
            }
            capture_control.stop();
            return Ok(());
        }

        if self.paused_flag.load(Ordering::Relaxed) {
            return Ok(());
        }

        if let Some(encoder) = self.encoder.as_mut() {
            encoder.send_frame(frame)?;
        }
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        if let Some(encoder) = self.encoder.take() {
            let _ = encoder.finish();
        }
        self.stop_flag.store(true, Ordering::Relaxed);
        self.ctx.request_repaint();
        Ok(())
    }
}

fn mux_video_and_audio(
    video_tmp: &str,
    audio_wav: &str,
    final_output: &str,
) -> Result<Option<String>, String> {
    if !Path::new(video_tmp).exists() {
        return Err("临时视频文件不存在，编码可能提前中断".to_string());
    }

    if !Path::new(audio_wav).exists() {
        std::fs::rename(video_tmp, final_output)
            .map_err(|e| format!("重命名视频文件失败: {e}"))?;
        return Ok(Some("音频文件缺失，已仅保存视频".to_string()));
    }

    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-i",
            video_tmp,
            "-i",
            audio_wav,
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-shortest",
            final_output,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    match status {
        Ok(s) if s.success() => {
            let _ = std::fs::remove_file(video_tmp);
            let _ = std::fs::remove_file(audio_wav);
            Ok(Some("已封装系统音频 (AAC 192kbps)".to_string()))
        }
        Ok(s) => {
            let _ = std::fs::rename(video_tmp, final_output);
            Ok(Some(format!(
                "ffmpeg 封装退出码 {s:?}，音轨已保留于: {audio_wav}"
            )))
        }
        Err(_) => {
            let _ = std::fs::rename(video_tmp, final_output);
            Ok(Some(format!(
                "未检测到 ffmpeg，音轨已另存为: {audio_wav}"
            )))
        }
    }
}

struct ActiveSession {
    running: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
}

fn spawn_capture(
    output_path: String,
    shared: Arc<Mutex<SharedState>>,
    ctx: egui::Context,
) -> ActiveSession {
    let config = shared
        .lock()
        .map(|s| s.recorder_config.clone())
        .unwrap_or_default();

    let running = Arc::new(AtomicBool::new(true));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let paused_flag = Arc::new(AtomicBool::new(false));

    let running_c = Arc::clone(&running);
    let stop_c = Arc::clone(&stop_flag);
    let paused_c = Arc::clone(&paused_flag);

    if let Ok(mut s) = shared.lock() {
        s.recorder = RecorderStatus::Picking;
    }
    ctx.request_repaint();

    thread::spawn(move || {
        let stem = output_path.strip_suffix(".mp4").unwrap_or(&output_path);
        let (video_tmp, audio_wav_opt) = if config.system_audio {
            (format!("{stem}.video.mp4"), Some(format!("{stem}.audio.wav")))
        } else {
            (output_path.clone(), None)
        };

        let audio_slot: Arc<Mutex<Option<AudioCaptureHandle>>> = Arc::new(Mutex::new(None));

        let run_result = (|| -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
            let Some(item) = GraphicsCapturePicker::pick_item()? else {
                if let Ok(mut s) = shared.lock() {
                    s.recorder = RecorderStatus::Idle;
                }
                ctx.request_repaint();
                return Ok(None);
            };

            let (raw_w, raw_h) = item.size()?;
            let width = raw_w.max(2) as u32;
            let height = raw_h.max(2) as u32;
            let width = width - (width % 2);
            let height = height - (height % 2);

            let flags = CaptureFlags {
                width,
                height,
                video_output_path: video_tmp.clone(),
                final_output_path: output_path.clone(),
                audio_wav_path: audio_wav_opt.clone(),
                config,
                stop_flag: Arc::clone(&stop_c),
                paused_flag: Arc::clone(&paused_c),
                audio_slot: Arc::clone(&audio_slot),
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

            ScreenRecorder::start(settings)?;

            if let Ok(mut s) = shared.lock() {
                s.recorder = RecorderStatus::Muxing {
                    output_path: output_path.clone(),
                };
            }
            ctx.request_repaint();

            let audio_handle = audio_slot.lock().ok().and_then(|mut g| g.take());
            let mut note = None;
            if let Some(handle) = audio_handle {
                match handle.stop_and_join() {
                    Ok(summary) => {
                        note = mux_video_and_audio(&video_tmp, &summary.wav_path, &output_path)?;
                    }
                    Err(audio_err) => {
                        if Path::new(&video_tmp).exists() && video_tmp != output_path {
                            let _ = std::fs::rename(&video_tmp, &output_path);
                        }
                        note = Some(format!("音频内录异常，已仅保存视频: {audio_err}"));
                    }
                }
            }

            Ok(Some(note.unwrap_or_default()))
        })();

        if let Some(handle) = audio_slot.lock().ok().and_then(|mut g| g.take()) {
            let _ = handle.stop_and_join();
        }

        running_c.store(false, Ordering::Relaxed);

        match run_result {
            Ok(Some(note_str)) => {
                if let Ok(mut s) = shared.lock() {
                    s.recorder = RecorderStatus::Saved {
                        output_path,
                        note: if note_str.is_empty() {
                            None
                        } else {
                            Some(note_str)
                        },
                    };
                }
            }
            Ok(None) => {}
            Err(e) => {
                if let Ok(mut s) = shared.lock() {
                    s.recorder = RecorderStatus::Error(e.to_string());
                }
            }
        }
        ctx.request_repaint();
    });

    ActiveSession {
        running,
        stop_flag,
        paused_flag,
    }
}

pub fn run_recorder_worker(
    shared: Arc<Mutex<SharedState>>,
    cmd_rx: Receiver<RecorderCmd>,
    ctx: egui::Context,
) {
    let mut session: Option<ActiveSession> = None;

    while let Ok(cmd) = cmd_rx.recv() {
        if session
            .as_ref()
            .is_some_and(|s| !s.running.load(Ordering::Relaxed))
        {
            session = None;
        }

        match cmd {
            RecorderCmd::Start { output_path } => {
                if session.is_none() {
                    session = Some(spawn_capture(output_path, Arc::clone(&shared), ctx.clone()));
                }
            }
            RecorderCmd::Stop => {
                if let Some(s) = &session {
                    s.stop_flag.store(true, Ordering::Relaxed);
                }
            }
            RecorderCmd::Toggle { output_path } => {
                if let Some(s) = &session {
                    s.stop_flag.store(true, Ordering::Relaxed);
                } else {
                    session = Some(spawn_capture(output_path, Arc::clone(&shared), ctx.clone()));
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
        }
    }
}

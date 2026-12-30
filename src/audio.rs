use std::ffi::c_void;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};

pub const TARGET_SAMPLE_RATE: u32 = 48_000;

#[derive(Debug, Clone)]
pub struct AudioSummary {
    pub wav_path: String,
    #[allow(dead_code)]
    pub sample_rate: u32,
    #[allow(dead_code)]
    pub frames_written: u64,
}

pub struct AudioCaptureHandle {
    stop_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<Result<AudioSummary, String>>>,
}

impl AudioCaptureHandle {
    pub fn stop_and_join(mut self) -> Result<AudioSummary, String> {
        self.stop_flag.store(true, Ordering::Relaxed);
        match self.join.take() {
            Some(handle) => handle
                .join()
                .map_err(|_| "音频采集线程异常退出".to_string())?,
            None => Err("音频采集线程句柄已释放".to_string()),
        }
    }
}

struct CoTaskMemGuard(*mut c_void);

impl Drop for CoTaskMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0 as *const c_void)) };
        }
    }
}

#[derive(Clone, Copy)]
enum RawSampleFormat {
    Float32,
    Pcm16,
    Pcm24,
    Pcm32,
}

struct MixFormat {
    sample_rate: u32,
    channels: usize,
    block_align: usize,
    raw_fmt: RawSampleFormat,
}

fn parse_mix_format(pwfx: *const WAVEFORMATEX) -> Result<MixFormat, String> {
    let w_format_tag = unsafe { (*pwfx).wFormatTag };
    let channels = unsafe { (*pwfx).nChannels } as usize;
    let sample_rate = unsafe { (*pwfx).nSamplesPerSec };
    let bits_per_sample = unsafe { (*pwfx).wBitsPerSample };
    let block_align = unsafe { (*pwfx).nBlockAlign } as usize;
    let cb_size = unsafe { (*pwfx).cbSize };

    if channels == 0 || sample_rate == 0 || block_align == 0 {
        return Err("无效的默认音频混音格式".to_string());
    }

    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    const SUBTYPE_TAIL: [u8; 12] = [
        0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
    ];

    let is_float = match w_format_tag {
        WAVE_FORMAT_IEEE_FLOAT => true,
        WAVE_FORMAT_PCM => false,
        WAVE_FORMAT_EXTENSIBLE if cb_size >= 22 => {
            let sub_bytes: [u8; 16] =
                unsafe { std::ptr::read_unaligned((pwfx as *const u8).add(24) as *const [u8; 16]) };
            let data1 =
                u32::from_le_bytes([sub_bytes[0], sub_bytes[1], sub_bytes[2], sub_bytes[3]]);
            let tail = &sub_bytes[4..16];
            if tail != SUBTYPE_TAIL {
                return Err(format!("不支持的音频子格式 GUID data1={data1:#x}"));
            }
            match data1 {
                3 => true,
                1 => false,
                other => return Err(format!("不支持的音频 SubFormat: {other}")),
            }
        }
        other => return Err(format!("不支持的音频格式标识: {other:#x}")),
    };

    let raw_fmt = match (is_float, bits_per_sample) {
        (true, 32) => RawSampleFormat::Float32,
        (false, 16) => RawSampleFormat::Pcm16,
        (false, 24) => RawSampleFormat::Pcm24,
        (false, 32) => RawSampleFormat::Pcm32,
        _ => {
            return Err(format!(
                "不支持的采样位深: float={is_float}, bits={bits_per_sample}"
            ));
        }
    };

    Ok(MixFormat {
        sample_rate,
        channels,
        block_align,
        raw_fmt,
    })
}

fn sample_to_i16(frame: &[u8], ch: usize, fmt: RawSampleFormat) -> i16 {
    match fmt {
        RawSampleFormat::Float32 => {
            let start = ch * 4;
            let Some(b) = frame.get(start..start + 4) else {
                return 0;
            };
            let s = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
        }
        RawSampleFormat::Pcm16 => {
            let start = ch * 2;
            let Some(b) = frame.get(start..start + 2) else {
                return 0;
            };
            i16::from_le_bytes([b[0], b[1]])
        }
        RawSampleFormat::Pcm24 => {
            let start = ch * 3;
            let Some(b) = frame.get(start..start + 3) else {
                return 0;
            };
            (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 16) as i16
        }
        RawSampleFormat::Pcm32 => {
            let start = ch * 4;
            let Some(b) = frame.get(start..start + 4) else {
                return 0;
            };
            (i32::from_le_bytes([b[0], b[1], b[2], b[3]]) >> 16) as i16
        }
    }
}

/// 简单线性重采样到 48 kHz 立体声 i16
fn resample_stereo(src: &[(i16, i16)], src_rate: u32, dst_rate: u32, out: &mut Vec<u8>) {
    if src.is_empty() {
        return;
    }
    if src_rate == dst_rate {
        out.reserve(src.len() * 4);
        for &(l, r) in src {
            out.extend_from_slice(&l.to_le_bytes());
            out.extend_from_slice(&r.to_le_bytes());
        }
        return;
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let dst_len = ((src.len() as f64) / ratio).round().max(1.0) as usize;
    out.reserve(dst_len * 4);
    for i in 0..dst_len {
        let pos = i as f64 * ratio;
        let idx = (pos.floor() as usize).min(src.len() - 1);
        let next = (idx + 1).min(src.len() - 1);
        let frac = pos - idx as f64;
        let l = (src[idx].0 as f64 * (1.0 - frac) + src[next].0 as f64 * frac) as i16;
        let r = (src[idx].1 as f64 * (1.0 - frac) + src[next].1 as f64 * frac) as i16;
        out.extend_from_slice(&l.to_le_bytes());
        out.extend_from_slice(&r.to_le_bytes());
    }
}

struct WavWriter {
    writer: BufWriter<File>,
    data_bytes: u32,
}

impl WavWriter {
    fn create(path: &str, sample_rate: u32) -> std::io::Result<Self> {
        let mut writer = BufWriter::new(File::create(path)?);
        let channels: u16 = 2;
        let bits_per_sample: u16 = 16;
        let block_align: u16 = channels * (bits_per_sample / 8);
        let byte_rate: u32 = sample_rate * block_align as u32;

        writer.write_all(b"RIFF")?;
        writer.write_all(&0u32.to_le_bytes())?;
        writer.write_all(b"WAVE")?;
        writer.write_all(b"fmt ")?;
        writer.write_all(&16u32.to_le_bytes())?;
        writer.write_all(&1u16.to_le_bytes())?;
        writer.write_all(&channels.to_le_bytes())?;
        writer.write_all(&sample_rate.to_le_bytes())?;
        writer.write_all(&byte_rate.to_le_bytes())?;
        writer.write_all(&block_align.to_le_bytes())?;
        writer.write_all(&bits_per_sample.to_le_bytes())?;
        writer.write_all(b"data")?;
        writer.write_all(&0u32.to_le_bytes())?;

        Ok(Self {
            writer,
            data_bytes: 0,
        })
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        if let Some(next_total) = self.data_bytes.checked_add(bytes.len() as u32)
            && next_total <= u32::MAX - 36
        {
            self.writer.write_all(bytes)?;
            self.data_bytes = next_total;
        }
        Ok(())
    }

    fn finish(self) -> std::io::Result<()> {
        let mut file = self.writer.into_inner()?;
        let riff_size = 36u32.saturating_add(self.data_bytes);
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&riff_size.to_le_bytes())?;
        file.seek(SeekFrom::Start(40))?;
        file.write_all(&self.data_bytes.to_le_bytes())?;
        file.flush()
    }
}

fn drain_packets(capture_client: &IAudioCaptureClient) -> Result<(), String> {
    loop {
        let next = unsafe { capture_client.GetNextPacketSize() }
            .map_err(|e| format!("读取音频队列失败: {e}"))?;
        if next == 0 {
            break;
        }
        let mut data_ptr = std::ptr::null_mut();
        let mut num_frames = 0u32;
        let mut flags = 0u32;
        unsafe {
            capture_client
                .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                .map_err(|e| format!("获取音频包失败: {e}"))?;
            capture_client
                .ReleaseBuffer(num_frames)
                .map_err(|e| format!("释放音频包失败: {e}"))?;
        }
    }
    Ok(())
}

/// 启动系统内录（is_mic = false）或麦克风采集（is_mic = true）
pub fn start_wasapi_wav(
    wav_path: String,
    is_mic: bool,
    paused: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
) -> AudioCaptureHandle {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop_flag);

    let join = thread::spawn(move || {
        let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let should_uninit = com_hr.is_ok();

        let result = run_capture_inner(wav_path, is_mic, stop_c, paused, muted);

        if should_uninit {
            unsafe { CoUninitialize() };
        }
        result
    });

    AudioCaptureHandle {
        stop_flag,
        join: Some(join),
    }
}

fn run_capture_inner(
    wav_path: String,
    is_mic: bool,
    stop_flag: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
) -> Result<AudioSummary, String> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("创建 MMDeviceEnumerator 失败: {e}"))?;

    let data_flow = if is_mic { eCapture } else { eRender };
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(data_flow, eConsole) }
        .map_err(|e| format!("未找到默认{}设备: {e}", if is_mic { "麦克风" } else { "播放" }))?;

    let audio_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| format!("激活 IAudioClient 失败: {e}"))?;

    let pwfx = unsafe { audio_client.GetMixFormat() }
        .map_err(|e| format!("获取混音格式失败: {e}"))?;
    let _pwfx_guard = CoTaskMemGuard(pwfx as *mut c_void);

    let fmt = parse_mix_format(pwfx)?;
    let stream_flags = if is_mic {
        0
    } else {
        AUDCLNT_STREAMFLAGS_LOOPBACK
    };

    unsafe {
        audio_client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                stream_flags,
                2_000_000,
                0,
                pwfx,
                None,
            )
            .map_err(|e| format!("初始化 WASAPI 采集失败: {e}"))?;
    }

    let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }
        .map_err(|e| format!("获取 IAudioCaptureClient 失败: {e}"))?;

    let mut wav = WavWriter::create(&wav_path, TARGET_SAMPLE_RATE)
        .map_err(|e| format!("创建临时 WAV 文件失败: {e}"))?;

    unsafe { audio_client.Start() }.map_err(|e| format!("启动音频捕获失败: {e}"))?;

    let mut frames_written: u64 = 0;
    let mut active_elapsed = Duration::ZERO;
    let mut last_tick = Instant::now();
    let mut stereo_buf: Vec<(i16, i16)> = Vec::with_capacity(fmt.sample_rate as usize / 20);
    let mut scratch = Vec::<u8>::with_capacity(TARGET_SAMPLE_RATE as usize / 10 * 4);
    let silence_tolerance = (TARGET_SAMPLE_RATE / 25) as u64;

    while !stop_flag.load(Ordering::Relaxed) {
        let now = Instant::now();
        let dt = now.saturating_duration_since(last_tick);
        last_tick = now;

        if paused.load(Ordering::Relaxed) {
            let _ = drain_packets(&capture_client);
            thread::sleep(Duration::from_millis(10));
            continue;
        }

        active_elapsed += dt;
        let mut received_any = false;
        let is_muted = is_mic && muted.load(Ordering::Relaxed);

        loop {
            let next_frames = unsafe { capture_client.GetNextPacketSize() }
                .map_err(|e| format!("读取音频包长度失败: {e}"))?;
            if next_frames == 0 {
                break;
            }
            received_any = true;

            let mut data_ptr = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut flags = 0u32;
            unsafe {
                capture_client
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .map_err(|e| format!("获取音频数据失败: {e}"))?;
            }

            let nf = num_frames as usize;
            let expected_frames = (active_elapsed.as_secs_f64() * TARGET_SAMPLE_RATE as f64) as u64;
            let approx_out =
                ((nf as f64) * (TARGET_SAMPLE_RATE as f64 / fmt.sample_rate as f64)).round() as u64;
            if expected_frames > frames_written + approx_out + silence_tolerance {
                let pad_frames = (expected_frames - frames_written - approx_out) as usize;
                scratch.clear();
                scratch.resize(pad_frames * 4, 0);
                let _ = wav.write_bytes(&scratch);
                frames_written += pad_frames as u64;
            }

            let is_silent = is_muted
                || (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0
                || data_ptr.is_null();

            stereo_buf.clear();
            if is_silent {
                stereo_buf.resize(nf, (0, 0));
            } else {
                let total_bytes = nf * fmt.block_align;
                let raw = unsafe { std::slice::from_raw_parts(data_ptr, total_bytes) };
                for i in 0..nf {
                    let offset = i * fmt.block_align;
                    let Some(frame) = raw.get(offset..offset + fmt.block_align) else {
                        break;
                    };
                    let l = sample_to_i16(frame, 0, fmt.raw_fmt);
                    let r = if fmt.channels >= 2 {
                        sample_to_i16(frame, 1, fmt.raw_fmt)
                    } else {
                        l
                    };
                    stereo_buf.push((l, r));
                }
            }

            unsafe {
                capture_client
                    .ReleaseBuffer(num_frames)
                    .map_err(|e| format!("释放音频缓冲失败: {e}"))?;
            }

            scratch.clear();
            resample_stereo(&stereo_buf, fmt.sample_rate, TARGET_SAMPLE_RATE, &mut scratch);
            if let Err(e) = wav.write_bytes(&scratch) {
                let _ = unsafe { audio_client.Stop() };
                return Err(format!("写入 WAV 失败: {e}"));
            }
            frames_written += (scratch.len() / 4) as u64;
        }

        if !received_any {
            let expected_frames = (active_elapsed.as_secs_f64() * TARGET_SAMPLE_RATE as f64) as u64;
            if expected_frames > frames_written + silence_tolerance {
                let pad_frames = (expected_frames - frames_written) as usize;
                scratch.clear();
                scratch.resize(pad_frames * 4, 0);
                let _ = wav.write_bytes(&scratch);
                frames_written += pad_frames as u64;
            }
        }

        thread::sleep(Duration::from_millis(10));
    }

    let _ = unsafe { audio_client.Stop() };
    wav.finish().map_err(|e| format!("回填 WAV 文件头失败: {e}"))?;

    Ok(AudioSummary {
        wav_path,
        sample_rate: TARGET_SAMPLE_RATE,
        frames_written,
    })
}

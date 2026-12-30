use std::ffi::c_void;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};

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
                .map_err(|_| "音频内录线程异常退出".to_string())?,
            None => Err("音频内录线程句柄已释放".to_string()),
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

pub fn start_loopback_wav(wav_path: String, paused: Arc<AtomicBool>) -> AudioCaptureHandle {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop_flag);

    let join = thread::spawn(move || {
        let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let should_uninit = com_hr.is_ok();

        let result = run_loopback_inner(wav_path, stop_c, paused);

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

fn run_loopback_inner(
    wav_path: String,
    stop_flag: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
) -> Result<AudioSummary, String> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("创建 MMDeviceEnumerator 失败: {e}"))?;

    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .map_err(|e| format!("未找到默认播放设备: {e}"))?;

    let audio_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| format!("激活 IAudioClient 失败: {e}"))?;

    let pwfx = unsafe { audio_client.GetMixFormat() }
        .map_err(|e| format!("获取混音格式失败: {e}"))?;
    let _pwfx_guard = CoTaskMemGuard(pwfx as *mut c_void);

    let fmt = parse_mix_format(pwfx)?;

    let hns_buffer_duration: i64 = 2_000_000;
    unsafe {
        audio_client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                hns_buffer_duration,
                0,
                pwfx,
                None,
            )
            .map_err(|e| format!("初始化 WASAPI Loopback 失败: {e}"))?;
    }

    let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }
        .map_err(|e| format!("获取 IAudioCaptureClient 失败: {e}"))?;

    let mut wav = WavWriter::create(&wav_path, fmt.sample_rate)
        .map_err(|e| format!("创建临时 WAV 文件失败: {e}"))?;

    unsafe { audio_client.Start() }.map_err(|e| format!("启动音频回环捕获失败: {e}"))?;

    let mut frames_written: u64 = 0;
    let mut active_elapsed = Duration::ZERO;
    let mut last_tick = Instant::now();
    let mut scratch = Vec::<u8>::with_capacity(fmt.sample_rate as usize / 10 * 4);
    let silence_tolerance = (fmt.sample_rate / 25) as u64;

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

            let num_frames_usize = num_frames as usize;
            let expected_frames = (active_elapsed.as_secs_f64() * fmt.sample_rate as f64) as u64;
            if expected_frames > frames_written + num_frames as u64 + silence_tolerance {
                let pad_frames = (expected_frames - frames_written - num_frames as u64) as usize;
                scratch.clear();
                scratch.resize(pad_frames * 4, 0);
                let _ = wav.write_bytes(&scratch);
                frames_written += pad_frames as u64;
            }

            let is_silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
            scratch.clear();
            scratch.reserve(num_frames_usize * 4);

            if is_silent {
                scratch.resize(num_frames_usize * 4, 0);
            } else {
                let total_bytes = num_frames_usize * fmt.block_align;
                let raw = unsafe { std::slice::from_raw_parts(data_ptr, total_bytes) };
                for i in 0..num_frames_usize {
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
                    scratch.extend_from_slice(&l.to_le_bytes());
                    scratch.extend_from_slice(&r.to_le_bytes());
                }
            }

            unsafe {
                capture_client
                    .ReleaseBuffer(num_frames)
                    .map_err(|e| format!("释放音频缓冲失败: {e}"))?;
            }

            if let Err(e) = wav.write_bytes(&scratch) {
                let _ = unsafe { audio_client.Stop() };
                return Err(format!("写入 WAV 失败: {e}"));
            }
            frames_written += num_frames as u64;
        }

        if !received_any {
            let expected_frames = (active_elapsed.as_secs_f64() * fmt.sample_rate as f64) as u64;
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
        sample_rate: fmt.sample_rate,
        frames_written,
    })
}

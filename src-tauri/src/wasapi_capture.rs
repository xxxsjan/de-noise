/// WASAPI 共享模式低延迟录音。
///
/// 使用 `windows` crate 直接操作 COM/WASAPI，不依赖 `wasapi` crate。
/// 每个线程自己做 COM MTA init，确保跨线程安全。
///
/// 输出始终是 **mono f32 @ 48 kHz, 480-sample frames**。
/// 如果设备 mix format 不同，内联做 downmix + 线性重采样。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::core::Interface;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::mmcss::ProAudio;
use crate::debug::debug_log;
use crate::wasapi_util;

/// 每帧样本数（10ms @ 48kHz = 480）
pub const FRAME_SAMPLES: usize = 480;
/// 目标采样率
pub const SAMPLE_RATE: u32 = 48000;

/// 帧类型：mono f32, 480 samples
pub type Frame = [f32; FRAME_SAMPLES];

/// 录音线程产生的帧回调。必须轻量且非阻塞——推入 ring buffer 然后返回。
pub trait FrameSink: Send {
    fn on_frame(&mut self, frame: &Frame);
    fn on_glitch(&mut self, _flags: u32) {}
}

pub struct WasapiCapture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WasapiCapture {
    /// 打开录音设备，开始向 sink 推送 480-sample 帧。
    /// 录音线程使用 MMCSS "Pro Audio" 调度。
    pub fn start(device_id: &str, mut sink: Box<dyn FrameSink>) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let device_id = device_id.to_string();

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        let thread = std::thread::Builder::new()
            .name("capture-wasapi".into())
            .spawn(move || {
                if let Err(e) = capture_loop(&device_id, &mut *sink, &stop_thread, &ready_tx) {
                    log::error!("capture loop error: {e}");
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| format!("spawn capture thread: {e}"))?;

        // 等待线程初始化完成，同步获取错误
        ready_rx.recv().map_err(|_| "capture thread died".to_string())??;

        Ok(Self { stop, thread: Some(thread) })
    }
}

impl Drop for WasapiCapture {
    fn drop(&mut self) {
        // 必须先置停止标志再 join：
        // 否则线程会继续访问已随 Box<dyn FrameSink> 释放的 sink → 访问违例。
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn capture_loop(
    device_id: &str,
    sink: &mut dyn FrameSink,
    stop: &AtomicBool,
    ready_tx: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    unsafe {
        wasapi_util::init_com();

        let enumerator = wasapi_util::create_enumerator()?;
        let device = wasapi_util::find_device(&enumerator, device_id, eCapture)?;

        let client: IAudioClient3 = device
            .Activate::<IAudioClient3>(CLSCTX_ALL, None)
            .map_err(|e| format!("IAudioClient::Activate: {e}"))?;

        let mix_ptr = client.GetMixFormat()
            .map_err(|e| format!("GetMixFormat: {e}"))?;
        let mix_info = wasapi_util::parse_mix_format(mix_ptr as *const _);

        let device_rate = mix_info.sample_rate;
        let device_channels = mix_info.channels as usize;
        let needs_convert = !(device_rate == SAMPLE_RATE && device_channels == 1);

        // 采样格式：优先用 parse_mix_format 解析出的 SubFormat 判断。
        // 本机几乎所有设备都是 WAVE_FORMAT_EXTENSIBLE(0xFFFE)，
        // 直接按 tag 分派会导致全部数据被丢弃。
        let is_float = mix_info.is_float;
        let sub_format_str = if is_float {
            "IEEE_FLOAT".to_string()
        } else {
            "PCM".to_string()
        };
        debug_log(&format!(
            "CAPTURE: device_rate={} channels={} format={} needs_convert={}",
            device_rate, device_channels, sub_format_str, needs_convert
        ));

        // 初始化共享流（带 flags / period 兼容性回退）
        // 注意：periodinframes 是「帧数」而非 100ns 时长，且不能带 NOPERSIST，
        // 否则大部分驱动会返回 AUDCLNT_E_INVALID_STREAM_FLAG / _DEVICE_PERIOD。
        let stream = wasapi_util::init_shared_stream(&client, mix_ptr, true)
            .map_err(|e| format!("IAudioClient3::InitializeSharedAudioStream: {e}"))?;

        // mix_ptr 由 WASAPI 分配，Initialize 完成后才能释放
        wasapi_util::free_mix_format(mix_ptr);

        let capture_client: IAudioCaptureClient = client.GetService()
            .map_err(|e| format!("IAudioClient::GetService: {e}"))?;

        let buffer_frames = stream.buffer_frames;
        // 只有事件回调模式才需要 / 能设置事件句柄
        let use_event = stream.flags & AUDCLNT_STREAMFLAGS_EVENTCALLBACK != 0;
        let event = if use_event {
            // WASAPI EVENTCALLBACK 必须用 auto-reset（bManualReset=false）
            let ev = CreateEventW(None, false, false, None)
                .map_err(|e| format!("CreateEventW: {e}"))?;
            client.SetEventHandle(ev)
                .map_err(|e| format!("SetEventHandle: {e}"))?;
            Some(ev)
        } else {
            None
        };

        client.Start()
            .map_err(|e| format!("IAudioClient::Start: {e}"))?;

        let _pro_audio = ProAudio::new();

        let _ = ready_tx.send(Ok(())).map_err(|e| format!("{e:?}"))?;

        let mut frame_accumulator = FrameAccumulator::new();
        let mut converter = if needs_convert {
            Some(InlineConverter::new(device_rate, device_channels, SAMPLE_RATE))
        } else {
            None
        };

        let mut frame_count = 0u64;

        while !stop.load(Ordering::Acquire) {
            if let Some(ev) = event {
                // 事件回调模式：等待驱动信号
                let wait = WaitForSingleObject(ev, 200);
                if wait != WAIT_OBJECT_0 {
                    continue;
                }
            } else {
                // pull 模式：短暂让出线程后轮询
                std::thread::sleep(std::time::Duration::from_millis(10));
            }

            let padding = client.GetCurrentPadding()
                .map_err(|e| format!("GetCurrentPadding: {e}"))?;

            let frames_available = buffer_frames.saturating_sub(padding);
            if frames_available == 0 {
                continue;
            }

            let mut data_ptr = std::ptr::null_mut();
            let mut frames_read = 0u32;
            let mut flags = 0u32;

            capture_client.GetBuffer(
                &mut data_ptr,
                &mut frames_read,
                &mut flags,
                None,
                None,
            )
            .map_err(|e| format!("GetBuffer: {e}"))?;

            if frames_read == 0 {
                continue;
            }

            // 把当前 buffer 的样本转成 mono f32
            let mono: Vec<f32> = if is_float {
                let samples = std::slice::from_raw_parts(
                    data_ptr as *const f32,
                    frames_read as usize * device_channels,
                );
                crate::audio_utils::downmix_to_mono(samples, device_channels)
            } else {
                let samples = std::slice::from_raw_parts(
                    data_ptr as *const i16,
                    frames_read as usize * device_channels,
                );
                let mut f32_samples = Vec::with_capacity(samples.len());
                for &s in samples {
                    f32_samples.push(s as f32 / 32768.0);
                }
                crate::audio_utils::downmix_to_mono(&f32_samples, device_channels)
            };

            // 重采样到 48kHz（如果需要）
            let resampled: Vec<f32> = match converter.as_mut() {
                Some(conv) => conv.process(&mono, mono.len()).to_vec(),
                None => mono,
            };

            frame_accumulator.feed(&resampled, |frame| {
                sink.on_frame(frame);
                frame_count += 1;
            });

            // ⚠️ 必须把 GetBuffer 返回的 flags 传给 ReleaseBuffer，
            //    否则驱动会认为该 buffer 有效而不释放，导致设备卡死。
            capture_client.ReleaseBuffer(frames_read)
                .map_err(|e| format!("ReleaseBuffer: {e}"))?;
        }

        let _ = client.Stop();
        debug_log(&format!("CAPTURE: thread exiting (processed {} frames)", frame_count));
        Ok(())
    }
}

/// 将任意长度的 mono f32 流攒成固定 480-sample 帧
struct FrameAccumulator {
    buf: Vec<f32>,
}

impl FrameAccumulator {
    fn new() -> Self {
        Self { buf: Vec::with_capacity(FRAME_SAMPLES * 2) }
    }

    fn feed(&mut self, samples: &[f32], mut emit: impl FnMut(&Frame)) {
        let mut i = 0;
        while i < samples.len() {
            let need = FRAME_SAMPLES - self.buf.len();
            let take = need.min(samples.len() - i);
            self.buf.extend_from_slice(&samples[i..i + take]);
            i += take;
            if self.buf.len() == FRAME_SAMPLES {
                let mut frame = [0f32; FRAME_SAMPLES];
                frame.copy_from_slice(&self.buf);
                self.buf.clear();
                emit(&frame);
            }
        }
    }
}

/// 内联 downmix + 线性重采样器
struct InlineConverter {
    src_rate: u32,
    src_channels: usize,
    dst_rate: u32,
    last_sample: f32,
    phase: f64,
    out: Vec<f32>,
}

impl InlineConverter {
    fn new(src_rate: u32, src_channels: usize, dst_rate: u32) -> Self {
        Self {
            src_rate, src_channels, dst_rate,
            last_sample: 0.0, phase: 0.0,
            out: Vec::with_capacity(2048),
        }
    }

    fn process(&mut self, interleaved: &[f32], frames: usize) -> &[f32] {
        let mono = interleaved;

        self.out.clear();
        if self.src_rate == self.dst_rate {
            self.out.extend_from_slice(mono);
            self.last_sample = *mono.last().unwrap_or(&self.last_sample);
            return &self.out;
        }

        let ratio = self.src_rate as f64 / self.dst_rate as f64;
        let total_src = mono.len() as f64;
        while self.phase < total_src {
            let idx = self.phase as usize;
            let frac = self.phase - idx as f64;
            let a = if idx == 0 { self.last_sample } else { mono[idx - 1] };
            let b = mono.get(idx).copied().unwrap_or(self.last_sample);
            self.out.push((a as f64 + (b as f64 - a as f64) * frac) as f32);
            self.phase += ratio;
        }
        self.phase -= total_src;
        if let Some(&s) = mono.last() {
            self.last_sample = s;
        }
        &self.out
    }
}

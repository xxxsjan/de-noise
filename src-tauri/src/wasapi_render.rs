/// WASAPI 共享模式低延迟输出。
///
/// 从 `FrameSource` 拉取 mono f32 @48kHz 帧，经 upmix/重采样后写入 WASAPI 渲染设备。
/// 对齐 MeowMic：auto-reset 事件、启动预填静音、按设备帧数换算源采样数。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::core::Interface;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::debug::debug_log;
use crate::mmcss::ProAudio;
use crate::wasapi_capture::{Frame, FRAME_SAMPLES, SAMPLE_RATE};
use crate::wasapi_util;

/// 渲染线程的数据源。必须无锁/无等待，因为它在音频引擎的 tick 中被轮询。
/// 返回 None 时渲染一个周期的静音。
pub trait FrameSource: Send {
    fn next_frame(&mut self) -> Option<Frame>;
    fn on_underrun(&mut self) {}
}

pub struct WasapiRender {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WasapiRender {
    /// 打开输出设备，开始从 `source` 拉取帧并渲染。
    pub fn start(device_id: &str, mut source: Box<dyn FrameSource>) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let device_id = device_id.to_string();

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        let thread = std::thread::Builder::new()
            .name("render-wasapi".into())
            .spawn(move || {
                if let Err(e) = render_loop(&device_id, &mut *source, &stop_thread, &ready_tx) {
                    log::error!("render loop error: {e}");
                    debug_log(&format!("RENDER: 线程异常退出: {e}"));
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| format!("spawn render thread: {e}"))?;

        ready_rx.recv().map_err(|_| "render thread died".to_string())??;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for WasapiRender {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn render_loop(
    device_id: &str,
    source: &mut dyn FrameSource,
    stop: &AtomicBool,
    ready_tx: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    unsafe {
        wasapi_util::init_com();

        let enumerator = wasapi_util::create_enumerator()?;
        let device = wasapi_util::find_device(&enumerator, device_id, eRender)?;
        let friendly = wasapi_util::device_friendly_name(&device).unwrap_or_default();

        let client: IAudioClient3 = device
            .Activate::<IAudioClient3>(CLSCTX_ALL, None)
            .map_err(|e| format!("IAudioClient::Activate: {e}"))?;

        let mix_ptr = client
            .GetMixFormat()
            .map_err(|e| format!("GetMixFormat: {e}"))?;
        let mix_info = wasapi_util::parse_mix_format(mix_ptr as *const _);

        let device_rate = mix_info.sample_rate;
        let device_channels = mix_info.channels as usize;
        let block_align = ((*mix_ptr).nBlockAlign) as usize;

        debug_log(&format!(
            "RENDER_INIT: device='{friendly}' id='{device_id}' rate={device_rate} ch={device_channels} float={} bits={}",
            mix_info.is_float, mix_info.bits_per_sample
        ));

        let stream = wasapi_util::init_shared_stream(&client, mix_ptr, true)
            .map_err(|e| format!("IAudioClient3::InitializeSharedAudioStream: {e}"))?;
        wasapi_util::free_mix_format(mix_ptr);

        let render_client: IAudioRenderClient = client
            .GetService()
            .map_err(|e| format!("IAudioClient::GetService: {e}"))?;

        let buffer_frames = stream.buffer_frames;
        // ⚠️ WASAPI 要求 auto-reset 事件；manual-reset 会导致通知异常 → 无声/卡死
        let use_event = stream.flags & AUDCLNT_STREAMFLAGS_EVENTCALLBACK != 0;
        let event = if use_event {
            let ev = CreateEventW(None, false, false, None)
                .map_err(|e| format!("CreateEventW: {e}"))?;
            client
                .SetEventHandle(ev)
                .map_err(|e| format!("SetEventHandle: {e}"))?;
            Some(ev)
        } else {
            None
        };

        // 清空硬件残留，预填静音，避免启动欠载回声
        let _ = client.Reset();
        if buffer_frames > 0 {
            if let Ok(prefill) = render_client.GetBuffer(buffer_frames) {
                std::ptr::write_bytes(prefill, 0, buffer_frames as usize * block_align.max(1));
                let _ = render_client.ReleaseBuffer(
                    buffer_frames,
                    AUDCLNT_BUFFERFLAGS_SILENT.0 as u32,
                );
            }
        }

        client
            .Start()
            .map_err(|e| format!("IAudioClient::Start: {e}"))?;

        let _pro_audio = ProAudio::new();
        let _ = ready_tx.send(Ok(())).map_err(|e| format!("{e:?}"))?;

        debug_log(&format!(
            "RENDER_BUFFER: device='{friendly}' buffer_frames={buffer_frames} period_ms={:.1}",
            buffer_frames as f64 / device_rate.max(1) as f64 * 1000.0
        ));

        let mut upconverter = UpConverter::new(SAMPLE_RATE, device_rate, device_channels);
        let mut pending: Vec<f32> = Vec::with_capacity(FRAME_SAMPLES * 4);
        let mut tick: u64 = 0;
        let mut underruns: u64 = 0;

        while !stop.load(Ordering::Acquire) {
            if let Some(ev) = event {
                let wait = WaitForSingleObject(ev, 200);
                if wait != WAIT_OBJECT_0 {
                    continue;
                }
            } else {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }

            let padding = client
                .GetCurrentPadding()
                .map_err(|e| format!("GetCurrentPadding: {e}"))?;
            let frames_writable = buffer_frames.saturating_sub(padding);
            if frames_writable == 0 {
                continue;
            }

            // 设备端 frames_writable 对应需要多少 48kHz mono 源采样
            let needed_src = ((frames_writable as u64 * SAMPLE_RATE as u64 + device_rate as u64 - 1)
                / device_rate.max(1) as u64) as usize;

            while pending.len() < needed_src {
                match source.next_frame() {
                    Some(f) => pending.extend_from_slice(&f),
                    None => {
                        underruns += 1;
                        source.on_underrun();
                        pending.extend(std::iter::repeat(0.0).take(FRAME_SAMPLES));
                    }
                }
            }

            tick += 1;
            if tick == 1 || tick % 200 == 0 {
                let peak = pending
                    .iter()
                    .take(needed_src.min(pending.len()))
                    .map(|s| s.abs())
                    .fold(0.0f32, f32::max);
                debug_log(&format!(
                    "RENDER: device='{friendly}' tick={tick} peak={peak:.5} underruns={underruns} writable={frames_writable}"
                ));
            }

            let data_ptr = render_client
                .GetBuffer(frames_writable)
                .map_err(|e| format!("GetBuffer: {e}"))?;

            let src_slice = &pending[..needed_src.min(pending.len())];
            let consumed = if mix_info.is_float {
                upconverter.write_into_f32(src_slice, data_ptr as *mut f32, frames_writable as usize)
            } else {
                upconverter.write_into_i16(src_slice, data_ptr as *mut i16, frames_writable as usize)
            };
            pending.drain(..consumed.min(pending.len()));

            render_client
                .ReleaseBuffer(frames_writable, 0)
                .map_err(|e| format!("ReleaseBuffer: {e}"))?;
        }

        let _ = client.Stop();
        debug_log(&format!(
            "RENDER: device='{friendly}' 退出 tick={tick} underruns={underruns}"
        ));
        Ok(())
    }
}

/// Mono 48kHz → 设备采样率 / 多声道
struct UpConverter {
    src_rate: u32,
    dst_rate: u32,
    dst_channels: usize,
    phase: f64,
    last: f32,
}

impl UpConverter {
    fn new(src_rate: u32, dst_rate: u32, dst_channels: usize) -> Self {
        Self {
            src_rate,
            dst_rate: dst_rate.max(1),
            dst_channels: dst_channels.max(1),
            phase: 0.0,
            last: 0.0,
        }
    }

    unsafe fn write_into_f32(&mut self, src: &[f32], dst: *mut f32, frames: usize) -> usize {
        if src.is_empty() {
            std::ptr::write_bytes(dst, 0, frames * self.dst_channels);
            return 0;
        }
        let ratio = self.src_rate as f64 / self.dst_rate as f64;
        for f in 0..frames {
            let pos = self.phase + f as f64 * ratio;
            let idx = pos as usize;
            let frac = pos - idx as f64;
            let a = if idx == 0 {
                self.last
            } else {
                src.get(idx - 1).copied().unwrap_or(self.last)
            };
            let b = src.get(idx).copied().unwrap_or(self.last);
            let s = (a as f64 + (b as f64 - a as f64) * frac) as f32;
            for c in 0..self.dst_channels {
                *dst.add(f * self.dst_channels + c) = s;
            }
        }
        let advance = frames as f64 * ratio + self.phase;
        let consumed = advance as usize;
        self.phase = advance - consumed as f64;
        if consumed > 0 {
            self.last = src[(consumed - 1).min(src.len() - 1)];
        }
        consumed.min(src.len())
    }

    unsafe fn write_into_i16(&mut self, src: &[f32], dst: *mut i16, frames: usize) -> usize {
        if src.is_empty() {
            std::ptr::write_bytes(dst as *mut u8, 0, frames * self.dst_channels * 2);
            return 0;
        }
        let ratio = self.src_rate as f64 / self.dst_rate as f64;
        for f in 0..frames {
            let pos = self.phase + f as f64 * ratio;
            let idx = pos as usize;
            let frac = pos - idx as f64;
            let a = if idx == 0 {
                self.last
            } else {
                src.get(idx - 1).copied().unwrap_or(self.last)
            };
            let b = src.get(idx).copied().unwrap_or(self.last);
            let s = (a as f64 + (b as f64 - a as f64) * frac) as f32;
            let i = (s * 32768.0).clamp(-32768.0, 32767.0) as i16;
            for c in 0..self.dst_channels {
                *dst.add(f * self.dst_channels + c) = i;
            }
        }
        let advance = frames as f64 * ratio + self.phase;
        let consumed = advance as usize;
        self.phase = advance - consumed as f64;
        if consumed > 0 {
            self.last = src[(consumed - 1).min(src.len() - 1)];
        }
        consumed.min(src.len())
    }
}

//! 输入设备 Source 插件 / 输出设备 Sink 插件
//!
//! 把 WASAPI 采集与渲染包装成流水线的一端。
//!
//! 采集侧：WASAPI 采集线程 → channel → Source 插件取出帧
//! 渲染侧：Sink 插件写入帧 → channel → WASAPI 渲染线程消费

use super::{AudioFrame, PluginConfig, SinkPlugin, SourcePlugin};
use crate::debug::debug_log;
use crate::wasapi_capture::{FrameSink, WasapiCapture};
use crate::wasapi_render::{FrameSource, WasapiRender};
use crossbeam_channel::{bounded, Receiver, Sender};
use std::sync::atomic::{AtomicU64, Ordering};

// ── Source：输入设备 ──────────────────────────────────────────

pub struct InputDevicePlugin {
    device_id: String,
    capture: Option<WasapiCapture>,
}

impl InputDevicePlugin {
    pub fn new(config: &PluginConfig) -> Self {
        Self {
            device_id: config.option("device_id", ""),
            capture: None,
        }
    }
}

impl SourcePlugin for InputDevicePlugin {
    fn start(&mut self, downstream: Box<dyn FrameSink>) -> Result<(), String> {
        // ⚠️ 下游（处理链 + 输出汇）直接挂在采集线程上：
        //    采集线程每收到一帧就依次过一遍处理链，最后写入输出。
        //    这样既保证「上一个输出即下一个输入」，又不引入额外 channel 延迟。
        let capture = WasapiCapture::start(&self.device_id, downstream)?;
        self.capture = Some(capture);
        Ok(())
    }

    fn stop(&mut self) {
        // drop 会 join 采集线程；下游随之 drop（连带停止渲染线程）
        self.capture = None;
    }

    fn is_running(&self) -> bool {
        self.capture.is_some()
    }
}

// ── Sink：输出设备 ────────────────────────────────────────────

/// 从管线取帧喂给渲染
struct RenderFeeder {
    rx: Receiver<AudioFrame>,
}

impl FrameSource for RenderFeeder {
    fn next_frame(&mut self) -> Option<AudioFrame> {
        // 队列空时返回 None → 渲染静音
        self.rx.try_recv().ok()
    }
}

pub struct OutputDevicePlugin {
    device_id: String,
    label: String,
    render: Option<WasapiRender>,
    tx: Option<Sender<AudioFrame>>,
    rx: Option<Receiver<AudioFrame>>,
    write_count: AtomicU64,
}

impl OutputDevicePlugin {
    pub fn new(config: &PluginConfig) -> Self {
        let (tx, rx) = bounded::<AudioFrame>(64);
        let kind = config.kind.as_str();
        let label = if kind == "monitor" {
            format!("监听/{}", config.id)
        } else {
            format!("输出/{}", config.id)
        };
        Self {
            device_id: config.option("device_id", ""),
            label,
            render: None,
            tx: Some(tx),
            rx: Some(rx),
            write_count: AtomicU64::new(0),
        }
    }
}

impl SinkPlugin for OutputDevicePlugin {
    fn start(&mut self) -> Result<(), String> {
        // 只把 rx 交给渲染线程；tx 必须留在本插件，write() 才能把帧推进队列。
        // ⚠️ 若误 take(tx)，渲染线程会永远吃空队列 → 全链路无声（输出/监听皆然）。
        if self.device_id.trim().is_empty() {
            return Err(format!("{}：未选择输出设备", self.label));
        }
        let rx = self.rx.take().ok_or("输出设备插件已被启动过")?;
        if self.tx.is_none() {
            return Err("输出设备插件已被启动过".into());
        }
        let render = WasapiRender::start(&self.device_id, Box::new(RenderFeeder { rx }))?;
        self.render = Some(render);
        debug_log(&format!(
            "SINK: {} 已连接 device_id={}",
            self.label, self.device_id
        ));
        Ok(())
    }

    fn stop(&mut self) {
        self.render = None;
        self.tx = None;
        self.rx = None;
    }

    fn write(&mut self, frame: &AudioFrame) -> Result<(), String> {
        let Some(tx) = &self.tx else {
            return Ok(());
        };
        let n = self.write_count.fetch_add(1, Ordering::Relaxed);
        if n == 0 || n % 200 == 0 {
            let peak = frame.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
            debug_log(&format!(
                "SINK: {} write#{n} peak={peak:.5} queue_ok={}",
                self.label,
                !tx.is_full()
            ));
        }
        // 队列满时丢弃，保证实时性
        match tx.try_send(*frame) {
            Ok(()) => Ok(()),
            Err(crossbeam_channel::TrySendError::Full(_)) => Ok(()),
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                debug_log(&format!(
                    "SINK: {} 渲染线程已断开，帧无法送达",
                    self.label
                ));
                Ok(())
            }
        }
    }

    fn is_running(&self) -> bool {
        self.render.is_some()
    }
}

//! 音频流水线插件框架
//!
//! 管线结构：
//!
//! ```text
//!   ┌──────────────┐   ┌──────────────┐   ┌──────────────┐   ┌──────────────┐
//!   │ Source 插件  │ → │ Processor 1  │ → │ Processor 2  │ → │ Sink 插件    │
//!   │ (输入设备)   │   │ (频谱图)     │   │ (降噪/增益)  │   │ (输出设备)   │
//!   └──────────────┘   └──────────────┘   └──────────────┘   └──────────────┘
//!         采集帧            逐个串联处理                写入输出
//! ```
//!
//! **核心约定：上一个处理器的输出，就是下一个处理器的输入。**
//!
//! 实现方式：所有处理都在**采集线程内联执行**（同一帧缓冲原地修改），
//! 这样既保证「串联」语义，又不引入额外的 channel 延迟。
//!
//! 数据格式约定（全程不变）：
//!   范围: normalized f32 [-1.0, 1.0]
//!   采样率: 48kHz
//!   帧大小: 480 samples (10ms)
//!   声道: mono

pub mod agc_plugin;
pub mod denoise_plugin;
pub mod device_plugin;
pub mod gain_plugin;
pub mod hot;
pub mod meter_plugin;
pub mod noise_gate_plugin;
pub mod registry;
pub mod spectrum_plugin;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub use registry::{PluginDescriptor, PluginParamSpec, all_plugins, find_plugin};

/// 音频帧（mono f32 @ 48kHz，480 samples）
pub type AudioFrame = [f32; 480];

/// 帧大小常量（480 samples = 10ms @ 48kHz）
pub const FRAME_SIZE: usize = 480;

/// 采样率常量
pub const SAMPLE_RATE: u32 = 48_000;

// ──────────────────────────────────────────────────────────────────
// 插件配置
// ──────────────────────────────────────────────────────────────────

/// 单个插件实例的配置
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginConfig {
    /// 插件类型 ID（注册表里的 key）
    pub kind: String,
    /// 实例 ID（同一类型可添加多个实例）
    pub id: String,
    /// 是否启用（关闭则跳过该插件，但仍占位保持顺序）
    pub enabled: bool,
    /// 插件参数（键值对，含义由插件类型决定）
    pub params: HashMap<String, f64>,
    /// 字符串参数（设备 ID 等）
    #[serde(default)]
    pub options: HashMap<String, String>,
}

impl PluginConfig {
    pub fn new(kind: &str, id: &str) -> Self {
        Self {
            kind: kind.to_string(),
            id: id.to_string(),
            enabled: true,
            params: HashMap::new(),
            options: HashMap::new(),
        }
    }

    /// 读取数值参数（带默认值）
    pub fn param(&self, key: &str, default: f64) -> f64 {
        self.params.get(key).copied().unwrap_or(default)
    }

    /// 读取字符串参数（兼容 snake_case / camelCase 键名）
    pub fn option(&self, key: &str, default: &str) -> String {
        if let Some(v) = self.options.get(key) {
            return v.clone();
        }
        // device_id ↔ deviceId
        let alt = if key.contains('_') {
            let mut out = String::new();
            let mut caps = false;
            for c in key.chars() {
                if c == '_' {
                    caps = true;
                } else if caps {
                    out.extend(c.to_uppercase());
                    caps = false;
                } else {
                    out.push(c);
                }
            }
            out
        } else {
            let mut out = String::new();
            for c in key.chars() {
                if c.is_uppercase() {
                    out.push('_');
                    out.extend(c.to_lowercase());
                } else {
                    out.push(c);
                }
            }
            out
        };
        self.options
            .get(&alt)
            .cloned()
            .unwrap_or_else(|| default.to_string())
    }
}

/// 完整管线配置
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineConfig {
    /// 音频处理总开关
    pub audio_processing_on: bool,
    /// 有序节点列表：输入设备 / 处理插件 / 输出设备按从上到下的顺序执行。
    /// 输入设备负责产生音频；输出设备把当前音频写入设备后**继续向后传递**（可多个、可在中间）。
    #[serde(default)]
    pub nodes: Vec<PluginConfig>,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        // 默认链：输入 → 音平表 → 降噪 → 音平表 → 自动增益 → 噪声门 → 音平表 → 输出
        // 降噪在 AGC 之前：让模型看到未经动态压缩的原始信号；AGC 仅对降噪后的干净语音做电平归一化。
        Self {
            audio_processing_on: false,
            nodes: vec![
                PluginConfig::new("input_device", "source-0"),
                PluginConfig::new("level_meter", "level_meter-0"),
                PluginConfig::new("denoise", "denoise-0"),
                PluginConfig::new("level_meter", "level_meter-1"),
                PluginConfig::new("agc", "agc-0"),
                PluginConfig::new("noise_gate", "noise_gate-0"),
                PluginConfig::new("level_meter", "level_meter-2"),
                PluginConfig::new("output_device", "sink-0"),
            ],
        }
    }
}

// ──────────────────────────────────────────────────────────────────
// 插件 trait
// ──────────────────────────────────────────────────────────────────

/// 处理器插件：原地处理音频帧
///
/// **上一个处理器的输出缓冲会被传入本处理器**，处理结果同样写回该缓冲。
pub trait ProcessorPlugin: Send {
    /// 插件类型 ID
    fn kind(&self) -> &str;
    /// 处理一帧（原地修改）
    fn process(&mut self, frame: &mut AudioFrame);
    /// 应用配置变化
    fn apply_config(&mut self, _config: &PluginConfig) {}
    /// 重置内部状态
    fn reset(&mut self) {}
}

/// Source 插件：产生音频帧
pub trait SourcePlugin: Send {
    /// 启动，并把下游（处理链 + 输出）接上
    fn start(&mut self, downstream: Box<dyn crate::wasapi_capture::FrameSink>) -> Result<(), String>;
    /// 停止
    fn stop(&mut self);
    /// 是否仍在运行
    fn is_running(&self) -> bool;
}

/// Sink 插件：消费音频帧
pub trait SinkPlugin: Send {
    /// 启动
    fn start(&mut self) -> Result<(), String>;
    /// 停止
    fn stop(&mut self);
    /// 写入一帧
    fn write(&mut self, frame: &AudioFrame) -> Result<(), String>;
    /// 是否仍在运行
    fn is_running(&self) -> bool;
}

/// 插件工厂：根据类型 ID 创建实例
pub type PluginFactory = fn(&PluginConfig) -> Box<dyn ProcessorPlugin>;

/// 串联执行器：按节点顺序执行
///
/// 挂在 Source 插件下游，采集线程每收到一帧就按顺序走一遍节点：
/// - 处理插件：原地处理该帧
/// - 输出设备：把当前帧写给设备，然后**继续向后传递**（因此可以有多个输出、也可以不在末尾）
///
/// 输入设备之前的节点不会收到音频（采集从输入设备开始）。
pub struct PipelineRunner {
    stages: Vec<NodeStage>,
    processor_count: usize,
}

/// 一个链上节点：要么是处理插件，要么是输出设备
pub struct NodeStage {
    processor: Option<Box<dyn ProcessorPlugin>>,
    sink: Option<Box<dyn SinkPlugin>>,
}

impl NodeStage {
    pub fn processor(p: Box<dyn ProcessorPlugin>) -> Self {
        Self {
            processor: Some(p),
            sink: None,
        }
    }

    pub fn sink(s: Box<dyn SinkPlugin>) -> Self {
        Self {
            processor: None,
            sink: Some(s),
        }
    }
}

impl PipelineRunner {
    pub fn new(stages: Vec<NodeStage>) -> Self {
        let processor_count = stages.iter().filter(|s| s.processor.is_some()).count();
        Self {
            stages,
            processor_count,
        }
    }

    /// 处理插件数量
    pub fn processor_count(&self) -> usize {
        self.processor_count
    }
}

impl crate::wasapi_capture::FrameSink for PipelineRunner {
    fn on_frame(&mut self, frame: &AudioFrame) {
        // 采集侧给的是不可变引用，这里复制一份用于串联处理
        let mut buf = *frame;
        for stage in self.stages.iter_mut() {
            if let Some(p) = stage.processor.as_mut() {
                p.process(&mut buf);
            }
            if let Some(s) = stage.sink.as_mut() {
                let _ = s.write(&buf);
            }
        }
        // 底部状态栏：输入 = 采集到的原始电平，输出 = 整条链处理后的最终电平
        crate::engine::set_levels(
            crate::pipeline::meter_plugin::db_of_frame(frame),
            crate::pipeline::meter_plugin::db_of_frame(&buf),
        );
        crate::engine::inc_frames(1);
    }
}

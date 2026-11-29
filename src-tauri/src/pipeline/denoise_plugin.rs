//! 降噪处理器插件
//!
//! 封装 RNNoise / DeepFilterNet3 模型为流水线中的一环。

use super::{AudioFrame, PluginConfig, ProcessorPlugin};
use crate::denoise::{self, DenoiseModel};

/// 模型枚举索引 → 后端模型名
fn model_name(index: f64) -> &'static str {
    // 顺序必须与 registry.rs 中 denoise 的 model.choices 一致
    match index.round() as i64 {
        1 => denoise::MODEL_DEEPFILTER,
        2 => denoise::MODEL_PUREVOX_D,
        3 => denoise::MODEL_PUREVOX_F,
        _ => denoise::MODEL_RNNOISE,
    }
}

pub struct DenoisePlugin {
    model: Box<dyn DenoiseModel>,
    current_kind: String,
    strength: f32,
}

impl DenoisePlugin {
    pub fn new(config: &PluginConfig) -> Self {
        let kind = model_name(config.param("model", 0.0)).to_string();
        let mut model = denoise::create_model(&kind, None);
        let strength = config.param("strength", 1.0) as f32;
        model.update_strength(strength);
        Self {
            model,
            current_kind: kind,
            strength,
        }
    }
}

impl ProcessorPlugin for DenoisePlugin {
    fn kind(&self) -> &str {
        "denoise"
    }

    fn process(&mut self, frame: &mut AudioFrame) {
        // RNNoise / DeepFilterNet3 都要求 input 与 output 是不同缓冲
        // （部分实现会原地处理同一块内存），这里用临时缓冲避免别名问题。
        let original = *frame;
        let mut out = [0.0f32; crate::pipeline::FRAME_SIZE];
        self.model.process_frame(&mut out, &original);

        // RNNoise 没有内部强度控制，通过原声 / 降噪声混合实现强度调节。
        if self.strength < 1.0 && !self.model.has_internal_strength_control() {
            for (denoised, &dry) in out.iter_mut().zip(original.iter()) {
                *denoised = dry * (1.0 - self.strength) + *denoised * self.strength;
            }
        }
        frame.copy_from_slice(&out);
    }

    fn apply_config(&mut self, config: &PluginConfig) {
        let kind = model_name(config.param("model", 0.0)).to_string();
        let strength = config.param("strength", 1.0) as f32;

        // 模型变了 → 重建
        if kind != self.current_kind {
            self.model = denoise::create_model(&kind, None);
            self.current_kind = kind;
        }
        // 强度变了 → 实时下发
        if (strength - self.strength).abs() > f32::EPSILON {
            self.strength = strength;
            self.model.update_strength(strength);
        }
    }

    fn reset(&mut self) {
        self.model.load_state(&[]);
    }
}

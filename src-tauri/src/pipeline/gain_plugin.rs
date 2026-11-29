//! 麦克风增益处理器插件

use super::{AudioFrame, PluginConfig, ProcessorPlugin};

/// dB → 线性倍率（0 dB = 1.0）
fn db_to_linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub struct GainPlugin {
    /// 线性倍率：参数以 dB 传入，内部换算后参与逐样本乘法
    gain: f32,
}

impl GainPlugin {
    pub fn new(config: &PluginConfig) -> Self {
        Self {
            gain: db_to_linear(config.param("gain", 0.0) as f32),
        }
    }
}

impl ProcessorPlugin for GainPlugin {
    fn kind(&self) -> &str {
        "gain"
    }

    fn process(&mut self, frame: &mut AudioFrame) {
        if self.gain == 1.0 {
            return;
        }
        for s in frame.iter_mut() {
            *s *= self.gain;
        }
    }

    fn apply_config(&mut self, config: &PluginConfig) {
        self.gain = db_to_linear(config.param("gain", 0.0) as f32);
    }
}

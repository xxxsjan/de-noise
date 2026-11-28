//! 麦克风增益处理器插件

use super::{AudioFrame, PluginConfig, ProcessorPlugin};

pub struct GainPlugin {
    gain: f32,
}

impl GainPlugin {
    pub fn new(config: &PluginConfig) -> Self {
        Self {
            gain: config.param("gain", 1.0) as f32,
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
        self.gain = config.param("gain", 1.0) as f32;
    }
}

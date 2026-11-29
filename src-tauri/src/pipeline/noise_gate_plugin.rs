//! 噪声门处理器插件
//!
//! 参数语义对齐 OBS `noise-gate-filter`：
//! - 打开 / 关闭双阈值（dB）：幅值高于打开阈值立刻开，峰值包络低于关闭阈值才关，
//!   两个阈值之间的滞回避免在门限附近抖动；
//! - 启动 / 保持 / 释放时间（ms）：开/关各走一段线性增益斜坡，关闭前先保持一段时间。
//!
//! 逐样本处理：`level = max(level, |x|) - decay`，零延迟、无 lookahead。
//! 关闭时增益压到 0（没有残留底），需要底噪就串一个增益节点。

use super::{AudioFrame, PluginConfig, ProcessorPlugin, SAMPLE_RATE};

const DEFAULT_OPEN_DB: f64 = -26.0;
const DEFAULT_CLOSE_DB: f64 = -32.0;
const DEFAULT_ATTACK_MS: f64 = 25.0;
const DEFAULT_HOLD_MS: f64 = 200.0;
const DEFAULT_RELEASE_MS: f64 = 150.0;

/// 包络回落速度：阈值差在 1/75 s 内衰减完（同 OBS）
const LEVEL_DECAY_SECONDS: f32 = 1.0 / 75.0;

fn db_to_linear(db: f64) -> f32 {
    10f32.powf(db as f32 / 20.0)
}

/// 每样本增益步进：约 ms 毫秒线性走到 1
fn ramp_step(ms: f64) -> f32 {
    if ms <= 0.0 {
        1.0
    } else {
        (1.0 / (ms as f32 / 1000.0 * SAMPLE_RATE as f32)).min(1.0)
    }
}

fn hold_samples(ms: f64) -> u32 {
    (ms.max(0.0) as f32 / 1000.0 * SAMPLE_RATE as f32).round() as u32
}

pub struct NoiseGatePlugin {
    /// 打开阈值（线性幅值）
    open_lin: f32,
    /// 关闭阈值（线性幅值）
    close_lin: f32,
    attack_step: f32,
    release_step: f32,
    hold_len: u32,
    /// 峰值包络每样本的回落量
    decay: f32,

    // ── 流式状态 ──
    level: f32,
    gain: f32,
    held: u32,
    is_open: bool,
}

impl NoiseGatePlugin {
    pub fn new(config: &PluginConfig) -> Self {
        let mut plugin = Self {
            open_lin: db_to_linear(DEFAULT_OPEN_DB),
            close_lin: db_to_linear(DEFAULT_CLOSE_DB),
            attack_step: ramp_step(DEFAULT_ATTACK_MS),
            release_step: ramp_step(DEFAULT_RELEASE_MS),
            hold_len: hold_samples(DEFAULT_HOLD_MS),
            decay: 1e-12,
            level: 0.0,
            gain: 0.0,
            held: 0,
            is_open: false,
        };
        plugin.apply_config(config);
        plugin
    }

    fn reconfigure(&mut self, config: &PluginConfig) {
        let open_db = config.param("open_threshold", DEFAULT_OPEN_DB);
        let close_db = config.param("close_threshold", DEFAULT_CLOSE_DB);
        self.open_lin = db_to_linear(open_db);
        self.close_lin = db_to_linear(close_db);
        self.attack_step = ramp_step(config.param("attack_time", DEFAULT_ATTACK_MS));
        self.release_step = ramp_step(config.param("release_time", DEFAULT_RELEASE_MS));
        self.hold_len = hold_samples(config.param("hold_time", DEFAULT_HOLD_MS));
        // 包络在 1/75 s 内从打开阈值落到关闭阈值
        self.decay = ((self.open_lin - self.close_lin).abs()
            / (SAMPLE_RATE as f32 * LEVEL_DECAY_SECONDS))
            .max(1e-12);
    }
}

impl ProcessorPlugin for NoiseGatePlugin {
    fn kind(&self) -> &str {
        "noise_gate"
    }

    fn process(&mut self, frame: &mut AudioFrame) {
        for x in frame.iter_mut() {
            let cur = x.abs();

            // 打开看瞬时幅值，关闭看回落后的峰值包络 → 双阈值滞回
            if cur > self.open_lin && !self.is_open {
                self.is_open = true;
                self.held = 0;
            }
            if self.level < self.close_lin && self.is_open {
                self.is_open = false;
                self.held = 0;
            }

            self.level = (self.level.max(cur) - self.decay).max(0.0);

            if self.is_open {
                self.held = 0;
                self.gain = (self.gain + self.attack_step).min(1.0);
            } else if self.held >= self.hold_len {
                self.gain = (self.gain - self.release_step).max(0.0);
            } else {
                self.held += 1;
            }

            *x *= self.gain;
        }
    }

    fn apply_config(&mut self, config: &PluginConfig) {
        self.reconfigure(config);
    }

    fn reset(&mut self) {
        self.level = 0.0;
        self.gain = 0.0;
        self.held = 0;
        self.is_open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(open_db: f64, close_db: f64, attack: f64, hold: f64, release: f64) -> NoiseGatePlugin {
        let mut config = PluginConfig::new("noise_gate", "gate-0");
        config.params.insert("open_threshold".into(), open_db);
        config.params.insert("close_threshold".into(), close_db);
        config.params.insert("attack_time".into(), attack);
        config.params.insert("hold_time".into(), hold);
        config.params.insert("release_time".into(), release);
        NoiseGatePlugin::new(&config)
    }

    fn sine(amp: f32) -> AudioFrame {
        let mut frame: AudioFrame = [0.0; 480];
        for (i, s) in frame.iter_mut().enumerate() {
            *s = amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48000.0).sin();
        }
        frame
    }

    fn rms(frame: &AudioFrame) -> f32 {
        (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt()
    }

    /// 静音时门保持关闭，输出全 0
    #[test]
    fn silence_is_muted() {
        let mut gate = plugin(-26.0, -32.0, 25.0, 200.0, 150.0);
        let mut frame: AudioFrame = [0.0; 480];
        gate.process(&mut frame);
        assert!(frame.iter().all(|s| *s == 0.0), "静音帧应被压到 0");
    }

    /// 高于打开阈值的信号在启动时间后基本直通
    #[test]
    fn loud_signal_opens() {
        let mut gate = plugin(-26.0, -32.0, 25.0, 200.0, 150.0);
        let mut frame = sine(0.5); // ≈ -6 dBFS，远高于 -26 dB
        for _ in 0..30 {
            frame = sine(0.5);
            gate.process(&mut frame);
        }
        let ratio = rms(&frame) / rms(&sine(0.5));
        assert!(ratio > 0.9, "门打开后应基本直通，实际 ratio={ratio}");
    }

    /// 保持时间内（低于关闭阈值的）信号仍按原增益放行
    #[test]
    fn hold_keeps_gate_open() {
        let mut gate = plugin(-26.0, -32.0, 5.0, 200.0, 50.0);
        // 先让门完全打开
        for _ in 0..20 {
            let mut loud = sine(0.5);
            gate.process(&mut loud);
        }
        // 0.01（≈ -40 dB）低于关闭阈值，但在 200ms 保持期内
        let mut quiet = sine(0.01);
        for _ in 0..10 {
            quiet = sine(0.01);
            gate.process(&mut quiet);
        }
        let ratio = rms(&quiet) / rms(&sine(0.01));
        assert!(ratio > 0.9, "保持期内不应衰减，实际 ratio={ratio}");
    }

    /// 保持期结束后，低于关闭阈值的信号被释放到静音
    #[test]
    fn release_closes_after_hold() {
        let mut gate = plugin(-26.0, -32.0, 5.0, 200.0, 20.0);
        for _ in 0..20 {
            let mut loud = sine(0.5);
            gate.process(&mut loud);
        }
        // 保持 200ms + 释放 20ms 后再多跑一些
        let mut quiet = sine(0.01);
        for _ in 0..80 {
            quiet = sine(0.01);
            gate.process(&mut quiet);
        }
        assert!(rms(&quiet) < 1e-4, "保持期后应关闭，实际 rms={}", rms(&quiet));
    }
}

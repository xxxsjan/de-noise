//! 自动增益（AGC）处理器插件
//!
//! 原理对齐 MeowMic（NanCheng-L/MeowMic）`agc.rs`：
//! - dagc：逐帧增益更新 + 冻结控制
//! - WebRTC AGC2：噪声限增益 + 连续语音帧门控 + 增益速率限制
//!
//! 流程（每帧 480 samples @ 48kHz）：
//! 1. VAD：噪声底估计 + 是否人声
//! 2. 仅在人声段更新平滑 RMS → 目标增益 = target_rms / smoothed_rms
//! 3. 增益提升需连续语音帧达标；带每帧变化速率限制
//! 4. 用噪声底约束最大增益，避免把底噪拉爆
//!
//! `target_db` / `speed` 是热参数：运行中改值不重建管线，下一帧就生效。
//! 安静段残余噪声由独立的 `noise_gate` 插件处理（不再内嵌在本插件里）。

use super::hot::{self, HotParam};
use super::{AudioFrame, PluginConfig, ProcessorPlugin};

/// Hangover：人声结束后保持增益冻结约 200ms（20 × 10ms）
const HANGOVER_FRAMES: u32 = 20;
/// 增益提升前需连续检测到的语音帧数
const ADJACENT_SPEECH_THRESHOLD: u32 = 7;
/// 最大增益（线性，约 +20 dB）
const MAX_GAIN: f32 = 10.0;
/// 最小增益
const MIN_GAIN: f32 = 0.1;
/// 每帧最大增益变化（线性，约 0.5 dB/帧）
const MAX_GAIN_CHANGE_PER_FRAME: f32 = 0.06;
/// 最大输出噪声底（约 -50 dB），超限则压增益
const MAX_OUTPUT_NOISE: f32 = 0.003;

const NOISE_FLOOR_ADAPT_UP: f32 = 0.005;
const NOISE_FLOOR_ADAPT_DOWN: f32 = 0.1;
/// 信号需超过噪声底多少倍才算人声
const VAD_ABOVE_NOISE: f32 = 6.0;
const VAD_MIN_THRESHOLD: f32 = 0.002;

/// 默认目标电平 -30 dB ≈ 0.0316 线性 RMS
const DEFAULT_TARGET_DB: f64 = -30.0;
/// 默认跟随速度（0..1，帧级增益平滑系数；0.15 等价于旧的 0.15/0.05/0.3 速率组合）
const DEFAULT_SPEED: f64 = 0.15;

fn db_to_linear(db: f64) -> f32 {
    10f64.powf(db / 20.0).clamp(1e-4, 1.0) as f32
}

fn frame_rms(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let sum: f32 = frame.iter().map(|s| s * s).sum();
    (sum / frame.len() as f32).sqrt()
}

/// 内嵌 VAD（与 MeowMic `dsp::vad::VadState` 同逻辑）
struct VadState {
    noise_floor: f32,
    smoothed_rms: f32,
    adjacent_speech_count: u32,
    last_has_voice: bool,
}

impl VadState {
    fn new() -> Self {
        Self {
            noise_floor: 0.001,
            smoothed_rms: 0.001,
            adjacent_speech_count: 0,
            last_has_voice: false,
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    fn analyze(&mut self, frame: &[f32]) {
        if frame.is_empty() {
            return;
        }
        let rms = frame_rms(frame);

        if rms < self.noise_floor * 2.0 {
            let adapt = if rms < self.noise_floor {
                NOISE_FLOOR_ADAPT_DOWN
            } else {
                NOISE_FLOOR_ADAPT_UP
            };
            self.noise_floor += (rms - self.noise_floor) * adapt;
        }
        self.noise_floor = self.noise_floor.max(1e-7);

        let threshold = (self.noise_floor * VAD_ABOVE_NOISE).max(VAD_MIN_THRESHOLD);
        let has_voice = rms > threshold;

        if has_voice {
            self.adjacent_speech_count = self.adjacent_speech_count.saturating_add(1);
        } else {
            self.adjacent_speech_count = 0;
        }

        let speed = if rms > self.smoothed_rms { 0.3 } else { 0.05 };
        self.smoothed_rms += (rms - self.smoothed_rms) * speed;
        self.smoothed_rms = self.smoothed_rms.max(1e-6);
        self.last_has_voice = has_voice;
    }
}

pub struct AgcPlugin {
    gain: f32,
    vad: VadState,
    smoothed_rms: f32,
    hangover: u32,
    initialized: bool,
    /// 目标输出线性 RMS
    target_rms: f32,
    /// 热参数句柄：目标电平 / 跟随速度
    target_param: HotParam,
    speed_param: HotParam,
    /// 最近一次读到的热参数值（用于判断是否需要重算派生量）
    target_db: f64,
    speed_value: f64,
}

impl AgcPlugin {
    pub fn new(config: &PluginConfig) -> Self {
        let target_db = config.param("target_db", DEFAULT_TARGET_DB);
        let speed_value = config.param("speed", DEFAULT_SPEED).clamp(0.0, 1.0);
        Self {
            gain: 1.0,
            vad: VadState::new(),
            smoothed_rms: 0.001,
            hangover: 0,
            initialized: false,
            target_rms: db_to_linear(target_db),
            target_param: hot::param_for(&config.id, "target_db", target_db),
            speed_param: hot::param_for(&config.id, "speed", speed_value),
            target_db,
            speed_value,
        }
    }

    /// 读取热参数（音频线程只读原子值，不拿锁）
    fn sync_hot_params(&mut self) {
        let target_db = self.target_param.get();
        if (target_db - self.target_db).abs() > 1e-9 {
            self.target_db = target_db;
            self.target_rms = db_to_linear(target_db);
        }
        let speed = self.speed_param.get();
        if (speed - self.speed_value).abs() > 1e-9 {
            self.speed_value = speed.clamp(0.0, 1.0);
        }
    }
}

impl ProcessorPlugin for AgcPlugin {
    fn kind(&self) -> &str {
        "agc"
    }

    fn process(&mut self, frame: &mut AudioFrame) {
        self.sync_hot_params();
        let target_rms = self.target_rms;
        let speed = self.speed_value as f32;

        self.vad.analyze(frame);
        let has_voice = self.vad.last_has_voice;
        let noise_floor = self.vad.noise_floor;
        let gain_increase_allowed = self.vad.adjacent_speech_count >= ADJACENT_SPEECH_THRESHOLD;

        if has_voice {
            self.hangover = HANGOVER_FRAMES;

            let input_rms = self.vad.smoothed_rms;
            if !self.initialized {
                self.smoothed_rms = input_rms.max(1e-6);
                self.initialized = true;
            } else {
                let speed = if input_rms > self.smoothed_rms {
                    0.3
                } else {
                    0.05
                };
                self.smoothed_rms += (input_rms - self.smoothed_rms) * speed;
                self.smoothed_rms = self.smoothed_rms.max(1e-6);
            }

            let desired_gain = target_rms.max(1e-6) / self.smoothed_rms;
            let gain_diff = desired_gain - self.gain;
            if !(gain_diff > 0.0 && !gain_increase_allowed) {
                // speed 统一缩放三档旧速率：默认 0.15 → 快 0.3 / 升 0.15 / 降 0.05
                let rate = if gain_diff.abs() > 1.0 {
                    (speed * 2.0).min(1.0)
                } else if gain_diff > 0.0 {
                    speed
                } else {
                    speed / 3.0
                };
                let change = (gain_diff * rate)
                    .clamp(-MAX_GAIN_CHANGE_PER_FRAME, MAX_GAIN_CHANGE_PER_FRAME);
                self.gain += change;
            }
        } else if self.hangover > 0 {
            self.hangover -= 1;
        }

        let noise_limited_max = (MAX_OUTPUT_NOISE / noise_floor.max(1e-7)).min(MAX_GAIN);
        let dynamic_max = (target_rms / noise_floor.max(1e-7)).min(noise_limited_max);
        self.gain = self.gain.clamp(MIN_GAIN, dynamic_max.max(MIN_GAIN));

        for sample in frame.iter_mut() {
            *sample *= self.gain;
        }
    }

    fn apply_config(&mut self, config: &PluginConfig) {
        self.target_db = config.param("target_db", DEFAULT_TARGET_DB);
        self.speed_value = config.param("speed", DEFAULT_SPEED).clamp(0.0, 1.0);
        self.target_rms = db_to_linear(self.target_db);
        self.target_param = hot::param_for(&config.id, "target_db", self.target_db);
        self.speed_param = hot::param_for(&config.id, "speed", self.speed_value);
    }

    fn reset(&mut self) {
        self.gain = 1.0;
        self.vad.reset();
        self.smoothed_rms = 0.001;
        self.hangover = 0;
        self.initialized = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::hot;
    use crate::pipeline::PipelineConfig;

    fn config(id: &str, target_db: f64, speed: f64) -> PluginConfig {
        let mut c = PluginConfig::new("agc", id);
        c.params.insert("target_db".into(), target_db);
        c.params.insert("speed".into(), speed);
        c
    }

    fn sine() -> AudioFrame {
        let mut frame: AudioFrame = [0.0; 480];
        for (i, s) in frame.iter_mut().enumerate() {
            *s = 0.03 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
        }
        frame
    }

    /// 运行中改热参数：不新建实例，下一帧就生效
    #[test]
    fn hot_params_apply_without_rebuild() {
        let cfg = config("agc-hot-1", -30.0, 0.15);
        let mut agc = AgcPlugin::new(&cfg);
        let mut frame = sine();
        agc.process(&mut frame);
        let target_before = agc.target_rms;

        let mut next = cfg.clone();
        next.params.insert("target_db".into(), -12.0);
        next.params.insert("speed".into(), 0.8);
        hot::apply_config(&PipelineConfig {
            audio_processing_on: true,
            nodes: vec![next],
        });

        let mut frame = sine();
        agc.process(&mut frame);
        assert!(agc.target_rms > target_before, "目标电平应实时更新");
        assert!((agc.speed_value - 0.8).abs() < 1e-9, "跟随速度应实时更新");
    }

    /// speed 越大，增益跟随越快
    #[test]
    fn higher_speed_adapts_faster() {
        let mut slow = AgcPlugin::new(&config("agc-slow-1", -30.0, 0.05));
        let mut fast = AgcPlugin::new(&config("agc-fast-1", -30.0, 1.0));
        for _ in 0..12 {
            let mut a = sine();
            slow.process(&mut a);
            let mut b = sine();
            fast.process(&mut b);
        }
        assert!(
            fast.gain > slow.gain,
            "speed=1.0 应比 speed=0.05 跟随更快（fast={}, slow={}）",
            fast.gain,
            slow.gain
        );
    }
}

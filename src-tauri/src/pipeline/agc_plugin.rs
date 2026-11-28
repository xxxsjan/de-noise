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
//! 5. 应用增益后过噪声门，抑制放大后的安静段噪声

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

// 噪声门默认参数（与旧硬编码值一致，保证默认行为不变）
const DEFAULT_GATE_ON: f64 = 1.0;
const DEFAULT_GATE_ATTACK: f64 = 0.15;
const DEFAULT_GATE_RELEASE: f64 = 0.03;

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

/// 内嵌噪声门（与 MeowMic `dsp::noise_gate::NoiseGate` 同逻辑）
struct NoiseGate {
    state: f32,
    threshold: f32,
    attack_speed: f32,
    release_speed: f32,
}

impl NoiseGate {
    fn new(threshold: f32) -> Self {
        Self {
            state: 1.0,
            threshold,
            attack_speed: 0.15,
            release_speed: 0.03,
        }
    }

    fn reset(&mut self) {
        self.state = 1.0;
    }

    fn process(&mut self, frame: &mut [f32]) {
        let rms = frame_rms(frame);
        let target = if rms > self.threshold { 1.0 } else { 0.0 };
        let speed = if target > self.state {
            self.attack_speed
        } else {
            self.release_speed
        };
        self.state += (target - self.state) * speed;
        if self.state < 0.99 {
            for sample in frame.iter_mut() {
                *sample *= self.state;
            }
        }
    }
}

pub struct AgcPlugin {
    gain: f32,
    vad: VadState,
    noise_gate: NoiseGate,
    /// 噪声门是否启用（关闭则完全不压安静段）
    gate_enabled: bool,
    smoothed_rms: f32,
    hangover: u32,
    initialized: bool,
    /// 目标输出线性 RMS
    target_rms: f32,
}

impl AgcPlugin {
    pub fn new(config: &PluginConfig) -> Self {
        let target_db = config.param("target_db", DEFAULT_TARGET_DB);
        let mut noise_gate = NoiseGate::new(0.003);
        noise_gate.attack_speed = config.param("gate_attack", DEFAULT_GATE_ATTACK).clamp(0.0, 1.0) as f32;
        noise_gate.release_speed = config.param("gate_release", DEFAULT_GATE_RELEASE).clamp(0.0, 1.0) as f32;
        Self {
            gain: 1.0,
            vad: VadState::new(),
            noise_gate,
            gate_enabled: config.param("gate_on", DEFAULT_GATE_ON) >= 0.5,
            smoothed_rms: 0.001,
            hangover: 0,
            initialized: false,
            target_rms: db_to_linear(target_db),
        }
    }
}

impl ProcessorPlugin for AgcPlugin {
    fn kind(&self) -> &str {
        "agc"
    }

    fn process(&mut self, frame: &mut AudioFrame) {
        let target_rms = self.target_rms;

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
                let speed = if gain_diff.abs() > 1.0 {
                    0.3
                } else if gain_diff > 0.0 {
                    0.15
                } else {
                    0.05
                };
                let change = (gain_diff * speed)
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

        if self.gate_enabled {
            self.noise_gate.threshold = noise_floor * 3.0;
            self.noise_gate.process(frame);
        }
    }

    fn apply_config(&mut self, config: &PluginConfig) {
        let target_db = config.param("target_db", DEFAULT_TARGET_DB);
        self.target_rms = db_to_linear(target_db);
        self.gate_enabled = config.param("gate_on", DEFAULT_GATE_ON) >= 0.5;
        self.noise_gate.attack_speed =
            config.param("gate_attack", DEFAULT_GATE_ATTACK).clamp(0.0, 1.0) as f32;
        self.noise_gate.release_speed =
            config.param("gate_release", DEFAULT_GATE_RELEASE).clamp(0.0, 1.0) as f32;
    }

    fn reset(&mut self) {
        self.gain = 1.0;
        self.vad.reset();
        self.noise_gate.reset();
        self.smoothed_rms = 0.001;
        self.hangover = 0;
        self.initialized = false;
    }
}

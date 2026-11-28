use super::DenoiseModel;
use purevox_denoise_rust::Engine;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use rustfft::num_complex::Complex32;
use std::f32::consts::PI;
use std::path::Path;
use std::sync::Arc;

// 与 purevox 参考实现（stft.rs / meta.json）对齐的 STFT 参数
const N_FFT: usize = 960;
const HOP: usize = 480;
const BINS: usize = N_FFT / 2 + 1; // 481
const PAD: usize = N_FFT / 2; // 480，center=True 的单侧补零

// 起音保护：检测到能量陡增（话音起始）时，短暂混入干声，
// 避免因果模型在掩码尚未打开时把首个音节压没。
const ONSET_ABS_RMS: f32 = 0.0025; // 触发下限（normalized f32）
const ONSET_RATIO: f32 = 2.5; // 快包络相对慢包络的陡增倍数
const GUARD_HOPS: u32 = 4; // 保护时长 ≈ 40ms
const GUARD_DECAY: f32 = 0.7; // 每跳干声占比衰减

/// PureVox 降噪模型（11d 家族：202611d / 202611f）
///
/// purevox 是频域模型：每跳输入/输出 481 个复频点。本适配器把它包成管线要的
/// 时域 480 样本接口，并精确复刻其 STFT/iSTFT：
///   - periodic Hann，n_fft=960，hop=480，center=True
///   - 正向 rFFT 不做归一化
///   - 逆向 iFFT 乘 1/N，并按 win² 的和做 COLA 归一化
///
/// center=True 使输出相对输入有 1 跳（480 样本 = 10ms）的算法延迟。
pub struct PurevoxModel {
    engine: Engine,
    name: String,

    r2c: Arc<dyn RealToComplex<f32>>,
    c2r: Arc<dyn ComplexToReal<f32>>,
    win: Vec<f32>,

    // 流式状态
    prev_hop: [f32; HOP],
    cur_hop: [f32; HOP],
    prev_recon: Vec<f32>, // 上一分析帧的时域重建（已 ×1/N×win）
    cur_recon: Vec<f32>,
    have_prev: bool,

    // 复用缓冲
    fft_in: Vec<f32>,
    spec_in: Vec<Complex32>,
    spec_f32: Vec<f32>,
    spec_c: Vec<Complex32>,
    ifft_out: Vec<f32>,
    out_hop: [f32; HOP],

    strength: f32,

    // 起音保护状态（快/慢双包络）
    env_fast: f32,
    env_slow: f32,
    guard: u32,
    guard_level: f32,
}

impl PurevoxModel {
    pub fn load(dir: &Path, display_name: &str) -> Result<Self, String> {
        let engine = Engine::load(dir).map_err(|e| format!("PureVox 权重加载失败: {e}"))?;

        let win: Vec<f32> = (0..N_FFT)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / N_FFT as f32).cos())
            .collect();

        let mut planner = RealFftPlanner::<f32>::new();
        let r2c = planner.plan_fft_forward(N_FFT);
        let c2r = planner.plan_fft_inverse(N_FFT);

        Ok(Self {
            engine,
            name: display_name.to_string(),
            r2c,
            c2r,
            win,
            prev_hop: [0.0; HOP],
            cur_hop: [0.0; HOP],
            prev_recon: vec![0.0; N_FFT],
            cur_recon: vec![0.0; N_FFT],
            have_prev: false,
            fft_in: vec![0.0; N_FFT],
            spec_in: vec![Complex32::new(0.0, 0.0); BINS],
            spec_f32: vec![0.0; 2 * BINS],
            spec_c: vec![Complex32::new(0.0, 0.0); BINS],
            ifft_out: vec![0.0; N_FFT],
            out_hop: [0.0; HOP],
            strength: 0.5,
            env_fast: 0.0,
            env_slow: 0.0,
            guard: 0,
            guard_level: 0.0,
        })
    }

    fn floor_db(&self) -> f32 {
        // 与 DeepFilterNet3 的 atten_lim 语义对齐：
        // strength 0 → 0dB（近似直通），1 → -100dB（最大衰减）
        -(self.strength.clamp(0.0, 1.0) * 100.0)
    }
}

impl DenoiseModel for PurevoxModel {
    fn name(&self) -> &str {
        &self.name
    }

    fn process_frame(&mut self, output: &mut [f32], input: &[f32]) {
        // 当前跳（不足补零 / 超出截断）
        for (i, c) in self.cur_hop.iter_mut().enumerate() {
            *c = input.get(i).copied().unwrap_or(0.0);
        }

        // 分析帧 = [上一跳, 当前跳] × 周期性 Hann
        for i in 0..HOP {
            self.fft_in[i] = self.prev_hop[i] * self.win[i];
            self.fft_in[HOP + i] = self.cur_hop[i] * self.win[HOP + i];
        }
        self.r2c
            .process(&mut self.fft_in, &mut self.spec_in)
            .expect("purevox rfft 失败");

        // 打包为 purevox 的布局 [re(0..481), im(0..481)]
        for b in 0..BINS {
            self.spec_f32[b] = self.spec_in[b].re;
            self.spec_f32[BINS + b] = self.spec_in[b].im;
        }

        let den = self
            .engine
            .process_hop_with_ctrl(&self.spec_f32, (self.floor_db(), 1.0));

        // 逆向变换
        for b in 0..BINS {
            self.spec_c[b] = Complex32::new(den[b], den[BINS + b]);
        }
        self.spec_c[0].im = 0.0;
        self.spec_c[BINS - 1].im = 0.0;
        self.c2r
            .process(&mut self.spec_c, &mut self.ifft_out)
            .expect("purevox irfft 失败");

        let inv = 1.0 / N_FFT as f32;
        for i in 0..N_FFT {
            self.cur_recon[i] = self.ifft_out[i] * inv * self.win[i];
        }

        // 输出第 (t-1) 跳：相邻两帧重叠相加，除以 win² 之和（与参考 istft 一致）
        if self.have_prev {
            for j in 0..HOP {
                let acc = self.prev_recon[PAD + j] + self.cur_recon[j];
                let ws = self.win[PAD + j] * self.win[PAD + j] + self.win[j] * self.win[j];
                self.out_hop[j] = if ws > 1e-11 { acc / ws } else { 0.0 };
            }
        } else {
            self.out_hop.iter_mut().for_each(|v| *v = 0.0);
        }

        // 起音保护：被输出的这一跳（prev_hop）若干声能量陡增，短暂混入干声
        if self.have_prev {
            let dry = self.prev_hop;
            let rms = (dry.iter().map(|v| v * v).sum::<f32>() / HOP as f32).sqrt();
            // 快包络抓瞬时起音，慢包络跟踪电平；两者比值在话音起始处陡增，
            // 静音期间慢包络能及时回落，因此每句话都能重新触发（不依赖重启）。
            let fast_a = if rms > self.env_fast { 0.6 } else { 0.25 };
            self.env_fast += (rms - self.env_fast) * fast_a;
            let slow_a = if rms > self.env_slow { 0.12 } else { 0.08 };
            self.env_slow += (rms - self.env_slow) * slow_a;
            if rms > ONSET_ABS_RMS && self.env_fast > self.env_slow * ONSET_RATIO {
                self.guard = GUARD_HOPS;
                self.guard_level = 1.0;
            }

            if self.guard > 0 {
                let m = self.guard_level;
                self.guard_level *= GUARD_DECAY;
                self.guard -= 1;
                for j in 0..HOP {
                    self.out_hop[j] = m * dry[j] + (1.0 - m) * self.out_hop[j];
                }
            }
        }

        for (o, s) in output.iter_mut().zip(self.out_hop.iter()) {
            *o = *s;
        }

        // 推进状态
        std::mem::swap(&mut self.prev_recon, &mut self.cur_recon);
        self.prev_hop.copy_from_slice(&self.cur_hop);
        self.have_prev = true;
    }

    fn update_strength(&mut self, strength: f32) {
        self.strength = strength;
    }

    fn has_internal_strength_control(&self) -> bool {
        true // 通过 floor_db 在模型内部控制衰减深度
    }

    fn load_state(&mut self, _state: &[u8]) {
        // reset：清空推理缓存与 STFT 状态
        let n = self.engine.cache_len();
        self.engine.set_cache_flat(&vec![0.0; n]);
        self.prev_hop = [0.0; HOP];
        self.cur_hop = [0.0; HOP];
        self.prev_recon.iter_mut().for_each(|v| *v = 0.0);
        self.cur_recon.iter_mut().for_each(|v| *v = 0.0);
        self.have_prev = false;
        self.env_fast = 0.0;
        self.env_slow = 0.0;
        self.guard = 0;
        self.guard_level = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 冒烟测试：加载随包权重并连跑几跳，确认 STFT/Engine 长度契约一致、输出有限。
    #[test]
    fn purevox_smoke_loads_and_processes() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources/purevox/purevox_denoise_202611d");
        let mut m = PurevoxModel::load(&dir, "PureVox-202611d").expect("加载 PureVox 权重");

        let mut out = [0.0f32; HOP];
        let mut inp = [0.0f32; HOP];
        for n in 0..16 {
            for (i, v) in inp.iter_mut().enumerate() {
                let t = (n * HOP + i) as f32;
                *v = 0.2 * (2.0 * PI * 440.0 * t / 48_000.0).sin();
            }
            m.process_frame(&mut out, &inp);
            assert!(out.iter().all(|v| v.is_finite()), "非有限输出");
        }
    }
}

//! 频谱图处理器插件（旁路：不改变音频，只做分析）
//!
//! FFT 窗长 2048 样本 ≈ 42.7ms @ 48kHz，50% 重叠。
//! 结果写入全局共享状态，供前端轮询。

use super::{AudioFrame, PluginConfig, ProcessorPlugin};
use rustfft::{num_complex::Complex, FftPlanner};
use std::sync::Mutex;

const FFT_WINDOW: usize = 2048;
const SPEC_BARS: usize = 48;
const SAMPLE_RATE: f32 = 48_000.0;

/// 全局频谱状态（供前端读取）
static SPECTRUM: Mutex<Vec<f32>> = Mutex::new(Vec::new());

/// 取最新频谱（48 个 bin，0..1）
pub fn get_spectrum() -> Vec<f32> {
    let g = SPECTRUM.lock().unwrap();
    g.clone()
}

/// 清空频谱
pub fn reset_spectrum() {
    let mut g = SPECTRUM.lock().unwrap();
    if g.len() != SPEC_BARS {
        *g = vec![0.0; SPEC_BARS];
    } else {
        g.iter_mut().for_each(|v| *v = 0.0);
    }
}

/// 计算对数分箱频谱
fn compute_spectrum(buff: &[f32]) -> Vec<f32> {
    let n = buff.len();
    let mut cplx: Vec<Complex<f32>> = buff
        .iter()
        .enumerate()
        .map(|(i, &x)| {
            let w = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos();
            Complex::new(x * w, 0.0)
        })
        .collect();

    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(n);
    fft.process(&mut cplx);

    let nyq = SAMPLE_RATE * 0.5;
    let fmin = 20.0f32;
    let fmax = 20_000.0f32;

    let mut bars = vec![0.0f32; SPEC_BARS];
    let mut peak = 0.0f32;
    for b in 0..SPEC_BARS {
        let flo = fmin * (fmax / fmin).powf(b as f32 / SPEC_BARS as f32);
        let fhi = fmin * (fmax / fmin).powf((b + 1) as f32 / SPEC_BARS as f32);
        let b_lo = ((flo / nyq) * n as f32) as usize;
        let b_hi = (((fhi / nyq) * n as f32).ceil() as usize).min(n / 2);
        let b_lo = b_lo.min(n / 2).max(1);
        let mut mx = 0.0f32;
        for k in b_lo..b_hi {
            let v = cplx[k].re * cplx[k].re + cplx[k].im * cplx[k].im;
            if v > mx {
                mx = v;
            }
        }
        bars[b] = mx.sqrt();
        if bars[b] > peak {
            peak = bars[b];
        }
    }
    let norm = if peak < 1e-8 { 1.0 } else { peak };
    for v in bars.iter_mut() {
        let db = 20.0 * (*v / norm).max(1e-5).log10();
        *v = (db + 40.0).clamp(0.0, 40.0) / 40.0;
    }
    bars
}

pub struct SpectrumPlugin {
    accum: Vec<f32>,
}

impl SpectrumPlugin {
    pub fn new(_config: &PluginConfig) -> Self {
        // 不清空全局频谱，避免切换设备时频谱图短暂消失
        Self {
            accum: Vec::with_capacity(FFT_WINDOW),
        }
    }
}

impl ProcessorPlugin for SpectrumPlugin {
    fn kind(&self) -> &str {
        "spectrum"
    }

    fn process(&mut self, frame: &mut AudioFrame) {
        // 旁路：不修改音频
        self.accum.extend_from_slice(frame);
        if self.accum.len() >= FFT_WINDOW {
            let win = self.accum[..FFT_WINDOW].to_vec();
            self.accum.drain(..FFT_WINDOW / 2);
            let spec = compute_spectrum(&win);
            // 平滑：新值 70% + 旧值 30%
            let mut g = SPECTRUM.lock().unwrap();
            if g.len() != SPEC_BARS {
                *g = spec;
            } else {
                for i in 0..SPEC_BARS {
                    g[i] = spec[i] * 0.7 + g[i] * 0.3;
                }
            }
        }
    }

    fn reset(&mut self) {
        self.accum.clear();
        reset_spectrum();
    }
}

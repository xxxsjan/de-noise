/// 音频工具函数：格式转换、重采样、RMS 计算、频谱分析、监听写入

use rustfft::{FftPlanner, num_complex::Complex, FftDirection};

/// 计算帧的 RMS 值（归一化 f32）
pub fn calculate_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

/// 计算频谱到输出缓冲区（64 个频点）
pub fn compute_spectrum_into(samples: &[f32], spectrum: &mut [f32]) {
    let n = samples.len();
    let mut planner = FftPlanner::new();
    let fft = planner.plan_fft(n, FftDirection::Forward);

    // 创建复数输入，应用汉宁窗
    let mut buffer: Vec<Complex<f32>> = samples.iter()
        .enumerate()
        .map(|(i, &s)| {
            let window = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * i as f32 / (n - 1) as f32).cos());
            Complex::new(s * window, 0.0)
        })
        .collect();

    fft.process(&mut buffer);

    // 计算幅度谱（仅前半部分，对称）
    let half = n / 2;
    let spectrum_len = spectrum.len().min(half);
    for i in 0..spectrum_len {
        let mag = buffer[i].norm();
        // 转换为 dB，范围约 -100 到 0
        spectrum[i] = if mag > 0.0 { 20.0 * mag.log10().max(-100.0) } else { -100.0 };
    }
    // 填充剩余
    for i in spectrum_len..spectrum.len() {
        spectrum[i] = -100.0;
    }
}

/// 将 f32 样本写入监听设备（WASAPI render）
///
/// 监听写入由 `wasapi_render::render_loop` 统一处理（它负责 upmix、重采样
/// 和按设备格式写入）。此函数仅保留一个便捷入口：把 normalized f32 单声道帧
/// 转成设备要求的 i16 PCM，供需要手动写缓冲的调用方使用。
pub fn f32_frame_to_i16(frame: &[f32], channels: usize) -> Vec<i16> {
    let interleaved = upmix_from_mono(frame, channels);
    let mut out = vec![0i16; interleaved.len()];
    f32_to_i16(&interleaved, &mut out);
    out
}

/// 将 i16 样本转换为 normalized f32
pub fn i16_to_f32(samples: &[i16], output: &mut [f32]) {
    for (i, &s) in samples.iter().enumerate() {
        if i < output.len() {
            output[i] = s as f32 / 32768.0;
        }
    }
}

/// 将 normalized f32 样本转换为 i16
pub fn f32_to_i16(samples: &[f32], output: &mut [i16]) {
    for (i, &s) in samples.iter().enumerate() {
        if i < output.len() {
            output[i] = (s * 32768.0).clamp(-32768.0, 32767.0) as i16;
        }
    }
}

/// 下采样：线性插值重采样（单声道）
pub fn resample_linear(samples: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if src_rate == dst_rate {
        return samples.to_vec();
    }

    let ratio = src_rate as f64 / dst_rate as f64;
    let dst_len = (samples.len() as f64 / ratio) as usize + 1;
    let mut output = Vec::with_capacity(dst_len);
    let mut phase: f64 = 0.0;

    while phase < samples.len() as f64 {
        let idx = phase as usize;
        let frac = phase - idx as f64;
        let a = samples.get(idx).copied().unwrap_or(0.0);
        let b = samples.get(idx + 1).copied().unwrap_or(a);
        output.push(a + (b - a) * frac as f32);
        phase += ratio;
    }

    output
}

/// 上采样：线性插值重采样（单声道）
pub fn upsample_linear(samples: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    resample_linear(samples, src_rate, dst_rate)
}

/// 多声道转单声道（简单平均）
pub fn downmix_to_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }

    let frames = interleaved.len() / channels;
    let mut mono = Vec::with_capacity(frames);
    for f in 0..frames {
        let base = f * channels;
        let mut acc = 0.0f32;
        for c in 0..channels {
            acc += interleaved[base + c];
        }
        mono.push(acc / channels as f32);
    }
    mono
}

/// 单声道上混到多声道（复制到所有声道）
pub fn upmix_from_mono(mono: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return mono.to_vec();
    }

    let mut interleaved = Vec::with_capacity(mono.len() * channels);
    for &s in mono {
        for _ in 0..channels {
            interleaved.push(s);
        }
    }
    interleaved
}

/// Frame 类型别名（mono f32, 480 samples）
pub type AudioFrame = [f32; 480];
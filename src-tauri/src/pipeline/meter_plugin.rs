//! 音平表处理器插件（旁路：不改变音频，只做电平测量）
//!
//! 测量链上**该插件位置**的信号电平。
//! 由于插件串联，音平表放在链上不同位置就能测到不同阶段的电平
//! （例如放在降噪前测原始电平，放在降噪后测降噪效果）。
//!
//! 电平按**插件实例 id** 分开存，前端用 `pl_get_meter_levels` 一次取回
//! `{ "<插件 id>": -23.4, ... }`，这样链上多个音平表互不覆盖。

use super::{AudioFrame, PluginConfig, ProcessorPlugin};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// 每个音平表实例的最新电平（dB，-60 表示静音）
fn levels() -> &'static Mutex<HashMap<String, f32>> {
    static LEVELS: OnceLock<Mutex<HashMap<String, f32>>> = OnceLock::new();
    LEVELS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 取所有音平表实例的电平（key = 插件实例 id）
pub fn get_levels_map() -> HashMap<String, f32> {
    levels()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// 取某个实例的电平；没有数据时按静音返回 -60dB
pub fn get_level(id: &str) -> f32 {
    levels()
        .lock()
        .ok()
        .and_then(|g| g.get(id).copied())
        .unwrap_or(-60.0)
}

/// 兼容旧接口：返回（输入电平, 输出电平）=（当前最大电平, 当前最大电平）
pub fn get_levels() -> (f32, f32) {
    let max = levels()
        .lock()
        .map(|g| g.values().copied().fold(-60.0_f32, f32::max))
        .unwrap_or(-60.0);
    (max, max)
}

/// 重置所有电平（启动/停止音频链时调用）
pub fn reset_levels() {
    if let Ok(mut g) = levels().lock() {
        g.clear();
    }
}

/// 帧 RMS → dB（-60 表示静音）
pub(crate) fn db_of_frame(frame: &AudioFrame) -> f32 {
    let mut sum = 0f64;
    for s in frame.iter() {
        sum += (*s as f64) * (*s as f64);
    }
    let rms = (sum / frame.len() as f64).sqrt() as f32;
    if rms < 1e-6 {
        return -60.0;
    }
    (20.0 * rms.log10()).max(-60.0)
}

pub struct LevelMeterPlugin {
    /// 插件实例 id（同一类型可添加多个实例，电平按 id 分开存）
    id: String,
}

impl LevelMeterPlugin {
    pub fn new(config: &PluginConfig) -> Self {
        Self {
            id: config.id.clone(),
        }
    }
}

impl ProcessorPlugin for LevelMeterPlugin {
    fn kind(&self) -> &str {
        "level_meter"
    }

    fn process(&mut self, frame: &mut AudioFrame) {
        // 旁路：不修改音频，只记录本级电平
        let db = db_of_frame(frame);
        if let Ok(mut g) = levels().lock() {
            g.insert(self.id.clone(), db);
        }
    }

    fn reset(&mut self) {
        // 只清本实例，避免多音平表互相抹掉对方的读数
        if let Ok(mut g) = levels().lock() {
            g.remove(&self.id);
        }
    }
}

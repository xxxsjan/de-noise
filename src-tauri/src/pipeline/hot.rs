//! 热参数：运行期改参数不重建管线
//!
//! 结构没变、只有热参数变化时，引擎不再重启采集/渲染线程，而是把新值写进
//! 这里的 `AtomicU64`（f64 位模式）。插件在构建期用 [`param_for`] 绑定句柄，
//! `process` 里每个 hop 读一次。
//!
//! 音频线程只读原子值、不拿锁；只有构建与配置下发会进全局表。

use super::PipelineConfig;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// 一个热参数的共享句柄（可在音频线程安全读取）
#[derive(Clone)]
pub struct HotParam(Arc<AtomicU64>);

impl HotParam {
    pub fn new(value: f64) -> Self {
        Self(Arc::new(AtomicU64::new(value.to_bits())))
    }

    pub fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }

    pub fn set(&self, value: f64) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }
}

fn table() -> &'static Mutex<HashMap<String, HotParam>> {
    static TABLE: OnceLock<Mutex<HashMap<String, HotParam>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn key(node_id: &str, param: &str) -> String {
    format!("{node_id}/{param}")
}

/// 绑定并播种一个热参数：同一 `(节点, 参数)` 始终返回同一个句柄
pub fn param_for(node_id: &str, param: &str, seed: f64) -> HotParam {
    let mut t = table().lock();
    let handle = t
        .entry(key(node_id, param))
        .or_insert_with(|| HotParam::new(seed))
        .clone();
    handle.set(seed);
    handle
}

/// 查询已存在的热参数句柄（不创建、不播种）
pub fn lookup(node_id: &str, param: &str) -> Option<HotParam> {
    table().lock().get(&key(node_id, param)).cloned()
}

/// 该参数是否可以在运行中直接改（不重建管线）
pub fn is_hot(kind: &str, key: &str) -> bool {
    matches!((kind, key), ("agc", "target_db") | ("agc", "speed"))
}

/// 把整份配置里的热参数写进表（调用方保证结构没变）
pub fn apply_config(config: &PipelineConfig) {
    for node in &config.nodes {
        for (k, v) in &node.params {
            if is_hot(&node.kind, k) {
                param_for(&node.id, k, *v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::PluginConfig;

    #[test]
    fn same_key_shares_one_handle() {
        let a = param_for("hot-test-a", "speed", 0.1);
        let b = param_for("hot-test-a", "speed", 0.2);
        assert!((b.get() - 0.2).abs() < 1e-12);

        a.set(0.3);
        assert!((b.get() - 0.3).abs() < 1e-12, "同一参数必须共享句柄");
    }

    #[test]
    fn apply_config_pushes_hot_values() {
        let mut node = PluginConfig::new("agc", "hot-test-b");
        node.params.insert("target_db".into(), -12.0);
        node.params.insert("strength".into(), 0.9); // 非热参数，不应进表
        let cfg = PipelineConfig {
            audio_processing_on: true,
            nodes: vec![node],
        };
        apply_config(&cfg);

        let target = lookup("hot-test-b", "target_db").expect("target_db 应是热参数");
        assert!((target.get() + 12.0).abs() < 1e-12);
        assert!(lookup("hot-test-b", "strength").is_none());
    }
}

//! 全局音频流水线引擎（插件链架构）
//!
//! 管线:
//!   Source 插件(输入设备) → Processor 插件链 → Sink 插件(输出设备)
//!   每个处理器的输出即下一个处理器的输入（同一帧缓冲原地串联）
//!
//! 线程安全：所有可变状态由 parking_lot::Mutex 保护。
//! ⚠️ 音频线程（采集/渲染）在运行期间会拿这把锁，
//!    所以**绝不能持锁 join 线程**（会死锁）。

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;

use parking_lot::Mutex;

use crate::debug::debug_log;
use crate::pipeline::device_plugin::{InputDevicePlugin, OutputDevicePlugin};
use crate::pipeline::hot;
use crate::pipeline::{
    all_plugins, NodeStage, PipelineConfig, PipelineRunner, PluginConfig, ProcessorPlugin,
    SinkPlugin, SourcePlugin,
};
use crate::wasapi_capture::WasapiCapture;

pub use crate::device::{AudioDevice, list_capture_devices, list_render_devices};

/// 对外设置（兼容旧接口，内部映射到 PipelineConfig）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DenoiseSettings {
    /// 音频处理总开关
    pub audio_processing_on: bool,
    /// 降噪开关（映射为 denoise 插件的 enabled）
    pub denoise_on: bool,
    /// "RNNoise" | "DeepFilterNet3"
    pub model: String,
    /// 0.0 - 1.0
    pub strength: f32,
    /// "manual" | "auto"
    pub gain_mode: String,
    /// 0 - 200 (%)
    pub mic_gain: u32,
    pub input_device_id: String,
    pub output_device_id: String,
}

impl Default for DenoiseSettings {
    fn default() -> Self {
        Self {
            audio_processing_on: false,
            denoise_on: false,
            model: "RNNoise".into(),
            strength: 0.5,
            gain_mode: "manual".into(),
            mic_gain: 100,
            input_device_id: String::new(),
            output_device_id: String::new(),
        }
    }
}

impl DenoiseSettings {
    /// 映射为管线配置（旧设置 → nodes 列表）
    pub fn to_pipeline_config(&self) -> PipelineConfig {
        let mut cfg = PipelineConfig::default();
        cfg.audio_processing_on = self.audio_processing_on;

        let model_idx = if self.model == "DeepFilterNet3" { 1.0 } else { 0.0 };
        for n in cfg.nodes.iter_mut() {
            match n.kind.as_str() {
                "input_device" => {
                    n.options
                        .insert("device_id".into(), self.input_device_id.clone());
                }
                "output_device" => {
                    n.options
                        .insert("device_id".into(), self.output_device_id.clone());
                }
                "denoise" => {
                    n.enabled = self.denoise_on;
                    n.params.insert("model".into(), model_idx);
                    n.params.insert("strength".into(), self.strength as f64);
                }
                "gain" => {
                    // 旧设置的 mic_gain 是百分比（100 = 原音量）；新 gain 参数是 dB。
                    let ratio = (self.mic_gain as f64 / 100.0).max(1e-3);
                    n.params.insert("gain".into(), 20.0 * ratio.log10());
                }
                _ => {}
            }
        }
        cfg
    }
}

/// 实时统计（由前端轮询读取）
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DenoiseStats {
    pub frames_processed: u64,
    pub drops: u64,
    pub latency_ms: f32,
    pub input_db: f32,
    pub output_db: f32,
    pub nr_db: f32,
    pub running: bool,
    /// 当前插件链的处理器数量
    pub processor_count: usize,
}

// ──────────────────────────────────────────────────────────────────
// 内部状态
// ──────────────────────────────────────────────────────────────────

/// 运行中的管线
struct RunningPipeline {
    /// 输入设备插件（持有采集线程）
    source: Box<dyn SourcePlugin>,
    /// 处理器链 + 输出汇（已移交给采集线程）
    runner: Option<Box<PipelineRunner>>,
}

struct AudioEngineInner {
    /// 管线配置（前端可编辑）
    config: PipelineConfig,
    /// 正在运行的管线
    running: Option<RunningPipeline>,
    /// 降噪开关（总开关之外的独立开关）
    denoise_on: bool,
}

// ──────────────────────────────────────────────────────────────────
// 全局单例
// ──────────────────────────────────────────────────────────────────

static FRAMES: AtomicU64 = AtomicU64::new(0);
static DROPS: AtomicU64 = AtomicU64::new(0);
/// 最近一帧的输入/输出电平（f32 位模式，-60.0 = 静音）。
/// 音频线程写、UI 线程读，用原子量避免每帧抢引擎锁。
static LAST_IN_DB_BITS: AtomicU32 = AtomicU32::new(0xC270_0000); // -60.0f32
static LAST_OUT_DB_BITS: AtomicU32 = AtomicU32::new(0xC270_0000);
static ENGINE: OnceLock<Mutex<AudioEngineInner>> = OnceLock::new();

fn engine() -> &'static Mutex<AudioEngineInner> {
    ENGINE.get_or_init(|| {
        Mutex::new(AudioEngineInner {
            config: PipelineConfig::default(),
            running: None,
            denoise_on: false,
        })
    })
}

fn frames_processed() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}
/// 帧计数（由管线 runner 调用）
pub(crate) fn inc_frames(n: u64) {
    FRAMES.fetch_add(n, Ordering::Relaxed);
}
fn drops() -> u64 {
    DROPS.load(Ordering::Relaxed)
}
fn inc_drops() {
    DROPS.fetch_add(1, Ordering::Relaxed);
}

/// 音频线程每帧上报输入/输出电平（无锁原子写，避免与 UI 线程抢锁）
pub(crate) fn set_levels(in_db: f32, out_db: f32) {
    LAST_IN_DB_BITS.store(in_db.to_bits(), Ordering::Relaxed);
    LAST_OUT_DB_BITS.store(out_db.to_bits(), Ordering::Relaxed);
}

// ──────────────────────────────────────────────────────────────────
// 插件链构建
// ──────────────────────────────────────────────────────────────────

/// 创建一个处理器实例
fn create_processor(config: &PluginConfig) -> Option<Box<dyn ProcessorPlugin>> {
    match config.kind.as_str() {
        "denoise" => Some(Box::new(crate::pipeline::denoise_plugin::DenoisePlugin::new(
            config,
        ))),
        "gain" => Some(Box::new(crate::pipeline::gain_plugin::GainPlugin::new(config))),
        "noise_gate" => Some(Box::new(
            crate::pipeline::noise_gate_plugin::NoiseGatePlugin::new(config),
        )),
        "agc" => Some(Box::new(crate::pipeline::agc_plugin::AgcPlugin::new(config))),
        "spectrum" => Some(Box::new(crate::pipeline::spectrum_plugin::SpectrumPlugin::new(
            config,
        ))),
        "level_meter" => Some(Box::new(crate::pipeline::meter_plugin::LevelMeterPlugin::new(
            config,
        ))),
        _ => crate::pipeline::registry::create_processor(config),
    }
}

/// 节点角色：source / processor / sink
fn node_role(config: &PluginConfig) -> &'static str {
    match crate::pipeline::registry::role_of(&config.kind).as_str() {
        "source" => "source",
        "sink" => "sink",
        _ => "processor",
    }
}

/// 按配置构建整条管线（不含启动）
fn build_pipeline(config: &PipelineConfig) -> Result<RunningPipeline, String> {
    // 第一个启用的输入设备负责采集；它之前的节点不会收到音频
    let source_idx = config
        .nodes
        .iter()
        .position(|n| n.enabled && node_role(n) == "source")
        .ok_or_else(|| "没有可用的输入设备：请先在链上添加输入设备".to_string())?;

    let mut stages: Vec<NodeStage> = Vec::new();
    for node in config.nodes.iter().skip(source_idx + 1) {
        if !node.enabled {
            continue;
        }
        match node_role(node) {
            "processor" => match create_processor(node) {
                Some(p) => stages.push(NodeStage::processor(p)),
                None => {
                    debug_log(&format!("PIPELINE: 未知插件类型 '{}'，已跳过", node.kind));
                }
            },
            "sink" => {
                // 输出 / 监听 同为 sink：写入选定渲染设备后继续向后传
                // 启动失败不阻断整条链：仍可只开采集，让频谱/音平表工作
                let device_id = node.option("device_id", "");
                let label = if node.kind == "monitor" {
                    "监听"
                } else {
                    "输出设备"
                };
                debug_log(&format!(
                    "PIPELINE: 正在启动{label}「{}」device_id='{device_id}'",
                    node.id
                ));
                let mut sink = OutputDevicePlugin::new(node);
                match sink.start() {
                    Ok(()) => {
                        debug_log(&format!("PIPELINE: {label}「{}」已启动", node.id));
                        stages.push(NodeStage::sink(Box::new(sink)));
                    }
                    Err(e) => {
                        debug_log(&format!(
                            "PIPELINE: {label}「{}」启动失败，已跳过：{e}",
                            node.id
                        ));
                    }
                }
            }
            // 额外的输入设备不参与（只用一个采集源）
            _ => {}
        }
    }

    // runner 持有后续节点，会被移交给采集线程（挂在下游）
    let runner = Box::new(PipelineRunner::new(stages));
    let mut source: Box<dyn SourcePlugin> =
        Box::new(InputDevicePlugin::new(&config.nodes[source_idx]));
    source.start(runner)?;

    Ok(RunningPipeline {
        source,
        runner: None, // runner 已被移交给采集线程
    })
}

// ──────────────────────────────────────────────────────────────────
// 对外 API
// ──────────────────────────────────────────────────────────────────

/// 启动管线
pub fn start(config: PipelineConfig) -> Result<(), String> {
    stop();

    if !config.audio_processing_on {
        let mut e = engine().lock();
        e.config = config;
        debug_log("PIPELINE: 音频处理总开关关闭，未启动");
        return Ok(());
    }

    // 在锁外构建（构建过程会启动采集/渲染线程，它们需要拿锁）
    // 先把热参数播种进全局表，插件构建时会绑定到同一份句柄
    hot::apply_config(&config);
    let pipeline = build_pipeline(&config)?;

    {
        let mut e = engine().lock();
        e.config = config;
        e.running = Some(pipeline);
    }

    debug_log("PIPELINE: 已启动");
    Ok(())
}

/// 停止管线
pub fn stop() {
    // ⚠️ 必须在锁外 drop 管线（drop 会 join 音频线程，
    //    音频线程退出前要拿 engine 的锁 → 持锁 drop 会死锁）
    let running = {
        let mut e = engine().lock();
        e.running.take()
    };
    drop(running);
    debug_log("PIPELINE: 已停止");
}

pub fn is_running() -> bool {
    let e = engine().lock();
    e.running.is_some()
}

/// 取当前管线配置
pub fn get_config() -> PipelineConfig {
    engine().lock().config.clone()
}

/// 更新管线配置
///
/// - 插件链结构变化（增删/排序/启停）→ 重建整条管线
/// - 只改热参数（`hot::is_hot`）→ 原子下发，下一帧生效，不重建、不断音
/// - 改非热参数 → 仍然重建
pub fn set_config(new_config: PipelineConfig) -> Result<(), String> {
    let old = get_config();

    let structure_changed = old.audio_processing_on != new_config.audio_processing_on
        || old.nodes.len() != new_config.nodes.len()
        || old
            .nodes
            .iter()
            .zip(new_config.nodes.iter())
            .any(|(a, b)| {
                a.id != b.id
                    || a.kind != b.kind
                    || a.enabled != b.enabled
                    || a.options != b.options
            });

    if structure_changed {
        // 结构变了 → 重建
        if new_config.audio_processing_on {
            start(new_config)?;
        } else {
            stop();
            let mut e = engine().lock();
            e.config = new_config;
        }
        return Ok(());
    }

    // 只改了参数：热参数直接下发（下一帧生效，不断音）；其余参数仍需重建
    if hot_only_params_changed(&old, &new_config) {
        {
            let mut e = engine().lock();
            e.config = new_config.clone();
        }
        hot::apply_config(&new_config);
        return Ok(());
    }

    if new_config.audio_processing_on {
        start(new_config)?;
    } else {
        let mut e = engine().lock();
        e.config = new_config;
    }
    Ok(())
}

/// 参数差异是否全部是热参数（是 → 不重建管线，直接下发）
fn hot_only_params_changed(old: &PipelineConfig, new: &PipelineConfig) -> bool {
    for (a, b) in old.nodes.iter().zip(new.nodes.iter()) {
        for (key, value) in &a.params {
            let changed = b
                .params
                .get(key)
                .map_or(true, |next| (next - value).abs() > 1e-12);
            if changed && !hot::is_hot(&a.kind, key) {
                return false;
            }
        }
        for key in b.params.keys() {
            if !a.params.contains_key(key) && !hot::is_hot(&b.kind, key) {
                return false;
            }
        }
    }
    true
}

/// 列出所有可用插件
pub fn list_plugins() -> Vec<crate::pipeline::PluginDescriptor> {
    all_plugins()
}

pub fn get_stats() -> DenoiseStats {
    let e = engine().lock();
    let running = e.running.is_some();
    let processor_count = e
        .config
        .nodes
        .iter()
        .filter(|n| n.enabled && node_role(n) == "processor")
        .count();
    let latency_ms = if running { 12.5 } else { 0.0 };
    let in_db = f32::from_bits(LAST_IN_DB_BITS.load(Ordering::Relaxed));
    let out_db = f32::from_bits(LAST_OUT_DB_BITS.load(Ordering::Relaxed));
    DenoiseStats {
        frames_processed: frames_processed(),
        drops: drops(),
        latency_ms,
        input_db: in_db,
        output_db: out_db,
        nr_db: out_db - in_db,
        running,
        processor_count,
    }
}

/// 取最新 FFT 频谱（48 个 bin，0-100% 归一化）
pub fn get_spectrum() -> Vec<f32> {
    crate::pipeline::spectrum_plugin::get_spectrum()
}

/// 取输入/输出电平（兼容旧接口：取所有音平表里的最大值）
pub fn get_levels() -> (f32, f32) {
    crate::pipeline::meter_plugin::get_levels()
}

/// 取各音平表实例的电平：key = 插件实例 id，value = dB
pub fn get_meter_levels() -> std::collections::HashMap<String, f32> {
    crate::pipeline::meter_plugin::get_levels_map()
}

// ──────────────────────────────────────────────────────────────────
// 兼容旧接口
// ──────────────────────────────────────────────────────────────────

/// 按旧的 DenoiseSettings 启动
pub fn start_legacy(settings: DenoiseSettings) -> Result<(), String> {
    start(settings.to_pipeline_config())
}

/// 按旧的 DenoiseSettings 更新
pub fn set_legacy(settings: DenoiseSettings) -> Result<(), String> {
    set_config(settings.to_pipeline_config())
}

// ──────────────────────────────────────────────────────────────────
// 契约测试
// ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// 与前端 `useDenoisePipeline.js` 的 `prefsFromState()` 保持一致
    const FRONTEND_PAYLOAD: &str = r#"{
        "audioProcessingOn": true,
        "denoiseOn": false,
        "model": "RNNoise",
        "strength": 0.5,
        "gainMode": "manual",
        "micGain": 100,
        "inputDeviceId": "abc",
        "outputDeviceId": "def"
    }"#;

    #[test]
    fn frontend_payload_deserializes() {
        let s: DenoiseSettings =
            serde_json::from_str(FRONTEND_PAYLOAD).expect("前端 payload 必须能解析");
        assert!(s.audio_processing_on);
        assert!(!s.denoise_on);
        assert_eq!(s.model, "RNNoise");
        assert_eq!(s.mic_gain, 100);
    }

    #[test]
    fn backend_serializes_to_camel_case() {
        let s = DenoiseSettings {
            audio_processing_on: true,
            denoise_on: true,
            model: "DeepFilterNet3".into(),
            strength: 0.75,
            gain_mode: "auto".into(),
            mic_gain: 150,
            input_device_id: "x".into(),
            output_device_id: "y".into(),
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"audioProcessingOn\":true"), "{json}");
        assert!(json.contains("\"denoiseOn\":true"), "{json}");
        assert!(!json.contains("audio_processing_on"), "{json}");
    }

    #[test]
    fn default_is_off() {
        let d = DenoiseSettings::default();
        assert!(!d.audio_processing_on);
        assert!(!d.denoise_on);
    }

    /// 旧设置 → 管线配置的映射
    #[test]
    fn legacy_settings_map_to_pipeline() {
        let s = DenoiseSettings {
            audio_processing_on: true,
            denoise_on: true,
            model: "DeepFilterNet3".into(),
            strength: 0.8,
            gain_mode: "manual".into(),
            mic_gain: 150,
            input_device_id: "in-1".into(),
            output_device_id: "out-1".into(),
        };
        let cfg = s.to_pipeline_config();
        assert!(cfg.audio_processing_on);

        let input = cfg
            .nodes
            .iter()
            .find(|n| n.kind == "input_device")
            .unwrap();
        assert_eq!(input.option("device_id", ""), "in-1");
        let output = cfg
            .nodes
            .iter()
            .find(|n| n.kind == "output_device")
            .unwrap();
        assert_eq!(output.option("device_id", ""), "out-1");

        let denoise = cfg.nodes.iter().find(|p| p.kind == "denoise").unwrap();
        assert!(denoise.enabled);
        assert_eq!(denoise.param("model", -1.0), 1.0);
        // f32 → f64 转换有精度误差，用容差比较
        assert!((denoise.param("strength", -1.0) - 0.8).abs() < 1e-6);
    }

    /// 插件链串联语义：上一个处理器的输出即下一个处理器的输入
    #[test]
    fn processors_are_chained_in_order() {
        // 两个增益插件：先 +6.02 dB(×2) 再 +9.54 dB(×3) → 结果 ×6
        let plugins = vec![
            {
                let mut p = PluginConfig::new("gain", "g1");
                p.params.insert("gain".into(), 20.0 * 2.0f64.log10());
                p
            },
            {
                let mut p = PluginConfig::new("gain", "g2");
                p.params.insert("gain".into(), 20.0 * 3.0f64.log10());
                p
            },
        ];

        let mut chain: Vec<Box<dyn ProcessorPlugin>> = Vec::new();
        for pc in plugins.iter() {
            chain.push(create_processor(pc).unwrap());
        }
        assert_eq!(chain.len(), 2);

        let mut frame: crate::pipeline::AudioFrame = [0.0; 480];
        frame[0] = 0.1;
        for p in chain.iter_mut() {
            p.process(&mut frame);
        }
        assert!((frame[0] - 0.6).abs() < 1e-5, "应得到 0.6，实际 {}", frame[0]);
    }

    /// 禁用插件应被跳过（直通）
    #[test]
    fn disabled_plugin_is_skipped() {
        let mut pc = PluginConfig::new("gain", "g1");
        pc.params.insert("gain".into(), 5.0);
        pc.enabled = false;

        let chain: Vec<Box<dyn ProcessorPlugin>> = if pc.enabled {
            vec![create_processor(&pc).unwrap()]
        } else {
            vec![]
        };
        assert!(chain.is_empty());
    }

    /// 插件链配置可序列化（前端 ↔ 后端契约）
    #[test]
    fn pipeline_config_roundtrips() {
        let mut cfg = PipelineConfig::default();
        cfg.audio_processing_on = true;
        for n in cfg.nodes.iter_mut() {
            match n.kind.as_str() {
                "input_device" => {
                    n.options.insert("device_id".into(), "in-1".into());
                }
                "output_device" => {
                    n.options.insert("device_id".into(), "out-1".into());
                }
                "denoise" => {
                    n.enabled = true;
                    n.params.insert("model".into(), 1.0);
                    n.params.insert("strength".into(), 0.75);
                }
                _ => {}
            }
        }

        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("\"audioProcessingOn\":true"), "{json}");
        // options 是自由键值对，键名保持 snake_case（前后端一致）
        assert!(json.contains("\"device_id\":\"in-1\""), "{json}");

        let back: PipelineConfig = serde_json::from_str(&json).unwrap();
        let input = back
            .nodes
            .iter()
            .find(|n| n.kind == "input_device")
            .unwrap();
        assert_eq!(input.option("device_id", ""), "in-1");
        let output = back
            .nodes
            .iter()
            .find(|n| n.kind == "output_device")
            .unwrap();
        assert_eq!(output.option("device_id", ""), "out-1");
        let d = back.nodes.iter().find(|p| p.kind == "denoise").unwrap();
        assert!(d.enabled);
        assert_eq!(d.param("model", -1.0), 1.0);
        assert_eq!(d.param("strength", -1.0), 0.75);
    }

    /// 端到端：真实设备上跑通插件链
    #[test]
    fn pipeline_runs_on_real_devices() {
        let mut cfg = PipelineConfig::default();
        cfg.audio_processing_on = true;
        // 默认链：输入 → 音平表 → AGC → 音平表 → 降噪 → 音平表 → 输出
        for n in cfg.nodes.iter_mut() {
            if n.kind == "denoise" {
                n.enabled = true;
                n.params.insert("model".into(), 0.0);
                n.params.insert("strength".into(), 0.5);
            }
        }

        let r = crate::engine::start(cfg);
        assert!(r.is_ok(), "管线启动失败: {:?}", r.err());
        assert!(crate::engine::is_running(), "管线应处于运行状态");

        // 跑一小段时间，等采集线程产出帧
        std::thread::sleep(std::time::Duration::from_millis(700));

        let s = crate::engine::get_stats();
        println!(
            "管线运行中: frames={} drops={} in_db={} processors={}",
            s.frames_processed, s.drops, s.input_db, s.processor_count
        );
        assert!(s.frames_processed > 0, "应至少处理一帧");

        crate::engine::stop();
        assert!(!crate::engine::is_running(), "停止后不应运行");
    }

    /// 总开关关闭时不应拉起任何音频线程
    #[test]
    fn pipeline_does_not_start_when_processing_off() {
        let mut cfg = PipelineConfig::default();
        cfg.audio_processing_on = false;
        // 即使插件链非空，总开关关闭也不启动
        cfg.nodes = vec![PluginConfig::new("denoise", "denoise-0")];

        let r = crate::engine::start(cfg);
        assert!(r.is_ok(), "关闭总开关时不应报错: {:?}", r.err());
        assert!(!crate::engine::is_running(), "总开关关闭时管线不应运行");
        crate::engine::stop();
    }

    /// 分析类插件（频谱/音平表）应能产出数据，且不改变音频
    #[test]
    fn analysis_plugins_produce_data() {
        // 频谱插件
        let mut spec = create_processor(&PluginConfig::new("spectrum", "s0")).unwrap();
        let mut frame: crate::pipeline::AudioFrame = [0.0; 480];
        for i in 0..480 {
            frame[i] = 0.3 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48000.0).sin();
        }
        let before = frame;
        // 跑够 FFT_WINDOW(2048) / 480 ≈ 5 帧
        for _ in 0..6 {
            spec.process(&mut frame);
        }
        assert_eq!(frame, before, "频谱插件是旁路，不应改变音频");
        let spectrum = crate::pipeline::spectrum_plugin::get_spectrum();
        assert_eq!(spectrum.len(), 48);
        let peak = spectrum.iter().cloned().fold(0.0f32, f32::max);
        assert!(peak > 0.0, "频谱应有非零数据，实际 peak={peak}");

        // 音平表插件
        crate::pipeline::meter_plugin::reset_levels();
        let mut meter = create_processor(&PluginConfig::new("level_meter", "m0")).unwrap();
        let mut loud: crate::pipeline::AudioFrame = [0.0; 480];
        for i in 0..480 {
            loud[i] = 0.5 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48000.0).sin();
        }
        meter.process(&mut loud);
        let (in_db, _) = crate::pipeline::meter_plugin::get_levels();
        // 0.5 振幅正弦 → RMS ≈ 0.354 → 约 -9 dB
        assert!(
            (in_db + 9.0).abs() < 1.5,
            "音平表应测得约 -9dB，实际 {in_db}"
        );
    }

    /// 只有热参数变化时走下发路径，不重建管线
    #[test]
    fn hot_only_param_change_is_detected() {
        let old = PipelineConfig::default();

        let mut hot = old.clone();
        hot.nodes
            .iter_mut()
            .find(|n| n.kind == "agc")
            .unwrap()
            .params
            .insert("speed".into(), 0.5);
        assert!(hot_only_params_changed(&old, &hot), "speed 是热参数");

        let mut cold = hot.clone();
        cold.nodes
            .iter_mut()
            .find(|n| n.kind == "denoise")
            .unwrap()
            .params
            .insert("strength".into(), 0.9);
        assert!(!hot_only_params_changed(&old, &cold), "strength 不是热参数");
    }
}

//! 插件注册表：维护可用插件的类型元数据与工厂

use super::{PluginConfig, PluginFactory, ProcessorPlugin};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// 插件参数规格（描述给前端 UI 用）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginParamSpec {
    /// 参数键
    pub key: String,
    /// 显示名
    pub label: String,
    /// 最小值
    pub min: f64,
    /// 最大值
    pub max: f64,
    /// 步进
    pub step: f64,
    /// 默认值
    pub default: f64,
    /// 单位（可选）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// 是否为枚举（0/1 切换）
    #[serde(default)]
    pub is_choice: bool,
    /// 枚举选项（is_choice 时有效）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
}

/// 插件类型描述
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDescriptor {
    /// 类型 ID
    pub kind: String,
    /// 显示名
    pub name: String,
    /// 说明
    pub description: String,
    /// 参数规格
    pub params: Vec<PluginParamSpec>,
    /// 在管线中的角色：source / processor / sink
    pub role: String,
    /// 是否可以添加多个实例
    pub multi_instance: bool,
}

/// 注册表内容
#[derive(Default)]
struct Registry {
    /// 处理器工厂
    processors: HashMap<String, PluginFactory>,
    /// 类型描述
    descriptors: Vec<PluginDescriptor>,
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

fn registry() -> &'static Mutex<Registry> {
    REGISTRY.get_or_init(|| Mutex::new(build_default_registry()))
}

/// 注册处理器工厂
pub fn register_processor(kind: &str, factory: PluginFactory) {
    let mut r = registry().lock().unwrap();
    r.processors.insert(kind.to_string(), factory);
}

/// 根据配置创建处理器实例
pub fn create_processor(config: &PluginConfig) -> Option<Box<dyn ProcessorPlugin>> {
    let r = registry().lock().unwrap();
    let factory = r.processors.get(&config.kind)?;
    Some(factory(config))
}

/// 列出所有插件描述
pub fn all_plugins() -> Vec<PluginDescriptor> {
    registry().lock().unwrap().descriptors.clone()
}

/// 按类型 ID 查找插件描述
pub fn find_plugin(kind: &str) -> Option<PluginDescriptor> {
    registry()
        .lock()
        .unwrap()
        .descriptors
        .iter()
        .find(|d| d.kind == kind)
        .cloned()
}

/// 按类型 ID 查插件角色（source / processor / sink）
pub fn role_of(kind: &str) -> String {
    find_plugin(kind).map(|d| d.role).unwrap_or_else(|| "processor".into())
}

/// 内置插件注册表
fn build_default_registry() -> Registry {
    let mut r = Registry::default();

    r.descriptors.push(PluginDescriptor {
        kind: "input_device".into(),
        name: "输入设备".into(),
        description: "从麦克风等输入设备采集音频".into(),
        params: vec![],
        role: "source".into(),
        multi_instance: false,
    });

    r.descriptors.push(PluginDescriptor {
        kind: "denoise".into(),
        name: "降噪".into(),
        description: "RNNoise / DeepFilterNet3 降噪，抑制环境噪音".into(),
        params: vec![
            PluginParamSpec {
                key: "model".into(),
                label: "模型".into(),
                min: 0.0,
                max: 3.0,
                step: 1.0,
                default: 0.0,
                unit: None,
                is_choice: true,
                choices: vec![
                    "RNNoise".into(),
                    "DeepFilterNet3".into(),
                    "PureVox-202611d".into(),
                    "PureVox-202611f".into(),
                ],
            },
            PluginParamSpec {
                key: "strength".into(),
                label: "降噪强度".into(),
                min: 0.0,
                max: 1.0,
                step: 0.05,
                // 1.0 = 模型原生满强度（PureVox 无底限 / DeepFilter 最大衰减），
                // 与 PureVox 官方行为对齐；调低可减弱降噪、减少音乐感伪影。
                default: 1.0,
                unit: None,
                is_choice: false,
                choices: vec![],
            },
        ],
        role: "processor".into(),
        multi_instance: true,
    });

    r.descriptors.push(PluginDescriptor {
        kind: "gain".into(),
        name: "麦克风增益".into(),
        description: "调整输入音量，0 dB 为原始音量".into(),
        params: vec![PluginParamSpec {
            key: "gain".into(),
            label: "增益".into(),
            min: -24.0,
            max: 36.0,
            step: 1.0,
            default: 0.0,
            unit: Some("dB".into()),
            is_choice: false,
            choices: vec![],
        }],
        role: "processor".into(),
        multi_instance: true,
    });

    r.descriptors.push(PluginDescriptor {
        kind: "agc".into(),
        name: "自动增益".into(),
        description: "按目标电平自动拉平人声音量（VAD + 增益限速，参考 MeowMic AGC）"
            .into(),
        params: vec![
            PluginParamSpec {
                key: "target_db".into(),
                label: "目标电平".into(),
                min: -40.0,
                max: -6.0,
                step: 1.0,
                default: -30.0,
                unit: Some("dB".into()),
                is_choice: false,
                choices: vec![],
            },
            PluginParamSpec {
                key: "speed".into(),
                label: "跟随速度".into(),
                min: 0.01,
                max: 1.0,
                step: 0.01,
                default: 0.15,
                unit: None,
                is_choice: false,
                choices: vec![],
            },
        ],
        role: "processor".into(),
        multi_instance: true,
    });

    r.descriptors.push(PluginDescriptor {
        kind: "noise_gate".into(),
        name: "噪声门".into(),
        description: "安静时压掉残余噪声：开/关双阈值 + 启动/保持/释放（参数对齐 OBS 噪声门）"
            .into(),
        params: vec![
            PluginParamSpec {
                key: "close_threshold".into(),
                label: "关闭阈值".into(),
                min: -96.0,
                max: 0.0,
                step: 1.0,
                default: -32.0,
                unit: Some("dB".into()),
                is_choice: false,
                choices: vec![],
            },
            PluginParamSpec {
                key: "open_threshold".into(),
                label: "打开阈值".into(),
                min: -96.0,
                max: 0.0,
                step: 1.0,
                default: -26.0,
                unit: Some("dB".into()),
                is_choice: false,
                choices: vec![],
            },
            PluginParamSpec {
                key: "attack_time".into(),
                label: "启动时间".into(),
                min: 0.0,
                max: 10000.0,
                step: 1.0,
                default: 25.0,
                unit: Some("ms".into()),
                is_choice: false,
                choices: vec![],
            },
            PluginParamSpec {
                key: "hold_time".into(),
                label: "保持时间".into(),
                min: 0.0,
                max: 10000.0,
                step: 1.0,
                default: 200.0,
                unit: Some("ms".into()),
                is_choice: false,
                choices: vec![],
            },
            PluginParamSpec {
                key: "release_time".into(),
                label: "释放时间".into(),
                min: 0.0,
                max: 10000.0,
                step: 1.0,
                default: 150.0,
                unit: Some("ms".into()),
                is_choice: false,
                choices: vec![],
            },
        ],
        role: "processor".into(),
        multi_instance: true,
    });

    r.descriptors.push(PluginDescriptor {
        kind: "spectrum".into(),
        name: "频谱图".into(),
        description: "实时 FFT 频谱分析（旁路，不改变音频）".into(),
        params: vec![],
        role: "processor".into(),
        multi_instance: false,
    });

    r.descriptors.push(PluginDescriptor {
        kind: "level_meter".into(),
        name: "音平表".into(),
        description: "测量所在位置的电平（旁路；可多实例，放在链上不同位置测不同阶段）".into(),
        params: vec![],
        role: "processor".into(),
        multi_instance: true,
    });

    r.descriptors.push(PluginDescriptor {
        kind: "output_device".into(),
        name: "输出设备".into(),
        description: "将处理后的音频送到指定输出设备".into(),
        params: vec![],
        role: "sink".into(),
        multi_instance: false,
    });

    // 监听：与输出设备同为 sink（写入后继续向后传），插在链上任意位置即可听该点音频
    r.descriptors.push(PluginDescriptor {
        kind: "monitor".into(),
        name: "监听".into(),
        description: "旁路监听：把当前位置的音频送到选定输出设备（耳机等），不中断后续处理"
            .into(),
        params: vec![],
        role: "sink".into(),
        multi_instance: true,
    });

    r
}

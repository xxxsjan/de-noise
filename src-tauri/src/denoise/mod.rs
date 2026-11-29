mod deepfilter;
mod purevox;
mod rnnoise;

use deepfilter::DeepFilterFFI;
use purevox::PurevoxModel;
use rnnoise::RnnoiseModel;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// 应用资源目录（由 Tauri 的 `app.path().resource_dir()` 注入）
static RESOURCE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 设置资源目录（应用启动时调用一次）
pub fn set_resource_dir(dir: PathBuf) {
    let _ = RESOURCE_DIR.set(dir);
}

/// 获取当前生效的资源目录
pub fn app_resource_dir() -> Option<PathBuf> {
    RESOURCE_DIR.get().cloned()
}

// ──────────────────────────────────────────────────────────────────
// 单文件构建（embed-models）：模型资源编进 exe，启动时释放到临时目录
// ──────────────────────────────────────────────────────────────────

#[cfg(feature = "embed-models")]
mod embedded {
    pub const DEEPFILTER_DLL: &[u8] =
        include_bytes!("../../resources/deepfilter/deepfilter_runtime_bridge.dll");
    pub const PUREVOX_D_META: &[u8] =
        include_bytes!("../../resources/purevox/purevox_denoise_202611d/meta.json");
    pub const PUREVOX_D_WEIGHTS: &[u8] =
        include_bytes!("../../resources/purevox/purevox_denoise_202611d/weights.safetensors");
    pub const PUREVOX_F_META: &[u8] =
        include_bytes!("../../resources/purevox/purevox_denoise_202611f/meta.json");
    pub const PUREVOX_F_WEIGHTS: &[u8] =
        include_bytes!("../../resources/purevox/purevox_denoise_202611f/weights.safetensors");
}

/// 把内嵌资源释放到临时目录，返回可直接交给 `set_resource_dir` 的根目录。
///
/// 目录按版本隔离，避免升级后读到上一次残留的旧权重；
/// 大小一致即视为已释放，跳过重复写盘。
#[cfg(feature = "embed-models")]
pub fn prepare_embedded_resources() -> Option<PathBuf> {
    use std::fs;

    let root = std::env::temp_dir()
        .join("de-noise-embedded")
        .join(env!("CARGO_PKG_VERSION"));
    let files: [(&str, &[u8]); 5] = [
        (
            "deepfilter/deepfilter_runtime_bridge.dll",
            embedded::DEEPFILTER_DLL,
        ),
        (
            "purevox/purevox_denoise_202611d/meta.json",
            embedded::PUREVOX_D_META,
        ),
        (
            "purevox/purevox_denoise_202611d/weights.safetensors",
            embedded::PUREVOX_D_WEIGHTS,
        ),
        (
            "purevox/purevox_denoise_202611f/meta.json",
            embedded::PUREVOX_F_META,
        ),
        (
            "purevox/purevox_denoise_202611f/weights.safetensors",
            embedded::PUREVOX_F_WEIGHTS,
        ),
    ];

    for (rel, bytes) in files {
        let path = root.join(rel);
        let written = fs::metadata(&path)
            .map(|m| m.len() as usize == bytes.len())
            .unwrap_or(false);
        if written {
            continue;
        }
        let parent = path.parent()?;
        fs::create_dir_all(parent).ok()?;
        fs::write(&path, bytes).ok()?;
    }

    log::info!("DENOISE: 内嵌模型资源已释放到 {:?}", root);
    Some(root)
}

// ──────────────────────────────────────────────────────────────────
// 实际生效模型状态 / 回退通知
// ──────────────────────────────────────────────────────────────────

/// 最近一次创建降噪模型时的「请求模型 / 实际模型」状态
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DenoiseStatus {
    /// 用户选择的模型
    pub requested: String,
    /// 实际加载成功的模型（加载失败时为回退的 RNNoise）
    pub actual: String,
    /// 是否发生了回退（requested != actual）
    pub fallback: bool,
}

static ACTIVE_STATUS: OnceLock<Mutex<DenoiseStatus>> = OnceLock::new();
/// 回退事件发射器（由外层注入，避免本模块直接依赖 tauri，方便单元测试）
static FALLBACK_EMITTER: OnceLock<Box<dyn Fn(&DenoiseStatus) + Send + Sync>> = OnceLock::new();

fn status_slot() -> &'static Mutex<DenoiseStatus> {
    ACTIVE_STATUS.get_or_init(|| {
        Mutex::new(DenoiseStatus {
            requested: String::new(),
            actual: String::new(),
            fallback: false,
        })
    })
}

/// 注入回退事件发射器（setup 时调用一次）
pub fn set_fallback_emitter(f: impl Fn(&DenoiseStatus) + Send + Sync + 'static) {
    let _ = FALLBACK_EMITTER.set(Box::new(f));
}

/// 当前实际生效的降噪模型状态
pub fn active_status() -> DenoiseStatus {
    match status_slot().lock() {
        Ok(g) => g.clone(),
        Err(e) => e.into_inner().clone(),
    }
}

/// 记录请求/实际模型；首次进入回退（或请求变化）时广播 `denoise-fallback` 事件
fn record_status(requested: &str, model: &dyn DenoiseModel) {
    let actual = model.name().to_string();
    let fallback = actual != requested;
    let changed = {
        let mut s = match status_slot().lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let changed = s.requested != requested || s.actual != actual || s.fallback != fallback;
        s.requested = requested.to_string();
        s.actual = actual.clone();
        s.fallback = fallback;
        changed
    };
    if changed && fallback {
        log::warn!("DENOISE: 模型回退 {requested} → {actual}");
        if let Some(emit) = FALLBACK_EMITTER.get() {
            emit(&DenoiseStatus {
                requested: requested.to_string(),
                actual,
                fallback: true,
            });
        }
    }
}

/// 降噪模型统一接口
///
/// ══════════════════════════════════════════════════════════════
/// 【管线范围约定 — 禁止修改】
///
/// 音频管线（capture → DSP → render）全程使用 normalized f32：
///   范围: [-1.0, 1.0]
///   采样率: 48kHz
///   帧大小: 480 samples (10ms)
///   声道: mono
///
/// 每个模型的 process_frame 接收 normalized f32 输入，
/// 必须输出 normalized f32。
///
/// 模型内部需要自行处理范围转换（如 RNNoise 需要 i16 范围）。
/// 调用方（engine.rs）不需要关心各模型的内部范围。
///
/// ⚠️ 不要修改 process_frame 的输入输出范围！
/// ⚠️ 不要假设管线是 i16 范围！三线程重构后管线已改为 normalized！
/// ══════════════════════════════════════════════════════════════
pub trait DenoiseModel: Send {
    /// 模型显示名称
    fn name(&self) -> &str;
    /// 处理一帧音频（480 samples）
    /// 输入: normalized f32 [-1.0, 1.0]
    /// 输出: normalized f32 [-1.0, 1.0]
    fn process_frame(&mut self, output: &mut [f32], input: &[f32]);
    /// 保存模型内部状态（归一化统计等），用于切换模型时保持适应性
    fn save_state(&self) -> Option<Vec<u8>> { None }
    /// 恢复模型内部状态
    fn load_state(&mut self, _state: &[u8]) {}
    /// 更新降噪强度（0-1），仅 DeepFilterNet 支持
    fn update_strength(&mut self, _strength: f32) {}
    /// 是否由模型内部控制强度（如果是，外部不做 strength mixing）
    fn has_internal_strength_control(&self) -> bool { false }
}

/// 帧大小常量（480 samples = 10ms @ 48kHz）
pub const FRAME_SIZE: usize = 480;

/// 可选模型名（前端下拉框值 → 后端模型名）
pub const MODEL_RNNOISE: &str = "RNNoise";
pub const MODEL_DEEPFILTER: &str = "DeepFilterNet3";
pub const MODEL_PUREVOX_D: &str = "PureVox-202611d";
pub const MODEL_PUREVOX_F: &str = "PureVox-202611f";

/// 列出所有可用模型
pub fn list_models() -> Vec<&'static str> {
    vec![
        MODEL_RNNOISE,
        MODEL_DEEPFILTER,
        MODEL_PUREVOX_D,
        MODEL_PUREVOX_F,
    ]
}

/// 在给定基准目录下解析 DLL 所在目录。
///
/// 打包配置把 DLL 放在 `resources/deepfilter/` 子目录，而 Tauri 注入的
/// `resource_dir()` 是 `resources` 根本身，所以两种布局都要认。
fn resolve_dll_dir(base: &Path) -> Option<PathBuf> {
    const DLL: &str = "deepfilter_runtime_bridge.dll";
    if base.join(DLL).exists() {
        return Some(base.to_path_buf());
    }
    let sub = base.join("deepfilter");
    if sub.join(DLL).exists() {
        return Some(sub);
    }
    None
}

/// 根据名称创建模型实例
///
/// `resource_dir` 为 None 时会依次尝试：全局注入的资源目录 → 默认搜索路径。
/// DeepFilterNet3 / PureVox 加载失败会回退到 RNNoise，保证管线永不中断。
pub fn create_model(name: &str, resource_dir: Option<&Path>) -> Box<dyn DenoiseModel> {
    let model: Box<dyn DenoiseModel> = match name {
        MODEL_DEEPFILTER => {
            let dir = resource_dir
                .and_then(resolve_dll_dir)
                .or_else(|| app_resource_dir().and_then(|p| resolve_dll_dir(&p)))
                .or_else(default_resource_dir);
            let mut built: Option<Box<dyn DenoiseModel>> = None;
            if let Some(dir) = dir {
                match DeepFilterFFI::load(&dir) {
                    Ok(m) => {
                        log::info!("DENOISE: DeepFilterNet3 loaded from {:?}", dir);
                        built = Some(Box::new(m));
                    }
                    Err(e) => {
                        log::warn!("DENOISE: DeepFilterNet3 加载失败，回退 RNNoise: {e}");
                    }
                }
            } else {
                log::warn!("DENOISE: 未找到资源目录，DeepFilterNet3 回退 RNNoise");
            }
            built.unwrap_or_else(|| Box::new(RnnoiseModel::new()))
        }
        MODEL_PUREVOX_D | MODEL_PUREVOX_F => {
            let preset = purevox_preset(name).expect("purevox preset");
            let dir = resource_dir
                .and_then(|d| resolve_purevox_dir(d, preset))
                .or_else(|| app_resource_dir().and_then(|p| resolve_purevox_dir(&p, preset)))
                .or_else(|| default_purevox_dir(preset));
            let mut built: Option<Box<dyn DenoiseModel>> = None;
            if let Some(dir) = dir {
                match PurevoxModel::load(&dir, name) {
                    Ok(m) => {
                        log::info!("DENOISE: PureVox loaded from {:?}", dir);
                        built = Some(Box::new(m));
                    }
                    Err(e) => {
                        log::warn!("DENOISE: PureVox 加载失败，回退 RNNoise: {e}");
                    }
                }
            } else {
                log::warn!("DENOISE: 未找到 PureVox 资源目录，回退 RNNoise");
            }
            built.unwrap_or_else(|| Box::new(RnnoiseModel::new()))
        }
        _ => Box::new(RnnoiseModel::new()),
    };
    record_status(name, model.as_ref());
    model
}

/// 显示名 → 模型目录名
fn purevox_preset(name: &str) -> Option<&'static str> {
    match name {
        MODEL_PUREVOX_D => Some("purevox_denoise_202611d"),
        MODEL_PUREVOX_F => Some("purevox_denoise_202611f"),
        _ => None,
    }
}

fn is_purevox_model_dir(p: &Path) -> bool {
    p.join("meta.json").exists() && p.join("weights.safetensors").exists()
}

/// 在给定基准目录下解析 PureVox 模型目录（兼容 `resources/purevox/` 子目录布局）
fn resolve_purevox_dir(base: &Path, preset: &str) -> Option<PathBuf> {
    [base.join("purevox").join(preset), base.join(preset)]
        .into_iter()
        .find(|p| is_purevox_model_dir(p))
}

/// 默认资源目录搜索路径（开发态 / 便携版）
fn default_purevox_dir(preset: &str) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("purevox").join(preset));
            candidates.push(dir.join("resources").join("purevox").join(preset));
        }
    }
    candidates.push(PathBuf::from("resources").join("purevox").join(preset));
    candidates.push(
        PathBuf::from("src-tauri")
            .join("resources")
            .join("purevox")
            .join(preset),
    );
    candidates.into_iter().find(|p| is_purevox_model_dir(p))
}

/// DeepFilterNet3 DLL 是否可用（用于前端隐藏不可用的模型选项）
pub fn deepfilter_available(resource_dir: Option<&Path>) -> bool {
    if let Some(d) = resource_dir {
        return resolve_dll_dir(d).is_some();
    }
    if let Some(d) = app_resource_dir() {
        if resolve_dll_dir(&d).is_some() {
            return true;
        }
    }
    default_resource_dir().is_some()
}

/// 默认资源目录搜索路径（开发态 / 便携版）
fn default_resource_dir() -> Option<PathBuf> {
    const DLL: &str = "deepfilter_runtime_bridge.dll";
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("deepfilter"));
            candidates.push(dir.join("resources").join("deepfilter"));
        }
    }
    // 开发态：cwd 可能是项目根目录或 src-tauri 目录
    candidates.push(PathBuf::from("resources").join("deepfilter"));
    candidates.push(PathBuf::from("src-tauri").join("resources").join("deepfilter"));
    candidates.into_iter().find(|p| p.join(DLL).exists())
}

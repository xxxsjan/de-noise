use super::DenoiseModel;
use libloading::Library;
use std::path::Path;
use std::sync::Mutex;

/// DeepFilterNet3 降噪模型（通过自定义 DLL FFI）
///
/// 使用 `deepfilter_runtime_bridge.dll` 导出的 `dfgui_*` 函数，
/// 通过 libloading 动态加载。无需 ONNX Runtime 或 .onnx 模型文件。
///
/// DLL 导出签名（extern "C"）：
///   dfgui_create(channels, atten_lim_db, post_filter_beta, reduce_mask) -> *mut c_void
///   dfgui_process_frame(state, input: *const f32, output: *mut f32) -> f32 (衰减量 dB)
///   dfgui_free(state)
///   dfgui_get_frame_length(state) -> usize
///   dfgui_get_sample_rate(state) -> usize
///   dfgui_get_channel_count(state) -> usize
///   dfgui_set_atten_lim(state, db: f32)
///
/// 函数指针以裸指针保存（而非 `Symbol<'static>`），避免与自�� `Library`
/// 产生生命周期冲突——`Library` 放在同一结构体内，保证卸载晚于所有调用。
pub struct DeepFilterFFI {
    /// 内部状态指针（raw pointer 不实现 Send，用 Mutex 包住整个状态）
    inner: Mutex<Inner>,
    /// 帧长度（480 @ 48kHz mono）
    frame_len: usize,
    sample_rate: usize,
    channels: usize,
}

struct Inner {
    /// 必须保证 Library 比所有函数指针活得久：Library 放最后 drop
    _library: Library,
    create_fn: FnCreate,
    process_fn: FnProcessFrame,
    free_fn: FnFree,
    atten_fn: FnSetAttenLim,
    state: *mut std::ffi::c_void,
}

// SAFETY: state 指针只被 Mutex 保护，且所有访问都在同一把锁内串行执行。
unsafe impl Send for Inner {}

/// DLL 函数签名
type FnCreate = unsafe extern "C" fn(usize, f32, f32, i32) -> *mut std::ffi::c_void;
type FnFree = unsafe extern "C" fn(*mut std::ffi::c_void);
type FnProcessFrame = unsafe extern "C" fn(*mut std::ffi::c_void, *const f32, *mut f32) -> f32;
type FnGetFrameLength = unsafe extern "C" fn(*const std::ffi::c_void) -> usize;
type FnGetSampleRate = unsafe extern "C" fn(*const std::ffi::c_void) -> usize;
type FnGetChannelCount = unsafe extern "C" fn(*const std::ffi::c_void) -> usize;
type FnSetAttenLim = unsafe extern "C" fn(*mut std::ffi::c_void, f32);

impl DeepFilterFFI {
    /// 从目录加载 deepfilter_runtime_bridge.dll
    pub fn load(resource_dir: &Path) -> Result<Self, String> {
        let dll_path = resource_dir.join("deepfilter_runtime_bridge.dll");
        if !dll_path.exists() {
            return Err(format!("DeepFilterNet DLL not found at {:?}", dll_path));
        }

        // SAFETY: DLL 由本进程独占加载，函数地址在整个生命周期内有效。
        let library = unsafe { Library::new(&dll_path) }
            .map_err(|e| format!("Failed to load DLL {}: {}", dll_path.display(), e))?;

        // 取出符号并转成裸函数指针（复制出来，不借用 Library 的生命周期）
        let create_fn = unsafe {
            *library
                .get::<FnCreate>(b"dfgui_create")
                .map_err(|e| format!("dfgui_create not found: {e}"))?
        };
        let process_fn = unsafe {
            *library
                .get::<FnProcessFrame>(b"dfgui_process_frame")
                .map_err(|e| format!("dfgui_process_frame not found: {e}"))?
        };
        let free_fn = unsafe {
            *library
                .get::<FnFree>(b"dfgui_free")
                .map_err(|e| format!("dfgui_free not found: {e}"))?
        };
        let atten_fn = unsafe {
            *library
                .get::<FnSetAttenLim>(b"dfgui_set_atten_lim")
                .map_err(|e| format!("dfgui_set_atten_lim not found: {e}"))?
        };

        let frame_len_fn = unsafe {
            *library
                .get::<FnGetFrameLength>(b"dfgui_get_frame_length")
                .map_err(|e| format!("dfgui_get_frame_length not found: {e}"))?
        };
        let sr_fn = unsafe {
            *library
                .get::<FnGetSampleRate>(b"dfgui_get_sample_rate")
                .map_err(|e| format!("dfgui_get_sample_rate not found: {e}"))?
        };
        let ch_fn = unsafe {
            *library
                .get::<FnGetChannelCount>(b"dfgui_get_channel_count")
                .map_err(|e| format!("dfgui_get_channel_count not found: {e}"))?
        };

        // dfgui_create(channels, atten_lim_db, post_filter_beta, reduce_mask)
        let state = unsafe { create_fn(1, 100.0, 0.02, 1) };
        if state.is_null() {
            return Err("dfgui_create returned null".into());
        }

        let frame_len = unsafe { frame_len_fn(state) };
        let sample_rate = unsafe { sr_fn(state) };
        let channels = unsafe { ch_fn(state) };
        log::info!(
            "DeepFilterNet DLL loaded: frame_size={}, sr={}, ch={}",
            frame_len,
            sample_rate,
            channels
        );

        if frame_len == 0 {
            unsafe { free_fn(state) };
            return Err("dfgui_get_frame_length returned 0".into());
        }

        Ok(Self {
            inner: Mutex::new(Inner {
                _library: library,
                create_fn,
                process_fn,
                free_fn,
                atten_fn,
                state,
            }),
            frame_len,
            sample_rate,
            channels,
        })
    }

    /// 更新降噪强度 (0.0-1.0)
    ///
    /// 映射到 DLL 的 atten_lim_db：
    ///   0.0 → 0 dB   （不限制衰减 ≈ 不降噪）
    ///   0.5 → 50 dB  （中等）
    ///   1.0 → 100 dB （最大）
    pub fn update_strength(&self, strength: f32) {
        let atten_lim_db = strength.clamp(0.0, 1.0) * 100.0;
        let guard = match self.inner.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        unsafe {
            (guard.atten_fn)(guard.state, atten_lim_db);
        }
    }

    /// 设置绝对衰减上限 (dB)
    pub fn set_attenuation_limit(&self, db: f32) {
        let guard = match self.inner.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        unsafe {
            (guard.atten_fn)(guard.state, db);
        }
    }

    /// 处理一帧音频
    ///
    /// DLL 期望 normalized f32 [-1.0, 1.0]，480 samples @ 48kHz mono。
    pub fn process_frame(&self, input: &[f32], output: &mut [f32]) {
        let guard = match self.inner.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        unsafe {
            (guard.process_fn)(guard.state, input.as_ptr(), output.as_mut_ptr());
        }
    }

    /// 获取帧长度
    pub fn frame_length(&self) -> usize {
        self.frame_len
    }

    /// 获取采样率
    pub fn sample_rate(&self) -> usize {
        self.sample_rate
    }

    /// 获取声道数
    pub fn channel_count(&self) -> usize {
        self.channels
    }
}

impl DenoiseModel for DeepFilterFFI {
    fn name(&self) -> &str {
        "DeepFilterNet3"
    }

    fn process_frame(&mut self, output: &mut [f32], input: &[f32]) {
        // DLL 内部会按自己的 frame_len 处理，输入输出均为 normalized f32
        DeepFilterFFI::process_frame(self, input, output);
    }

    fn update_strength(&mut self, strength: f32) {
        DeepFilterFFI::update_strength(self, strength);
    }

    fn has_internal_strength_control(&self) -> bool {
        true // DeepFilterNet 内部控制强度 via atten_lim_db
    }
}

impl Drop for DeepFilterFFI {
    fn drop(&mut self) {
        if let Ok(guard) = self.inner.lock() {
            if !guard.state.is_null() {
                unsafe {
                    (guard.free_fn)(guard.state);
                }
            }
        }
        // _library 随 Inner 一起 drop（确保先释放 state 再卸载 DLL）
    }
}

/// WASAPI 公共工具：COM 初始化、设备查找、格式探测、字符串转换。
///
/// 采集 (wasapi_capture) 与渲染 (wasapi_render) 共享这些底层细节，
/// 避免两处重复实现导致行为不一致。

use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

/// MMDeviceEnumerator 的 CLSID。
/// `windows` 0.58 没有导出该常量，这里手工定义（值为官方固定值）。
#[allow(non_upper_case_globals)]
pub const CLSID_MMDeviceEnumerator: GUID =
    GUID::from_u128(0xBCDE0395_E52F_467C_8E3D_C4579291692E);

/// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
#[allow(non_upper_case_globals)]
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00AA00389B71);
/// KSDATAFORMAT_SUBTYPE_PCM
#[allow(non_upper_case_globals)]
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00AA00389B71);

/// 初始化当前线程为 COM 多线程单元 (MTA)。
///
/// WASAPI 的音频引擎要求调用方线程是 MTA。重复调用是安全的；
/// 如果线程已经被初始化为 STA，`RPC_E_CHANGED_MODE` 会被忽略
/// （调用方通常已在自己线程上做过 STA 初始化）。
pub fn init_com() {
    unsafe {
        // RPC_E_CHANGED_MODE 表示该线程已用不同模式初始化，忽略即可。
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// 把 WASAPI 返回的 `PWSTR` 拷贝成 Rust `String`，并释放 COM 分配的内存。
///
/// # Safety
/// `pwstr` 必须来自 WASAPI（`CoTaskMemAlloc` 家族）且尚未释放。
pub unsafe fn pwstr_to_string(pwstr: PWSTR) -> String {
    if pwstr.is_null() {
        return String::new();
    }
    let owned = pwstr.to_string().unwrap_or_default();
    CoTaskMemFree(Some(pwstr.as_ptr() as *const core::ffi::c_void));
    owned
}

/// 取得设备的稳定 ID（形如 `{0.0.0.00000000}.{...}`）。
pub fn device_id(device: &IMMDevice) -> Result<String, String> {
    unsafe {
        let pwstr = device.GetId().map_err(|e| format!("IMMDevice::GetId: {e}"))?;
        Ok(pwstr_to_string(pwstr))
    }
}

/// 取得设备的友好名称（"麦克风 (Realtek Audio)" 之类）。
pub fn device_friendly_name(device: &IMMDevice) -> Option<String> {
    unsafe {
        let props = device.OpenPropertyStore(STGM_READ).ok()?;
        let value = props
            .GetValue(&windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName)
            .ok()?;
        // PROPVARIANT 的显示名：字符串本身不是 COM 分配的 PWSTR，
        // 直接借用其内部缓冲，不要调用 pwstr_to_string（那会重复释放）。
        let name = value.to_string();
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }
}

/// 按 ID 或友好名称查找设备；找不到时回退到该方向的默认设备。
///
/// `device_id` 为空时直接返回默认设备。
pub fn find_device(
    enumerator: &IMMDeviceEnumerator,
    device_id: &str,
    flow: EDataFlow,
) -> Result<IMMDevice, String> {
    // 与设备列表一致：优先多媒体控制台默认（扬声器），再回退通讯默认
    let default_endpoint = || unsafe {
        enumerator
            .GetDefaultAudioEndpoint(flow, eConsole)
            .or_else(|_| enumerator.GetDefaultAudioEndpoint(flow, eMultimedia))
            .or_else(|_| enumerator.GetDefaultAudioEndpoint(flow, eCommunications))
            .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))
    };

    if device_id.is_empty() {
        return default_endpoint();
    }

    // 1) 直接按 WASAPI 设备 ID 查找（最精确）
    let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if let Ok(dev) = enumerator.GetDevice(windows::core::PCWSTR::from_raw(wide.as_ptr())) {
            return Ok(dev);
        }
    }

    // 2) 按友好名称匹配
    let collection = unsafe {
        enumerator
            .EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)
            .map_err(|e| format!("EnumAudioEndpoints: {e}"))?
    };
    let count = unsafe { collection.GetCount().map_err(|e| format!("GetCount: {e}"))? };
    for i in 0..count {
        let dev = match unsafe { collection.Item(i) } {
            Ok(d) => d,
            Err(_) => continue,
        };
        if let Some(name) = device_friendly_name(&dev) {
            if name == device_id {
                return Ok(dev);
            }
        }
    }

    // 3) 指定了设备却找不到：绝不偷偷回退到默认（否则监听选了扬声器却灌进 CABLE，听起来「没声」）
    Err(format!(
        "找不到音频设备 '{device_id}'。请重新选择设备后重试"
    ))
}

/// 设备混音格式的关键信息。
#[derive(Debug, Clone, Copy)]
pub struct MixFormatInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    /// 采样格式是否为 f32（否则是 i16 PCM）
    pub is_float: bool,
    /// 采样是否为交错（interleaved）多声道
    pub is_extensible: bool,
}

/// 读取 `WAVEFORMATEX`（或其 extensible 变体）并提取关键信息。
///
/// WASAPI 返回的 mix format 指针由 COM 分配，调用方负责 `CoTaskMemFree`。
///
/// # Safety
/// `ptr` 必须指向有效的 `WAVEFORMATEX`。
pub unsafe fn parse_mix_format(ptr: *const WAVEFORMATEX) -> MixFormatInfo {
    // WAVEFORMATEX and WAVEFORMATEXTENSIBLE are both #[repr(C, packed(1))].
    // Reading fields via references triggers E0793 (unaligned packed field).
    // Instead, read individual fields as raw bytes.
    //
    // ⚠️ 关键：`ptr.add(offset)` 对 `*const WAVEFORMATEX` 会按
    //    `offset * size_of::<WAVEFORMATEX>()` 字节偏移，而不是 `offset` 字节！
    //    所以必须先转成 `*const u8` 再做偏移。

    let base = ptr as *const u8;

    let read_u8 = |offset: usize| -> u8 { core::ptr::read_unaligned(base.add(offset)) };

    let read_u16_le = |offset: usize| -> u16 {
        u16::from_le_bytes([read_u8(offset), read_u8(offset + 1)])
    };

    let read_u32_le = |offset: usize| -> u32 {
        u32::from_le_bytes([
            read_u8(offset),
            read_u8(offset + 1),
            read_u8(offset + 2),
            read_u8(offset + 3),
        ])
    };

    // WAVEFORMATEX packed layout:
    //   0: wFormatTag (u16), 2: nChannels (u16), 4: nSamplesPerSec (u32),
    //   8: nAvgBytesPerSec (u32), 12: nBlockAlign (u16), 14: wBitsPerSample (u16),
    //   16: cbSize (u16)
    let w_format_tag = read_u16_le(0);
    let n_channels = read_u16_le(2);
    let n_samples_per_sec = read_u32_le(4);
    let w_bits_per_sample = read_u16_le(14);
    let cb_size = read_u16_le(16);

    let is_extensible = w_format_tag == 0xFFFE;

    // Read SubFormat GUID at offset 24 (WAVEFORMATEXTENSIBLE):
    //   24: data1 (u32), 28: data2 (u16), 30: data3 (u16), 32: data4 ([u8; 8])
    let read_subformat = || -> windows::core::GUID {
        let mut data4 = [0u8; 8];
        for i in 0..8 {
            data4[i] = read_u8(32 + i);
        }
        windows::core::GUID::from_values(read_u32_le(24), read_u16_le(28), read_u16_le(30), data4)
    };

    let mut is_float = match w_format_tag {
        3 => true,   // IEEE_FLOAT
        1 => false,  // PCM
        0xFFFE => {
            if cb_size >= 22 {
                let subformat = read_subformat();
                subformat == SUBTYPE_IEEE_FLOAT
            } else {
                // 缺少 SubFormat 时按位深猜测
                w_bits_per_sample == 32
            }
        }
        _ => w_bits_per_sample == 32,
    };

    if is_extensible && cb_size >= 22 {
        let subformat = read_subformat();
        if subformat == SUBTYPE_PCM {
            is_float = false;
        } else if subformat == SUBTYPE_IEEE_FLOAT {
            is_float = true;
        }
    }

    MixFormatInfo {
        sample_rate: n_samples_per_sec,
        channels: n_channels.max(1),
        bits_per_sample: w_bits_per_sample,
        is_float,
        is_extensible,
    }
}

/// 创建一个 MMDeviceEnumerator。
pub fn create_enumerator() -> Result<IMMDeviceEnumerator, String> {
    unsafe {
        CoCreateInstance(&CLSID_MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("CoCreateInstance(MMDeviceEnumerator): {e}"))
    }
}

/// 把 WAVEFORMATEX 指针释放掉（WASAPI 分配的内存）。
///
/// # Safety
/// `ptr` 必须来自 WASAPI 的 `GetMixFormat`。
pub unsafe fn free_mix_format(ptr: *mut WAVEFORMATEX) {
    if !ptr.is_null() {
        CoTaskMemFree(Some(ptr as *const core::ffi::c_void));
    }
}

// ──────────────────────────────────────────────────────────────────
// 共享流初始化
// ──────────────────────────────────────────────────────────────────
///
/// 【为什么不能直接调 InitializeSharedAudioStream】
///
/// `IAudioClient3::InitializeSharedAudioStream(streamflags, periodinframes, ...)`
/// 的第二个参数是 **periodinframes（帧数）**，不是 100ns 时长。
/// 而且不同驱动对 streamflags / period 的接受度差别很大：
///
/// 实测（本机 8 个设备，capture + render）：
///   · AUDCLNT_STREAMFLAGS_NOPERSIST → 0x88890021 (AUDCLNT_E_INVALID_STREAM_FLAG)
///     本机所有设备（Realtek / AB13X USB / VB-Audio Virtual Cable）都拒绝该标志。
///   · periodinframes 传 10_000_000 → 0x88890020 (AUDCLNT_E_INVALID_DEVICE_PERIOD)
///     端点只接受其默认周期（48kHz 下为 480 帧 = 10ms）。
///
/// 所以这里做**兼容性回退**：按优先级尝试若干组合，取第一个成功的。

/// 候选的 stream flags 组合（按优先级从高到低）
///
/// 1. `EVENTCALLBACK`：事件驱动 + 允许共享模式（驱动会自行决定是否共享）
/// 2. `EVENTCALLBACK | AUTOCONVERTPCM`：驱动不支持时让 Windows 做格式转换
/// 3. `0`：pull 模式（无事件回调）
///
/// ⚠️ 不使用 `NOPERSIST`——本机全部设备都拒绝它（0x88890021）。
const FLAG_CANDIDATES: &[(u32, &str)] = &[
    (AUDCLNT_STREAMFLAGS_EVENTCALLBACK, "EVENTCALLBACK"),
    (
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        "EVENTCALLBACK|AUTOCONVERTPCM",
    ),
    (0, "pull mode (flags=0)"),
];

/// 候选的 periodinframes（帧数）
///
/// - 480 = 48kHz 下 10ms，本机所有设备的默认周期
/// - 240 = 5ms，少数设备（VB-Audio）支持
/// - 128 = 2.5ms，Windows 允许的最小值
const PERIOD_CANDIDATES: &[u32] = &[480, 240, 128];

/// 流初始化结果
pub struct StreamInit {
    /// 实际使用的 stream flags
    pub flags: u32,
    /// 实际使用的 periodinframes
    pub period_in_frames: u32,
    /// 端点实际分配的缓冲区大小（帧）
    pub buffer_frames: u32,
}

/// 初始化共享音频流，带兼容性回退。
///
/// 会依次尝试 `FLAG_CANDIDATES × PERIOD_CANDIDATES` 的组合，
/// 第一个成功的即返回。全部失败时返回最后一个错误（附已尝试组合列表）。
///
/// # Safety
/// `client` 必须来自有效的 `IAudioClient3`；`mix_ptr` 必须来自该 client 的 `GetMixFormat`。
pub unsafe fn init_shared_stream(
    client: &IAudioClient3,
    mix_ptr: *mut WAVEFORMATEX,
    prefer_event_callback: bool,
) -> Result<StreamInit, String> {
    let mut last_err = String::new();
    let mut tried: Vec<String> = Vec::new();

    // 事件回调模式优先（低延迟）；pull 模式作为最后兜底
    let flag_list: Vec<(u32, &str)> = if prefer_event_callback {
        FLAG_CANDIDATES.to_vec()
    } else {
        let mut v = FLAG_CANDIDATES.to_vec();
        v.reverse();
        v
    };

    for (flags, flag_name) in flag_list {
        for &period in PERIOD_CANDIDATES {
            match client.InitializeSharedAudioStream(flags, period, mix_ptr as *const _, None) {
                Ok(()) => {
                    let buffer_frames = client.GetBufferSize().unwrap_or(0);
                    log::info!(
                        "WASAPI: stream initialized flags={flag_name} period={period} buffer={buffer_frames}"
                    );
                    return Ok(StreamInit {
                        flags,
                        period_in_frames: period,
                        buffer_frames,
                    });
                }
                Err(e) => {
                    let code = e.code().0 as u32;
                    last_err = format!("flags={flag_name} period={period} → 0x{code:08X}");
                    tried.push(last_err.clone());
                }
            }
        }
    }

    Err(format!(
        "所有 stream 初始化组合均失败。最后一次: {last_err}。已尝试: {}",
        tried.join("; ")
    ))
}

// ──────────────────────────────────────────────────────────────────
// 回归测试：确认所有本机端点都能用 init_shared_stream 初始化
// ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    fn com_init() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
    }

    /// 遍历本机所有 capture / render 端点，验证回退初始化能成功。
    ///
    /// 回归背景：曾用 `EVENTCALLBACK | NOPERSIST` + `periodinframes=10_000_000`
    /// 导致所有设备初始化失败（0x88890021 / 0x88890020）。
    ///
    /// 注意：`0x8889000A` (AUDCLNT_E_DEVICE_IN_USE) 表示设备被别的程序占用，
    /// 属于环境问题而非代码问题，这类端点跳过即可。
    #[test]
    fn all_endpoints_can_initialize_shared_stream() {
        com_init();
        let mut checked = 0usize;
        let mut failures: Vec<String> = Vec::new();
        let mut busy: Vec<String> = Vec::new();

        unsafe {
            let enumerator = create_enumerator().unwrap();
            for (flow_name, flow) in [("Capture", eCapture), ("Render", eRender)] {
                let coll = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).unwrap();
                for i in 0..coll.GetCount().unwrap() {
                    let dev = coll.Item(i).unwrap();
                    let id = device_id(&dev).unwrap();
                    let name = device_friendly_name(&dev).unwrap_or_default();

                    let client: IAudioClient3 =
                        dev.Activate::<IAudioClient3>(CLSCTX_ALL, None).unwrap();
                    let mix_ptr = client.GetMixFormat().unwrap();
                    let res = init_shared_stream(&client, mix_ptr, true);
                    free_mix_format(mix_ptr);

                    match res {
                        Ok(init) => {
                            checked += 1;
                            println!(
                                "  OK {flow_name} [{name}] flags=0x{:X} period={} buffer={}",
                                init.flags, init.period_in_frames, init.buffer_frames
                            );
                            let _ = client.Stop();
                        }
                        Err(e) => {
                            if e.contains("0x8889000A") {
                                // 设备被占用（环境因素），跳过
                                busy.push(format!("{flow_name} [{name}]"));
                                println!("  BUSY {flow_name} [{name}] 设备被占用，跳过");
                            } else {
                                failures.push(format!("{flow_name} [{name}]: {e}"));
                            }
                        }
                    }
                }
            }
        }

        assert!(checked > 0, "没有找到任何音频端点");
        assert!(
            failures.is_empty(),
            "以下端点无法初始化共享流:\n{}",
            failures.join("\n")
        );
        if !busy.is_empty() {
            println!("以下端点被其他程序占用，已跳过: {}", busy.join(", "));
        }
    }

    /// 回归测试：NOPERSIST 标志在本机设备上会被拒绝。
    /// 这条测试记录了「为什么不能加 NOPERSIST」，防止有人改回去。
    #[test]
    fn nopersist_flag_is_rejected_by_drivers() {
        com_init();
        unsafe {
            let enumerator = create_enumerator().unwrap();
            let coll = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE).unwrap();
            if coll.GetCount().unwrap() == 0 {
                return;
            }
            let dev = coll.Item(0).unwrap();
            let client: IAudioClient3 = dev.Activate::<IAudioClient3>(CLSCTX_ALL, None).unwrap();
            let mix_ptr = client.GetMixFormat().unwrap();

            // 旧写法：NOPERSIST + 错误的 period
            let bad = client.InitializeSharedAudioStream(
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST,
                10_000_000,
                mix_ptr as *const _,
                None,
            );
            free_mix_format(mix_ptr);
            assert!(
                bad.is_err(),
                "NOPERSIST + period=10_000_000 本应失败；若现在成功了说明驱动行为变了，需复核"
            );
        }
    }
}


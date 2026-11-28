//! 音频设备枚举：使用 WASAPI 枚举输入/输出设备
//!
//! 选项列表过滤逻辑对齐 MeowMic（NanCheng-L/MeowMic）：
//! - 输入：隐藏「CABLE Output」（VB-Cable 回采端），避免当麦克风误选导致无声
//! - 输出：不过滤，保留「CABLE Input」供推流/虚拟线缆使用
//! - 若系统默认输入是被过滤的虚拟线缆，则把「默认」标到第一个真实输入设备

use windows::Win32::Media::Audio::*;

use crate::wasapi_util;

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub is_input: bool,
}

/// 是否为 VB-Audio Virtual Cable 端点（MeowMic `is_virtual_cable`）
pub fn is_virtual_cable(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("cable input")
        || lower.contains("cable output")
        || lower.contains("vb-audio")
}

/// 输入设备下拉是否隐藏（MeowMic `list_input_devices`：过滤 CABLE Output）
fn should_hide_from_capture_list(name: &str) -> bool {
    name.to_lowercase().contains("cable output")
}

/// 枚举所有音频端点设备（未做展示过滤）
///
/// 默认设备按 `eConsole`（多媒体/扬声器）判定，与 Windows 音量面板一致；
/// 单台设备读名/取 ID 失败时跳过，不拖垮整表。
pub fn enumerate_devices(is_input: bool) -> Result<Vec<AudioDevice>, String> {
    unsafe {
        wasapi_util::init_com();

        let enumerator = wasapi_util::create_enumerator()?;

        let data_flow = if is_input { eCapture } else { eRender };
        let collection = enumerator
            .EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE)
            .map_err(|e| format!("EnumAudioEndpoints: {e}"))?;

        let count = collection
            .GetCount()
            .map_err(|e| format!("GetCount: {e}"))?;

        let mut devices = Vec::new();
        // eConsole = 多媒体默认（音量面板「扬声器」）；通讯默认常是耳机/别的端点
        let default_device = enumerator
            .GetDefaultAudioEndpoint(data_flow, eConsole)
            .ok()
            .or_else(|| {
                enumerator
                    .GetDefaultAudioEndpoint(data_flow, eMultimedia)
                    .ok()
            });

        for i in 0..count {
            let Ok(dev) = collection.Item(i) else {
                continue;
            };
            let Ok(device_id) = wasapi_util::device_id(&dev) else {
                continue;
            };
            let name = wasapi_util::device_friendly_name(&dev).unwrap_or_else(|| device_id.clone());

            let is_default = default_device
                .as_ref()
                .and_then(|d| wasapi_util::device_id(d).ok())
                .map(|id| id == device_id)
                .unwrap_or(false);

            devices.push(AudioDevice {
                id: device_id,
                name,
                is_default,
                is_input,
            });
        }

        Ok(devices)
    }
}

/// 获取默认输入设备（跳过被隐藏的虚拟线缆）
pub fn get_default_input_device() -> Option<AudioDevice> {
    let devices = list_capture_devices();
    devices
        .iter()
        .find(|d| d.is_default)
        .cloned()
        .or_else(|| devices.into_iter().next())
}

/// 获取默认输出设备
pub fn get_default_output_device() -> Option<AudioDevice> {
    let devices = list_render_devices();
    devices
        .iter()
        .find(|d| d.is_default)
        .cloned()
        .or_else(|| devices.into_iter().next())
}

/// 列输入设备（失败时返回空 Vec），默认设备排最前
///
/// 过滤：隐藏名称含 `CABLE Output` 的 VB-Cable 回采端（同 MeowMic）
pub fn list_capture_devices() -> Vec<AudioDevice> {
    let mut v = enumerate_devices(true).unwrap_or_default();
    v.retain(|d| !should_hide_from_capture_list(&d.name));

    // 系统默认若是被过滤的虚拟线缆，列表里没有 is_default → 标第一个真实设备
    if !v.is_empty() && !v.iter().any(|d| d.is_default) {
        v[0].is_default = true;
    }

    v.sort_by(|a, b| b.is_default.cmp(&a.is_default));
    v
}

/// 列输出设备（失败时返回空 Vec），默认设备排最前
///
/// 不过滤：保留 CABLE Input 等虚拟线缆，供推流使用（同 MeowMic）
pub fn list_render_devices() -> Vec<AudioDevice> {
    let mut v = enumerate_devices(false).unwrap_or_default();
    v.sort_by(|a, b| b.is_default.cmp(&a.is_default).then_with(|| a.name.cmp(&b.name)));
    v
}

/// 系统中是否检测到 VB-Audio Virtual Cable 虚拟声卡端点
///
/// 依据输出/输入路径中出现的 `cable input` / `cable output` / `vb-audio` 判定，
/// 与 MeowMic `is_virtual_cable` 同名端点判断一致。
pub fn vb_cable_available() -> bool {
    let render_ok = enumerate_devices(false)
        .map(|v| v.iter().any(|d| is_virtual_cable(&d.name)))
        .unwrap_or(false);
    if render_ok {
        return true;
    }
    enumerate_devices(true)
        .map(|v| v.iter().any(|d| is_virtual_cable(&d.name)))
        .unwrap_or(false)
}

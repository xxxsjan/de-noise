//! de-noise：独立麦克风降噪工具。
//!
//! 从弹幕机（danmu-ji）中抽离出的降噪功能：
//!   WASAPI 采集 → 插件链（音平表 / AGC / 增益 / 降噪 / 频谱）→ WASAPI 渲染
//! 降噪模型：RNNoise（内置）与 DeepFilterNet3（可选 DLL）。

mod audio_utils;
mod debug;
mod denoise;
mod device;
mod engine;
mod mmcss;
mod pipeline;
mod wasapi_capture;
mod wasapi_render;
mod wasapi_util;

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, WindowEvent,
};

/// 从托盘恢复主窗口（显示 → 取消最小化 → 聚焦）
fn show_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

// ──────────────────────────────────────────────────────────────
// 降噪音频引擎 commands
// ──────────────────────────────────────────────────────────────

#[tauri::command]
fn dn_get_devices() -> Result<(Vec<engine::AudioDevice>, Vec<engine::AudioDevice>), String> {
    Ok((engine::list_capture_devices(), engine::list_render_devices()))
}

/// 是否已安装 VB-Audio Virtual Cable 虚拟声卡（前端据此提示安装）
#[tauri::command]
fn dn_vb_cable_available() -> bool {
    device::vb_cable_available()
}

#[tauri::command]
fn dn_get_models() -> Vec<String> {
    denoise::list_models().into_iter().map(|s| s.to_string()).collect()
}

/// DeepFilterNet3 是否可用（DLL 存在）。前端据此隐藏不可用的模型选项。
#[tauri::command]
fn dn_deepfilter_available() -> bool {
    denoise::deepfilter_available(None)
}

/// 当前实际生效的降噪模型（含是否回退）
#[tauri::command]
fn dn_denoise_status() -> denoise::DenoiseStatus {
    denoise::active_status()
}

#[tauri::command]
fn dn_get_state() -> engine::DenoiseStats {
    engine::get_stats()
}

// ── 流水线插件链 API ─────────────────────────────────────────

/// 列出所有可用插件（前端据此渲染插件库）
#[tauri::command]
fn pl_get_plugins() -> Vec<pipeline::PluginDescriptor> {
    pipeline::all_plugins()
}

/// 取当前管线配置
#[tauri::command]
fn pl_get_config() -> pipeline::PipelineConfig {
    engine::get_config()
}

/// 应用管线配置（插件链增删/排序/参数）
#[tauri::command]
fn pl_apply_config(config: pipeline::PipelineConfig) -> Result<bool, String> {
    let was_running = engine::is_running();
    engine::set_config(config)?;
    Ok(was_running)
}

/// 启动管线
#[tauri::command]
fn pl_start(config: pipeline::PipelineConfig) -> Result<(), String> {
    engine::start(config)
}

/// 停止管线
#[tauri::command]
fn pl_stop() {
    engine::stop();
}

#[tauri::command]
fn pl_is_running() -> bool {
    engine::is_running()
}

/// 取输入/输出电平（所有音平表实例里的最大值）
#[tauri::command]
fn pl_get_levels() -> (f32, f32) {
    engine::get_levels()
}

/// 取各音平表实例的电平：{ "<插件实例 id>": dB }
#[tauri::command]
fn pl_get_meter_levels() -> std::collections::HashMap<String, f32> {
    engine::get_meter_levels()
}

/// 取最新 FFT 频谱（48 个 bin）
#[tauri::command]
fn dn_get_spectrum() -> Vec<f32> {
    engine::get_spectrum()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    tauri::Builder::default()
        .setup(|app| {
            // 注入资源目录（DeepFilterNet3 DLL / PureVox 权重查找用）
            // 单文件构建（embed-models）优先用 exe 内嵌并释放出来的资源
            #[cfg(feature = "embed-models")]
            let resource_dir = denoise::prepare_embedded_resources()
                .or_else(|| app.path().resource_dir().ok());
            #[cfg(not(feature = "embed-models"))]
            let resource_dir = app.path().resource_dir().ok();
            if let Some(dir) = resource_dir {
                denoise::set_resource_dir(dir);
            }
            // 注入降噪模型回退事件发射器（保持 denoise 模块不依赖 tauri）
            {
                let handle = app.handle().clone();
                denoise::set_fallback_emitter(move |st| {
                    use tauri::Emitter;
                    let _ = handle.emit("denoise-fallback", st.clone());
                });
            }

            // 关闭窗口 = 隐藏到托盘，音频处理继续运行；真正退出走托盘菜单
            if let Some(main) = app.get_webview_window("main") {
                let win = main.clone();
                main.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = win.hide();
                    }
                });
            }

            // 托盘菜单：显示界面 / 启停降噪 / 退出
            let show_item = MenuItem::with_id(app, "show", "显示主界面", true, None::<&str>)?;
            let start_item = MenuItem::with_id(app, "start", "开始降噪", true, None::<&str>)?;
            let stop_item = MenuItem::with_id(app, "stop", "停止降噪", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[&show_item, &start_item, &stop_item, &quit_item],
            )?;

            let mut tray = TrayIconBuilder::new()
                .tooltip("de-noise 降噪")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main_window(app),
                    // 启停交给前端统一处理（同步配置持久化与界面状态）
                    "start" => {
                        let _ = app.emit("tray-set-processing", true);
                    }
                    "stop" => {
                        let _ = app.emit("tray-set-processing", false);
                    }
                    "quit" => {
                        engine::stop();
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            dn_get_devices,
            dn_vb_cable_available,
            dn_get_models,
            dn_deepfilter_available,
            dn_denoise_status,
            dn_get_state,
            dn_get_spectrum,
            pl_get_plugins,
            pl_get_config,
            pl_apply_config,
            pl_start,
            pl_stop,
            pl_is_running,
            pl_get_levels,
            pl_get_meter_levels,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app_handle, event| {
            // 退出前停掉音频线程，避免采集/渲染线程被强杀导致设备残留占用
            if let tauri::RunEvent::ExitRequested { .. } = event {
                engine::stop();
            }
        });
}

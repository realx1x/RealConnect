use crate::{change_store, cleanup, model::*, settings_of, timestamp};
use rfd::FileDialog;
use std::{
    fs,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, Url, WindowEvent,
};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_updater::UpdaterExt;

fn restore(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.as_ref().show();
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

#[tauri::command]
pub fn hide_to_tray(app: AppHandle) -> Result<(), String> {
    crate::ai::hidden(&app);
    let window = app.get_webview_window("main").ok_or("找不到主窗口")?;
    window.hide().map_err(|e| e.to_string())?;
    let _ = window.as_ref().hide();
    Ok(())
}

pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    // Windows 隐藏顶层窗口时需同步 WebView2，页面才能暂停动画和采样。
    if let Some(window) = app.get_webview_window("main") {
        let view = window.as_ref().clone();
        let handle = app.clone();
        let minimized = AtomicBool::new(false);
        window.on_window_event(move |event| {
            if let WindowEvent::Resized(size) = event {
                let hidden = size.width == 0 || size.height == 0;
                if minimized.swap(hidden, Ordering::Relaxed) != hidden {
                    if hidden {
                        crate::ai::hidden(&handle);
                        let _ = view.hide();
                    } else {
                        let _ = view.show();
                    }
                }
            }
        });
    }
    let show = MenuItem::with_id(app, "show", "显示 RealConnect", true, None::<&str>)?;
    let hide = MenuItem::with_id(app, "hide", "隐藏到托盘", true, None::<&str>)?;
    let exit = MenuItem::with_id(app, "exit", "退出 RealConnect", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &hide, &exit])?;
    let mut builder = TrayIconBuilder::new()
        .tooltip("RealConnect")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => restore(app),
            "hide" => {
                let _ = hide_to_tray(app.clone());
            }
            "exit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                restore(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn endpoint(settings: &Settings) -> Result<Url, String> {
    use base64::Engine;
    let url = Url::parse(&settings.update_url).map_err(|_| "请填写完整的 HTTPS 更新地址")?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("更新地址须为不含账号密码的 HTTPS 地址".into());
    }
    let bad_key = "请填写 Tauri 生成的 .pub 公钥文件内容，请勿填写私钥";
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&settings.update_key)
        .map_err(|_| bad_key)?;
    let key = std::str::from_utf8(&decoded).map_err(|_| bad_key)?;
    minisign_verify::PublicKey::decode(key).map_err(|_| bad_key)?;
    Ok(url)
}

pub fn apply_preferences(
    app: &AppHandle,
    settings: &Settings,
    old: &Settings,
) -> Result<(), String> {
    if settings.auto_update || !settings.update_url.is_empty() || !settings.update_key.is_empty() {
        endpoint(settings)?;
    }
    if old.autostart != settings.autostart {
        let manager = app.autolaunch();
        if settings.autostart {
            manager.enable()
        } else {
            manager.disable()
        }
        .map_err(|e| format!("无法修改开机自启设置：{e}"))?;
    }
    Ok(())
}

async fn fetch_update(app: &AppHandle) -> Result<Option<tauri_plugin_updater::Update>, String> {
    let settings = settings_of(app);
    let handle = app.clone();
    let updater = app
        .updater_builder()
        .endpoints(vec![endpoint(&settings)?])
        .map_err(|e| e.to_string())?
        .pubkey(settings.update_key)
        .timeout(Duration::from_secs(90))
        .on_before_exit(move || {
            cleanup(&handle);
            handle.cleanup_before_exit();
        })
        .build()
        .map_err(|e| e.to_string())?;
    let update = updater
        .check()
        .await
        .map_err(|e| format!("检查更新失败：{e}"))?;
    if update
        .as_ref()
        .is_some_and(|u| u.download_url.scheme() != "https")
    {
        return Err("安装包须使用 HTTPS 地址".into());
    }
    Ok(update)
}

#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<Option<(String, String)>, String> {
    Ok(fetch_update(&app)
        .await?
        .map(|u| (u.version, u.body.unwrap_or_default())))
}

#[tauri::command]
pub async fn install_update(
    app: AppHandle,
    version: String,
    automatic: bool,
) -> Result<(), String> {
    let update = fetch_update(&app)
        .await?
        .filter(|u| u.version == version)
        .ok_or("版本已变化，请重新检查更新")?;
    let data = update
        .download(|_, _| {}, || {})
        .await
        .map_err(|e| format!("下载或验签失败：{e}"))?;
    if crate::ai::active(&app) {
        return Err("请先结束 AI 任务，再安装更新".into());
    }
    if automatic {
        let settings = settings_of(&app);
        let state = app.state::<crate::AppState>();
        let sessions = state.sessions.lock().unwrap();
        if !settings.auto_update
            || !settings.auto_install
            || !settings.startup_device.is_empty()
            || !sessions.pending.is_empty()
            || !sessions.running.is_empty()
            || !sessions.recordings.is_empty()
            || !sessions.apps.is_empty()
        {
            return Err("当前无法自动安装，请稍后在偏好设置中更新".into());
        }
    }
    update.install(data).map_err(|e| format!("安装失败：{e}"))
}

#[tauri::command(async)]
pub fn export_devices(app: AppHandle) -> Result<Option<String>, String> {
    let Some(path) = FileDialog::new()
        .set_title("导出设备档案")
        .add_filter("JSON", &["json"])
        .set_file_name("RealConnect-devices.json")
        .save_file()
    else {
        return Ok(None);
    };
    if path == crate::store::store_path(&app)? {
        return Err("不能覆盖正在使用的设置文件".into());
    }
    let mut devices = app
        .state::<crate::AppState>()
        .store
        .lock()
        .unwrap()
        .devices
        .clone();
    for item in &mut devices {
        item.identity.clear();
        item.routes.clear();
        item.ai_full_control = false;
    }
    let text = serde_json::to_vec_pretty(&devices).map_err(|e| e.to_string())?;
    fs::write(&path, text).map_err(|e| format!("导出失败：{e}"))?;
    Ok(Some(path.display().to_string()))
}

#[tauri::command(async)]
pub fn import_devices(app: AppHandle) -> Result<Option<(usize, usize)>, String> {
    let Some(path) = FileDialog::new()
        .set_title("导入设备档案")
        .add_filter("JSON", &["json"])
        .pick_file()
    else {
        return Ok(None);
    };
    let data = fs::read_to_string(path).map_err(|e| format!("读取档案失败：{e}"))?;
    let data = data.trim_start_matches('\u{feff}');
    let devices: Vec<Device> = serde_json::from_str(data)
        .or_else(|_| serde_json::from_str::<Store>(data).map(|s| s.devices))
        .map_err(|e| format!("档案格式错误：{e}"))?;
    if devices.is_empty() {
        return Err("文件中没有可导入的设备".into());
    }
    let total = devices.len();
    let mut count = 0;
    let batch = timestamp();
    change_store(&app, |store| {
        for (i, mut item) in devices.into_iter().enumerate() {
            item.serial = item.serial.trim().to_string();
            if item.serial.is_empty()
                || item.name.trim().is_empty()
                || item.wireless_port == 0
                || store.devices.iter().any(|d| d.serial == item.serial)
            {
                continue;
            }
            item.id = format!("import-{batch}-{i}");
            item.routes.clear();
            item.identity.clear();
            item.ai_full_control = false;
            store.devices.push(item);
            count += 1;
        }
        Ok(())
    })?;
    Ok(Some((count, total - count)))
}

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Manager};

mod adb;
mod ai;
mod desktop;
mod devices;
mod files;
mod model;
mod scrcpy;
#[cfg(windows)]
mod scrcpy_adb;
mod sessions;
mod store;
mod track;
mod unlock;

use model::*;

pub struct AppState {
    pub store: Mutex<Store>,
    tracker: Mutex<track::Tracker>,
    adb_version: adb::VersionCache,
    sessions: Mutex<sessions::Sessions>,
    ai: ai::ManagerState,
}

fn timestamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn device_of(app: &AppHandle, id: &str) -> Result<Device, String> {
    app.state::<AppState>()
        .store
        .lock()
        .unwrap()
        .devices
        .iter()
        .find(|d| d.id == id)
        .cloned()
        .ok_or_else(|| "设备档案不存在".to_string())
}

fn change_store(
    app: &AppHandle,
    edit: impl FnOnce(&mut Store) -> Result<(), String>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut guard = state.store.lock().unwrap();
    let mut next = guard.clone();
    edit(&mut next)?;
    store::save(app, &next)?;
    *guard = next;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RefreshResult {
    message: String,
    ips: Vec<InterfaceIp>,
    port: u16,
    address: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PairResult {
    message: String,
    host: String,
    guid: Option<String>,
}

#[derive(Serialize)]
struct RemoveDeviceResult {
    snapshot: Snapshot,
    warning: Option<String>,
}

fn settings_of(app: &AppHandle) -> Settings {
    app.state::<AppState>()
        .store
        .lock()
        .unwrap()
        .settings
        .clone()
}

fn snapshot(app: &AppHandle) -> Snapshot {
    let state = app.state::<AppState>();
    let store = state.store.lock().unwrap().clone();
    let (ver, err) = state.adb_version.get(&store.settings);
    let tools_ok = Path::new(&store.settings.adb_path).is_file()
        && Path::new(&store.settings.scrcpy_path).is_file();
    let conns = state.tracker.lock().unwrap().connections.clone();
    let sessions = state.sessions.lock().unwrap();
    Snapshot {
        settings: store.settings,
        devices: store.devices,
        connected: conns,
        scrcpy_running: sessions.running.keys().cloned().collect(),
        pending: sessions.pending.keys().cloned().collect(),
        recording: sessions.recordings.keys().cloned().collect(),
        app_windows: sessions.apps.keys().cloned().collect(),
        app_version: app.package_info().version.to_string(),
        adb_version: ver,
        tools_ok,
        adb_error: err,
    }
}

/// 设备列表由监听和前端主动对账更新，空列表也是有效状态。
#[tauri::command(async)]
fn get_snapshot(app: AppHandle) -> Snapshot {
    snapshot(&app)
}

#[tauri::command(async)]
fn save_settings(app: AppHandle, settings: Settings) -> Result<Snapshot, String> {
    let old = settings_of(&app);
    desktop::apply_preferences(&app, &settings, &old)?;
    if let Err(e) = change_store(&app, |store| {
        store.settings = settings.clone();
        Ok(())
    }) {
        let _ = desktop::apply_preferences(&app, &old, &settings);
        return Err(e);
    }
    if settings.adb_path != old.adb_path || settings.server_port != old.server_port {
        ai::interrupt(&app, None, "ADB 设置已更改");
        track::start(app.clone(), settings);
    }
    Ok(snapshot(&app))
}

#[tauri::command(async)]
fn upsert_device(app: AppHandle, mut device: Device) -> Result<Snapshot, String> {
    if device.serial.trim().is_empty() || device.wireless_port == 0 {
        return Err("请检查设备地址和无线端口".into());
    }
    ai::interrupt(&app, Some(&device.id), "设备档案正在修改");
    let busy = {
        let state = app.state::<AppState>();
        let sessions = state.sessions.lock().unwrap();
        sessions.active(&device.id)
    };
    change_store(&app, |store| {
        if store
            .devices
            .iter()
            .any(|d| d.serial == device.serial && d.id != device.id)
        {
            return Err("该连接地址已有设备档案".into());
        }
        // 档案表单不能授予 AI 操作权限，也不能替换已学习的身份和地址。
        device.identity.clear();
        device.routes.clear();
        device.ai_full_control = false;
        if let Some(slot) = store.devices.iter_mut().find(|d| d.id == device.id) {
            if busy && (slot.serial != device.serial || slot.wireless_port != device.wireless_port)
            {
                return Err("请先停止此设备的连接、镜像、录屏和应用窗口，再更改地址或端口".into());
            }
            if slot.serial == device.serial {
                device.identity = slot.identity.clone();
                device.ai_full_control = slot.ai_full_control;
                if device.auto_route {
                    device.routes = slot.routes.clone();
                }
            }
            *slot = device;
        } else {
            store.devices.push(device);
        }
        Ok(())
    })?;
    Ok(snapshot(&app))
}

#[tauri::command(async)]
fn remove_device(app: AppHandle, id: String) -> Result<RemoveDeviceResult, String> {
    let settings = settings_of(&app);
    let device = {
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        store.devices.iter().find(|d| d.id == id).cloned()
    };
    let mut warning = None;
    if let Some(device) = device {
        sessions::stop_device(&app, &id);
        if device.serial.contains(':') || device.serial.contains("_adb-tls-connect._tcp") {
            if let Err(e) = adb::disconnect(&settings, &device.serial) {
                warning = Some(format!("设备档案已删除，但无线 ADB 连接未能断开：{e}"));
            }
        }
    }
    change_store(&app, |store| {
        store.devices.retain(|d| d.id != id);
        if store.settings.startup_device == id {
            store.settings.startup_device.clear();
        }
        Ok(())
    })?;
    if unlock::forget(&id).is_err() {
        warning = Some(format!(
            "{}请在 Windows 凭据管理器中清除该设备的 RealConnect 解锁凭据。",
            warning.unwrap_or_default()
        ));
    }
    Ok(RemoveDeviceResult {
        snapshot: snapshot(&app),
        warning,
    })
}

// 将多台设备的阻塞式查询交给阻塞线程池，避免占满处理其他 IPC 的异步工作线程。
async fn device_query<T: Send + 'static>(
    query: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(query)
        .await
        .map_err(|e| format!("设备查询已停止：{e}"))?
}

#[tauri::command]
async fn refresh_connections(app: AppHandle) -> Result<Vec<Connected>, String> {
    device_query(move || track::refresh(&app)).await
}

#[tauri::command(async)]
fn connect_wireless(app: AppHandle, address: String) -> Result<String, String> {
    let settings = settings_of(&app);
    adb::connect(&settings, &address)
}

#[tauri::command(async)]
fn disconnect_wireless(app: AppHandle, id: String) -> Result<Vec<Connected>, String> {
    let address = device_of(&app, &id)?.serial;
    if !address.contains(':') && !address.contains("_adb-tls-connect._tcp") {
        return Err("仅支持断开无线设备".into());
    }
    sessions::stop_device(&app, &id);
    let settings = settings_of(&app);
    adb::disconnect(&settings, &address)?;
    track::refresh(&app)
}

/// 通过 USB 首次开启档案中的固定端口。
#[tauri::command(async)]
fn refresh_wireless(app: AppHandle, id: String) -> Result<RefreshResult, String> {
    ai::interrupt(&app, Some(&id), "无线连接正在更改");
    let device = device_of(&app, &id)?;
    let port = device.wireless_port;
    let serial = device.serial;
    if port == 0 || serial.contains(':') || serial.contains("_adb-tls-connect._tcp") {
        return Err("请通过 USB 设备设置有效的无线端口".into());
    }
    if app.state::<AppState>().sessions.lock().unwrap().active(&id) {
        return Err("请先停止此设备的镜像、录屏和应用窗口，再切换无线连接".into());
    }
    let settings = settings_of(&app);
    // 先取 IP，adbd 重启后可能短暂失联
    let ips = adb::detect_ips(&settings, &serial).unwrap_or_default();
    sessions::learn_routes(&app, &settings, &serial, &ips);
    let message = adb::tcpip(&settings, &serial, port)?;
    std::thread::sleep(Duration::from_millis(1600));
    let address = sessions::switch_from_usb(&app, &id, port)?;
    let _ = track::refresh(&app);
    Ok(RefreshResult {
        message,
        ips,
        port,
        address,
    })
}

#[tauri::command]
fn pairing_qr(name: String, code: String) -> Result<String, String> {
    let payload = format!("WIFI:T:ADB;S:{name};P:{code};;");
    let qr = qrcode::QrCode::new(payload).map_err(|e| format!("生成配对二维码失败：{e}"))?;
    Ok(qr
        .render::<qrcode::render::svg::Color>()
        .module_dimensions(6, 6)
        .build())
}

#[tauri::command(async)]
fn pair_device(
    app: AppHandle,
    address: String,
    code: String,
    debug_port: Option<u16>,
) -> Result<PairResult, String> {
    let settings = settings_of(&app);
    let (host, pair_port) = address.rsplit_once(':').unwrap_or(("", ""));
    let pair_port = pair_port.parse::<u16>().unwrap_or(0);
    if host.is_empty() || pair_port == 0 {
        return Err("请填写完整的配对地址（IP:配对端口）。".to_string());
    }
    if debug_port.is_some_and(|port| port == 0 || port == pair_port) {
        return Err("请核对「无线调试」主页的调试端口，不能使用配对端口。".to_string());
    }
    let message = adb::pair(&settings, &address, &code)?;
    let guid = message
        .split_once("[guid=")
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(guid, _)| guid.trim().to_string())
        .filter(|guid| !guid.is_empty());
    Ok(PairResult {
        message,
        host: host.to_string(),
        guid,
    })
}

// 配对只完成授权。独立执行这一步，方便跨网段时补填当前调试端口，不必再次配对。
#[tauri::command(async)]
fn configure_paired_wireless(
    app: AppHandle,
    host: String,
    guid: Option<String>,
    debug_port: Option<u16>,
    port: u16,
) -> Result<String, String> {
    if host.is_empty() || debug_port == Some(0) || port == 0 {
        return Err("当前调试地址无效。".to_string());
    }
    let settings = settings_of(&app);
    let target = format!("{host}:{port}");
    let serial = connect_paired_device(&settings, &host, &target, guid.as_deref(), debug_port)?;
    let verify = |address: &str| -> Result<(), String> {
        if let Some(id) = &guid {
            let start = Instant::now();
            let expired = || start.elapsed() >= Duration::from_secs(3);
            if !adb::has_pairing_guid(&settings, address, id, &expired) {
                return Err("无法确认连接属于刚才配对的手机，请核对调试地址。".into());
            }
        }
        Ok(())
    };
    if serial != target {
        // 已配对不代表固定端口已关闭，先尝试直接回连，避免无谓重启 adbd。
        let started = Instant::now();
        let expired = || started.elapsed() >= Duration::from_secs(2);
        adb::connect_for_launch(&settings, &target, &expired);
        if !adb::wait_device(&settings, &target, 800, &expired) {
            verify(&serial)?;
            adb::enable_wireless_port(&settings, ["-s", &serial], port, &target, &|| false)?;
        }
    }
    verify(&target)?;
    Ok(target)
}

fn connect_paired_device(
    settings: &Settings,
    host: &str,
    target: &str,
    guid: Option<&str>,
    debug_port: Option<u16>,
) -> Result<String, String> {
    let started = Instant::now();
    let expired = || started.elapsed() >= Duration::from_secs(8);
    let service = guid.map(|id| format!("{id}._adb-tls-connect._tcp"));
    let mut address = debug_port.map(|port| format!("{host}:{port}"));
    if let Some(addr) = &address {
        adb::connect_for_launch(settings, addr, &expired);
    }

    // 自动连接的设备可能以 mDNS 服务名出现。匹配时忽略末尾的点，发命令时保留原序列号。
    for attempt in 0..=6 {
        if expired() {
            break;
        }
        let devices = adb::devices_with_cancel(settings, Some(&expired))?;
        let mut online = devices.iter().filter(|d| d.state == "device");
        if online.clone().any(|d| d.serial == target) {
            return Ok(target.to_string());
        }
        if let Some(device) = online.clone().find(|d| {
            Some(d.serial.trim_end_matches('.')) == service.as_deref()
                || Some(d.serial.as_str()) == address.as_deref()
        }) {
            return Ok(device.serial.clone());
        }
        if attempt == 6 {
            break;
        }
        if address.is_none() {
            // Tailscale 上可能已有 IP 形式的连接，只有设备标识一致才能复用。
            if let Some(id) = guid.filter(|_| attempt == 0) {
                if let Some(device) = online.find(|d| {
                    d.serial.rsplit_once(':').is_some_and(|(ip, _)| ip == host)
                        && adb::has_pairing_guid(settings, &d.serial, id, &expired)
                }) {
                    return Ok(device.serial.clone());
                }
            }
            let Ok(services) = adb::mdns_services_with_cancel(settings, &expired) else {
                break;
            };
            let mut matches = services.iter().filter(|svc| {
                svc.service == "_adb-tls-connect._tcp"
                    && guid.map_or_else(
                        || {
                            svc.address
                                .rsplit_once(':')
                                .is_some_and(|(ip, _)| ip == host)
                        },
                        |id| svc.name == id,
                    )
            });
            if let Some(svc) = matches.next() {
                if guid.is_none() && matches.next().is_some() {
                    break;
                }
                // 只取服务端口，保留配对时使用的 IP。
                if let Some((_, port)) = svc.address.rsplit_once(':') {
                    let addr = format!("{host}:{port}");
                    adb::connect_for_launch(settings, &addr, &expired);
                    address = Some(addr);
                    continue;
                }
            }
        }
        if !adb::wait_delay(600, &expired) {
            break;
        }
    }
    // 端口可能已切换，但上次回连超时。只在确认目标在线后返回。
    let started = Instant::now();
    if adb::wait_wireless(settings, target, 2000, &|| {
        started.elapsed() >= Duration::from_secs(2)
    }) {
        return Ok(target.to_string());
    }
    Err(match address {
        Some(addr) => format!("无法连接当前调试地址 {addr}。"),
        None => "未发现当前调试端口，尚未设置固定端口。".to_string(),
    })
}

#[tauri::command(async)]
fn discover_mdns(app: AppHandle) -> Result<Vec<MdnsService>, String> {
    let settings = settings_of(&app);
    adb::mdns_services(&settings)
}

#[tauri::command]
async fn detect_ips(app: AppHandle, serial: String) -> Result<Vec<InterfaceIp>, String> {
    device_query(move || {
        let settings = settings_of(&app);
        let ips = adb::detect_ips(&settings, &serial);
        sessions::learn_routes(&app, &settings, &serial, ips.as_deref().unwrap_or_default());
        ips
    })
    .await
}

#[tauri::command(async)]
fn restart_adb(app: AppHandle) -> Result<String, String> {
    ai::interrupt(&app, None, "正在重启 ADB");
    let settings = settings_of(&app);
    let _ = adb::run(&settings, &["kill-server"]);
    std::thread::sleep(Duration::from_millis(700));
    let out = adb::run(&settings, &["start-server"])?;
    track::start(app.clone(), settings);
    std::thread::sleep(Duration::from_millis(400));
    let _ = track::refresh(&app);
    let msg = format!("{}{}", out.stdout, out.stderr);
    Ok(msg.trim().to_string())
}

#[tauri::command]
fn autodetect_tools(app: AppHandle) -> Settings {
    adb::autodetect(app.path().resource_dir().ok())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(windows)]
    scrcpy_adb::run_if_requested();

    tauri::Builder::default()
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let handle = app.handle().clone();
            let mut store = store::load(&handle)?;
            use tauri_plugin_autostart::ManagerExt;
            if let Ok(enabled) = app.autolaunch().is_enabled() {
                store.settings.autostart = enabled;
            }
            let detected = adb::autodetect(handle.path().resource_dir().ok());
            if store.settings.adb_path.trim().is_empty()
                || !Path::new(&store.settings.adb_path).is_file()
            {
                store.settings.adb_path = detected.adb_path;
            }
            if store.settings.scrcpy_path.trim().is_empty()
                || !Path::new(&store.settings.scrcpy_path).is_file()
            {
                store.settings.scrcpy_path = detected.scrcpy_path;
            }
            let _ = store::save(&handle, &store);

            let settings = store.settings.clone();
            app.manage(AppState {
                tracker: Mutex::default(),
                adb_version: adb::VersionCache::default(),
                store: Mutex::new(store),
                sessions: Mutex::new(sessions::Sessions::default()),
                ai: ai::ManagerState::default(),
            });

            desktop::setup_tray(&handle)?;
            track::start(handle.clone(), settings);
            sessions::watch(handle);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ai::provider::ai_list_profiles,
            ai::provider::ai_save_profile,
            ai::provider::ai_delete_profile,
            ai::provider::ai_forget_key,
            ai::provider::ai_probe,
            ai::ai_set_permission,
            ai::ai_start,
            ai::ai_status,
            ai::ai_control,
            ai::ai_decide,
            ai::ai_heartbeat,
            ai::ai_preview,
            get_snapshot,
            save_settings,
            upsert_device,
            remove_device,
            refresh_connections,
            connect_wireless,
            disconnect_wireless,
            refresh_wireless,
            pairing_qr,
            pair_device,
            configure_paired_wireless,
            discover_mdns,
            detect_ips,
            sessions::launch_scrcpy,
            sessions::repair_wireless,
            sessions::mirror_latency_ms,
            sessions::cancel_launch,
            sessions::stop_scrcpy,
            devices::device_info,
            devices::screenshot,
            devices::open_captures,
            devices::set_recording,
            devices::list_apps,
            devices::phone_app,
            unlock::unlock_status,
            unlock::save_unlock,
            unlock::clear_unlock,
            files::list_files,
            files::transfer,
            desktop::export_devices,
            desktop::import_devices,
            desktop::check_update,
            desktop::install_update,
            desktop::hide_to_tray,
            restart_adb,
            autodetect_tools
        ])
        .build(tauri::generate_context!())
        .expect("RealConnect 启动失败")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                cleanup(app);
            }
        });
}

fn cleanup(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        ai::interrupt(app, None, "应用正在退出");
        state.tracker.lock().unwrap().stop();
        sessions::shutdown(app);
    }
}

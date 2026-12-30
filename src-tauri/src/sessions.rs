mod titlebar;

use crate::{
    adb, change_store, device_of,
    model::*,
    scrcpy::{self, ScrcpyProc},
    settings_of, snapshot, AppState,
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Default)]
pub struct Sessions {
    pub running: HashMap<String, ScrcpyProc>,
    pub pending: HashMap<String, String>,
    pub recordings: HashMap<String, (ScrcpyProc, PathBuf)>,
    pub apps: HashMap<(String, String), ScrcpyProc>,
    previews: titlebar::Previews,
    unlocking: HashSet<String>,
    exiting: bool,
}

impl Sessions {
    pub(crate) fn ai_conflict(&self, id: &str) -> bool {
        self.exiting || self.pending.contains_key(id) || self.unlocking.contains(id)
    }

    pub fn active(&self, id: &str) -> bool {
        self.pending.contains_key(id) || self.running.contains_key(id) || self.has_tools(id)
    }

    pub fn has_tools(&self, id: &str) -> bool {
        self.recordings.contains_key(id) || self.apps.keys().any(|(device, _)| device == id)
    }

    fn take_device(&mut self, id: &str) -> Vec<ScrcpyProc> {
        self.pending.remove(id);
        let mut processes: Vec<_> = self.running.remove(id).into_iter().collect();
        if let Some((rec, _)) = self.recordings.remove(id) {
            processes.push(rec);
        }
        let keys: Vec<_> = self.apps.keys().filter(|(d, _)| d == id).cloned().collect();
        for key in keys {
            processes.extend(self.apps.remove(&key));
        }
        processes
    }
}

pub fn stop_device(app: &AppHandle, id: &str) {
    crate::ai::interrupt(app, Some(id), "设备正在断开");
    let processes = app
        .state::<AppState>()
        .sessions
        .lock()
        .unwrap()
        .take_device(id);
    for proc in processes {
        proc.stop();
    }
}

pub fn shutdown(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mut sessions = state.sessions.lock().unwrap();
    sessions.exiting = true;
    sessions.pending.clear();
    let mut processes: Vec<_> = sessions.recordings.drain().map(|(_, (p, _))| p).collect();
    processes.extend(sessions.apps.drain().map(|(_, p)| p));
    processes.extend(sessions.running.drain().map(|(_, p)| p));
    drop(sessions);
    for proc in &processes {
        proc.request_close();
    }
    for proc in processes {
        proc.stop();
    }
}

pub fn notify(app: &AppHandle, message: String, kind: &str) {
    let _ = app.emit("session-change", (message, kind));
}

fn identity(settings: &Settings, serial: &str, cancel: &dyn Fn() -> bool) -> Option<String> {
    let start = Instant::now();
    let expired = || cancel() || start.elapsed() > Duration::from_secs(3);
    let result = adb::run_with_cancel(
        settings,
        &["-s", serial, "shell", "getprop", "ro.serialno"],
        Some(&expired),
    )
    .ok()?;
    let id = result.stdout.trim();
    (result.code == 0 && !id.is_empty() && id != "unknown" && !id.chars().any(char::is_whitespace))
        .then(|| id.to_owned())
}

pub fn learn_routes(app: &AppHandle, settings: &Settings, serial: &str, ips: &[InterfaceIp]) {
    let state = app.state::<AppState>();
    let dev = state
        .store
        .lock()
        .unwrap()
        .devices
        .iter()
        .find(|d| {
            d.serial == serial && (d.auto_route || (serial.contains(':') && d.identity.is_empty()))
        })
        .cloned();
    let Some(dev) = dev else { return };
    let Some(identity) = identity(settings, serial, &|| false) else {
        return;
    };
    if !dev.identity.is_empty() && identity != dev.identity {
        return;
    }
    let routes: Vec<_> = ips
        .iter()
        .filter(|i| dev.auto_route && matches!(i.kind.as_str(), "wifi" | "tailscale"))
        .map(|i| i.ip.clone())
        .collect();
    if identity == dev.identity && (routes.is_empty() || routes == dev.routes) {
        return;
    }
    if let Err(e) = change_store(app, |store| {
        if let Some(slot) = store
            .devices
            .iter_mut()
            .find(|d| d.id == dev.id && d.serial == serial)
        {
            if !slot.identity.is_empty() && slot.identity != identity {
                return Err("手机身份已更改，请核对设备档案".into());
            }
            if slot.auto_route && !routes.is_empty() {
                slot.routes = routes;
            }
            slot.identity = identity;
        }
        Ok(())
    }) {
        notify(app, e, "warn");
    }
}

// 先复用现有连接。只有所有可用地址都离线时，才允许进入端口恢复流程。
fn choose_address(
    settings: &Settings,
    device: &Device,
    target: &str,
    fixed_only: bool,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<String>, String> {
    let connected = adb::devices_with_cancel(settings, Some(cancel))?;
    let verify = !device.identity.is_empty();
    let mut candidates = Vec::new();
    if !fixed_only && device.auto_route && verify {
        for ip in &device.routes {
            if ip.parse::<std::net::Ipv4Addr>().is_ok() {
                let address = format!("{ip}:{}", device.wireless_port);
                if !candidates.contains(&address) {
                    candidates.push(address);
                }
            }
        }
    }
    if !fixed_only && !candidates.contains(&device.serial) {
        candidates.push(device.serial.clone());
    }
    if (verify || device.serial == target) && !candidates.iter().any(|addr| addr == target) {
        candidates.push(target.to_owned());
    }
    let online = |address: &str| {
        connected
            .iter()
            .any(|d| d.serial == address && d.state == "device")
    };
    // 正在使用的地址优先。全部离线时，已开启自动选路的档案仍按 Wi-Fi、Tailscale 顺序尝试。
    candidates.sort_by_key(|address| {
        if !online(address) {
            2
        } else if address == &device.serial {
            0
        } else {
            1
        }
    });
    let mut mismatch = false;
    for address in candidates {
        if cancel() {
            return Err("已取消连接".into());
        }
        if !online(&address) {
            let start = Instant::now();
            let timeout = if address == device.serial { 8500 } else { 3000 };
            let expired = || cancel() || start.elapsed() > Duration::from_millis(timeout);
            adb::connect_for_launch(settings, &address, &expired);
            if !adb::wait_device(settings, &address, 1400, &expired) {
                continue;
            }
        }
        if verify && identity(settings, &address, cancel).as_deref() != Some(&device.identity) {
            mismatch = true;
            continue;
        }
        return Ok(Some(address));
    }
    if mismatch {
        return Err("没有地址能确认手机身份，请核对设备和连接地址".into());
    }
    if adb::devices_with_cancel(settings, Some(cancel))?
        .iter()
        .any(|d| (d.serial == target || d.serial == device.serial) && d.state == "unauthorized")
    {
        return Err("设备未授权，请在手机上允许调试或重新配对".into());
    }
    Ok(None)
}

pub fn switch_from_usb(app: &AppHandle, id: &str, port: u16) -> Result<Option<String>, String> {
    let mut device = device_of(app, id)?;
    let original = device.serial.clone();
    if !device.auto_route || device.identity.is_empty() || device.routes.is_empty() {
        return Ok(None);
    }
    device.serial = format!("{}:{port}", device.routes[0]);
    let Ok(Some(address)) =
        choose_address(&settings_of(app), &device, &device.serial, false, &|| false)
    else {
        return Ok(None);
    };
    change_store(app, |store| {
        if store
            .devices
            .iter()
            .any(|d| d.serial == address && d.id != id)
        {
            return Err("目标地址已有档案，请直接使用现有无线设备".into());
        }
        let slot = store
            .devices
            .iter_mut()
            .find(|d| d.id == id && d.serial == original)
            .ok_or("设备档案已更改")?;
        slot.serial = address.clone();
        slot.wireless_port = port;
        Ok(())
    })?;
    Ok(Some(address))
}

// 一轮断线重连共用一次恢复机会，防止网络不通时反复重启手机的 adbd。
enum Recovery {
    Auto,
    Manual(Option<u16>),
    Attempted,
}

fn recovery_source(
    settings: &Settings,
    device: &Device,
    target: &str,
    debug_port: Option<u16>,
    cancel: &dyn Fn() -> bool,
) -> Result<(Connected, bool), String> {
    let (host, _) = target.rsplit_once(':').ok_or("请检查无线地址")?;
    let started = Instant::now();
    let expired = || cancel() || started.elapsed() >= Duration::from_secs(12);
    // 核验与切换都绑定同一个 transport，避免断线后同名地址指向另一台手机。
    let check = |conn: &Connected, discovered: bool| {
        if conn.state != "device" || !conn.transport_id.parse::<u64>().is_ok_and(|id| id > 0) {
            return None;
        }
        let tls = conn
            .serial
            .trim_end_matches('.')
            .ends_with("._adb-tls-connect._tcp");
        let endpoint = conn.serial.rsplit_once(':');
        if !tls && conn.serial != device.identity && endpoint.is_none() {
            return None;
        }
        let start = Instant::now();
        let timeout = || expired() || start.elapsed() >= Duration::from_secs(3);
        let props =
            "getprop ro.serialno; getprop service.adb.tcp.port; getprop service.adb.tls.port";
        let result = adb::run_with_cancel(
            settings,
            &["-t", &conn.transport_id, "shell", "-T", props],
            Some(&timeout),
        )
        .ok()?;
        let mut lines = result.stdout.lines().map(str::trim);
        if result.code != 0 || lines.next()? != device.identity {
            return None;
        }
        let current = lines.next().and_then(|p| p.parse::<u16>().ok());
        let tls_port = lines.next().and_then(|p| p.parse::<u16>().ok());
        if let Some((ip, port)) = endpoint {
            let port = port.parse::<u16>().ok()?;
            // 同一手机可能同时有 Wi-Fi 和 Tailscale 地址。跨地址只接受已验证的调试连接。
            if !discovered
                && conn.serial != device.serial
                && conn.serial != target
                && Some(port) != tls_port
                && !(ip == host && Some(port) == debug_port)
            {
                return None;
            }
        }
        Some((conn.clone(), current == Some(device.wireless_port)))
    };
    let online = adb::devices_with_cancel(settings, Some(&expired))?;
    if let Some(conn) = online
        .iter()
        .find(|c| c.serial == target && c.state == "device")
    {
        return check(conn, false)
            .ok_or_else(|| "无法确认固定端口连接的手机身份，未更改端口。".into());
    }
    if let Some(source) = online.iter().find_map(|conn| check(conn, false)) {
        return Ok(source);
    }

    // 跨网段可直接指定本次调试端口。自动发现只使用本机已知的地址或这台手机的服务名。
    let mut addresses = Vec::new();
    if let Some(port) = debug_port {
        addresses.push(format!("{host}:{port}"));
    } else {
        let prefix = format!("adb-{}-", device.identity);
        let services = adb::mdns_services_with_cancel(settings, &expired).unwrap_or_default();
        for svc in services {
            if svc.service != "_adb-tls-connect._tcp" {
                continue;
            }
            let Some((ip, _)) = svc.address.rsplit_once(':') else {
                continue;
            };
            if ip == host
                || svc.name.starts_with(&prefix)
                || (device.auto_route && device.routes.iter().any(|route| route == ip))
            {
                addresses.push(svc.address);
            }
        }
    }
    if device.serial != target && !addresses.contains(&device.serial) {
        addresses.push(device.serial.clone());
    }
    for address in addresses {
        if expired() || address == target {
            continue;
        }
        let start = Instant::now();
        let timeout = || expired() || start.elapsed() >= Duration::from_secs(4);
        adb::connect_for_launch(settings, &address, &timeout);
        if adb::wait_device(settings, &address, 1200, &timeout) {
            let list = adb::devices_with_cancel(settings, Some(&expired))?;
            if let Some(conn) = list.iter().find(|c| c.serial == address) {
                return check(conn, true).ok_or_else(|| {
                    "无法确认调试连接属于这台手机，未更改端口。请核对设备和调试端口。".into()
                });
            }
        }
    }
    if online
        .iter()
        .any(|c| c.serial == device.identity && c.state == "unauthorized")
    {
        return Err("已找到这台手机的 USB 连接。请在手机上允许 USB 调试后重试。".into());
    }
    if let Some(port) = debug_port {
        return Err(format!("无法通过 {host}:{port} 修复连接。请核对手机「无线调试」主页的当前端口及配对状态，或接入已授权的 USB。"));
    }
    Err(format!("无法连接 {target}。请开启已配对的无线调试，或接入已授权的 USB。使用 Tailscale 时，可在「修复无线连接」中填写当前调试端口。"))
}

fn restore_port(
    app: &AppHandle,
    settings: &Settings,
    device: &Device,
    target: &str,
    recovery: &mut Recovery,
    cancel: &dyn Fn() -> bool,
) -> Result<(), String> {
    if device.identity.is_empty() {
        return Err(format!("无法连接 {}，档案还未记录手机身份。请先通过 USB 开启无线连接，或在「添加设备」中完成无线配对，再回到此档案连接。", device.serial));
    }
    let debug_port = match recovery {
        Recovery::Auto => None,
        Recovery::Manual(port) => *port,
        Recovery::Attempted => {
            return Err(format!(
                "已尝试恢复端口，仍无法连接 {target}，请检查手机网络和调试授权。"
            ))
        }
    };
    let (source, enabled) = recovery_source(settings, device, target, debug_port, cancel)?;
    // 查找 USB 或无线调试的过程中，原连接可能已经自行恢复。
    if source.serial == target
        || adb::devices_with_cancel(settings, Some(cancel))?
            .iter()
            .any(|d| d.serial == target && d.state == "device")
    {
        if identity(settings, target, cancel).as_deref() == Some(&device.identity) {
            return Ok(());
        }
        return Err("无法确认固定端口连接的手机身份，未更改端口。".into());
    }
    if enabled && matches!(recovery, Recovery::Auto) {
        return Err(format!(
            "手机已启用端口 {}，但无法连接 {target}。请检查网络或使用「修复无线连接」。",
            device.wireless_port
        ));
    }
    let state = app.state::<AppState>();
    let devices = state.store.lock().unwrap().devices.clone();
    if devices
        .iter()
        .any(|d| d.id != device.id && d.serial == target)
    {
        return Err("目标地址已由其他档案使用".into());
    }
    {
        let sessions = state.sessions.lock().unwrap();
        if devices.iter().any(|d| {
            d.id != device.id
                && (d.identity == device.identity
                    || d.serial == source.serial
                    || d.serial == device.identity)
                && sessions.active(&d.id)
        }) {
            return Err("同一手机的其他档案正在使用，请先停止连接、镜像、录屏和应用窗口".into());
        }
    }
    if cancel() {
        return Err("已取消连接".into());
    }
    *recovery = Recovery::Attempted;
    notify(
        app,
        format!(
            "{} · 正在恢复无线端口 {}",
            device.name, device.wireless_port
        ),
        "info",
    );
    adb::enable_wireless_port(
        settings,
        ["-t", &source.transport_id],
        device.wireless_port,
        target,
        cancel,
    )?;
    if identity(settings, target, cancel).as_deref() != Some(&device.identity) {
        return Err("恢复后无法确认手机身份，未更新设备档案".into());
    }
    Ok(())
}

fn prepare(
    app: &AppHandle,
    id: &str,
    recovery: &mut Recovery,
    cancel: &dyn Fn() -> bool,
) -> Result<(Settings, Device), String> {
    let settings = settings_of(app);
    let mut device = device_of(app, id)?;
    let port = device.wireless_port;
    let manual = matches!(recovery, Recovery::Manual(_));
    if port == 0 || matches!(recovery, Recovery::Manual(Some(0))) {
        return Err("无线端口必须在 1 到 65535 之间".into());
    }
    let Some((host, _)) = device.serial.rsplit_once(':') else {
        if manual {
            return Err("请选择使用 IP 和端口的无线设备".into());
        }
        if !adb::wait_device(&settings, &device.serial, 8000, cancel) {
            if adb::devices_with_cancel(&settings, Some(cancel))?
                .iter()
                .any(|c| c.serial == device.serial && c.state == "unauthorized")
            {
                return Err("设备未授权，请在手机上允许 USB 调试".into());
            }
            return Err("设备未就绪，请检查 USB 连接、调试授权或无线配对".into());
        }
        return Ok((settings, device));
    };
    if host.trim().is_empty() {
        return Err("请在设备档案中填写完整的无线连接地址".into());
    }
    let target = format!("{host}:{port}");
    let in_use = {
        let state = app.state::<AppState>();
        let sessions = state.sessions.lock().unwrap();
        sessions.has_tools(id) || sessions.running.contains_key(id)
    };
    if in_use {
        if (manual && device.serial != target)
            || !adb::wait_device(&settings, &device.serial, 2000, cancel)
        {
            return Err("请先关闭该设备上的镜像、录屏和应用窗口，再修复无线连接".into());
        }
        if !device.identity.is_empty()
            && identity(&settings, &device.serial, cancel).as_deref() != Some(&device.identity)
        {
            return Err("无法确认当前连接的手机身份，请核对设备档案".into());
        }
        return Ok((settings, device));
    }
    if manual && device.serial != target && device.identity.is_empty() {
        // 旧档案切换端口时只能从原地址学习身份，不能把任意插入的 USB 手机当成目标。
        device.identity = identity(&settings, &device.serial, cancel)
            .ok_or("请先通过档案中的原地址连接这台手机，记录身份后再切换固定端口。")?;
    }
    let address = match choose_address(&settings, &device, &target, manual, cancel)? {
        Some(address) => address,
        None => {
            restore_port(app, &settings, &device, &target, recovery, cancel)?;
            target
        }
    };
    let learn = device.identity.is_empty();
    if learn {
        device.identity = identity(&settings, &address, cancel).unwrap_or_default();
    }
    if cancel() {
        return Err("已取消连接".into());
    }
    if address != device.serial || (learn && !device.identity.is_empty()) {
        change_store(app, |store| {
            if store
                .devices
                .iter()
                .any(|d| d.id != id && d.serial == address)
            {
                return Err("目标地址已由其他档案使用".into());
            }
            let slot = store
                .devices
                .iter_mut()
                .find(|d| d.id == id && d.serial == device.serial && d.wireless_port == port)
                .ok_or("设备档案已更改")?;
            if !slot.identity.is_empty() && slot.identity != device.identity {
                return Err("手机身份已更改，请核对设备档案".into());
            }
            slot.identity = device.identity.clone();
            slot.serial = address;
            device = slot.clone();
            Ok(())
        })?;
    }
    Ok((settings, device))
}

fn reserve(app: &AppHandle, id: &str, request: &str) -> Result<(), String> {
    crate::ai::interrupt(app, Some(id), "设备连接或窗口正在切换");
    let state = app.state::<AppState>();
    let mut sessions = state.sessions.lock().unwrap();
    if sessions.unlocking.contains(id) {
        return Err("该设备正在解锁，请稍后再试".into());
    }
    if sessions.exiting || sessions.pending.contains_key(id) {
        return Err("该设备正在连接".into());
    }
    sessions.pending.insert(id.to_owned(), request.to_owned());
    Ok(())
}

// 按实际启动参数决定是否启用标题栏和控制按钮，独立窗口可能已单独获得控制授权。
fn spawn_window(
    app: &AppHandle,
    settings: &Settings,
    device: &Device,
    args: Vec<String>,
) -> Result<ScrcpyProc, String> {
    let has_caption = !args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--no-window"
                | "--window-borderless"
                | "--otg"
                | "--no-video"
                | "--no-video-playback"
                | "--no-playback"
                | "-N"
        )
    });
    let control = !args
        .iter()
        .any(|a| matches!(a.as_str(), "--no-control" | "-n"));
    let proc = scrcpy::spawn(settings, device, args)?;
    if has_caption {
        titlebar::attach(app, &device.id, &proc, control);
    }
    Ok(proc)
}

fn request_active(app: &AppHandle, id: &str, request: &str) -> bool {
    app.state::<AppState>()
        .sessions
        .lock()
        .unwrap()
        .pending
        .get(id)
        .is_some_and(|r| r == request)
}

pub fn open_app_window(
    app: &AppHandle,
    settings: &Settings,
    device: &Device,
    package: &str,
    args: Vec<String>,
) -> Result<Option<String>, String> {
    crate::ai::interrupt(app, Some(&device.id), "正在打开独立应用窗口");
    let state = app.state::<AppState>();
    let id = &device.id;
    let key = (id.clone(), package.to_owned());
    let request = next_request();
    {
        let mut sessions = state.sessions.lock().unwrap();
        if sessions.unlocking.contains(id) {
            return Err("该设备正在解锁，请稍后再试".into());
        }
        if sessions.exiting || sessions.apps.contains_key(&key) || sessions.pending.contains_key(id)
        {
            return Err("设备正在连接或该应用窗口已打开".into());
        }
        sessions.pending.insert(id.clone(), request.clone());
    }
    // 与主镜像共用设备预留，等待手机响应时不持有会话锁。
    let warning = crate::unlock::unlock_once(app, device, crate::unlock::Trigger::Launch, &|| {
        !request_active(app, id, &request)
    })
    .err();
    let mut sessions = state.sessions.lock().unwrap();
    if sessions.pending.get(id) != Some(&request) {
        return Err("已取消打开独立窗口".into());
    }
    sessions.pending.remove(id);
    sessions
        .apps
        .insert(key, spawn_window(app, settings, device, args)?);
    Ok(warning)
}

fn attempt(
    app: &AppHandle,
    id: &str,
    request: &str,
    recovery: &mut Recovery,
    automatic: bool,
) -> Result<bool, String> {
    let state = app.state::<AppState>();
    let cancelled = || !request_active(app, id, request);
    let prepared = prepare(app, id, recovery, &cancelled);
    if let Ok((_, device)) = &prepared {
        let read_only = device
            .options
            .extra_args
            .split_whitespace()
            .any(|arg| matches!(arg, "--no-control" | "-n"));
        if !automatic && !read_only && !cancelled() {
            if let Err(warning) =
                crate::unlock::unlock_once(app, device, crate::unlock::Trigger::Launch, &cancelled)
            {
                if !cancelled() {
                    notify(app, format!("{} · {warning}", device.name), "warn");
                }
            }
        }
    }
    let mut sessions = state.sessions.lock().unwrap();
    if sessions.pending.get(id).map(String::as_str) != Some(request) {
        return Ok(false);
    }
    let (settings, device) = prepared?;
    // 仅替换同一档案的镜像。新设备准备失败时不影响任何已有窗口。
    let proc = spawn_window(app, &settings, &device, scrcpy::build_args(&device))?;
    let old = sessions.running.insert(id.to_owned(), proc);
    sessions.pending.remove(id);
    drop(sessions);
    if let Some(proc) = old {
        proc.stop();
    }
    Ok(true)
}

fn cancel(app: &AppHandle, id: &str, request: &str) -> bool {
    let state = app.state::<AppState>();
    let mut sessions = state.sessions.lock().unwrap();
    if sessions.pending.get(id).map(String::as_str) != Some(request) {
        return false;
    }
    sessions.pending.remove(id);
    true
}

#[tauri::command]
pub fn cancel_launch(app: AppHandle, id: String, request_id: String) -> bool {
    cancel(&app, &id, &request_id)
}

#[tauri::command(async)]
pub fn launch_scrcpy(
    app: AppHandle,
    id: String,
    request_id: String,
) -> Result<Option<Snapshot>, String> {
    reserve(&app, &id, &request_id)?;
    match attempt(&app, &id, &request_id, &mut Recovery::Auto, false) {
        Ok(true) => Ok(Some(snapshot(&app))),
        Ok(false) => Ok(None),
        Err(e) => {
            cancel(&app, &id, &request_id);
            Err(e)
        }
    }
}

#[tauri::command(async)]
pub fn repair_wireless(
    app: AppHandle,
    id: String,
    request_id: String,
    debug_port: Option<u16>,
) -> Result<Option<Snapshot>, String> {
    reserve(&app, &id, &request_id)?;
    let cancelled = || !request_active(&app, &id, &request_id);
    let result = prepare(&app, &id, &mut Recovery::Manual(debug_port), &cancelled);
    if !cancel(&app, &id, &request_id) {
        return Ok(None);
    }
    let (_, device) = result?;
    let connected = crate::track::refresh(&app)?;
    if !connected
        .iter()
        .any(|c| c.serial == device.serial && c.state == "device")
    {
        return Err(format!(
            "{} 已再次离线，请检查手机网络和调试授权。",
            device.serial
        ));
    }
    Ok(Some(snapshot(&app)))
}

#[tauri::command(async)]
pub fn stop_scrcpy(app: AppHandle, id: String) -> Snapshot {
    let proc = {
        let state = app.state::<AppState>();
        let mut sessions = state.sessions.lock().unwrap();
        sessions.pending.remove(&id);
        sessions.running.remove(&id)
    };
    if let Some(proc) = proc {
        proc.stop();
    }
    snapshot(&app)
}

#[tauri::command]
pub async fn mirror_latency_ms(app: AppHandle, id: String) -> Option<f64> {
    let serial = app
        .state::<AppState>()
        .sessions
        .lock()
        .unwrap()
        .running
        .get(&id)?
        .serial
        .clone();
    tauri::async_runtime::spawn_blocking(move || adb::latency_ms(&settings_of(&app), &serial))
        .await
        .ok()
        .flatten()
}

fn next_request() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "auto-{}",
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

fn reconnect(app: AppHandle, id: String, startup: bool, request: String) {
    crate::ai::interrupt(&app, Some(&id), "设备正在重新连接");
    let Ok(device) = device_of(&app, &id) else {
        cancel(&app, &id, &request);
        return;
    };
    if !startup && !device.auto_reconnect {
        cancel(&app, &id, &request);
        return;
    }
    if app
        .state::<AppState>()
        .sessions
        .lock()
        .unwrap()
        .pending
        .get(&id)
        != Some(&request)
    {
        return;
    }
    let name = device.name;
    notify(
        &app,
        format!(
            "{name} · {}",
            if startup {
                "启动时连接"
            } else {
                "连接中断，正在恢复"
            }
        ),
        "info",
    );
    thread::spawn(move || {
        let cancelled = || {
            app.state::<AppState>()
                .sessions
                .lock()
                .unwrap()
                .pending
                .get(&id)
                != Some(&request)
        };
        let mut error = String::new();
        let mut recovery = Recovery::Auto;
        for delay in [if startup { 0 } else { 1500 }, 3000, 6000, 12000, 24000] {
            if !adb::wait_delay(delay, &cancelled) {
                return;
            }
            match attempt(&app, &id, &request, &mut recovery, true) {
                Ok(true) => {
                    notify(&app, format!("{name} · 已启动镜像"), "ok");
                    return;
                }
                Ok(false) => return,
                Err(e) => error = e,
            }
            if !device.auto_reconnect {
                break;
            }
        }
        if cancel(&app, &id, &request) {
            notify(&app, format!("{name} · 自动连接已停止，{error}"), "err");
        }
    });
}

pub fn watch(app: AppHandle) {
    titlebar::follow_theme(&app);
    let startup = settings_of(&app).startup_device;
    let request = next_request();
    if !startup.is_empty() && reserve(&app, &startup, &request).is_ok() {
        reconnect(app.clone(), startup, true, request);
    }
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(600));
        let state = app.state::<AppState>();
        let mut sessions = state.sessions.lock().unwrap();
        if sessions.exiting {
            return;
        }
        let mut lost = Vec::new();
        let mut events = Vec::new();
        sessions.running.retain(|id, proc| {
            let Ok(Some(exit)) = proc.child.try_wait() else {
                return true;
            };
            // scrcpy 的退出码 2 专指设备断开，正常关窗和参数错误都不重试。
            if exit.code() == Some(2) {
                lost.push((id.clone(), next_request()));
            }
            events.push((
                format!(
                    "{} · 镜像已退出（{}）",
                    proc.serial,
                    exit.code().unwrap_or(-1)
                ),
                if exit.success() { "info" } else { "warn" },
            ));
            false
        });
        sessions.recordings.retain(|_, (proc, path)| {
            let Ok(Some(exit)) = proc.child.try_wait() else {
                return true;
            };
            if exit.success() && path.metadata().is_ok_and(|m| m.len() > 0) {
                events.push((format!("录屏已保存到 {}", path.display()), "ok"));
            } else {
                events.push((format!("录屏异常结束，请检查 {}", path.display()), "err"));
            }
            false
        });
        sessions.apps.retain(|(_, package), proc| {
            let Ok(Some(exit)) = proc.child.try_wait() else {
                return true;
            };
            if exit.success() {
                events.push((format!("{package} · 独立窗口已关闭"), "info"));
            } else {
                events.push((
                    format!("{package} · 独立窗口异常退出，请检查手机是否支持虚拟显示"),
                    "warn",
                ));
            }
            false
        });
        // 同一把锁内把已掉线的进程转为待重连，手动断开可在任何阶段取消。
        lost.retain(|(id, request)| {
            if sessions.pending.contains_key(id) {
                return false;
            }
            sessions.pending.insert(id.clone(), request.clone());
            true
        });
        drop(sessions);
        for (id, request) in lost {
            reconnect(app.clone(), id, false, request);
        }
        for (message, kind) in events {
            notify(&app, message, kind);
        }
    });
}

mod credential;
mod tailscale;

use crate::{adb, device_of, model::*, settings_of};
use credential::Credential;
use std::{
    net::SocketAddrV4,
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};
use zeroize::Zeroizing;

const OFFLINE: &str = "请先连接手机并允许此电脑调试";
const UNVERIFIED: &str = "无法确认手机和当前用户的身份，未输入密码";
const UNSAFE_LINK: &str =
    "请选择局域网私有 IPv4 地址、USB、已配对的无线调试或经验证的 Tailscale IP:5555";
const LAN_DISABLED: &str =
    "此密码尚未授权局域网 ADB。请在可信内网连接这台手机，到「设备工具 → 自动解锁」重新保存一次";
const NEW_NODE: &str = "此密码未绑定当前 Tailscale 节点，请核对手机后在「自动解锁」中重新保存";
const NO_PROMPT: &str = "未能确认手机锁屏密码界面，密码未发送";
const NO_STATE: &str = "无法确认手机当前的锁屏状态";
const PAUSED: &str = "自动解锁已暂停，请在「设备工具 → 自动解锁」核对并重新保存密码";
pub(crate) const LOCKED: &str = "手机已锁屏，请手动解锁后重新发起任务";

// 只串行化凭据变更，防止清除或替换后，被较早的解锁请求重新写回。
static CHANGES: Mutex<()> = Mutex::new(());

fn valid_password(value: &str) -> bool {
    (4..=64).contains(&value.len()) && value.bytes().all(|b| (b' '..=b'~').contains(&b))
}

fn is_lan_address(address: &str) -> bool {
    address
        .parse::<SocketAddrV4>()
        .is_ok_and(|addr| addr.port() != 0 && addr.ip().is_private())
}

#[tauri::command(async)]
pub fn unlock_status(app: AppHandle, id: String) -> Result<&'static str, String> {
    device_of(&app, &id)?;
    Ok(match Credential::read(&id)? {
        None => "off",
        Some(c) if c.paused => "paused",
        Some(c) if c.allow_lan => "enabled_lan",
        Some(_) => "enabled",
    })
}

#[tauri::command(async)]
pub fn save_unlock(app: AppHandle, id: String, password: String) -> Result<(), String> {
    let password = Zeroizing::new(password);
    if !valid_password(&password) {
        return Err("请输入 4 至 64 位 PIN 码或由英文、数字、半角符号和空格组成的密码".into());
    }
    let device = device_of(&app, &id)?;
    let settings = trusted_settings(&app)?;
    let start = Instant::now();
    let target = resolve(&settings, &device, None, &|| {
        start.elapsed() >= Duration::from_secs(6)
    })?;
    let _guard = CHANGES.lock().unwrap();
    if device_of(&app, &id)?.serial != device.serial {
        return Err("设备地址已变化，请重新确认设备".into());
    }
    // 同一台手机为同一个密码新增线路时，保留之前核验过的授权。
    let previous =
        Credential::read(&id)?.filter(|c| c.binding == target.binding && c.password == password);
    Credential {
        binding: target.binding,
        allow_lan: target.lan_tcp || previous.as_ref().is_some_and(|c| c.allow_lan),
        tailscale_node: target
            .tailscale_node
            .or_else(|| previous.and_then(|c| c.tailscale_node)),
        password,
        paused: false,
    }
    .write(&id, false)
}

pub fn forget(id: &str) -> Result<(), String> {
    let _guard = CHANGES.lock().unwrap();
    credential::delete(id)
}

#[tauri::command(async)]
pub fn clear_unlock(app: AppHandle, id: String) -> Result<(), String> {
    device_of(&app, &id)?;
    forget(&id)
}

// 解锁仅使用随本应用发布的客户端，避免将密码交给设置中可任意替换的程序。
fn trusted_settings(app: &AppHandle) -> Result<Settings, String> {
    let path = app
        .path()
        .resource_dir()
        .map_err(|_| "无法定位内置 ADB")?
        .join("resources/scrcpy/adb.exe");
    if !path.is_file() {
        return Err("自动解锁需要内置 ADB".into());
    }
    Ok(Settings {
        adb_path: path.to_string_lossy().into_owned(),
        server_port: settings_of(app).server_port,
        ..Settings::default()
    })
}

struct Target {
    transport: String,
    binding: String,
    tailscale_node: Option<String>,
    lan_tcp: bool,
    user: u32,
    serial: String,
    guid: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockState {
    Locked,
    Unlocked,
}

fn identify(
    settings: &Settings,
    conn: &Connected,
    cancel: &dyn Fn() -> bool,
) -> Result<Target, String> {
    if !conn.transport_id.parse::<u64>().is_ok_and(|id| id != 0) {
        return Err(UNVERIFIED.into());
    }
    let script = "getprop ro.serialno; am get-current-user; settings --user current get secure android_id; getprop persist.adb.wifi.guid";
    let result = adb::run_with_cancel(
        settings,
        &["-t", &conn.transport_id, "shell", "-T", script],
        Some(cancel),
    )
    .map_err(|_| UNVERIFIED)?;
    let mut lines = result.stdout.lines().map(str::trim);
    let serial = lines.next().ok_or(UNVERIFIED)?;
    let user = lines
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or(UNVERIFIED)?;
    let android_id = lines.next().ok_or(UNVERIFIED)?;
    if result.code != 0
        || matches!(serial, "" | "unknown" | "null")
        || serial.len() > 128
        || serial.chars().any(char::is_whitespace)
        || !u64::from_str_radix(android_id, 16).is_ok_and(|v| v != 0)
        || android_id.len() > 16
    {
        return Err(UNVERIFIED.into());
    }
    Ok(Target {
        transport: conn.transport_id.clone(),
        binding: format!("{serial}/{user}/{android_id}"),
        tailscale_node: None,
        lan_tcp: false,
        user,
        serial: serial.to_owned(),
        guid: lines.next().unwrap_or_default().to_owned(),
    })
}

impl Target {
    fn accepts(&self, address: &str, services: &[MdnsService]) -> bool {
        if !address.contains(':') {
            return address == self.serial
                || (!self.guid.is_empty()
                    && address.trim_end_matches('.')
                        == format!("{}._adb-tls-connect._tcp", self.guid));
        }
        // 备用线路只接受同一手机的 USB 或配对无线调试。私网和 Tailscale 只核验档案所选地址。
        !self.guid.is_empty()
            && !address.ends_with(":5555")
            && services.iter().any(|s| {
                s.service == "_adb-tls-connect._tcp" && s.name == self.guid && s.address == address
            })
    }
}

fn resolve(
    settings: &Settings,
    device: &Device,
    saved: Option<&Credential>,
    cancel: &dyn Fn() -> bool,
) -> Result<Target, String> {
    let mut list = adb::devices_with_cancel(settings, Some(cancel)).map_err(|_| OFFLINE)?;
    let selected = list
        .iter()
        .find(|c| c.state == "device" && c.serial == device.serial)
        .ok_or(OFFLINE)?;
    let mut target = identify(settings, selected, cancel)?;
    if (!device.identity.is_empty() && device.identity != target.serial)
        || saved.is_some_and(|c| c.binding != target.binding)
    {
        return Err(UNVERIFIED.into());
    }
    if target.accepts(&selected.serial, &[]) {
        return Ok(target);
    }
    target.lan_tcp = is_lan_address(&selected.serial);
    // 保存设置、查询状态和锁屏都不向手机发送密码，可直接使用已核对身份的私网连接。
    if target.lan_tcp && saved.is_none() {
        return Ok(target);
    }
    // 只核对档案选中的地址。验证失败时仍可使用同一手机的 USB 或配对无线调试。
    let warning = if let Some(ip) = tailscale::candidate(&selected.serial) {
        match tailscale::verify(ip, settings.server_port, cancel) {
            Ok(node) if saved.is_some_and(|c| c.tailscale_node.as_ref() != Some(&node)) => NEW_NODE,
            Ok(node) => {
                target.tailscale_node = Some(node);
                return Ok(target);
            }
            Err(message) => message,
        }
    } else {
        UNSAFE_LINK
    };
    // 刷新 5555 后，已配对的无线调试可能稍晚上线。这里只等连接，不重试密码。
    let services = if target.lan_tcp
        && !list
            .iter()
            .any(|c| c.state == "device" && c.serial.contains(':') && !c.serial.ends_with(":5555"))
    {
        Vec::new()
    } else {
        adb::mdns_services_with_cancel(settings, cancel).unwrap_or_default()
    };
    for step in 0..=3 {
        for conn in list
            .iter()
            .filter(|c| c.state == "device" && target.accepts(&c.serial, &services))
        {
            let other = identify(settings, conn, cancel)?;
            if other.binding == target.binding && other.accepts(&conn.serial, &services) {
                return Ok(other);
            }
        }
        if step == 3
            || (target.lan_tcp && saved.is_some_and(|c| c.allow_lan))
            || !adb::wait_delay(400, cancel)
        {
            break;
        }
        list = adb::devices_with_cancel(settings, Some(cancel)).map_err(|_| OFFLINE)?;
    }
    if target.lan_tcp {
        return Ok(target);
    }
    Err(warning.into())
}

fn keyguard_phase(
    settings: &Settings,
    target: &Target,
    phase: &str,
    password: Option<&str>,
    cancel: &dyn Fn() -> bool,
) -> Option<i32> {
    let script = format!(
        "phase={phase}\nuser_id={}\n{}",
        target.user,
        include_str!("unlock/keyguard.sh").replace('\r', "")
    );
    let mut cmd = adb::base_cmd(settings);
    cmd.env_remove("ADB_TRACE")
        .args([
            "-H",
            "127.0.0.1",
            "-t",
            &target.transport,
            "shell",
            "-T",
            "-e",
            "none",
            &script,
        ])
        .stdin(std::process::Stdio::null());
    // 密码只通过标准输入传入。任何原始输出均不进入错误提示或日志。
    adb::cancellable_output(cmd, cancel, password)
        .ok()?
        .status
        .code()
}

fn keyguard(
    settings: &Settings,
    target: &Target,
    password: Option<&str>,
    cancel: &dyn Fn() -> bool,
) -> Option<i32> {
    let phase = if password.is_some() {
        "submit"
    } else {
        "prepare"
    };
    keyguard_phase(settings, target, phase, password, cancel)
}

fn state_for(
    settings: &Settings,
    target: &Target,
    cancel: &dyn Fn() -> bool,
) -> Result<LockState, String> {
    match keyguard_phase(settings, target, "state", None, cancel) {
        Some(0) => Ok(LockState::Unlocked),
        Some(10) => Ok(LockState::Locked),
        _ => Err(NO_STATE.into()),
    }
}

// 仅供 AI 核对用户主动选择的连接。不会读取解锁凭据、切换线路或唤醒屏幕。
#[derive(Clone, PartialEq)]
pub(crate) struct AiTarget {
    binding: String,
    node: Option<String>,
    pub transport: String,
    pub user: u32,
    pub link: &'static str,
}

pub(crate) fn ai_target(
    app: &AppHandle,
    device: &Device,
    cancel: &dyn Fn() -> bool,
) -> Result<(Settings, AiTarget), String> {
    let settings = trusted_settings(app).map_err(|_| "AI 助手需要内置 ADB")?;
    let list = adb::devices_with_cancel(&settings, Some(cancel)).map_err(|_| OFFLINE)?;
    let conn = list
        .iter()
        .find(|c| c.state == "device" && c.serial == device.serial)
        .ok_or(OFFLINE)?;
    let target = identify(&settings, conn, cancel).map_err(|_| "无法确认手机和 Android 用户")?;
    if !device.identity.is_empty() && device.identity != target.serial {
        return Err("手机身份与设备档案不符".into());
    }
    let mut node = None;
    let link = if target.accepts(&conn.serial, &[]) {
        if conn.serial == target.serial {
            "USB"
        } else {
            "配对无线调试"
        }
    } else if let Some(ip) = tailscale::candidate(&conn.serial) {
        node = Some(
            tailscale::verify(ip, settings.server_port, cancel)
                .map_err(|_| "无法核验 Tailscale 节点，请改用 USB")?,
        );
        "已核验 Tailscale"
    } else if !target.guid.is_empty()
        && !conn.serial.ends_with(":5555")
        && target.accepts(
            &conn.serial,
            &adb::mdns_services_with_cancel(&settings, cancel).unwrap_or_default(),
        )
    {
        "配对无线调试"
    } else if is_lan_address(&conn.serial) {
        "局域网 ADB（明文）"
    } else {
        return Err("无法核实当前连接，请使用 USB 或已配对的无线调试".into());
    };
    if state_for(&settings, &target, cancel)? != LockState::Unlocked {
        return Err(LOCKED.into());
    }
    Ok((
        settings,
        AiTarget {
            binding: target.binding,
            node,
            transport: target.transport,
            user: target.user,
            link,
        },
    ))
}

fn send_lock(
    settings: &Settings,
    target: &Target,
    cancel: &dyn Fn() -> bool,
) -> Result<(), String> {
    let result = adb::run_with_cancel(
        settings,
        &[
            "-t",
            &target.transport,
            "shell",
            "input",
            "-d",
            "0",
            "keyevent",
            "KEYCODE_SLEEP",
        ],
        Some(cancel),
    )
    .map_err(|_| "无法发送锁屏指令".to_string())?;
    if result.code == 0 {
        Ok(())
    } else {
        Err("无法发送锁屏指令".into())
    }
}

pub fn lock_state(
    app: &AppHandle,
    device: &Device,
    cancelled: &dyn Fn() -> bool,
) -> Result<LockState, String> {
    let settings = trusted_settings(app)?;
    let start = Instant::now();
    let stop = || cancelled() || start.elapsed() >= Duration::from_secs(8);
    let target = resolve(&settings, device, None, &stop)?;
    state_for(&settings, &target, &stop)
}

pub fn lock_once(
    app: &AppHandle,
    device: &Device,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let settings = trusted_settings(app)?;
    let start = Instant::now();
    let stop = || cancelled() || start.elapsed() >= Duration::from_secs(18);
    let target = resolve(&settings, device, None, &stop)?;
    if state_for(&settings, &target, &stop)? == LockState::Locked {
        return Ok(());
    }
    send_lock(&settings, &target, &stop)?;
    for _ in 0..4 {
        if state_for(&settings, &target, &stop) == Ok(LockState::Locked) {
            return Ok(());
        }
        if !adb::wait_delay(180, &stop) {
            break;
        }
    }
    Err("未能确认手机已锁屏".into())
}

pub enum Trigger {
    Launch,
    Titlebar,
    Ai,
}

pub fn unlock_once(
    app: &AppHandle,
    device: &Device,
    trigger: Trigger,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let no_password = || match trigger {
        Trigger::Launch => Ok(()),
        Trigger::Titlebar => Err("请先在 RealConnect 的「设备工具 → 自动解锁」保存锁屏密码".into()),
        Trigger::Ai => Err("手机已锁屏，请手动解锁后重新发起任务，或在「设备工具 → 自动解锁」保存锁屏密码".into()),
    };
    let Some(saved) = Credential::read(&device.id)? else {
        return no_password();
    };
    if saved.paused {
        return Err(PAUSED.into());
    }
    let settings = trusted_settings(app)?;
    let start = Instant::now();
    let stop = || cancelled() || start.elapsed() >= Duration::from_secs(18);
    let target = resolve(&settings, device, Some(&saved), &stop)?;
    if target.lan_tcp && !saved.allow_lan {
        // 手机未锁屏时无需传送密码，也无需提示用户重新授权。
        return match state_for(&settings, &target, &stop)? {
            LockState::Unlocked => Ok(()),
            LockState::Locked => Err(LAN_DISABLED.into()),
        };
    }
    match keyguard(&settings, &target, None, &stop) {
        Some(0) => {
            // 刚息屏但尚未锁定时，只有主动点击才唤醒。WAKEUP 不会把已亮的屏幕关闭。
            if matches!(trigger, Trigger::Titlebar) {
                let wake = adb::run_with_cancel(
                    &settings,
                    &[
                        "-t",
                        &target.transport,
                        "shell",
                        "input",
                        "-d",
                        "0",
                        "keyevent",
                        "KEYCODE_WAKEUP",
                    ],
                    Some(&stop),
                );
                if !wake.is_ok_and(|out| out.code == 0) {
                    return Err("手机已解锁，但未能唤醒屏幕".into());
                }
            }
            return Ok(());
        }
        Some(10) => {}
        Some(11) => return Err("已上滑，仍未确认 PIN 码或密码输入界面，密码未发送".into()),
        _ => return Err(NO_PROMPT.into()),
    }

    // 提交前再次检查是否已清除或更改。先持久化暂停标记，异常退出也不会重复尝试。
    let _guard = CHANGES.lock().unwrap();
    if stop() || device_of(app, &device.id)?.serial != device.serial {
        return Err(UNVERIFIED.into());
    }
    let Some(current) = Credential::read(&device.id)? else {
        return no_password();
    };
    if current != saved {
        return Err("自动解锁设置已更改，本次未输入密码".into());
    }
    if target.lan_tcp || target.tailscale_node.is_some() {
        // 唤醒、等待锁屏界面时可能已切换网络或重启 ADB，提交前复核线路和传输编号。
        let list = adb::devices_with_cancel(&settings, Some(&stop)).map_err(|_| OFFLINE)?;
        let conn = list
            .iter()
            .find(|c| {
                c.state == "device"
                    && c.serial == device.serial
                    && c.transport_id == target.transport
            })
            .ok_or(OFFLINE)?;
        if let Some(node) = &target.tailscale_node {
            let ip = tailscale::candidate(&device.serial).ok_or(UNSAFE_LINK)?;
            if tailscale::verify(ip, settings.server_port, &stop)? != *node {
                return Err(NEW_NODE.into());
            }
        }
        if target.lan_tcp && identify(&settings, conn, &stop)?.binding != saved.binding {
            return Err(UNVERIFIED.into());
        }
    }
    saved.write(&device.id, true)?;
    match keyguard(&settings, &target, Some(&saved.password), &stop) {
        Some(0) => {
            saved.write(&device.id, false)?;
            Ok(())
        }
        Some(12) => {
            // 脚本确认尚未输入任何字符，保留下一次手动连接的解锁能力。
            saved.write(&device.id, false)?;
            Err("未能再次确认锁屏密码界面，本次未输入密码".into())
        }
        _ => Err(format!("未能确认手机已解锁。{PAUSED}")),
    }
}

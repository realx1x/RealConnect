use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use crate::model::{Connected, InterfaceIp, MdnsService, Settings};
use windows_sys::Win32::{Foundation::WAIT_TIMEOUT, System::Threading::WaitForSingleObject};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 构造 adb 命令行，统一走私有端口的本地 server，并隐藏控制台窗口
pub fn base_cmd(settings: &Settings) -> Command {
    let mut c = Command::new(&settings.adb_path);
    c.arg("-P").arg(settings.server_port.to_string());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

pub struct AdbOut {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl AdbOut {
    /// adb 的成功与否既看退出码，也看输出里的错误关键字
    pub fn ok_text(&self) -> String {
        if self.code != 0 {
            let msg = first_meaningful(&[self.stderr.as_str(), self.stdout.as_str()]);
            return format!("adb 返回错误（{}）：{}", self.code, msg);
        }
        let all = format!("{}{}", self.stdout, self.stderr);
        if all.to_lowercase().contains("error:") || all.contains("cannot connect") {
            let msg = first_meaningful(&[self.stderr.as_str(), self.stdout.as_str()]);
            return format!("adb 返回错误：{}", msg);
        }
        self.stdout.clone()
    }
}

fn first_meaningful(items: &[&str]) -> String {
    items
        .iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .map(|s| s.lines().next().unwrap_or("").trim().to_string())
        .unwrap_or_else(|| "未知错误".to_string())
}

pub fn run(settings: &Settings, args: &[&str]) -> Result<AdbOut, String> {
    run_with_cancel(settings, args, None)
}

pub fn run_with_cancel(
    settings: &Settings,
    args: &[&str],
    cancelled: Option<&dyn Fn() -> bool>,
) -> Result<AdbOut, String> {
    if settings.adb_path.trim().is_empty() {
        return Err("尚未配置 adb 路径，请在设置里指定".to_string());
    }
    let mut cmd = base_cmd(settings);
    cmd.args(args).stdin(Stdio::null());
    let out = match cancelled {
        Some(check) => cancellable_output(cmd, check, None),
        None => cmd.output(),
    }
    .map_err(|e| format!("无法执行 adb（{}）：{e}", settings.adb_path))?;
    Ok(AdbOut {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

// 仅终止本次连接创建的 adb 客户端，保留共享服务和设备监听进程。
pub(crate) fn cancellable_output(
    mut cmd: Command,
    cancelled: &dyn Fn() -> bool,
    input: Option<&str>,
) -> io::Result<Output> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let Some(line) = input {
        if let Err(err) = writeln!(child.stdin.take().unwrap(), "{line}") {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
    }
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    // 并行读完两个管道，避免输出较多时子进程阻塞在写入上。
    let status = std::thread::scope(|scope| -> io::Result<_> {
        let read_out = scope.spawn(|| stdout.read_to_end(&mut out));
        let read_err = scope.spawn(|| stderr.read_to_end(&mut err));
        // 子进程结束即唤醒，只有仍在运行时才每 40 ms 检查一次取消。
        while unsafe { WaitForSingleObject(child.as_raw_handle(), 40) } == WAIT_TIMEOUT {
            if cancelled() {
                let _ = child.kill();
                break;
            }
        }
        let status = child.wait()?;
        read_out.join().unwrap()?;
        read_err.join().unwrap()?;
        Ok(status)
    })?;
    Ok(Output { status, stdout: out, stderr: err })
}

#[derive(Default)]
pub struct VersionCache {
    // 仅复用同一个可执行文件的成功结果，路径或文件变化后重新读取。
    entry: Mutex<Option<(String, SystemTime, u64, String)>>,
}

impl VersionCache {
    pub fn get(&self, settings: &Settings) -> (String, Option<String>) {
        let path = &settings.adb_path;
        let stamp = std::fs::metadata(path)
            .ok()
            .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
        let mut entry = self.entry.lock().unwrap();
        if let Some((cached_path, modified, size, value)) = entry.as_ref() {
            if cached_path == path && stamp == Some((*modified, *size)) {
                return (value.clone(), None);
            }
        }
        let (value, error) = version(settings);
        *entry = stamp
            .filter(|_| error.is_none())
            .map(|(modified, size)| (path.clone(), modified, size, value.clone()));
        (value, error)
    }
}

fn version(settings: &Settings) -> (String, Option<String>) {
    if settings.adb_path.trim().is_empty() {
        return ("未配置".to_string(), Some("尚未配置 adb 路径".to_string()));
    }
    match run(settings, &["version"]) {
        Ok(o) if o.code == 0 => {
            // 输出形如 `Version 37.0.0-14910828`，只取数字版本
            let full = o
                .stdout
                .lines()
                .find(|l| l.trim_start().starts_with("Version"))
                .map(|l| l.trim_start().trim_start_matches("Version").trim().to_string())
                .unwrap_or_default();
            let short = full.split('-').next().unwrap_or("").trim().to_string();
            if short.is_empty() {
                ("adb".to_string(), None)
            } else {
                (short, None)
            }
        }
        Ok(o) => ("未知".to_string(), Some(o.ok_text())),
        Err(e) => ("未知".to_string(), Some(e)),
    }
}

/// 解析 `adb devices -l` / `track-devices -l` 的设备行
pub fn parse_devices(text: &str) -> Vec<Connected> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with('*')
            || line.starts_with("List of devices")
            || line.starts_with("adb server")
        {
            continue;
        }
        let mut fields = line.split_whitespace();
        let serial = match fields.next() {
            Some(s) => s.to_string(),
            None => continue,
        };
        // 跳过 daemon 提示之类的杂项
        if serial.contains("daemon") {
            continue;
        }
        let rest: Vec<&str> = fields.collect();
        let state = if line.contains("no permissions") {
            "no permissions".to_string()
        } else {
            rest.first().map(|s| s.to_string()).unwrap_or_default()
        };
        if state.is_empty() {
            continue;
        }

        let mut c = Connected {
            serial,
            state,
            ..Default::default()
        };
        for tok in &rest {
            if let Some((k, v)) = tok.split_once(':') {
                match k {
                    "model" => c.model = v.to_string(),
                    "product" => c.product = v.to_string(),
                    "device" => c.device = v.to_string(),
                    "transport_id" => c.transport_id = v.to_string(),
                    _ => {}
                }
            }
        }
        out.push(c);
    }
    out
}

pub fn devices(settings: &Settings) -> Result<Vec<Connected>, String> {
    let start = Instant::now();
    devices_with_cancel(settings, Some(&|| start.elapsed() > Duration::from_secs(15)))
}

pub fn devices_with_cancel(
    settings: &Settings,
    cancelled: Option<&dyn Fn() -> bool>,
) -> Result<Vec<Connected>, String> {
    let o = run_with_cancel(settings, &["devices", "-l"], cancelled)?;
    if o.code != 0 {
        return Err(o.ok_text());
    }
    Ok(parse_devices(&o.stdout))
}

pub fn connect(settings: &Settings, address: &str) -> Result<String, String> {
    let o = run(settings, &["connect", address])?;
    Ok(o.ok_text())
}

pub(crate) fn sync_stream(port: u16, serial: &str, timeout: Duration) -> io::Result<TcpStream> {
    let server = (Ipv4Addr::LOCALHOST, port).into();
    let mut stream = TcpStream::connect_timeout(&server, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.set_nodelay(true)?;

    let transport = format!("host:transport:{serial}");
    for service in [transport.as_str(), "sync:"] {
        let request = format!("{:04x}{service}", service.len());
        stream.write_all(request.as_bytes())?;
        let mut status = [0; 4];
        stream.read_exact(&mut status)?;
        if &status != b"OKAY" {
            return Err(io::Error::other("无法在所选设备上打开 ADB 文件传输通道"));
        }
    }
    Ok(stream)
}

/// 复用指定设备的 ADB 连接，只计一次只读请求的往返时间，排除建连和启动进程的耗时。
pub fn latency_ms(settings: &Settings, serial: &str) -> Option<f64> {
    let mut stream = sync_stream(settings.server_port, serial, Duration::from_millis(1500)).ok()?;

    // SYNC v1 的 STAT 请求只查询根目录属性，响应由标识和三个 32 位字段组成。
    let mut reply = [0; 16];
    let start = Instant::now();
    stream.write_all(b"STAT\x01\0\0\0/").ok()?;
    stream.read_exact(&mut reply).ok()?;
    let elapsed = start.elapsed();
    let _ = stream.write_all(b"QUIT\0\0\0\0");
    reply.starts_with(b"STAT").then_some(elapsed.as_secs_f64() * 1000.0)
}

pub fn disconnect(settings: &Settings, address: &str) -> Result<String, String> {
    let o = run(settings, &["disconnect", address])?;
    let message = o.ok_text();
    if o.code != 0 || message.starts_with("adb 返回错误") {
        return Err(message);
    }
    Ok(message)
}

/// 让设备的 adbd 重新监听 TCP 端口（替代 recover_port.bat）
pub fn tcpip(settings: &Settings, serial: &str, port: u16) -> Result<String, String> {
    tcpip_with_cancel(settings, ["-s", serial], port, None)
}

fn tcpip_with_cancel(
    settings: &Settings,
    selector: [&str; 2],
    port: u16,
    cancelled: Option<&dyn Fn() -> bool>,
) -> Result<String, String> {
    let p = port.to_string();
    let [flag, target] = selector;
    let o = run_with_cancel(settings, &[flag, target, "tcpip", &p], cancelled)?;
    let message = o.ok_text();
    if o.code != 0 || message.starts_with("adb 返回错误") {
        return Err(message);
    }
    Ok(message)
}

/// 切换一次端口，等待设备端重启，然后只重试连接。调用方负责核验手机身份。
pub fn enable_wireless_port(
    settings: &Settings,
    selector: [&str; 2],
    port: u16,
    target: &str,
    cancel: &dyn Fn() -> bool,
) -> Result<(), String> {
    let start = Instant::now();
    let expired = || cancel() || start.elapsed() >= Duration::from_secs(8);
    tcpip_with_cancel(settings, selector, port, Some(&expired))
        .map_err(|e| format!("开启无线端口 {port} 失败：{e}"))?;
    if !wait_delay(1600, cancel) || !wait_wireless(settings, target, 8000, cancel) {
        return Err(format!(
            "已发送端口切换命令，但无法重新连接 {target}。请检查手机网络和地址。"
        ));
    }
    Ok(())
}

/// 配对码和扫码口令均走标准输入，避免出现在进程命令行里。
pub fn pair(settings: &Settings, address: &str, code: &str) -> Result<String, String> {
    let mut cmd = base_cmd(settings);
    cmd.args(["pair", address]);
    let start = Instant::now();
    let expired = || start.elapsed() >= Duration::from_secs(20);
    let out = cancellable_output(cmd, &expired, Some(code))
        .map_err(|e| format!("无法执行 adb 配对：{e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let message = stdout.trim().trim_start_matches("Enter pairing code:").trim();
    if out.status.success() && message.starts_with("Successfully paired") {
        return Ok(message.to_string());
    }
    if expired() {
        return Err("配对超时，请确认手机与电脑在同一局域网后重新配对。".to_string());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let reason = first_meaningful(&[message, &stderr]);
    Err(format!("配对失败：{}", reason.replace(code, "******")))
}

pub fn has_pairing_guid(
    settings: &Settings,
    serial: &str,
    guid: &str,
    cancelled: &dyn Fn() -> bool,
) -> bool {
    run_with_cancel(
        settings,
        &["-s", serial, "shell", "getprop", "persist.adb.wifi.guid"],
        Some(cancelled),
    )
    .is_ok_and(|out| out.code == 0 && out.stdout.trim() == guid)
}

pub fn mdns_services(settings: &Settings) -> Result<Vec<MdnsService>, String> {
    mdns_services_with_cancel(settings, &|| false)
}

pub fn mdns_services_with_cancel(
    settings: &Settings,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<MdnsService>, String> {
    let start = Instant::now();
    let expired = || cancel() || start.elapsed() >= Duration::from_secs(6);
    let o = run_with_cancel(settings, &["mdns", "services"], Some(&expired))?;
    if o.code != 0 {
        return Err(o.ok_text());
    }
    let mut out = Vec::new();
    for raw in o.stdout.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("List of") || line.starts_with('*') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3 {
            let addr = parts[parts.len() - 1].to_string();
            if addr.parse::<std::net::SocketAddr>().is_ok() {
                out.push(MdnsService {
                    name: parts[0].to_string(),
                    service: parts[1].trim_end_matches('.').to_string(),
                    address: addr,
                });
            }
        }
    }
    Ok(out)
}

/// 读取设备各网卡 IPv4，用于开启无线连接后自动选地址
pub fn detect_ips(settings: &Settings, serial: &str) -> Result<Vec<InterfaceIp>, String> {
    let start = Instant::now();
    let o = run_with_cancel(
        settings,
        &["-s", serial, "shell", "ip", "-f", "inet", "addr", "show"],
        Some(&|| start.elapsed() > Duration::from_secs(15)),
    )?;
    if o.code != 0 && o.stdout.trim().is_empty() {
        return Err(o.ok_text());
    }
    Ok(parse_ips(&o.stdout))
}

fn parse_ips(text: &str) -> Vec<InterfaceIp> {
    let mut cur = "";
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_header = !line.starts_with(' ') && !line.starts_with('\t');
        if is_header {
            // 形如 `26: wlan0: <BROADCAST...>` 或 `18: rmnet_data2@rmnet_ipa0:`
            if let Some((_, rest)) = trimmed.split_once(": ") {
                let name = rest.split(':').next().unwrap_or("").trim();
                cur = name.split('@').next().unwrap_or("");
            }
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("inet ") {
            let ip = v.split('/').next().unwrap_or("").trim();
            if ip.is_empty() || ip.starts_with("127.") {
                continue;
            }
            let kind = classify(cur, ip);
            out.push(InterfaceIp {
                iface: cur.to_string(),
                ip: ip.to_string(),
                label: label_for(kind).to_string(),
                kind: kind.to_string(),
            });
        }
    }
    // wifi 优先（延迟最低），其次 Tailscale，再其它
    out.sort_by_key(|i| match i.kind.as_str() {
        "wifi" => 0,
        "tailscale" => 1,
        "ethernet" => 2,
        "cellular" => 3,
        _ => 4,
    });
    out
}

/// Tailscale 使用 100.64.0.0/10 的 CGNAT 段
fn is_cgnat(ip: &str) -> bool {
    let mut it = ip.split('.');
    let a: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let b: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    a == 100 && (64..=127).contains(&b)
}

fn classify(iface: &str, ip: &str) -> &'static str {
    if is_cgnat(ip) && (iface.starts_with("tun") || iface.starts_with("tailscale")) {
        "tailscale"
    } else if iface.starts_with("wlan") || iface.starts_with("swlan") || iface == "ap0" {
        "wifi"
    } else if iface.starts_with("tun")
        || iface.starts_with("wg")
        || iface.starts_with("tailscale")
        || iface.starts_with("ppp")
    {
        "vpn"
    } else if iface.starts_with("rmnet")
        || iface.starts_with("ccmni")
        || iface.starts_with("pdp")
        || iface.starts_with("clat")
    {
        "cellular"
    } else if iface.starts_with("eth") || iface.starts_with("rndis") {
        "ethernet"
    } else {
        "other"
    }
}

fn label_for(kind: &str) -> &'static str {
    match kind {
        "wifi" => "Wi-Fi",
        "tailscale" => "Tailscale",
        "vpn" => "VPN",
        "cellular" => "蜂窝",
        "ethernet" => "以太网",
        _ => "其它",
    }
}

pub fn connect_for_launch(settings: &Settings, address: &str, cancelled: &dyn Fn() -> bool) {
    // 以之后的设备状态为准，连接命令本身可能返回「已连接」等提示。
    let _ = run_with_cancel(settings, &["connect", address], Some(cancelled));
}

pub fn wait_delay(ms: u64, cancelled: &dyn Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(ms);
    while !cancelled() {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return true;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(40)));
    }
    false
}

/// 轮询等待设备进入 device 状态
pub fn wait_device(
    settings: &Settings,
    serial: &str,
    timeout_ms: u64,
    cancelled: &dyn Fn() -> bool,
) -> bool {
    let steps = timeout_ms / 400 + 1;
    for _ in 0..steps {
        if let Ok(list) = devices_with_cancel(settings, Some(cancelled)) {
            if list
                .iter()
                .any(|d| d.serial == serial && d.state == "device")
            {
                return true;
            }
        }
        if !wait_delay(400, cancelled) {
            break;
        }
    }
    false
}

/// adbd 重启后反复建立连接，直到目标无线地址恢复在线。
pub fn wait_wireless(
    settings: &Settings,
    address: &str,
    timeout_ms: u64,
    cancelled: &dyn Fn() -> bool,
) -> bool {
    let started = std::time::Instant::now();
    let timeout = std::time::Duration::from_millis(timeout_ms);
    let expired = || cancelled() || started.elapsed() >= timeout;
    while !expired() {
        connect_for_launch(settings, address, &expired);
        if wait_device(settings, address, 400, &expired) {
            return true;
        }
    }
    false
}

/// 优先使用应用内置工具，再探测常见安装位置。
pub fn autodetect(resource_dir: Option<PathBuf>) -> Settings {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = resource_dir {
        candidates.push(dir.join("resources").join("scrcpy"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.to_path_buf());
        }
    }
    for p in [
        r"D:\scrcpy-win64-v4.0",
        r"C:\scrcpy",
        r"C:\Tools\scrcpy",
        r"D:\Tools\scrcpy",
    ] {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(pf) = std::env::var("LOCALAPPDATA") {
        candidates.push(Path::new(&pf).join("scrcpy"));
    }

    for dir in &candidates {
        let adb = dir.join("adb.exe");
        let scrcpy = dir.join("scrcpy.exe");
        if adb.is_file() && scrcpy.is_file() {
            return Settings {
                adb_path: adb.to_string_lossy().to_string(),
                scrcpy_path: scrcpy.to_string_lossy().to_string(),
                ..Settings::default()
            };
        }
    }
    // 退而求其次：只有 adb
    let adb = PathBuf::from(r"C:\Android\platform-tools\adb.exe");
    Settings {
        adb_path: if adb.exists() {
            adb.to_string_lossy().to_string()
        } else {
            String::new()
        },
        scrcpy_path: String::new(),
        ..Settings::default()
    }
}

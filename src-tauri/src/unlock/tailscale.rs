use crate::adb;
use serde::Deserialize;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use windows_sys::{
    core::GUID,
    Win32::{Foundation::ERROR_INSUFFICIENT_BUFFER, NetworkManagement::IpHelper::*},
};

// Tailscale Windows 客户端的 tsconst.WintunInterfaceGUID，网卡名称可以被用户修改。
const TUNNEL: GUID = GUID::from_u128(0x37217669_42da_4657_a55b_0d995d328250);
const NO_ROUTE: &str = "未确认 ADB 连接经过 Tailscale，请检查电脑的 Tailscale 连接和设备地址";
const NO_STATUS: &str = "无法读取本机 Tailscale 状态，请确认已安装并连接 Windows 客户端";
const NO_PEER: &str = "未找到对应的在线 Tailscale 节点，请确认手机已连接并使用手机的 Tailscale IP";

#[derive(Deserialize)]
struct Status {
    #[serde(rename = "BackendState")]
    state: String,
    #[serde(rename = "TUN")]
    tun: bool,
    #[serde(rename = "TailscaleIPs")]
    local: Vec<IpAddr>,
    #[serde(rename = "Peer")]
    peers: HashMap<String, Peer>,
}

#[derive(Deserialize)]
struct Peer {
    #[serde(rename = "ID")]
    id: String,
    #[serde(rename = "TailscaleIPs")]
    ips: Option<Vec<IpAddr>>,
    #[serde(rename = "Online")]
    online: bool,
    #[serde(rename = "InNetworkMap")]
    in_map: bool,
    #[serde(rename = "Expired", default)]
    expired: bool,
}

pub(super) fn candidate(serial: &str) -> Option<Ipv4Addr> {
    let ip = serial.strip_suffix(":5555")?.parse::<Ipv4Addr>().ok()?;
    matches!(ip.octets(), [100, 64..=127, _, _]).then_some(ip)
}

fn routed_via_tailscale(ip: Ipv4Addr) -> bool {
    let mut luid = Default::default();
    let (mut tunnel, mut route) = (0, 0);
    // GetBestInterface 使用网络字节序的 IPv4 地址。只查询路由，不发送探测包。
    unsafe {
        ConvertInterfaceGuidToLuid(&TUNNEL, &mut luid) == 0
            && ConvertInterfaceLuidToIndex(&luid, &mut tunnel) == 0
            && GetBestInterface(u32::from_ne_bytes(ip.octets()), &mut route) == 0
            && route != 0
            && route == tunnel
    }
}

// 旧 TCP 会话可能在路由改变前建立。核对本地 ADB 服务进程已有连接的源地址。
fn adb_uses_tunnel(ip: Ipv4Addr, server_port: u16, local: &[IpAddr]) -> bool {
    let mut size = 0;
    if unsafe { GetTcpTable2(std::ptr::null_mut(), &mut size, 0) } != ERROR_INSUFFICIENT_BUFFER {
        return false;
    }
    // 给两次查询之间新建的连接留出空间。表头和 MIB_TCPROW2 均按 DWORD 对齐。
    let mut buf = vec![0u32; (size as usize).div_ceil(4) + 128];
    size = (buf.len() * 4) as u32;
    if unsafe { GetTcpTable2(buf.as_mut_ptr().cast(), &mut size, 0) } != 0 {
        return false;
    }
    // 表头是行数，后续每行只含 32 位整数。按缓冲区容量检查行数后再读取。
    let (_, rows, _) = unsafe { buf[1..].align_to::<MIB_TCPROW2>() };
    let Some(rows) = rows.get(..buf[0] as usize) else {
        return false;
    };
    let Some(server) = rows.iter().find(|r| {
        r.dwState == MIB_TCP_STATE_LISTEN as u32
            && u16::from_be(r.dwLocalPort as u16) == server_port
            && matches!(
                Ipv4Addr::from(r.dwLocalAddr.to_ne_bytes()),
                Ipv4Addr::LOCALHOST | Ipv4Addr::UNSPECIFIED
            )
    }) else {
        return false;
    };
    let mut found = false;
    for row in rows.iter().filter(|r| {
        r.dwOwningPid == server.dwOwningPid
            && r.dwState == MIB_TCP_STATE_ESTAB as u32
            && r.dwRemoteAddr.to_ne_bytes() == ip.octets()
            && u16::from_be(r.dwRemotePort as u16) == 5555
    }) {
        if !local.contains(&IpAddr::V4(row.dwLocalAddr.to_ne_bytes().into())) {
            return false;
        }
        found = true;
    }
    found
}

pub(super) fn verify(
    ip: Ipv4Addr,
    server_port: u16,
    cancel: &dyn Fn() -> bool,
) -> Result<String, &'static str> {
    if !routed_via_tailscale(ip) {
        return Err(NO_ROUTE);
    }
    // 只从 Windows 的安装目录调用客户端，不搜索工作目录或 PATH，也不记录状态输出。
    let dir = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(NO_STATUS)?;
    let mut cmd = Command::new(dir.join(r"Tailscale\tailscale.exe"));
    cmd.args(["status", "--json"])
        .creation_flags(0x0800_0000)
        .stdin(Stdio::null());
    let start = Instant::now();
    let stop = || cancel() || start.elapsed() >= Duration::from_secs(2);
    let out = adb::cancellable_output(cmd, &stop, None).map_err(|_| NO_STATUS)?;
    if !out.status.success() || stop() {
        return Err(NO_STATUS);
    }
    let status: Status = serde_json::from_slice(&out.stdout).map_err(|_| NO_STATUS)?;
    if status.state != "Running" || !status.tun {
        return Err(NO_STATUS);
    }
    let mut peers = status.peers.into_values().filter(|p| {
        p.in_map
            && p.ips
                .as_ref()
                .is_some_and(|ips| ips.contains(&IpAddr::V4(ip)))
    });
    let peer = peers.next().ok_or(NO_PEER)?;
    if peers.next().is_some()
        || !peer.online
        || peer.expired
        || peer.id.is_empty()
        || peer.id.chars().any(char::is_whitespace)
    {
        return Err(NO_PEER);
    }
    if !adb_uses_tunnel(ip, server_port, &status.local) || !routed_via_tailscale(ip) {
        return Err(NO_ROUTE);
    }
    Ok(peer.id)
}

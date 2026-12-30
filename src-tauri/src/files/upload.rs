use crate::adb;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

// 两个入口都直接将 UTF-8 路径写入 ADB SYNC，长度按字节计算，不经过 Windows 命令行。
fn request(stream: &mut TcpStream, id: &[u8; 4], path: &str) -> io::Result<()> {
    if path.len() > 1024 {
        return Err(io::Error::other("手机端文件路径过长"));
    }
    stream.write_all(id)?;
    stream.write_all(&(path.len() as u32).to_le_bytes())?;
    stream.write_all(path.as_bytes())
}

// STAT 兼容旧版 Android，LST2 可返回完整的 64 位文件大小和错误码。
fn stat(stream: &mut TcpStream, path: &str, large: bool) -> io::Result<Option<(u32, u64)>> {
    let id = if large { b"LST2" } else { b"STAT" };
    request(stream, id, path)?;
    let mut reply = [0; 72];
    stream.read_exact(if large { &mut reply } else { &mut reply[..16] })?;
    if &reply[..4] != id {
        return Err(io::Error::other("手机未返回有效的文件信息"));
    }
    let word = |i: usize| u32::from_le_bytes(reply[i..i + 4].try_into().unwrap());
    if large {
        return match word(4) {
            0 => Ok(Some((
                word(24),
                u64::from_le_bytes(reply[40..48].try_into().unwrap()),
            ))),
            2 => Ok(None),
            code => Err(io::Error::other(format!(
                "手机无法查询文件（错误码 {code}）"
            ))),
        };
    }
    Ok((word(4) != 0).then(|| (word(4), u64::from(word(8)))))
}

pub(crate) enum Upload {
    Sent(String),
    Skipped(String),
}

pub(crate) fn send_file(
    port: u16,
    serial: &str,
    source: &Path,
    directory: &str,
    skip_existing: bool,
) -> io::Result<Upload> {
    let name = source
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| super::valid_name(s))
        .ok_or_else(|| io::Error::other("无效的文件名"))?;
    let target = format!("{}/{name}", directory.trim_end_matches('/'));
    let mut file = File::open(source)?;
    let meta = file.metadata()?;
    let large = meta.len() > u64::from(u32::MAX);
    let mut stream = adb::sync_stream(port, serial, Duration::from_secs(60))?;
    if let Some((mode, _)) = stat(&mut stream, &target, large)? {
        if skip_existing {
            return Ok(Upload::Skipped(target));
        }
        if mode & 0o170000 != 0o100000 {
            return Err(io::Error::other("手机端存在同名目录或链接"));
        }
    }

    // SEND 的末尾为十进制文件模式，DATA 每帧最多 64 KiB，DONE 携带修改时间。
    request(&mut stream, b"SEND", &format!("{target},{}", 0o100644))?;
    let mut frame = vec![0; 8 + 64 * 1024];
    frame[..4].copy_from_slice(b"DATA");
    loop {
        let n = file.read(&mut frame[8..])?;
        if n == 0 {
            break;
        }
        frame[4..8].copy_from_slice(&(n as u32).to_le_bytes());
        stream.write_all(&frame[..8 + n])?;
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default()
        .as_secs()
        .min(u32::MAX.into()) as u32;
    stream.write_all(b"DONE")?;
    stream.write_all(&modified.to_le_bytes())?;
    let mut reply = [0; 8];
    stream.read_exact(&mut reply)?;
    match &reply[..4] {
        b"OKAY" => {}
        b"FAIL" => {
            let n = u32::from_le_bytes(reply[4..].try_into().unwrap()) as usize;
            let msg = &mut frame[..n.min(4096)];
            stream.read_exact(msg)?;
            return Err(io::Error::other(String::from_utf8_lossy(msg).into_owned()));
        }
        _ => return Err(io::Error::other("手机未确认收到文件")),
    }
    let remote = stat(&mut stream, &target, large)?;
    let _ = stream.write_all(b"QUIT\0\0\0\0");
    match remote {
        Some((mode, size)) if mode & 0o170000 == 0o100000 && size == meta.len() => {
            Ok(Upload::Sent(target))
        }
        _ => Err(io::Error::other(format!(
            "手机端文件名或大小与原文件不符：{target}"
        ))),
    }
}

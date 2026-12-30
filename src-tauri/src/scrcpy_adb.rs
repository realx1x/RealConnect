//! scrcpy 拖放普通文件时复用「发送文件」的 UTF-8 上传和校验逻辑。

use std::env;
use std::ffi::OsStr;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{self, Child, Command, Stdio};
use windows_sys::Win32::Foundation::ERROR_INVALID_HANDLE;
use windows_sys::Win32::System::{JobObjects::*, Threading::CREATE_NO_WINDOW};

const REAL_ADB: &str = "REALCONNECT_SCRCPY_ADB";
const PUSH_DIR: &str = "REALCONNECT_SCRCPY_PUSH_DIR";

pub fn configure(cmd: &mut Command, adb: &str, args: &[String]) -> Result<(), String> {
    let exe = env::current_exe().map_err(|e| format!("无法定位 RealConnect：{e}"))?;
    if Path::new(adb) == exe {
        return Err("请将 ADB 路径设为 adb.exe".into());
    }
    let dir = args
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, arg)| {
            if arg == "--push-target" {
                args.get(i + 1).map(String::as_str)
            } else {
                arg.strip_prefix("--push-target=")
            }
        })
        .unwrap_or("/sdcard/Download/");
    cmd.env("ADB", exe).env(REAL_ADB, adb).env(PUSH_DIR, dir);
    Ok(())
}

// scrcpy 取消命令时会终止转发进程。让 adb 客户端一起退出，保留其启动的共享服务。
fn track_client(child: &Child) -> Option<OwnedHandle> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if handle.is_null() {
            return None;
        }
        let job = OwnedHandle::from_raw_handle(handle);
        if SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(handle, child.as_raw_handle()) == 0
        {
            return None;
        }
        Some(job)
    }
}

fn forward(adb: &OsStr, dir: &OsStr) -> io::Result<i32> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    // 只接管拖放的普通文件。上传 scrcpy 服务端、安装 APK 等仍交给原 adb。
    if let [flag, serial, action, source, target] = args.as_slice() {
        let path = Path::new(source);
        if flag == "-s" && action == "push" && target == dir && !dir.is_empty() && path.is_file() {
            let port = env::var("ANDROID_ADB_SERVER_PORT")
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| io::Error::other("未指定 ADB 服务端口"))?;
            let serial = serial
                .to_str()
                .ok_or_else(|| io::Error::other("无效的设备序列号"))?;
            let dir = dir
                .to_str()
                .ok_or_else(|| io::Error::other("无效的接收目录"))?;
            crate::files::send_file(port, serial, path, dir, false)?;
            return Ok(0);
        }
    }
    let mut cmd = Command::new(adb);
    cmd.args(args)
        .env_remove(REAL_ADB)
        .env_remove(PUSH_DIR)
        .env("ADB", adb)
        .creation_flags(CREATE_NO_WINDOW);
    // scrcpy 读取设备列表时可能只继承 stdout 管道，stderr 句柄无效。
    let mut child = match cmd.spawn() {
        Err(e) if e.raw_os_error() == Some(ERROR_INVALID_HANDLE as i32) => {
            cmd.stderr(Stdio::null()).spawn()?
        }
        result => result?,
    };
    let _job = track_client(&child);
    Ok(child.wait()?.code().unwrap_or(1))
}

// 仅 scrcpy 子进程带有这两个标记，在创建任何 Tauri 窗口前完成转发。
pub fn run_if_requested() {
    if let (Some(adb), Some(dir)) = (env::var_os(REAL_ADB), env::var_os(PUSH_DIR)) {
        process::exit(forward(&adb, &dir).unwrap_or_else(|e| {
            eprintln!("无法执行 adb：{e}");
            1
        }));
    }
}

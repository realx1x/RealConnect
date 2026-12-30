use std::path::Path;
use std::process::{Child, Command, Stdio};

use crate::model::{Device, Settings};

pub struct ScrcpyProc {
    pub child: Child,
    pub serial: String,
}

impl ScrcpyProc {
    // 请求 SDL 正常退出，给录制器留出写完文件索引的时间。
    pub fn request_close(&self) {
        use windows_sys::Win32::{
            Foundation::{HWND, LPARAM},
            UI::WindowsAndMessaging::*,
        };
        unsafe extern "system" fn close_window(hwnd: HWND, pid: LPARAM) -> i32 {
            let mut owner = 0;
            GetWindowThreadProcessId(hwnd, &mut owner);
            if owner == pid as u32 && IsWindowVisible(hwnd) != 0 {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            1
        }
        unsafe {
            EnumWindows(Some(close_window), self.child.id() as LPARAM);
        }
    }

    pub fn stop(mut self) {
        self.request_close();
        for step in 0..40 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            if step == 12 {
                self.request_close();
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 整机镜像和独立应用共用同一份设备档案。
fn profile_args(device: &Device, title: &str) -> Vec<String> {
    let o = &device.options;
    let mut a = vec![
        format!("--serial={}", device.serial),
        format!("--window-title={title}"),
    ];
    if o.max_size > 0 {
        a.push(format!("--max-size={}", o.max_size));
    }
    if o.max_fps > 0 {
        a.push(format!("--max-fps={}", o.max_fps));
    }
    if !o.bit_rate.trim().is_empty() {
        a.push(format!("--video-bit-rate={}", o.bit_rate.trim()));
    }
    if !o.codec.trim().is_empty() {
        a.push(format!("--video-codec={}", o.codec.trim()));
    }
    if o.no_audio {
        a.push("--no-audio".to_string());
    }
    if o.stay_awake {
        a.push("--stay-awake".to_string());
    }
    if o.turn_screen_off {
        a.push("--turn-screen-off".to_string());
    }
    a
}

pub fn build_args(device: &Device) -> Vec<String> {
    let mut args = profile_args(device, &device.name);
    args.extend(
        device
            .options
            .extra_args
            .split_whitespace()
            .map(str::to_owned),
    );
    args
}

pub fn app_window_args(
    device: &Device,
    package: &str,
    allow_control: bool,
) -> Result<Vec<String>, String> {
    let title = format!("{} · {package}", device.name);
    let mut args = profile_args(device, &title);
    let mut display = "--new-display";
    let mut extra = device.options.extra_args.split_whitespace().peekable();
    while let Some(token) = extra.next() {
        let (flag, value) = token
            .split_once('=')
            .map_or((token, None), |(k, v)| (k, Some(v)));
        match flag {
            // 保留档案指定的虚拟屏幕尺寸和 DPI，只创建一个显示器。
            "--new-display" => display = token,
            "--no-control" | "-n" => {
                if !allow_control {
                    return Err("只读镜像无法启动指定应用，请确认本次允许控制".into());
                }
            }
            // 设备、标题和目标应用由当前选择决定，不能复用主镜像的录制文件。
            "--serial" | "-s" | "--window-title" | "--start-app" | "--display-id" | "--record"
            | "-r" | "--record-format" | "--video-source" => {
                if value.is_none() && extra.peek().is_some_and(|v| !v.starts_with('-')) {
                    extra.next();
                }
            }
            "--select-usb"
            | "-d"
            | "--select-tcpip"
            | "-e"
            | "--tcpip"
            | "--otg"
            | "--no-window"
            | "--no-video"
            | "--no-video-playback"
            | "--no-playback"
            | "-N" => {}
            // 短参数也允许把值直接接在选项后面，例如 -rfile.mkv。
            _ if token.starts_with("-r") || token.starts_with("-s") => {}
            _ => args.push(token.to_owned()),
        }
    }
    // --stay-awake 仅在接电时生效，独立窗口还需在电池供电时防止闲置休眠。
    let stay_awake = args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--stay-awake" | "-w"));
    if stay_awake && !args.iter().any(|arg| arg == "--keep-active") {
        args.push("--keep-active".to_owned());
    }
    args.push(display.to_owned());
    args.push(format!("--start-app={package}"));
    Ok(args)
}

pub fn command(settings: &Settings) -> Result<Command, String> {
    if settings.scrcpy_path.trim().is_empty() {
        return Err("尚未配置 scrcpy 路径，请在设置里指定".to_string());
    }
    let mut cmd = Command::new(&settings.scrcpy_path);
    cmd.env("ANDROID_ADB_SERVER_PORT", settings.server_port.to_string())
        // 强制 scrcpy 使用我们指定的 adb，避免命中 PATH 上别的版本
        .env("ADB", &settings.adb_path)
        .stdin(Stdio::null());
    // 使用与所选客户端配套的服务端，避免外部环境变量指向其它版本。
    if let Some(dir) = Path::new(&settings.scrcpy_path).parent() {
        let server = dir.join("scrcpy-server");
        if server.is_file() {
            cmd.env("SCRCPY_SERVER_PATH", server);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    Ok(cmd)
}

pub fn spawn(
    settings: &Settings,
    device: &Device,
    args: Vec<String>,
) -> Result<ScrcpyProc, String> {
    let mut cmd = command(settings)?;
    #[cfg(windows)]
    if !args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--no-control" | "-n" | "--no-window" | "--otg"
        )
    }) {
        crate::scrcpy_adb::configure(&mut cmd, &settings.adb_path, &args)?;
    }
    let child = cmd
        .args(args)
        .spawn()
        .map_err(|e| format!("无法启动 scrcpy（{}）：{e}", settings.scrcpy_path))?;
    Ok(ScrcpyProc {
        child,
        serial: device.serial.clone(),
    })
}

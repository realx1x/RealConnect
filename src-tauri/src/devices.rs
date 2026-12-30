use crate::{adb, device_of, model::*, scrcpy, settings_of, snapshot, timestamp, AppState};
use serde::Serialize;
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};

pub(crate) fn shell(settings: &Settings, serial: &str, script: &str) -> Result<String, String> {
    let start = Instant::now();
    let timeout = || start.elapsed() > Duration::from_secs(15);
    let out = adb::run_with_cancel(
        settings,
        &["-s", serial, "shell", "-T", script],
        Some(&timeout),
    )?;
    if timeout() {
        return Err("设备响应超时".into());
    }
    if out.code != 0 {
        return Err(out.ok_text());
    }
    Ok(out.stdout)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub(crate) percent: Option<u32>,
    pub(crate) charging: String,
    pub(crate) temperature: Option<f32>,
    pub(crate) android: String,
    pub(crate) model: String,
    pub(crate) total_kib: Option<u64>,
    pub(crate) free_kib: Option<u64>,
}

pub(crate) const INFO_QUERY: &str =
    "getprop ro.build.version.release; getprop ro.product.model; dumpsys battery; df -k /data";

#[tauri::command]
pub async fn device_info(app: AppHandle, id: String) -> Result<DeviceInfo, String> {
    let raw = crate::device_query(move || {
        let device = device_of(&app, &id)?;
        shell(&settings_of(&app), &device.serial, INFO_QUERY)
    })
    .await?;
    Ok(parse_info(&raw))
}

pub(crate) fn parse_info(raw: &str) -> DeviceInfo {
    let mut lines = raw.lines();
    let android = lines.next().unwrap_or("").trim().to_owned();
    let model = lines.next().unwrap_or("").trim().to_owned();
    let battery = |key: &str| -> Option<i32> {
        raw.lines().find_map(|line| {
            let (label, value) = line.trim().split_once(':')?;
            if label == key {
                value.trim().parse().ok()
            } else {
                None
            }
        })
    };
    let percent = battery("level").filter(|n| *n >= 0).map(|n| {
        (100.0 * n as f64 / battery("scale").unwrap_or(100).max(1) as f64)
            .round()
            .min(100.0) as u32
    });
    let charging = match battery("status") {
        Some(2) => "充电中",
        Some(3) => "放电中",
        Some(4) => "未充电",
        Some(5) => "已充满",
        _ => "",
    }
    .to_owned();
    let disk: Vec<_> = lines
        .rev()
        .find(|line| line.split_whitespace().last() == Some("/data"))
        .unwrap_or("")
        .split_whitespace()
        .collect();
    DeviceInfo {
        percent,
        charging,
        android,
        model,
        temperature: battery("temperature").map(|t| t as f32 / 10.0),
        total_kib: disk.get(1).and_then(|n| n.parse().ok()),
        free_kib: disk.get(3).and_then(|n| n.parse().ok()),
    }
}

fn capture_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let path = app
        .path()
        .picture_dir()
        .map_err(|e| e.to_string())?
        .join("RealConnect");
    fs::create_dir_all(&path).map_err(|e| format!("无法创建媒体目录：{e}"))?;
    Ok(path)
}

#[tauri::command(async)]
pub fn open_captures(app: AppHandle) -> Result<(), String> {
    std::process::Command::new("explorer.exe")
        .arg(capture_dir(&app)?)
        .spawn()
        .map_err(|e| format!("无法打开目录：{e}"))?;
    Ok(())
}

#[tauri::command(async)]
pub fn screenshot(app: AppHandle, id: String) -> Result<String, String> {
    let device = device_of(&app, &id)?;
    let out = adb::base_cmd(&settings_of(&app))
        .args(["-s", &device.serial, "exec-out", "screencap", "-p"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() || !out.stdout.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(format!(
            "截图失败，请检查设备状态。{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let path = capture_dir(&app)?.join(format!("截图-{}.png", timestamp()));
    fs::write(&path, out.stdout).map_err(|e| format!("无法保存截图：{e}"))?;
    Ok(path.display().to_string())
}

#[tauri::command(async)]
pub fn set_recording(app: AppHandle, id: String, start: bool) -> Result<Snapshot, String> {
    let device = device_of(&app, &id)?;
    let settings = settings_of(&app);
    let state = app.state::<AppState>();
    if start {
        let path = capture_dir(&app)?.join(format!("录屏-{}.mkv", timestamp()));
        // 独立预览进程可随时关闭，避免切断用户正在控制的主镜像。
        let args = vec![
            format!("--serial={}", device.serial),
            format!("--window-title=录屏 · {}", device.name),
            "--no-control".into(),
            "--no-audio".into(),
            "--window-width=360".into(),
            format!("--record={}", path.display()),
        ];
        let mut sessions = state.sessions.lock().unwrap();
        if sessions.pending.contains_key(&id) || sessions.recordings.contains_key(&id) {
            return Err("该设备正在连接或录屏".into());
        }
        sessions
            .recordings
            .insert(id, (scrcpy::spawn(&settings, &device, args)?, path));
    } else {
        // 预览可能还没有创建窗口。重复发送正常关闭请求，由监听器验证退出结果。
        let pid = state
            .sessions
            .lock()
            .unwrap()
            .recordings
            .get(&id)
            .map(|(proc, _)| proc.child.id())
            .ok_or("录屏已结束")?;
        for _ in 0..24 {
            {
                let sessions = state.sessions.lock().unwrap();
                let Some((proc, _)) = sessions.recordings.get(&id) else {
                    break;
                };
                if proc.child.id() != pid {
                    break;
                }
                proc.request_close();
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        if state
            .sessions
            .lock()
            .unwrap()
            .recordings
            .get(&id)
            .is_some_and(|(p, _)| p.child.id() == pid)
        {
            return Err("录屏仍在运行，请关闭录屏预览窗口完成保存".into());
        }
    }
    Ok(snapshot(&app))
}

pub(crate) fn package_valid(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'_')
}

#[derive(Clone, Serialize)]
pub struct PhoneApp {
    pub(crate) name: String,
    pub(crate) package: String,
    pub(crate) system: bool,
}

#[tauri::command(async)]
pub fn list_apps(app: AppHandle, id: String) -> Result<Vec<PhoneApp>, String> {
    let device = device_of(&app, &id)?;
    let settings = settings_of(&app);
    let result = scrcpy::command(&settings)?
        .args([format!("--serial={}", device.serial), "--list-apps".into()])
        .output()
        .map_err(|e| format!("无法读取应用：{e}"))?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let mut apps = parse_apps(&text);
    if apps.is_empty() {
        // 兼容没有 --list-apps 或使用不同输出格式的自定义 scrcpy。
        for line in shell(&settings, &device.serial, "pm list packages")?.lines() {
            if let Some(package) = line
                .trim()
                .strip_prefix("package:")
                .filter(|p| package_valid(p))
            {
                apps.push(PhoneApp {
                    name: package.to_owned(),
                    package: package.to_owned(),
                    system: false,
                });
            }
        }
    }
    apps.sort_by(|a, b| (a.system, &a.name).cmp(&(b.system, &b.name)));
    if apps.is_empty() {
        return Err("未能获取手机应用列表".into());
    }
    Ok(apps)
}

pub(crate) fn parse_apps(text: &str) -> Vec<PhoneApp> {
    let mut apps = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let line = line.trim_start();
        let Some(entry) = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")) else {
            continue;
        };
        let (name, package) = if let Some(next) = lines.peek().filter(|s| {
            s.starts_with("                                 ") && package_valid(s.trim())
        }) {
            let pair = (entry, next.trim());
            lines.next();
            pair
        } else {
            let Some(pair) = entry.rsplit_once(' ') else {
                continue;
            };
            pair
        };
        if package_valid(package) {
            apps.push(PhoneApp {
                name: name.trim().to_owned(),
                package: package.to_owned(),
                system: line.starts_with('*'),
            });
        }
    }
    apps
}

#[derive(Serialize)]
pub struct PhoneAppResult {
    snapshot: Snapshot,
    warning: Option<String>,
}

#[tauri::command(async)]
pub fn phone_app(
    app: AppHandle,
    id: String,
    package: String,
    action: String,
    allow_control: Option<bool>,
) -> Result<PhoneAppResult, String> {
    if !package_valid(&package) {
        return Err("应用包名无效".into());
    }
    let device = device_of(&app, &id)?;
    let settings = settings_of(&app);
    let state = app.state::<AppState>();
    let mut warning = None;
    match action.as_str() {
        "launch" => {
            crate::ai::interrupt(&app, Some(&id), "已切换为手动启动应用");
            let out = shell(&settings, &device.serial,
                &format!("am start -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -p {package} 2>&1"))?;
            if out.contains("Error") || out.contains("Exception") {
                return Err(format!("该应用无法直接启动。{}", out.trim()));
            }
        }
        "window" => {
            let args = scrcpy::app_window_args(&device, &package, allow_control.unwrap_or(false))?;
            warning = crate::sessions::open_app_window(&app, &settings, &device, &package, args)?;
        }
        "close" => {
            let proc = state.sessions.lock().unwrap().apps.remove(&(id, package));
            if let Some(proc) = proc {
                proc.stop();
            }
        }
        _ => return Err("不支持的应用操作".into()),
    }
    Ok(PhoneAppResult {
        snapshot: snapshot(&app),
        warning,
    })
}

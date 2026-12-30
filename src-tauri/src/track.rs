use std::io::{BufReader, Read};
use std::process::{Child, Stdio};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};

use crate::adb;
use crate::model::{Connected, Settings};
use crate::AppState;

const LOG_LIMIT: u64 = 256 * 1024;

/// 轻量诊断日志，写入 %APPDATA%\com.reallab.realconnect\track.log
pub fn diag(msg: &str) {
    use std::io::Write;
    let Ok(dir) = std::env::var("APPDATA") else {
        return;
    };
    let p = std::path::Path::new(&dir)
        .join("com.reallab.realconnect")
        .join("track.log");
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // 超过上限直接重开，避免无限增长
    if let Ok(meta) = std::fs::metadata(&p) {
        if meta.len() > LOG_LIMIT {
            let _ = std::fs::remove_file(&p);
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{now}] {msg}");
    }
}

#[derive(Default)]
pub struct Tracker {
    generation: u64,
    child: Option<Child>,
    pub connections: Vec<Connected>,
    revision: u64,
}

impl Tracker {
    fn update(&mut self, app: &AppHandle, list: &[Connected]) {
        if self.connections != list {
            crate::ai::connections(app, list);
            self.connections = list.to_vec();
            self.revision += 1;
            let _ = app.emit("devices-changed", list);
        }
    }

    pub fn stop(&mut self) {
        self.generation += 1;
        self.revision += 1;
        // 关闭自己的监听客户端，让阻塞在 read_frame 的旧线程立即退出。
        if let Some(mut child) = self.child.take() {
            if child.kill().is_ok() {
                let _ = child.wait();
            }
        }
    }
}

pub fn refresh(app: &AppHandle) -> Result<Vec<Connected>, String> {
    let state = app.state::<AppState>();
    let revision = state.tracker.lock().unwrap().revision;
    let list = adb::devices(&crate::settings_of(app))?;
    let mut tracker = state.tracker.lock().unwrap();
    // 查询期间收到更新时以新的监听结果为准，避免旧列表覆盖刚上线的设备。
    if tracker.revision != revision {
        return Ok(tracker.connections.clone());
    }
    tracker.update(app, &list);
    Ok(list)
}

/// 常驻读取 `adb track-devices`，更换工具或端口时只保留一份监听。
pub fn start(app: AppHandle, settings: Settings) {
    let mine = {
        let state = app.state::<AppState>();
        let mut tracker = state.tracker.lock().unwrap();
        tracker.stop();
        tracker.update(&app, &[]);
        tracker.generation
    };
    if settings.adb_path.trim().is_empty() {
        return;
    }
    diag(&format!("track start gen={mine}"));

    std::thread::spawn(move || loop {
        let state = app.state::<AppState>();
        if state.tracker.lock().unwrap().generation != mine {
            return;
        }

        let spawned = {
            let mut cmd = adb::base_cmd(&settings);
            cmd.args(["track-devices", "-l"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        };

        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                diag(&format!("spawn failed: {e}"));
                let _ = app.emit("track-error", format!("无法启动 adb track-devices：{e}"));
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };

        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut err = child.stderr.take().unwrap();
        {
            let mut tracker = state.tracker.lock().unwrap();
            if tracker.generation != mine {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            tracker.child = Some(child);
        }

        // stderr 单独线程读走，否则缓冲区写满会让 adb 阻塞
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                diag(&format!(
                    "adb stderr: {}",
                    String::from_utf8_lossy(&buf[..n]).trim()
                ));
            }
        });

        loop {
            let frame = read_frame(&mut stdout);
            let mut tracker = state.tracker.lock().unwrap();
            if tracker.generation != mine {
                return;
            }
            match frame {
                Ok(payload) => tracker.update(&app, &adb::parse_devices(&payload)),
                Err(e) => {
                    crate::ai::interrupt(&app, None, "ADB 监听中断，旧授权已失效");
                    let child = tracker.child.take();
                    drop(tracker);
                    if let Some(mut child) = child {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    diag(&format!("frame error: {e}"));
                    break;
                }
            }
        }
        let _ = app.emit("track-restarting", ());
        std::thread::sleep(Duration::from_millis(1200));
    });
}

/// track-devices 的帧格式：4 位十六进制长度前缀 + UTF-8 载荷
fn read_frame(reader: &mut impl Read) -> std::io::Result<String> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let hex = std::str::from_utf8(&len_buf)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "长度前缀非文本"))?;
    let n = usize::from_str_radix(hex, 16)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "长度前缀非十六进制"))?;
    let mut buf = vec![0u8; n];
    reader.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

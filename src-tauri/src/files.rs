use crate::{adb, device_of, devices::shell, model::Settings, settings_of};
use rfd::FileDialog;
use serde::Serialize;
use std::path::Path;
use tauri::AppHandle;

mod upload;
pub(crate) use upload::send_file;
use upload::Upload;

#[derive(Serialize)]
pub struct Entry {
    name: String,
    directory: bool,
}

fn valid_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', '\0', '\r', '\n'])
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn remote(folder: &str) -> Result<String, String> {
    if folder.is_empty() {
        return Ok("/sdcard".into());
    }
    if !folder.split('/').all(valid_name) {
        return Err("目录名称无效".into());
    }
    Ok(format!("/sdcard/{folder}"))
}

#[tauri::command(async)]
pub fn list_files(app: AppHandle, id: String, folder: String) -> Result<Vec<Entry>, String> {
    let path = remote(&folder)?;
    // 用 NUL 分隔条目，保留带空格、中文和引号的文件名。
    let script = format!(
        r#"cd {} || exit 1
[ -r . ] || exit 1
for f in ./* ./.[!.]* ./..?*; do
  [ -L "$f" ] && continue
  if [ -d "$f" ]; then printf 'd%s\000' "${{f#./}}"
  elif [ -f "$f" ]; then printf 'f%s\000' "${{f#./}}"
  fi
done"#,
        quote(&path)
    );
    let raw = shell(&settings_of(&app), &device_of(&app, &id)?.serial, &script)?;
    let mut entries = Vec::new();
    for value in raw.split('\0') {
        let Some(name) = value.get(1..).filter(|n| valid_name(n)) else {
            continue;
        };
        entries.push(Entry {
            name: name.into(),
            directory: value.starts_with('d'),
        });
    }
    entries.sort_by(|a, b| (!a.directory, &a.name).cmp(&(!b.directory, &b.name)));
    Ok(entries)
}

fn download(settings: &Settings, serial: &str, path: &Path, phone: &str) -> Result<(), String> {
    let out = adb::base_cmd(settings)
        .args(["-s", serial, "pull", phone])
        .arg(path)
        .output()
        .map_err(|e| format!("无法启动传输：{e}"))?;
    if !out.status.success() {
        return Err(format!(
            "传输失败：{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        ));
    }
    Ok(())
}

#[tauri::command]
pub async fn transfer(
    app: AppHandle,
    id: String,
    folder: String,
    name: Option<String>,
) -> Result<Option<String>, String> {
    let path = remote(&folder)?;
    let serial = device_of(&app, &id)?.serial;
    let settings = settings_of(&app);
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(name) = name {
            if !valid_name(&name) {
                return Err("文件名无效".into());
            }
            let safe_name = name.replace([':', '*', '?', '"', '<', '>', '|'], "_");
            let Some(target) = FileDialog::new()
                .set_title("保存到电脑")
                .set_file_name(&safe_name)
                .save_file()
            else {
                return Ok(None);
            };
            let temp = tempfile::NamedTempFile::new_in(target.parent().ok_or("目录无效")?)
                .map_err(|e| format!("无法创建文件：{e}"))?
                .into_temp_path();
            download(&settings, &serial, &temp, &format!("{path}/{name}"))?;
            temp.persist(&target)
                .map_err(|e| format!("保存失败：{e}"))?;
            Ok(Some(format!("已下载到 {}", target.display())))
        } else {
            let Some(files) = FileDialog::new().set_title("发送文件到手机").pick_files()
            else {
                return Ok(None);
            };
            let mut count = 0;
            let mut skipped = 0;
            for source in &files {
                let sent = send_file(settings.server_port, &serial, source, &path, true)
                    .map_err(|e| format!("发送 {} 失败：{e}", source.display()))?;
                match sent {
                    Upload::Sent(target) if files.len() == 1 => {
                        return Ok(Some(format!("已发送并核对文件名和大小：{target}")));
                    }
                    Upload::Skipped(target) if files.len() == 1 => {
                        return Ok(Some(format!("手机上已存在同名文件，已跳过：{target}")));
                    }
                    Upload::Sent(_) => count += 1,
                    Upload::Skipped(_) => skipped += 1,
                }
            }
            Ok(Some(format!(
                "已发送 {count} 个文件到 {path}，跳过 {skipped} 个同名文件"
            )))
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

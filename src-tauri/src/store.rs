use std::fs;
use std::io::Write;
use std::path::PathBuf;

use tauri::{AppHandle, Manager};

use crate::model::Store;

pub fn store_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法定位应用数据目录：{e}"))?;
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建应用数据目录：{e}"))?;
    Ok(dir.join("realconnect.json"))
}

pub fn load(app: &AppHandle) -> Result<Store, String> {
    let path = store_path(app)?;
    match fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(store) => Ok(store),
            Err(_) => {
                let backup = path.with_extension(format!("invalid-{}.json", crate::timestamp()));
                fs::copy(&path, &backup).map_err(|e| format!("备份损坏的档案失败：{e}"))?;
                rfd::MessageDialog::new()
                    .set_title("设备档案无法读取")
                    .set_description(format!(
                        "原始文件已备份到 {}。可在设置里导入之前导出的档案。",
                        backup.display()
                    ))
                    .show();
                Ok(Store::default())
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
        Err(e) => Err(format!("读取设备档案失败：{e}")),
    }
}

pub fn save(app: &AppHandle, store: &Store) -> Result<(), String> {
    let path = store_path(app)?;
    let text =
        serde_json::to_string_pretty(store).map_err(|e| format!("序列化设备档案失败：{e}"))?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())
        .map_err(|e| format!("创建档案临时文件失败：{e}"))?;
    file.write_all(text.as_bytes())
        .and_then(|_| file.as_file().sync_all())
        .map_err(|e| format!("写入设备档案失败：{e}"))?;
    file.persist(path)
        .map_err(|e| format!("保存设备档案失败：{e}"))?;
    Ok(())
}

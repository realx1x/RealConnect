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
        Ok(text) => match serde_json::from_str::<Store>(&text) {
            Ok(store) => Ok(migrate(store)),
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

// 旧版单模型配置迁移为第一个模型档案（id=default，沿用原凭据 RealConnect/AI/default）。
fn migrate(mut store: Store) -> Store {
    if store.ai_profiles.is_empty() && !store.ai.is_null() {
        if let Ok(mut profile) =
            serde_json::from_value::<crate::ai::Config>(store.ai.take())
        {
            if !profile.base_url.is_empty() {
                profile.id = "default".into();
                if profile.name.trim().is_empty() {
                    profile.name = if profile.model.trim().is_empty() {
                        "默认模型".into()
                    } else {
                        profile.model.clone()
                    };
                }
                store.ai_profiles.push(profile);
            }
        }
        store.ai = serde_json::Value::Null;
    }
    for profile in &mut store.ai_profiles {
        if profile.reasoning_effort.is_empty() {
            profile.reasoning_effort = "none".into();
        }
    }
    store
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

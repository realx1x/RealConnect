use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tauri_utils::{config::parse, platform::Target, resources::ResourcePaths};

fn main() {
    if matches!(env::var("CARGO_CFG_TARGET_OS").as_deref(), Ok("windows")) && tauri_build::is_dev()
    {
        skip_unchanged_scrcpy_resources().expect("无法检查开发构建中的 scrcpy 资源");
    }
    tauri_build::build()
}

fn skip_unchanged_scrcpy_resources() -> Result<(), Box<dyn Error>> {
    let mut overrides: Value = match env::var("TAURI_CONFIG") {
        Ok(value) => serde_json::from_str(&value)?,
        Err(env::VarError::NotPresent) => json!({}),
        Err(error) => return Err(error.into()),
    };
    let (mut config, _) = parse::read_from(Target::Windows, Path::new("."))?;
    json_patch::merge(&mut config, &overrides);
    let Some(resources) = config
        .pointer("/bundle/resources")
        .filter(|value| value.is_array())
    else {
        return Ok(());
    };
    let patterns: Vec<String> = serde_json::from_value(resources.clone())?;

    // 与 Tauri 一样，从 OUT_DIR 向上找到 Cargo 的构建输出目录。
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("缺少 OUT_DIR")?);
    let target_dir = out_dir
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
        .ok_or("无法从 OUT_DIR 定位构建输出目录")?;

    let mut resources = ResourcePaths::new(&patterns, true).iter();
    let mut files_to_copy = Vec::new();
    let mut skipped = false;
    for resource in resources.by_ref() {
        let resource = resource?;
        if resource.target().starts_with("resources/scrcpy")
            && same_contents(resource.path(), &target_dir.join(resource.target()))
        {
            skipped = true;
        } else {
            files_to_copy.push(resource.path().to_owned());
        }
    }
    if skipped {
        // 保留对整个源目录的监听，确保跳过的资源更新后仍会触发构建。
        for path in resources.rerun_if_changed() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
        overrides["bundle"]["resources"] = serde_json::to_value(files_to_copy)?;
        env::set_var("TAURI_CONFIG", overrides.to_string());
    }
    Ok(())
}

fn same_contents(source: &Path, target: &Path) -> bool {
    let (Ok(source_meta), Ok(target_meta)) = (fs::metadata(source), fs::metadata(target)) else {
        return false;
    };
    source_meta.len() == target_meta.len()
        && matches!((fs::read(source), fs::read(target)), (Ok(source), Ok(target)) if source == target)
}

use std::{io, ptr, slice, str};
use windows_sys::Win32::{Foundation::ERROR_NOT_FOUND, Security::Credentials::*};
use zeroize::{Zeroize, Zeroizing};

// 独立于手机解锁凭据。每个模型档案一条记录，端点和密钥写在一起，防止手改档案后误用旧密钥。
fn target(id: &str) -> Result<Vec<u16>, String> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("模型档案标识无效".into());
    }
    Ok(format!("RealConnect/AI/{id}\0").encode_utf16().collect())
}

const ERROR: &str = "无法访问 Windows 凭据管理器中的 AI 密钥";

pub(super) fn read(id: &str) -> Result<Option<Zeroizing<String>>, String> {
    let mut raw = ptr::null_mut();
    unsafe {
        if CredReadW(target(id)?.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) == 0 {
            return if io::Error::last_os_error().raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                Ok(None)
            } else {
                Err(ERROR.into())
            };
        }
        let bytes = (*raw).CredentialBlob;
        let data = if bytes.is_null() {
            None
        } else {
            let buf = slice::from_raw_parts_mut(bytes, (*raw).CredentialBlobSize as usize);
            let value = str::from_utf8(buf)
                .ok()
                .map(|s| Zeroizing::new(s.to_owned()));
            buf.zeroize();
            value
        };
        CredFree(raw.cast());
        data.map(Some).ok_or_else(|| ERROR.into())
    }
}

pub(super) fn store(id: &str, value: Option<&str>) -> Result<(), String> {
    let mut name = target(id)?;
    if let Some(value) = value {
        let mut data = Zeroizing::new(value.as_bytes().to_vec());
        if data.len() > 2560 {
            return Err("API 地址和密钥总长度超出凭据容量".into());
        }
        let entry = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            TargetName: name.as_mut_ptr(),
            CredentialBlobSize: data.len() as u32,
            CredentialBlob: data.as_mut_ptr(),
            ..Default::default()
        };
        if unsafe { CredWriteW(&entry, 0) } == 0 {
            return Err(ERROR.into());
        }
    } else if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0
        && io::Error::last_os_error().raw_os_error() != Some(ERROR_NOT_FOUND as i32)
    {
        return Err(ERROR.into());
    }
    Ok(())
}

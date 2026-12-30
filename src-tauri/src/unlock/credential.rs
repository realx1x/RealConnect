use std::{io, ptr, slice, str};
use windows_sys::Win32::{Foundation::ERROR_NOT_FOUND, Security::Credentials::*};
use zeroize::{Zeroize, Zeroizing};

// 只存在当前 Windows 用户的本机通用凭据中，不参与设备档案的序列化。
#[derive(PartialEq)]
pub(super) struct Credential {
    pub binding: String,
    pub tailscale_node: Option<String>,
    pub allow_lan: bool,
    pub password: Zeroizing<String>,
    pub paused: bool,
}

fn target(id: &str) -> Result<Vec<u16>, String> {
    if id.is_empty() || id.len() > 128 || id.contains('\0') {
        return Err("设备档案标识无效".into());
    }
    Ok(format!("RealConnect/Unlock/{id}\0")
        .encode_utf16()
        .collect())
}

fn not_found() -> bool {
    io::Error::last_os_error().raw_os_error() == Some(ERROR_NOT_FOUND as i32)
}

impl Credential {
    fn decode(data: &[u8]) -> Option<Self> {
        let mut fields = str::from_utf8(data).ok()?.splitn(3, '\n');
        let paused = match fields.next()? {
            "enabled" => false,
            "paused" => true,
            _ => return None,
        };
        // 旧凭据缺少第三个字段，保留原有线路授权。
        let mut identity = fields.next()?.split('\t');
        let binding = identity.next()?;
        let tailscale_node = identity.next().filter(|s| !s.is_empty()).map(str::to_owned);
        let allow_lan = identity.next() == Some("lan");
        let password = fields.next()?;
        (super::valid_password(password) && !binding.is_empty()).then(|| Self {
            binding: binding.to_owned(),
            tailscale_node,
            allow_lan,
            password: Zeroizing::new(password.to_owned()),
            paused,
        })
    }

    pub fn read(id: &str) -> Result<Option<Self>, String> {
        let name = target(id)?;
        let mut raw = ptr::null_mut();
        // CredReadW 返回单块缓冲区，解析后先擦除密码，再统一交还给 CredFree。
        unsafe {
            if CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) == 0 {
                return if not_found() {
                    Ok(None)
                } else {
                    Err("无法读取 Windows 解锁凭据".into())
                };
            }
            let blob = (*raw).CredentialBlob;
            let credential = if blob.is_null() {
                None
            } else {
                let bytes = slice::from_raw_parts_mut(blob, (*raw).CredentialBlobSize as usize);
                let decoded = Self::decode(bytes);
                bytes.zeroize();
                decoded
            };
            CredFree(raw.cast());
            credential
                .map(Some)
                .ok_or_else(|| "解锁凭据无效，请清除后重新保存".into())
        }
    }

    pub fn write(&self, id: &str, paused: bool) -> Result<(), String> {
        let mut name = target(id)?;
        let state = if paused { "paused" } else { "enabled" };
        let mut identity = self.binding.clone();
        if self.tailscale_node.is_some() || self.allow_lan {
            identity.push('\t');
            identity.push_str(self.tailscale_node.as_deref().unwrap_or_default());
        }
        if self.allow_lan {
            identity.push_str("\tlan");
        }
        let mut data = Zeroizing::new(format!("{state}\n{identity}\n{}", self.password.as_str()));
        let entry = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            TargetName: name.as_mut_ptr(),
            CredentialBlobSize: data.len() as u32,
            CredentialBlob: data.as_mut_ptr(),
            ..Default::default()
        };
        // 两个缓冲区的生命周期覆盖同步写入。
        if unsafe { CredWriteW(&entry, 0) } == 0 {
            return Err("无法保存到 Windows 凭据管理器".into());
        }
        Ok(())
    }
}

pub(super) fn delete(id: &str) -> Result<(), String> {
    let name = target(id)?;
    if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 && !not_found() {
        return Err("未能清除 Windows 解锁凭据".into());
    }
    Ok(())
}

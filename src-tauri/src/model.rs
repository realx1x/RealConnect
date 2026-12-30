use serde::{Deserialize, Serialize};

/// scrcpy 启动参数模板（对应 connect.bat 里那串写死的参数）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScrcpyOptions {
    pub max_size: u32,
    pub max_fps: u32,
    pub bit_rate: String,
    pub codec: String,
    pub no_audio: bool,
    pub stay_awake: bool,
    pub turn_screen_off: bool,
    pub extra_args: String,
}

impl Default for ScrcpyOptions {
    fn default() -> Self {
        Self {
            max_size: 1280,
            max_fps: 60,
            bit_rate: "4M".to_string(),
            codec: "h264".to_string(),
            no_audio: true,
            stay_awake: true,
            turn_screen_off: false,
            extra_args: String::new(),
        }
    }
}

/// 用户记录的设备档案
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: String,
    /// adb 目标：USB 序列号（如 AMRF026417005501）或 ip:port
    pub serial: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub options: ScrcpyOptions,
    #[serde(default = "default_port")]
    pub wireless_port: u16,
    #[serde(default = "enabled")]
    pub auto_reconnect: bool,
    #[serde(default)]
    pub auto_route: bool,
    // 只使用已在线设备自己报告的网卡地址，切换前校验设备身份。
    #[serde(default)]
    pub routes: Vec<String>,
    #[serde(default)]
    pub identity: String,
    // 仅本机保存。旧版 aiControlAllowed 不等于免批准，升级后默认逐次请求批准。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ai_full_control: bool,
}

fn enabled() -> bool {
    true
}
fn default_port() -> u16 {
    5555
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub adb_path: String,
    pub scrcpy_path: String,
    /// adb server 端口，默认 5037 以兼容 scrcpy
    pub server_port: u16,
    #[serde(default)]
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub startup_device: String,
    /// 空值跟随主窗口主题，否则为 #RRGGBB。
    #[serde(default)]
    pub mirror_titlebar_color: String,
    #[serde(default)]
    pub update_url: String,
    #[serde(default)]
    pub update_key: String,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default)]
    pub auto_install: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            adb_path: String::new(),
            scrcpy_path: String::new(),
            server_port: 5037,
            minimize_to_tray: false,
            autostart: false,
            startup_device: String::new(),
            mirror_titlebar_color: String::new(),
            update_url: String::new(),
            update_key: String::new(),
            auto_update: false,
            auto_install: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Store {
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub devices: Vec<Device>,
    /// 旧版单模型配置，仅在读取旧档案时迁移到 ai_profiles，迁移后不再写出。
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub ai: serde_json::Value,
    #[serde(default)]
    pub ai_profiles: Vec<crate::ai::Config>,
}

/// adb 当前真实连接到的设备
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Connected {
    pub serial: String,
    pub state: String,
    pub model: String,
    pub product: String,
    pub device: String,
    pub transport_id: String,
}

/// 设备上的网卡地址
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InterfaceIp {
    pub iface: String,
    pub ip: String,
    /// wifi / tailscale / ethernet / cellular / other
    pub kind: String,
    pub label: String,
}

/// adb mdns 发现的无线调试服务
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MdnsService {
    pub name: String,
    pub service: String,
    pub address: String,
}

/// 前端首屏快照
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub settings: Settings,
    pub devices: Vec<Device>,
    pub connected: Vec<Connected>,
    pub scrcpy_running: Vec<String>,
    pub pending: Vec<String>,
    pub recording: Vec<String>,
    pub app_windows: Vec<(String, String)>,
    pub app_version: String,
    pub adb_version: String,
    pub tools_ok: bool,
    pub adb_error: Option<String>,
}

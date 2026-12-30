use super::{AppHandle, AppState, Manager, HWND};
use std::{
    mem::size_of,
    sync::atomic::{AtomicBool, Ordering},
};
use tauri::{Theme, WindowEvent};
use windows_sys::Win32::{
    Graphics::{Dwm::*, Gdi::*},
    UI::{Accessibility::*, WindowsAndMessaging::*},
};

static LIGHT: AtomicBool = AtomicBool::new(false);

// 主窗口已通过 setTheme 同步用户选择。镜像线程无需跨线程反复查询 WebView。
pub(in crate::sessions) fn follow_theme(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        LIGHT.store(
            matches!(window.theme(), Ok(Theme::Light)),
            Ordering::Relaxed,
        );
        window.on_window_event(|event| {
            if let WindowEvent::ThemeChanged(theme) = event {
                LIGHT.store(*theme == Theme::Light, Ordering::Relaxed);
            }
        });
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Palette {
    pub background: u32,
    pub text: u32,
    system: bool,
}

impl Palette {
    pub(super) unsafe fn current(app: &AppHandle) -> Self {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        if SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&mut contrast as *mut HIGHCONTRASTW).cast(),
            0,
        ) != 0
            && contrast.dwFlags & HCF_HIGHCONTRASTON != 0
        {
            return Self {
                background: GetSysColor(COLOR_BTNFACE),
                text: GetSysColor(COLOR_BTNTEXT),
                system: true,
            };
        }
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let color = &store.settings.mirror_titlebar_color;
        let custom = color
            .strip_prefix('#')
            .filter(|hex| hex.len() == 6)
            .and_then(|hex| u32::from_str_radix(hex, 16).ok());
        let (background, text) = if let Some(rgb) = custom {
            // 按 sRGB 相对亮度选择对比度更高的黑字或白字，Win32 COLORREF 使用 BGR。
            let [_, r, g, b] = rgb.to_be_bytes();
            let linear = |v: u8| {
                let x = f32::from(v) / 255.0;
                if x <= 0.04045 {
                    x / 12.92
                } else {
                    ((x + 0.055) / 1.055).powf(2.4)
                }
            };
            let luma = 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
            (
                u32::from_le_bytes([r, g, b, 0]),
                if luma > 0.179 { 0 } else { 0xffffff },
            )
        } else if LIGHT.load(Ordering::Relaxed) {
            (0xffffff, 0x171717)
        } else {
            (0x171717, 0xededed)
        };
        Self {
            background,
            text,
            system: false,
        }
    }

    pub(super) unsafe fn apply(self, owner: HWND) {
        let set = |attr: i32, value: u32| {
            DwmSetWindowAttribute(
                owner,
                attr as u32,
                (&value as *const u32).cast(),
                size_of::<u32>() as u32,
            )
        };
        // 旧版系统不支持标题栏着色时，保留原生颜色，只给锁屏键应用配色。
        let color = |value| {
            if self.system {
                DWMWA_COLOR_DEFAULT
            } else {
                value
            }
        };
        if set(DWMWA_CAPTION_COLOR, color(self.background)) >= 0 {
            set(DWMWA_TEXT_COLOR, color(self.text));
        }
    }

    pub(super) fn tint(self, percent: u32) -> u32 {
        let mix = |shift: u32| -> u32 {
            let bg = (self.background >> shift) & 255u32;
            let fg = (self.text >> shift) & 255u32;
            ((bg * (100 - percent) + fg * percent) / 100) << shift
        };
        mix(0) | mix(8) | mix(16)
    }
}

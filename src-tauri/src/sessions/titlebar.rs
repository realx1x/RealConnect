//! 保留 scrcpy 的原生窗口和系统缩放动画。锁屏键由 SDL 窗口拥有，不抢镜像焦点。
mod appearance;
use super::{device_of, notify, AppHandle, AppState, Manager, ScrcpyProc, Sessions};
use crate::unlock::LockState;
pub(super) use appearance::follow_theme;
use appearance::Palette;
use std::{
    cell::Cell,
    collections::HashMap,
    mem::size_of,
    ptr::{null, null_mut},
    sync::{Arc, Mutex, OnceLock, Weak},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::*, Controls::*, HiDpi::*, Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
};

#[derive(Clone)]
struct Mirror {
    app: AppHandle,
    id: String,
    serial: String,
    pid: u32,
}

impl Mirror {
    fn current(&self, sessions: &Sessions) -> bool {
        let matches = |proc: &ScrcpyProc| proc.child.id() == self.pid && proc.serial == self.serial;
        !sessions.exiting
            && (sessions.running.get(&self.id).is_some_and(matches)
                || sessions
                    .apps
                    .iter()
                    .any(|((id, _), proc)| id == &self.id && matches(proc)))
    }

    fn alive(&self) -> bool {
        self.current(&self.app.state::<AppState>().sessions.lock().unwrap())
    }

    fn turn_screen_off(&self, owner: usize) -> Result<(), String> {
        // 复用 scrcpy 的 Alt+O 控制消息，保持熄屏后仍可通过 scrcpy 注入触摸。
        unsafe {
            let hwnd = owner as HWND;
            if !belongs_to(hwnd, self.pid) {
                return Err("当前镜像已断开".into());
            }
            let key_lparam = |scan: u32, context: bool, up: bool| {
                let mut value = 1u32 | (scan << 16);
                if context {
                    value |= 1 << 29;
                }
                if up {
                    value |= (1 << 30) | (1 << 31);
                }
                value as LPARAM
            };
            let messages = [
                (
                    WM_SYSKEYDOWN,
                    VK_MENU as WPARAM,
                    key_lparam(0x38, false, false),
                ),
                (WM_SYSKEYDOWN, 'O' as WPARAM, key_lparam(0x18, true, false)),
                (WM_SYSKEYUP, 'O' as WPARAM, key_lparam(0x18, true, true)),
                (
                    WM_SYSKEYUP,
                    VK_MENU as WPARAM,
                    key_lparam(0x38, false, true),
                ),
            ];
            if messages
                .into_iter()
                .any(|(message, wp, lp)| PostMessageW(hwnd, message, wp, lp) == 0)
            {
                return Err("无法向 scrcpy 发送熄屏指令".into());
            }
        }
        Ok(())
    }

    fn lock_state(&self, owner: usize) -> Result<crate::unlock::LockState, String> {
        if !self.alive() || !belongs_to(owner as HWND, self.pid) {
            return Err("当前镜像已断开".into());
        }
        let cancelled = || !self.alive() || !belongs_to(owner as HWND, self.pid);
        let device = device_of(&self.app, &self.id)?;
        if device.serial != self.serial || cancelled() {
            return Err("当前镜像已断开".into());
        }
        crate::unlock::lock_state(&self.app, &device, &cancelled)
    }

    fn toggle(&self, owner: usize) -> Result<crate::unlock::LockState, String> {
        crate::ai::interrupt(&self.app, Some(&self.id), "用户已接管锁屏操作");
        let state = self.app.state::<AppState>();
        {
            let mut sessions = state.sessions.lock().unwrap();
            if !self.current(&sessions) || sessions.pending.contains_key(&self.id) {
                return Err("当前连接已变化，请稍后再试".into());
            }
            if !sessions.unlocking.insert(self.id.clone()) {
                return Err("这台手机正在执行锁屏或解锁操作".into());
            }
        }
        // 与启动镜像共用身份验证、凭据和失败暂停机制。等待设备时不持有会话锁。
        let cancelled = || !self.alive() || !belongs_to(owner as HWND, self.pid);
        let result = device_of(&self.app, &self.id).and_then(|device| {
            if device.serial != self.serial || cancelled() {
                return Err("当前镜像已断开".into());
            }
            match crate::unlock::lock_state(&self.app, &device, &cancelled)? {
                crate::unlock::LockState::Locked => {
                    crate::unlock::unlock_once(
                        &self.app,
                        &device,
                        crate::unlock::Trigger::Titlebar,
                        &cancelled,
                    )?;
                    if device.options.turn_screen_off {
                        self.turn_screen_off(owner)?;
                    }
                    Ok(crate::unlock::lock_state(&self.app, &device, &cancelled)
                        .unwrap_or(crate::unlock::LockState::Unlocked))
                }
                crate::unlock::LockState::Unlocked => {
                    crate::unlock::lock_once(&self.app, &device, &cancelled)?;
                    Ok(crate::unlock::LockState::Locked)
                }
            }
        });
        state.sessions.lock().unwrap().unlocking.remove(&self.id);
        result
    }
}

// 同一设备的主镜像和独立窗口共用一份显示状态。点击时仍由 toggle 重新核验设备和锁屏状态。
#[derive(Default)]
pub(super) struct Previews(HashMap<(String, String), Weak<Mutex<LockPreview>>>);

#[derive(Default)]
struct LockPreview {
    last: Option<(Instant, Option<LockState>)>,
    task: Option<thread::JoinHandle<(Instant, Option<LockState>)>>,
}

impl LockPreview {
    fn shared(mirror: &Mirror) -> Arc<Mutex<Self>> {
        let state = mirror.app.state::<AppState>();
        let mut sessions = state.sessions.lock().unwrap();
        let previews = &mut sessions.previews.0;
        previews.retain(|_, entry| entry.strong_count() > 0);
        let key = (mirror.id.clone(), mirror.serial.clone());
        let entry = previews.entry(key).or_default();
        if let Some(preview) = entry.upgrade() {
            return preview;
        }
        let preview = Arc::default();
        *entry = Arc::downgrade(&preview);
        preview
    }

    fn poll(&mut self, mirror: &Mirror, owner: usize) {
        if self.task.as_ref().is_some_and(|t| t.is_finished()) {
            self.last = self.task.take().unwrap().join().ok();
        }
        if self.task.is_none()
            && !self
                .last
                .is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(4))
        {
            let mirror = mirror.clone();
            self.task = Some(thread::spawn(move || {
                let result = mirror.lock_state(owner).ok();
                // 最小化期间可能没有窗口接收结果，按实际完成时间判断是否过期。
                (Instant::now(), result)
            }));
        }
    }
}

pub(super) fn attach(app: &AppHandle, id: &str, proc: &ScrcpyProc, control: bool) {
    let mirror = Mirror {
        app: app.clone(),
        id: id.to_owned(),
        serial: proc.serial.clone(),
        pid: proc.child.id(),
    };
    // 每个镜像在独立消息线程管理自己的 HWND，窗口操作和解锁均不占用 Tauri 主线程。
    let worker = thread::Builder::new()
        .name("scrcpy-titlebar".into())
        .spawn(move || unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            while mirror.alive() {
                let mut search: (u32, HWND) = (mirror.pid, null_mut());
                EnumWindows(Some(find_window), &mut search as *mut _ as LPARAM);
                if !search.1.is_null() {
                    if control {
                        run(&mirror, search.1);
                    } else {
                        // 只读镜像只更新配色，不创建按钮或查询手机锁屏状态。
                        while mirror.alive() && belongs_to(search.1, mirror.pid) {
                            sync_palette(&mirror, search.1);
                            thread::sleep(Duration::from_millis(350));
                        }
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(250));
            }
        });
    if worker.is_err() {
        notify(app, "无法初始化镜像窗口标题栏".into(), "warn");
    }
}

fn belongs_to(hwnd: HWND, pid: u32) -> bool {
    let mut owner = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut owner);
    }
    owner == pid
}

unsafe extern "system" fn find_window(hwnd: HWND, data: LPARAM) -> i32 {
    // EnumWindows 在当前线程同步调用，data 指向 attach 中仍存活的搜索结果。
    let (pid, found) = &mut *(data as *mut (u32, HWND));
    if belongs_to(hwnd, *pid)
        && IsWindowVisible(hwnd) != 0
        && GetWindow(hwnd, GW_OWNER).is_null()
        && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0
    {
        *found = hwnd;
        return 0;
    }
    1
}

const CHECK_TIMER: usize = 1;
const FRAME_TIMER: usize = 2;
const REFRESH_ANIMATION: u32 = WM_APP + 1;

// 每个镜像独占一个消息线程，WinEvent 回调也在该线程执行。
thread_local! {
    static BUTTON: Cell<HWND> = const { Cell::new(null_mut()) };
    static ICON: Cell<u16> = const { Cell::new(UNLOCK) };
    static ICON_SIZE: Cell<i32> = const { Cell::new(14) };
    static OPACITY: Cell<u8> = const { Cell::new(0) };
    static MOVE_PENDING: Cell<bool> = const { Cell::new(false) };
    static HOVER: Cell<bool> = const { Cell::new(false) };
    static PALETTE: Cell<Option<Palette>> = const { Cell::new(None) };
}

unsafe fn sync_palette(mirror: &Mirror, owner: HWND) {
    let palette = Palette::current(&mirror.app);
    if PALETTE.replace(Some(palette)) != Some(palette) {
        palette.apply(owner);
        let button = BUTTON.get();
        if !button.is_null() {
            InvalidateRect(button, null(), 0);
        }
    }
}

unsafe extern "system" fn moved(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    let button = BUTTON.get();
    if object == OBJID_WINDOW
        && !button.is_null()
        && GetWindow(button, GW_OWNER) == hwnd
        && !MOVE_PENDING.get()
    {
        // 连续拖动时合并尚未处理的位置事件，始终读取最新边界。
        MOVE_PENDING.set(PostMessageW(button, WM_APP, 0, 0) != 0);
    }
}

struct Layout {
    rect: RECT,
    window_size: (i32, i32),
    icon_size: i32,
    visibility: f32,
}

unsafe fn bounds(owner: HWND) -> Option<Layout> {
    let style = GetWindowLongW(owner, GWL_STYLE) as u32;
    if IsWindowVisible(owner) == 0 || IsIconic(owner) != 0 || style & WS_CAPTION != WS_CAPTION {
        return None;
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(
        owner,
        DWMWA_CLOAKED as u32,
        (&mut cloaked as *mut u32).cast(),
        size_of::<u32>() as u32,
    ) >= 0
        && cloaked != 0
    {
        return None;
    }
    let mut window = RECT::default();
    let mut buttons = RECT::default();
    let mut client = POINT::default();
    if GetWindowRect(owner, &mut window) == 0
        || ClientToScreen(owner, &mut client) == 0
        || DwmGetWindowAttribute(
            owner,
            DWMWA_CAPTION_BUTTON_BOUNDS as u32,
            (&mut buttons as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        ) < 0
        || buttons.left <= 0
        || buttons.right <= buttons.left
        || buttons.bottom <= buttons.top
    {
        return None;
    }
    let dpi = GetDpiForWindow(owner).max(96) as i32;
    let px = |v| (v * dpi + 48) / 96;
    let right = window.left + buttons.left;
    let space = right - client.x - px(48);
    let height = (client.y - window.top - buttons.top).min(px(30));
    if space <= px(18) || right > window.right || height < px(14) {
        return None;
    }
    // 宽窗口对齐系统按钮，窄窗口为标题和拖动区留出空间，最后 14 DIP 渐隐。
    let slot = ((buttons.right - buttons.left) / 3).clamp(px(28), px(46));
    let window_size = (window.right - window.left, window.bottom - window.top);
    let width = (window_size.0 / 9).clamp(px(26), slot).min(space);
    Some(Layout {
        rect: RECT {
            left: right - width,
            top: client.y - height,
            right,
            bottom: client.y,
        },
        window_size,
        icon_size: (width / 3).clamp(px(11), px(14)).min(height - px(3)),
        visibility: ((space - px(18)) as f32 / px(14) as f32).min(1.0),
    })
}

unsafe fn set_opacity(button: HWND, alpha: u8) {
    if OPACITY.replace(alpha) != alpha {
        SetLayeredWindowAttributes(button, 0, alpha, LWA_ALPHA);
    }
}

unsafe fn animations_enabled() -> bool {
    let mut enabled = 1i32;
    SystemParametersInfoW(
        SPI_GETCLIENTAREAANIMATION,
        0,
        (&mut enabled as *mut i32).cast(),
        0,
    );
    enabled != 0
}

enum Transition {
    Reveal(Instant),
    Resize(Instant),
}

#[derive(Default)]
struct Motion {
    zoomed: bool,
    window_size: (i32, i32),
    transition: Option<Transition>,
    animate: bool,
}

impl Motion {
    unsafe fn stop(&mut self, button: HWND) {
        if self.transition.take().is_some() {
            KillTimer(button, FRAME_TIMER);
        }
    }

    unsafe fn position(&mut self, button: HWND, owner: HWND) {
        let visible = IsWindowVisible(button) != 0;
        let Some(layout) = bounds(owner) else {
            self.stop(button);
            if visible {
                ShowWindow(button, SW_HIDE);
            }
            return;
        };
        let zoomed = IsZoomed(owner) != 0;
        let now = Instant::now();
        let idle = self.transition.is_none();
        // DWM 切换最大化时会先报告目标坐标。只在新位置淡入，避免按钮横穿桌面。
        if !self.animate {
            self.stop(button);
        } else if !visible || self.zoomed != zoomed {
            set_opacity(button, 0);
            self.transition = Some(Transition::Reveal(now));
        } else if self.window_size != layout.window_size
            && !matches!(self.transition, Some(Transition::Reveal(_)))
        {
            // 拖动边框时轻收图标，松手后回弹。位置和点击区域始终紧贴系统按钮。
            self.transition = Some(Transition::Resize(now));
        }
        self.zoomed = zoomed;
        self.window_size = layout.window_size;
        if idle && self.transition.is_some() {
            SetTimer(button, FRAME_TIMER, 16, None);
        }
        let mut opacity = if self.animate { layout.visibility } else { 1.0 };
        let mut scale = 0.7 + 0.3 * opacity;
        if let Some(transition) = &self.transition {
            let (start, delay, duration) = match transition {
                Transition::Reveal(start) => (start, 0.065, 0.145),
                Transition::Resize(start) => (start, 0.0, 0.130),
            };
            let t = ((now.duration_since(*start).as_secs_f32() - delay) / duration).clamp(0.0, 1.0);
            let progress = t * t * (3.0 - 2.0 * t);
            match transition {
                Transition::Reveal(_) => {
                    opacity *= progress;
                    scale *= 0.7 + 0.3 * progress;
                }
                Transition::Resize(_) => scale *= 0.88 + 0.12 * progress,
            }
            if t >= 1.0 {
                self.stop(button);
            }
        }
        let rect = layout.rect;
        let mut old = RECT::default();
        GetWindowRect(button, &mut old);
        let size = (layout.icon_size as f32 * scale).round() as i32;
        let redraw = ICON_SIZE.replace(size) != size;
        if !visible || EqualRect(&rect, &old) == 0 {
            SetWindowPos(
                button,
                null_mut(),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            );
        }
        if !visible
            || redraw
            || old.right - old.left != rect.right - rect.left
            || old.bottom - old.top != rect.bottom - rect.top
        {
            InvalidateRect(button, null(), 0);
        }
        set_opacity(button, (opacity * 255.0).round() as u8);
    }
}

// Segoe MDL2 Assets 系统图标。
const UNLOCK: u16 = 0xe785;
const LOCK: u16 = 0xe72e;
const WAIT: u16 = 0xe712;
const DONE: u16 = 0xe73e;
const WARNING: u16 = 0xe7ba;
const ACTION_UNKNOWN: u8 = 0;
const ACTION_UNLOCK: u8 = 1;
const ACTION_LOCK: u8 = 2;

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut rect = RECT::default();
    GetClientRect(hwnd, &mut rect);
    let icon = ICON.get();
    let Some(palette) = PALETTE.get() else {
        EndPaint(hwnd, &ps);
        return;
    };
    let (background, text) = match icon {
        DONE => (0x00466417, 0xffffff),
        WARNING => (0x001d487a, 0xffffff),
        _ if GetCapture() == hwnd => (palette.tint(21), palette.text),
        _ if HOVER.get() => (palette.tint(13), palette.text),
        _ => (palette.background, palette.text),
    };
    SetDCBrushColor(dc, background);
    FillRect(dc, &rect, GetStockObject(DC_BRUSH));
    let font = CreateFontW(
        -ICON_SIZE.get(),
        0,
        0,
        0,
        FW_NORMAL as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        ANTIALIASED_QUALITY as u32,
        0,
        w!("Segoe MDL2 Assets"),
    );
    let old = SelectObject(dc, font);
    SetTextColor(dc, text);
    SetBkMode(dc, TRANSPARENT as i32);
    DrawTextW(
        dc,
        &icon,
        1,
        &mut rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    SelectObject(dc, old);
    DeleteObject(font);
    EndPaint(hwnd, &ps);
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_SHOWWINDOW if wp == 0 => {
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            HOVER.set(false);
            set_opacity(hwnd, 0);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_SHOWWINDOW if lp == SW_PARENTOPENING as LPARAM => {
            // 不让系统把浮窗先显示在最小化前的旧位置。
            PostMessageW(hwnd, WM_APP, 0, 0);
        }
        WM_DPICHANGED => {
            PostMessageW(hwnd, WM_APP, 0, 0);
        }
        WM_SETTINGCHANGE => {
            PostMessageW(hwnd, REFRESH_ANIMATION, 0, 0);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_MOUSEMOVE if !HOVER.replace(true) => {
            TrackMouseEvent(&mut TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            });
            InvalidateRect(hwnd, null(), 0);
        }
        WM_MOUSELEAVE => {
            HOVER.set(false);
            InvalidateRect(hwnd, null(), 0);
        }
        WM_PAINT => paint(hwnd),
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

unsafe fn run(mirror: &Mirror, owner: HWND) {
    static CLASS: OnceLock<u16> = OnceLock::new();
    let instance = GetModuleHandleW(null());
    let class = w!("RealConnect.UnlockButton");
    let atom = CLASS.get_or_init(|| {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        });
        RegisterClassW(&WNDCLASSW {
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_HAND),
            lpszClassName: class,
            lpfnWndProc: Some(window_proc),
            ..Default::default()
        })
    });
    if !belongs_to(owner, mirror.pid) {
        return;
    }
    if *atom == 0 {
        notify(&mirror.app, "无法注册镜像窗口的解锁按钮".into(), "warn");
        return;
    }
    let button = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
        class,
        w!("一键锁屏 / 解锁"),
        WS_POPUP,
        0,
        0,
        0,
        0,
        owner,
        null_mut(),
        instance,
        null(),
    );
    if button.is_null() {
        notify(&mirror.app, "无法显示镜像窗口的解锁按钮".into(), "warn");
        return;
    }
    BUTTON.set(button);
    SetLayeredWindowAttributes(button, 0, 0, LWA_ALPHA);
    sync_palette(mirror, owner);
    let hook = SetWinEventHook(
        EVENT_OBJECT_LOCATIONCHANGE,
        EVENT_OBJECT_LOCATIONCHANGE,
        null_mut(),
        Some(moved),
        mirror.pid,
        0,
        WINEVENT_OUTOFCONTEXT,
    );
    let tip = CreateWindowExW(
        WS_EX_NOACTIVATE,
        TOOLTIPS_CLASSW,
        null(),
        WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
        0,
        0,
        0,
        0,
        button,
        null_mut(),
        instance,
        null(),
    );
    if !tip.is_null() {
        SendMessageW(tip, TTM_SETMAXTIPWIDTH, 0, 300);
    }
    let mut text = Vec::new();
    let mut status = |icon, message: &str| {
        let first = text.is_empty();
        if !first
            && ICON.get() == icon
            && text.iter().copied().eq(message.encode_utf16().chain([0]))
        {
            return;
        }
        let mut next: Vec<u16> = message.encode_utf16().chain([0]).collect();
        let info = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_IDISHWND | TTF_SUBCLASS,
            hwnd: button,
            uId: button as usize,
            lpszText: next.as_mut_ptr(),
            ..Default::default()
        };
        let msg = if first {
            TTM_ADDTOOLW
        } else {
            TTM_UPDATETIPTEXTW
        };
        if !tip.is_null() {
            SendMessageW(tip, msg, 0, &info as *const _ as LPARAM);
            if icon == WARNING && HOVER.get() && IsWindowVisible(button) != 0 {
                SendMessageW(tip, TTM_POPUP, 0, 0);
            }
        }
        text = next;
        ICON.set(icon);
        InvalidateRect(button, null(), 0);
    };
    let mut action = ACTION_UNKNOWN;
    status(WAIT, "检测锁屏状态…");
    let mut motion = Motion {
        animate: animations_enabled(),
        ..Default::default()
    };
    motion.position(button, owner);
    // 低频检查会话退出及全屏切换。正常拖动由位置事件驱动。
    SetTimer(
        button,
        CHECK_TIMER,
        if hook.is_null() { 60 } else { 350 },
        None,
    );
    PostMessageW(button, WM_TIMER, CHECK_TIMER, 0);
    let mut task: Option<thread::JoinHandle<Result<LockState, String>>> = None;
    let preview = LockPreview::shared(mirror);
    let mut reset = None;
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
        if msg.hwnd == button {
            match msg.message {
                WM_APP | WM_TIMER if msg.message == WM_APP || msg.wParam == FRAME_TIMER => {
                    if msg.message == WM_APP {
                        MOVE_PENDING.set(false);
                    }
                    if !belongs_to(owner, mirror.pid) || GetWindow(button, GW_OWNER) != owner {
                        break;
                    }
                    motion.position(button, owner);
                }
                REFRESH_ANIMATION => {
                    motion.animate = animations_enabled();
                }
                WM_TIMER if msg.wParam == CHECK_TIMER => {
                    if !belongs_to(owner, mirror.pid)
                        || GetWindow(button, GW_OWNER) != owner
                        || !mirror.alive()
                    {
                        break;
                    }
                    sync_palette(mirror, owner);
                    motion.position(button, owner);
                    if task.as_ref().is_some_and(|t| t.is_finished()) {
                        let result = task
                            .take()
                            .unwrap()
                            .join()
                            .unwrap_or_else(|_| Err("锁屏或解锁任务已停止".into()));
                        if let Ok(state) = &result {
                            // 操作前启动的只读查询不能覆盖刚确认的操作结果。
                            let mut preview = preview.lock().unwrap();
                            preview.task = None;
                            preview.last = Some((Instant::now(), Some(*state)));
                        }
                        let (icon, message, kind, seconds) = match result {
                            Ok(crate::unlock::LockState::Locked) => {
                                action = ACTION_UNLOCK;
                                (DONE, "手机已锁屏".to_string(), "ok", 2)
                            }
                            Ok(crate::unlock::LockState::Unlocked) => {
                                action = ACTION_LOCK;
                                (DONE, "手机已解锁".to_string(), "ok", 2)
                            }
                            Err(e) => (WARNING, e, "warn", 6),
                        };
                        status(icon, &message);
                        notify(&mirror.app, format!("{} · {message}", mirror.serial), kind);
                        reset = Some(Instant::now() + Duration::from_secs(seconds));
                    } else if reset.is_some_and(|until| Instant::now() >= until) {
                        reset = None;
                        match action {
                            ACTION_UNLOCK => status(UNLOCK, "一键解锁"),
                            ACTION_LOCK => status(LOCK, "一键锁屏"),
                            _ => status(WAIT, "检测锁屏状态…"),
                        }
                    }
                    if task.is_none() && reset.is_none() && IsWindowVisible(button) != 0 {
                        let last = {
                            let mut preview = preview.lock().unwrap();
                            preview.poll(mirror, owner as usize);
                            preview.last
                        };
                        match last {
                            Some((_, Some(LockState::Locked))) if action != ACTION_UNLOCK => {
                                action = ACTION_UNLOCK;
                                status(UNLOCK, "一键解锁");
                            }
                            Some((_, Some(LockState::Unlocked))) if action != ACTION_LOCK => {
                                action = ACTION_LOCK;
                                status(LOCK, "一键锁屏");
                            }
                            Some((_, None)) if action == ACTION_UNKNOWN => {
                                status(WARNING, "无法确认锁屏状态");
                            }
                            _ => {}
                        }
                    }
                }
                WM_LBUTTONDOWN
                    if task.is_none()
                        && OPACITY.get() >= 128
                        && WindowFromPoint(msg.pt) == button =>
                {
                    SetCapture(button);
                    InvalidateRect(button, null(), 0);
                }
                WM_LBUTTONUP if GetCapture() == button => {
                    ReleaseCapture();
                    InvalidateRect(button, null(), 0);
                    if task.is_none()
                        && OPACITY.get() >= 128
                        && WindowFromPoint(msg.pt) == button
                        && bounds(owner).is_some_and(|layout| PtInRect(&layout.rect, msg.pt) != 0)
                    {
                        reset = None;
                        status(WAIT, "正在处理…");
                        let mirror = mirror.clone();
                        let handle = owner as usize;
                        task = Some(thread::spawn(move || mirror.toggle(handle)));
                    }
                }
                _ => {}
            }
        }
        DispatchMessageW(&msg);
    }
    BUTTON.set(null_mut());
    if !hook.is_null() {
        UnhookWinEvent(hook);
    }
    if IsWindow(button) != 0 {
        DestroyWindow(button);
    }
}

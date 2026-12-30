use super::{
    policy::{on_off, Plan},
    vision::{Frame, MenuItem, Tree},
    visual::Tool,
    Action, Effect, Result, Worker,
};
use crate::{
    adb,
    devices::{self, PhoneApp},
    model::Settings,
    scrcpy, unlock, AppState,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    io::Read,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tauri::Manager;

pub(super) const CHANGED: &str = "前台窗口、用户或目标已变化，请重新核对手机";
const FAILED: &str = "手机未完成本次操作，请检查调试权限及系统兼容性";
const MAIN: &str = "-a android.intent.action.MAIN -c android.intent.category.LAUNCHER";
const HOME: &str = "-a android.intent.action.MAIN -c android.intent.category.HOME";
const FOCUS:&str="dumpsys window displays | grep -E 'Display: mDisplayId=|mCurrentFocus=|mTopFocusedDisplayId=|mSplitScreenActivated=true|mImeShowing=true|mInputShown=true|mDisplayFrozen=true|mShowingDream=true'";
// 部分 OEM 的 dumpsys window 格式不同，回退到 ActivityManager 的 resumed 记录。
const RESUMED: &str = "dumpsys activity activities | grep -E 'mResumedActivity|topResumedActivity'";
const WINDOWS: &str = "dumpsys window windows | grep -E 'Window #[0-9]+ Window\\{|mAttrs=|[[:space:]]fl=|FLAG_SECURE|mSecure=|isSecure='";
// 仅核对当前编辑器类型和所属包，不读取输入内容或历史记录。
const EDITOR: &str = r#"dumpsys input_method | grep -A 6 -E '^[[:space:]]*(mCurrentEditorInfo|mInputEditorInfo|mCurAttribute|mCurEditorInfo|curEditorInfo)[=:][[:space:]]*$' | grep -Eo '^[[:space:]]*(inputType=0x[0-9a-fA-F]+|packageName=[a-zA-Z0-9._]+)'"#;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Focus {
    pub package: String,
    pub activity: String,
    window: String,
    pub keyboard: bool,
}

impl Focus {
    fn parse(text: &str, user: u32) -> Option<Self> {
        let mut main = false;
        let mut keyboard = false;
        let mut focus = None;
        for row in text.lines().map(str::trim) {
            if let Some(display) = row.strip_prefix("Display: mDisplayId=") {
                main = display.split_whitespace().next() == Some("0");
            } else if let Some(display) = row.strip_prefix("mTopFocusedDisplayId=") {
                if display.trim() != "0" {
                    return None;
                }
            } else if main {
                if [
                    "mSplitScreenActivated=true",
                    "mDisplayFrozen=true",
                    "mShowingDream=true",
                ]
                .iter()
                .any(|s| row.contains(s))
                {
                    return None;
                }
                keyboard |= row.contains("mImeShowing=true") || row.contains("mInputShown=true");
                if let Some(window) = row.strip_prefix("mCurrentFocus=Window{") {
                    if focus.is_some() {
                        return None;
                    }
                    let mut words = window.strip_suffix('}')?.split_whitespace();
                    let token = words.next()?;
                    if words.next()? != format!("u{user}") {
                        return None;
                    }
                    let (package, activity) = words.next()?.split_once('/')?;
                    if !devices::package_valid(package)
                        || activity.is_empty()
                        || words.next().is_some()
                    {
                        return None;
                    }
                    focus = Some(Self {
                        package: package.into(),
                        activity: activity.into(),
                        window: token.into(),
                        keyboard: false,
                    });
                }
            }
        }
        let mut focus = focus?;
        focus.keyboard = keyboard;
        Some(focus)
    }
    // 回退解析：从 `mResumedActivity: ActivityRecord{<token> u<user> <pkg>/<activity> ...}` 提取前台。
    // 没有窗口令牌时 window 留空，后续窗口核验按包名匹配，粘贴前的窗口校验由调用方重新核对焦点。
    fn parse_resumed(text: &str, user: u32) -> Option<Self> {
        let expected = format!("u{user}");
        let parse = |line: &str| -> Option<Self> {
            let (_, rest) = line.split_once("ActivityRecord{")?;
            let (inner, _) = rest.split_once('}')?;
            let mut words = inner.split_whitespace();
            let _token = words.next()?;
            if words.next()? != expected {
                return None;
            }
            let (package, activity) = words.next()?.split_once('/')?;
            if !devices::package_valid(package) || activity.is_empty() {
                return None;
            }
            Some(Self {
                package: package.into(),
                activity: activity.into(),
                window: String::new(),
                keyboard: false,
            })
        };
        text.lines().find_map(parse)
    }
    pub fn settings(&self) -> bool {
        self.package == "com.android.settings" && self.ordinary()
    }
    pub fn same_window(&self, other: &Self) -> bool {
        self.package == other.package
            && self.activity == other.activity
            && self.window == other.window
    }
    pub fn ordinary(&self) -> bool {
        let component = format!("{}/{}", self.package, self.activity).to_ascii_lowercase();
        self.package != "android"
            && ![
                "systemui",
                "keyguard",
                "permissioncontroller",
                "packageinstaller",
                "authenticator",
                "login",
                "signin",
                "banking",
                "wallet",
                "alipay",
                "checkout",
                "cashier",
                "weixinpay",
                "passcode",
                "otpactivity",
                "password",
                "security",
                "credential",
                "permission",
                "biometric",
                "confirm",
                "lockscreen",
                "account",
                "enroll",
                "fingerprint",
                "faceunlock",
                "payment",
                "development",
                "install",
                "dialog",
            ]
            .iter()
            .any(|w| component.contains(w))
    }

    // 仅检查当前 Window 的标志。遇到未知格式时仅报告前台应用，不提取内容。
    fn visible_window(&self, windows: &str) -> bool {
        let marker = format!(" Window{{{} ", self.window);
        let mut matched = false;
        let mut flags = false;
        for line in windows.lines().map(str::trim) {
            if line.starts_with("Window #") {
                if matched {
                    break;
                }
                matched = if self.window.is_empty() {
                    line.contains(&format!(" {}/", self.package))
                } else {
                    line.contains(&marker) && line.contains(&format!(" {}/", self.package))
                };
                continue;
            }
            if !matched {
                continue;
            }
            if line.contains("mSecure=true")
                || line.contains("isSecure=true")
                || line
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(|w| matches!(w, "SECURE" | "FLAG_SECURE"))
            {
                return false;
            }
            for field in line.split_whitespace() {
                if let Some(value) = field.strip_prefix("fl=") {
                    let value = value.trim_end_matches('}');
                    let hex = value.strip_prefix("0x").or_else(|| value.strip_prefix('#'));
                    if let Some(raw) = hex {
                        if !u32::from_str_radix(raw, 16).is_ok_and(|bits| bits & 0x2000 == 0) {
                            return false;
                        }
                    } else if value != "0" && !value.starts_with(|c: char| c.is_ascii_uppercase()) {
                        return false;
                    }
                    flags = true;
                }
            }
        }
        matched && flags
    }
}

impl Worker {
    pub fn bind(&mut self) -> Result<()> {
        self.check()?;
        let live = crate::device_of(&self.app, &self.device.id)?;
        if live.serial != self.device.serial
            || live.options.extra_args != self.device.options.extra_args
            || live.ai_full_control != self.device.ai_full_control
        {
            return Err(CHANGED.into());
        }
        let state = self.app.state::<AppState>();
        if state.sessions.lock().unwrap().ai_conflict(&live.id) {
            return Err("手机正在连接、锁屏或解锁，请稍后再试".into());
        }
        let start = Instant::now();
        let stop = || self.check().is_err() || start.elapsed() >= Duration::from_secs(10);
        let (settings, target) = match unlock::ai_target(&self.app, &live, &stop) {
            Ok(value) => value,
            Err(e) if e == unlock::LOCKED => {
                // 手机锁屏时按本机保存的自动解锁设置尝试解锁一次，再重新核对连接和身份。
                self.note("checking", "手机已锁屏，正在按自动解锁设置尝试解锁")?;
                unlock::unlock_once(&self.app, &live, unlock::Trigger::Ai, &|| self.check().is_err())?;
                let start = Instant::now();
                let stop = || self.check().is_err() || start.elapsed() >= Duration::from_secs(10);
                unlock::ai_target(&self.app, &live, &stop)?
            }
            Err(e) => return Err(e),
        };
        if stop()
            || self.job.transport != target.transport
            || self.target.as_ref().is_some_and(|t| t != &target)
            || self
                .settings
                .as_ref()
                .is_some_and(|s| s.server_port != settings.server_port)
        {
            return Err(CHANGED.into());
        }
        self.job.inner.lock().unwrap().status.link = target.link.to_owned();
        self.target = Some(target);
        self.settings = Some(settings);
        self.check()
    }
    pub fn readonly(&self) -> bool {
        self.other_display()
            || self
                .device
                .options
                .extra_args
                .split_whitespace()
                .any(|s| matches!(s.split('=').next(), Some("--no-control" | "-n")))
    }
    pub fn other_display(&self) -> bool {
        let args = &self.device.options.extra_args;
        args.split_whitespace().any(|s| {
            matches!(
                s.split('=').next(),
                Some("--display-id" | "--new-display" | "--otg" | "--video-source")
            )
        }) || self
            .app
            .state::<AppState>()
            .sessions
            .lock()
            .unwrap()
            .apps
            .keys()
            .any(|(id, _)| id == &self.device.id)
    }
    fn settings(&self) -> Result<&Settings> {
        self.settings.as_ref().ok_or_else(|| CHANGED.into())
    }
    pub fn user(&self) -> Result<u32> {
        self.target
            .as_ref()
            .map(|t| t.user)
            .ok_or_else(|| CHANGED.into())
    }
    fn command(&self) -> Result<Command> {
        let mut cmd = adb::base_cmd(self.settings()?);
        cmd.args(["-H", "127.0.0.1", "-t", &self.job.transport]);
        Ok(cmd)
    }
    // 同时限制管道、总时长和任务代次。所有输出仅供本机解析，绝不进入常规 ADB 日志。
    fn run_tool(
        &self,
        cmd: &mut Command,
        effect: Effect,
        limit: usize,
        seconds: u64,
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_remove("ADB_TRACE");
        let mut child = self.dispatch(cmd, effect)?;
        let stdout = child.stdout.take().ok_or(FAILED)?;
        let stderr = child.stderr.take().ok_or(FAILED)?;
        let mut out = Vec::new();
        let mut err = Vec::new();
        let start = Instant::now();
        let status = thread::scope(|scope| -> Result<_> {
            let first = scope.spawn(|| stdout.take(limit as u64 + 1).read_to_end(&mut out));
            let second = scope.spawn(|| stderr.take(256 * 1024 + 1).read_to_end(&mut err));
            loop {
                match child.try_wait() {
                    Ok(Some(exit)) => break Ok(exit),
                    Ok(None)
                        if self.check().is_ok()
                            && start.elapsed() < Duration::from_secs(seconds) =>
                    {
                        thread::sleep(Duration::from_millis(25));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err("设备响应超时或任务已取消".into());
                    }
                }
            }
            .and_then(|exit| {
                let n = first.join().map_err(|_| FAILED)?.map_err(|_| FAILED)?;
                let e = second.join().map_err(|_| FAILED)?.map_err(|_| FAILED)?;
                if n > limit || e > 256 * 1024 {
                    return Err("手机返回的数据过大".into());
                }
                Ok(exit)
            })
        })?;
        self.check()?;
        if !status.success() {
            return Err(FAILED.into());
        }
        Ok((out, err))
    }
    fn shell(&self, script: &str, effect: Effect) -> Result<String> {
        let mut cmd = self.command()?;
        cmd.args(["shell", "-T", "-e", "none", script]);
        let (out, err) = self.run_tool(&mut cmd, effect, 2 * 1024 * 1024, 15)?;
        let errors = String::from_utf8_lossy(&err);
        let text = String::from_utf8(out).map_err(|_| FAILED)?;
        if [
            "Error:",
            "Exception",
            "Permission Denial",
            "SecurityException",
        ]
        .iter()
        .any(|e| errors.contains(e) || text.contains(e))
        {
            return Err(FAILED.into());
        }
        Ok(text)
    }
    pub fn read_info(&self) -> Result<devices::DeviceInfo> {
        self.shell(devices::INFO_QUERY, Effect::Read)
            .map(|s| devices::parse_info(&s))
    }
    pub fn focus(&self) -> Result<Focus> {
        let user = self.user()?;
        let out = self.shell(FOCUS, Effect::Read)?;
        let focus = match Focus::parse(&out, user) {
            Some(focus) => focus,
            None => {
                let alt = self.shell(RESUMED, Effect::Read).unwrap_or_default();
                Focus::parse_resumed(&alt, user).ok_or(CHANGED)?
            }
        };
        if focus.keyboard && !matches!(self.plan, Some(Plan::Visual {} | Plan::OpenApp { .. })) {
            return Err(CHANGED.into());
        }
        Ok(focus)
    }
    pub fn night(&self) -> Result<Option<bool>> {
        let out = self.shell("cmd uimode night", Effect::Read)?;
        Ok(match out.trim() {
            "Night mode: yes" => Some(true),
            "Night mode: no" => Some(false),
            _ => None,
        })
    }
    pub fn screen(&self, focus: &Focus) -> Result<Vec<u8>> {
        if !focus.settings() || self.focus()? != *focus {
            return Err(CHANGED.into());
        }
        self.capture(focus)
    }
    fn capture(&self, focus: &Focus) -> Result<Vec<u8>> {
        let mut cmd = self.command()?;
        cmd.args(["exec-out", "screencap", "-p"]);
        let (png, _) = self.run_tool(&mut cmd, Effect::Read, 16 * 1024 * 1024, 10)?;
        if self.focus()? != *focus {
            return Err(CHANGED.into());
        }
        Ok(png)
    }
    pub fn tree(&self, focus: &Focus) -> Result<Tree> {
        if !focus.settings() || self.focus()? != *focus {
            return Err(CHANGED.into());
        }
        // 通过管道读取，不在手机共享存储中生成 window_dump.xml。
        let raw = self.shell("uiautomator dump /dev/fd/1 | cat", Effect::Read)?;
        if self.focus()? != *focus {
            return Err(CHANGED.into());
        }
        Tree::parse(&raw)
    }
    pub fn verify_page(&self, focus: &Focus) -> Result<()> {
        if !focus.ordinary() {
            return Err("当前窗口可能涉及登录、支付、授权或其他敏感操作，请手动处理。".into());
        }
        if self.focus()? != *focus {
            return Err(CHANGED.into());
        }
        if !focus.visible_window(&self.shell(WINDOWS, Effect::Read)?) {
            return Err("窗口受保护或无法核验，已跳过页面内容".into());
        }
        Ok(())
    }
    pub fn observe(&self, focus: &Focus) -> Result<Option<Tree>> {
        self.verify_page(focus)?;
        let raw = self.shell("uiautomator dump /dev/fd/1 | cat", Effect::Read)?;
        self.verify_page(focus)?;
        if !raw.contains("<hierarchy") {
            return Ok(None);
        }
        Tree::page(&raw, &focus.package).map(Some)
    }
    pub(super) fn verify_editor(&self, focus: &Focus) -> Result<()> {
        let error = "无法确认当前为普通输入框，请手动完成输入或收起键盘。";
        let editor = self.shell(EDITOR, Effect::Read).map_err(|_| error)?;
        let mut fields = editor.split_whitespace();
        // 输入法与客户端可以同时报告编辑器。任何一方报告密码框或其他包都拒绝。
        let mut found = false;
        while let Some(field) = fields.next() {
            let input = field
                .strip_prefix("inputType=0x")
                .and_then(|s| u32::from_str_radix(s, 16).ok())
                .ok_or(error)?;
            let package = fields.next().and_then(|s| s.strip_prefix("packageName="));
            if package != Some(&focus.package)
                || !matches!(input & 15, 1..=4)
                || matches!(input & 0xfff, 0x81 | 0x91 | 0xe1 | 0x12)
            {
                return Err(error.into());
            }
            found = true;
        }
        found.then_some(()).ok_or_else(|| error.into())
    }
    pub fn visual_frame(&self, focus: &Focus) -> Result<Frame> {
        if self.other_display() {
            return Err("当前连接包含独立显示器或非主屏来源，无法确认截图目标。".into());
        }
        self.verify_page(focus)?;
        if focus.keyboard {
            self.verify_editor(focus)?;
        }
        let png = self.capture(focus)?;
        self.verify_page(focus)?;
        Frame::screen(&png)
    }

    // 每个组件独立运行，避免系统无法访问控件树时连剪贴板也不可用。
    fn input_helper(jar: &[u8], class: &str, args: &str) -> String {
        let helper = STANDARD.encode(jar);
        format!(
            r#"umask 077
dir=$(mktemp -d /data/local/tmp/realconnect-input.XXXXXXXX) || {{ echo RC_INPUT_MANUAL; exit 0; }}
trap 'rm -f "$dir/input.jar"; rmdir "$dir"' EXIT
printf '%s' '{helper}' | base64 -d > "$dir/input.jar" &&
chmod 400 "$dir/input.jar" &&
result=$(CLASSPATH="$dir/input.jar" app_process / com.realconnect.ai.{class} {args} 2>/dev/null) || result=RC_INPUT_MANUAL
"#
        )
    }

    fn text_command(&self, focus: &Focus, text: &str) -> Result<String> {
        self.verify_editor(focus)?;
        if text.is_ascii() && !text.contains("%s") {
            let escaped = text.replace('\'', "'\\''");
            return Ok(format!("input -d 0 text '{escaped}'"));
        }
        let user = self.user()?;
        let ime = self.shell(
            &format!("settings --user {user} get secure default_input_method"),
            Effect::Read,
        )?;
        let encoded = STANDARD.encode(text);
        if matches!(
            ime.trim(),
            "com.android.adbkeyboard/.AdbIME"
                | "com.android.adbkeyboard/com.android.adbkeyboard.AdbIME"
        ) {
            return Ok(format!(
                "am broadcast --user {user} -a ADB_INPUT_B64 -p com.android.adbkeyboard --es msg '{encoded}'"
            ));
        }
        let script = Self::input_helper(
            include_bytes!("input/FocusedInput.jar"),
            "FocusedInput",
            &format!("'{}' '{encoded}'", focus.package),
        );
        Ok(script + "echo \"${result:-RC_INPUT_MANUAL}\"")
    }

    pub(super) fn paste_text(&mut self, focus: &Focus, frame: &Frame, text: &str) -> Result<bool> {
        self.verify_editor(focus)?;
        let user = self.user()?;
        if !focus.window.is_empty() && !focus.window.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CHANGED.into());
        }
        let detail = format!(
            "将以下文字写入手机剪贴板并粘贴到当前输入框，不按回车。原剪贴板会被覆盖，投屏同步时也可能影响电脑剪贴板。\n{text}"
        );
        let preview = if self.device.ai_full_control {
            None
        } else {
            Some(std::sync::Arc::new(frame.png()?))
        };
        let permit = self.authorize(Action::Step, &detail, preview)?;
        self.bind()?;
        if self.readonly() || !frame.matches(&self.visual_frame(focus)?, &[]) {
            return Err(CHANGED.into());
        }
        self.verify_editor(focus)?;
        let helper = Self::input_helper(
            include_bytes!("input/ClipboardInput.jar"),
            "ClipboardInput",
            &format!("'{}' {user}", STANDARD.encode(text)),
        );
        // 在手机端再次核对窗口和本次剪贴板标记，任何一项不匹配都不能发出粘贴按键。
        let guard = if focus.window.is_empty() {
            String::new()
        } else {
            format!(
                "dumpsys window displays | grep -Fq 'mCurrentFocus=Window{{{} u{user} {}/' || {{ echo RC_WINDOW_CHANGED; exit 0; }}\n  ",
                focus.window, focus.package
            )
        };
        let script = format!(
            r#"{helper}if [ "$result" = RC_CLIP_READY ]; then
  {guard}input -d 0 keyevent KEYCODE_PASTE && echo RC_PASTE_SENT
fi"#
        );
        if self.focus()? != *focus {
            return Err(CHANGED.into());
        }
        self.note("acting", "正在写入并核对手机剪贴板，随后粘贴")?;
        let result = self.shell(&script, permit)?;
        match result.trim() {
            "RC_PASTE_SENT" => Ok(true),
            "RC_WINDOW_CHANGED" => Err(CHANGED.into()),
            _ => Ok(false),
        }
    }

    // 工具只生成固定类型的主屏操作。模型不能传入 shell、Intent 或按键编码。
    pub fn visual_action(
        &mut self,
        focus: &Focus,
        frame: &Frame,
        tool: &Tool,
        permit: Effect,
    ) -> Result<bool> {
        self.bind()?;
        if self.readonly()
            || matches!(tool, Tool::SendMessage { .. })
                != matches!(permit, Effect::Approved(Action::Send, _))
        {
            return Err(super::policy::CONTROL_DENIED.into());
        }
        if matches!(tool, Tool::Home {} | Tool::Back {}) {
            self.verify_page(focus)?;
        } else if let Tool::SendMessage {
            recipient,
            text,
            x,
            y,
        } = tool
        {
            // 发送前不做像素比对，改为让模型对最新截图做语义核对。
            self.verify_send_state(focus, frame, recipient, text, *x, *y)?;
        } else {
            let points = tool.points();
            let mut fresh = self.visual_frame(focus)?;
            let mut stable = frame.matches(&fresh, &points);
            // 通知横幅、页面切换动画或列表惯性可能让画面短暂变化：稍等后重新截图复核。
            for _ in 0..2 {
                if stable {
                    break;
                }
                self.wait(700)?;
                fresh = self.visual_frame(focus)?;
                stable = frame.matches(&fresh, &points);
            }
            // 像素只作快速通道：仍不稳定时由模型对最新截图做语义核对，确认目标仍在原位才执行。
            if !stable {
                stable = self.verify_action_state(focus, frame, &fresh, tool)?;
            }
            if !stable {
                return Ok(false);
            }
        }
        let script = match tool {
            Tool::Tap { x, y, .. } | Tool::SendMessage { x, y, .. } => {
                let (x, y) = frame.device_point(*x, *y)?;
                format!("input -d 0 tap {x} {y}")
            }
            Tool::LongPress { x, y, .. } => {
                let (x, y) = frame.device_point(*x, *y)?;
                format!("input -d 0 swipe {x} {y} {x} {y} 750")
            }
            Tool::Swipe { x1, y1, x2, y2, .. } => {
                let (x1, y1) = frame.device_point(*x1, *y1)?;
                let (x2, y2) = frame.device_point(*x2, *y2)?;
                format!("input -d 0 swipe {x1} {y1} {x2} {y2} 400")
            }
            Tool::Back {} => "input -d 0 keyevent KEYCODE_BACK".to_owned(),
            Tool::Home {} => "input -d 0 keyevent KEYCODE_HOME".to_owned(),
            Tool::InputText { text, .. } => self.text_command(focus, text)?,
            _ => return Err("不是可派发的设备工具".into()),
        };
        if self.focus()? != *focus || self.readonly() {
            return Err(CHANGED.into());
        }
        self.note("acting", &tool.description())?;
        let actions = self.job.inner.lock().unwrap().status.actions;
        let result = self.shell(&script, permit);
        if let Tool::InputText { text, purpose } = tool {
            let reason = match result {
                Ok(output) => match output.trim() {
                    "RC_INPUT_BLOCKED" => {
                        return Err("输入框所属应用不符或属于敏感输入框，已停止。".into())
                    }
                    "RC_INPUT_NO_FIELD" => Some("未找到支持直接写入的控件"),
                    "RC_INPUT_CONTENT" => Some("输入框可能已有内容"),
                    "RC_INPUT_REFUSED" => Some("控件未接受直接写入"),
                    "RC_INPUT_MANUAL" => Some("系统未能直接填写"),
                    _ => None,
                },
                Err(error) => {
                    self.check()?;
                    if self.job.inner.lock().unwrap().status.actions == actions {
                        return Err(error);
                    }
                    Some("输入命令未返回成功")
                }
            };
            self.wait(850)?;
            self.bind()?;
            let current = self.focus()?;
            if !focus.same_window(&current) {
                return Err(CHANGED.into());
            }
            let after = self.visual_frame(&current)?;
            if reason.is_some() || frame.same_message(&after) {
                self.recover_input(
                    &current,
                    &after,
                    text,
                    *purpose,
                    reason.unwrap_or("输入后画面没有明显变化"),
                )?;
            }
        } else {
            result?;
            self.wait(850)?;
        }
        Ok(true)
    }
    pub fn page_step(
        &mut self,
        focus: &Focus,
        before: &Tree,
        item: Option<&MenuItem>,
    ) -> Result<()> {
        let detail = match item {
            Some(item) => format!("在「{}」点击「{}」", focus.package, item.label),
            None => format!("在「{}」向下滚动列表", focus.package),
        };
        let permit = self.authorize(Action::Step, &detail, None)?;
        self.bind()?;
        if self.readonly() {
            return Err(super::policy::CONTROL_DENIED.into());
        }
        let fresh = self.observe(focus)?.ok_or(CHANGED)?;
        if fresh != *before {
            return Err(CHANGED.into());
        }
        let script = if let Some(item) = item {
            let target = fresh
                .menus()
                .into_iter()
                .find(|m| m == item)
                .ok_or(CHANGED)?;
            let (x, y) = target.area.center();
            format!("input -d 0 tap {x} {y}")
        } else {
            let (x, y1, y2) = fresh.page_scroll().ok_or(CHANGED)?;
            format!("input -d 0 swipe {x} {y1} {x} {y2} 350")
        };
        if self.focus()? != *focus {
            return Err(CHANGED.into());
        }
        self.shell(&script, permit)?;
        self.wait(650)
    }
    pub fn apps(&mut self, name: &str) -> Result<Vec<PhoneApp>> {
        let need_label = matches!(
            self.plan,
            Some(Plan::Explain {} | Plan::Notifications { .. })
        );
        self.lookup_apps(name, need_label)
    }

    pub(super) fn app_label(&mut self, package: &str) -> Result<Option<String>> {
        if let Some(label) = super::screen::known_app(package) {
            return Ok(Some(label.to_owned()));
        }
        Ok(self
            .lookup_apps(package, true)?
            .into_iter()
            .find(|app| app.package == package && !app.name.is_empty() && app.name != package)
            .map(|app| app.name))
    }

    fn lookup_apps(&mut self, name: &str, need_label: bool) -> Result<Vec<PhoneApp>> {
        self.bind()?;
        let allow_miss = !need_label
            && !self.request.revision.is_empty()
            && matches!(self.plan, None | Some(Plan::Visual {}));
        let packages = self.shell(
            &format!("pm list packages --user {}", self.user()?),
            Effect::Read,
        );
        if packages.is_err() && allow_miss {
            self.bind()?;
            return Ok(Vec::new());
        }
        let packages = packages?;
        let installed: std::collections::HashSet<_> = packages
            .lines()
            .filter_map(|l| l.trim().strip_prefix("package:"))
            .filter(|p| p.len() <= 240 && devices::package_valid(p))
            .collect();
        let label = match name.to_ascii_lowercase().as_str() {
            "wechat" => "微信",
            "alipay" => "支付宝",
            "设置" => "系统设置",
            _ => name,
        };
        let direct = installed.iter().copied().find(|package| {
            *package == name
                || (label != "手机桌面"
                    && super::screen::known_app(package)
                        .is_some_and(|app| app.eq_ignore_ascii_case(label)))
        });
        let by_package = |package: &str| PhoneApp {
            name: name.into(),
            package: package.into(),
            system: false,
        };
        if let Some(package) = direct.filter(|_| !need_label) {
            return Ok(vec![by_package(package)]);
        }
        let mut settings = self.settings()?.clone();
        let path = std::path::Path::new(&settings.adb_path).with_file_name("scrcpy.exe");
        settings.scrcpy_path = path.to_string_lossy().into_owned();
        let labels = scrcpy::command(&settings).and_then(|mut cmd| {
            cmd.args([
                format!("--serial={}", self.device.serial),
                "--list-apps".into(),
            ]);
            self.run_tool(&mut cmd, Effect::Read, 1024 * 1024, 16)
        });
        let (mut out, err) = match labels {
            Ok(output) => output,
            Err(_) => {
                self.check()?;
                if direct.is_none() && allow_miss {
                    self.bind()?;
                    return Ok(Vec::new());
                }
                return direct
                    .map(|p| vec![by_package(p)])
                    .ok_or_else(|| "无法读取应用名称，请尝试直接输入「打开 包名」".into());
            }
        };
        out.push(b'\n');
        out.extend(err);
        let mut apps = devices::parse_apps(&String::from_utf8_lossy(&out));
        self.bind()?;
        apps.retain(|a| {
            installed.contains(a.package.as_str())
                && a.name.chars().count() <= 100
                && !a.name.chars().any(char::is_control)
        });
        if let Some(package) = direct {
            let app = apps
                .into_iter()
                .find(|a| a.package == package)
                .unwrap_or_else(|| by_package(package));
            return Ok(vec![app]);
        }
        let key = name.to_lowercase();
        let exact = |a: &PhoneApp| a.name.to_lowercase() == key || a.package.to_lowercase() == key;
        if apps.iter().any(exact) {
            apps.retain(exact);
        } else {
            apps.retain(|a| a.name.to_lowercase().contains(&key));
        }
        apps.sort_by(|a, b| a.package.cmp(&b.package));
        apps.dedup_by(|a, b| a.package == b.package);
        if apps.len() > 8 {
            return Err("同名应用过多，请指定更完整的名称或包名".into());
        }
        Ok(apps)
    }

    // 只接受系统返回的单个组件，类名中的 $ 在传给 shell 时也必须保持原样。
    fn resolve_activity(&self, intent: &str) -> Result<Option<String>> {
        let user = self.user()?;
        let output = self.shell(
            &format!("cmd package resolve-activity --brief --user {user} {intent}"),
            Effect::Read,
        );
        self.check()?;
        let Ok(output) = output else {
            return Ok(None);
        };
        let mut components = output.lines().map(str::trim).filter(|line| {
            line.len() <= 512
                && line.split_once('/').is_some_and(|(pkg, class)| {
                    devices::package_valid(pkg)
                        && !class.is_empty()
                        && class
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'$'))
                })
        });
        Ok(components
            .next()
            .filter(|_| components.next().is_none())
            .map(str::to_owned))
    }

    pub(super) fn home_package(&self) -> Result<Option<String>> {
        Ok(self.resolve_activity(HOME)?.and_then(|component| {
            let (pkg, _) = component.split_once('/')?;
            (pkg != "android").then(|| pkg.to_owned())
        }))
    }

    pub(super) fn go_home(&mut self, focus: &Focus, permit: Effect) -> Result<()> {
        self.bind()?;
        self.verify_page(focus)?;
        self.note("acting", "正在返回手机桌面")?;
        self.shell("input -d 0 keyevent KEYCODE_HOME", permit)?;
        self.wait(650)
    }

    // None 只表示已派发启动命令但未确认前台。拒绝、取消和设备校验失败直接返回错误。
    pub(super) fn launch_app(
        &mut self,
        package: &str,
        permit: Option<Effect>,
        observed: Option<&Focus>,
    ) -> Result<Option<Focus>> {
        self.bind()?;
        if self.readonly() || !devices::package_valid(package) {
            return Err(CHANGED.into());
        }
        if let Some(permit) = permit {
            let user = self.user()?;
            let intent = format!("{MAIN} -p {package}");
            let intent = match self.resolve_activity(&intent)? {
                Some(component) if component.starts_with(&format!("{package}/")) => {
                    format!("{MAIN} -n '{component}'")
                }
                _ => intent,
            };
            if let Some(before) = observed {
                let current = self.focus()?;
                if current.package == package {
                    return Ok(Some(current));
                }
                if current != *before {
                    return Err(CHANGED.into());
                }
                if matches!(self.plan, Some(Plan::Visual {})) {
                    self.verify_page(before)?;
                }
            }
            let actions = self.job.inner.lock().unwrap().status.actions;
            let result = self.shell(
                &format!("am start --display 0 --user {user} {intent}"),
                permit,
            );
            // 部分系统在应用已启动时仍返回错误，以主屏前台包名为准。
            if let Err(error) = result {
                if self.job.inner.lock().unwrap().status.actions == actions {
                    return Err(error);
                }
                self.note("checking", "ADB 启动命令未返回成功，正在核对主屏前台应用")?;
            } else {
                self.note("checking", "正在核实 ADB 启动后的主屏前台应用")?;
            }
        }
        self.poll_foreground(package)
    }

    pub fn start_page(
        &mut self,
        request: Destination<'_>,
        permit: Option<Effect>,
    ) -> Result<Focus> {
        if let Destination::App(package) = request {
            return self
                .launch_app(package, permit, None)?
                .ok_or_else(|| format!("未能确认「{package}」在主屏前台，请在手机上核对。"));
        }
        self.bind()?;
        if self.readonly() {
            return Err("当前只允许基础查询".into());
        }
        let user = self.user()?;
        let settings = "com.android.settings";
        let (package,args)=match request {
            Destination::Page(page)=> (settings,format!("-a {} -p {settings}",page.spec().1)),
            Destination::Notifications(app) if devices::package_valid(app)=> (settings,
                format!("-a android.settings.APP_NOTIFICATION_SETTINGS -p {settings} --es android.provider.extra.APP_PACKAGE {app}")),
            Destination::Map(app,query) if devices::package_valid(app)=> {
                let encoded=tauri::Url::parse("geo:0,0").map(|mut url|{
                    url.query_pairs_mut().append_pair("q",query);
                    url.to_string()
                }).map_err(|_|"地点格式无效")?;
                if encoded.contains('\'') {return Err("地点格式无效".into());}
                (app, format!("-a android.intent.action.VIEW -d '{encoded}' -p {app}"))
            }
            _=>return Err("无法确认目标应用".into()),
        };
        if let Some(permit) = permit {
            let component = self.shell(
                &format!("cmd package resolve-activity --brief --user {user} {args}"),
                Effect::Read,
            )?;
            if !component.lines().any(|s| {
                s.trim()
                    .split_once('/')
                    .is_some_and(|(pkg, _)| pkg == package)
            }) {
                return Err("手机没有匹配的启动入口，请手动打开对应页面".into());
            }
            self.shell(
                &format!("am start -W --display 0 --user {user} {args}"),
                permit,
            )?;
        }
        self.poll_foreground(package)?.ok_or_else(|| {
            format!("已请求打开页面，但未能确认「{package}」在主屏前台，请在手机上核对。")
        })
    }

    // 启动动画或启动页切换期间焦点可能暂时为空。只重读焦点，不重发启动命令。
    pub(super) fn poll_foreground(&self, package: &str) -> Result<Option<Focus>> {
        for _ in 0..8 {
            self.wait(320)?;
            if let Ok(f) = self.focus() {
                if f.package == package {
                    return Ok(Some(f));
                }
            }
        }
        self.check()?;
        Ok(None)
    }
    pub fn gesture(&mut self, focus: &Focus, tree: &Tree, action: Gesture) -> Result<()> {
        let permit = match action {
            Gesture::Scroll => self.authorize(Action::Step, "在显示设置中向下滚动列表", None)?,
            Gesture::Dark(desired) => self.authorize(
                Action::Change,
                &format!(
                    "显示设置 · 深色模式\n{} → {}。仅点击这个开关一次。",
                    on_off(!desired),
                    on_off(desired)
                ),
                None,
            )?,
        };
        self.bind()?;
        if self.readonly() || !focus.settings() || self.tree(focus)? != *tree {
            return Err(CHANGED.into());
        }
        let command = match action {
            Gesture::Scroll => {
                let (x, y1, y2) = tree.scroll().ok_or(CHANGED)?;
                format!("input -d 0 swipe {x} {y1} {x} {y2} 350")
            }
            Gesture::Dark(desired) => {
                let control = tree
                    .dark()
                    .filter(|c| c.value != desired && c.clickable)
                    .ok_or(CHANGED)?;
                let (x, y) = control.area.center();
                format!("input -d 0 tap {x} {y}")
            }
        };
        if self.focus()? != *focus {
            return Err(CHANGED.into());
        }
        self.shell(&command, permit)?;
        self.wait(700)
    }
}

pub(super) enum Destination<'a> {
    Page(super::policy::Page),
    Notifications(&'a str),
    App(&'a str),
    Map(&'a str, &'a str),
}
pub(super) enum Gesture {
    Scroll,
    Dark(bool),
}

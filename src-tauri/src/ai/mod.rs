mod android;
mod credential;
mod engine;
mod policy;
pub(crate) mod provider;
mod screen;
mod vision;
mod visual;

use crate::{
    device_of,
    model::{Connected, Device},
    AppState,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use policy::{Plan, Shortcut};
pub(crate) use provider::Config;
use serde::{Deserialize, Serialize};
use std::{
    process::{Child, Command},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};

type Result<T> = std::result::Result<T, String>;
const EXPIRED: &str = "等待确认超过 30 秒，本次授权已失效";
const BUDGET: &str = "已达到任务时间或操作上限，请核对手机状态";
const STOP: &str = "本轮已停止";
const MAX_CALLS: u8 = 20;
const MAX_ACTIONS: u8 = 16;

fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[derive(Default)]
pub(crate) struct ManagerState {
    current: Mutex<Option<Arc<Job>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    device_id: String,
    goal: String,
    shortcut: Option<Shortcut>,
    revision: String,
    /// 本次会话的思考强度覆盖：none / low / medium / high / xhigh / max；空值使用模型档案默认。
    #[serde(default)]
    reasoning_effort: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Approval {
    id: String,
    title: String,
    detail: String,
    choices: Vec<String>,
    image: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    run_id: String,
    device_id: String,
    seq: u32,
    phase: &'static str,
    summary: String,
    link: String,
    model: String,
    view_only: bool,
    history: Vec<String>,
    calls: u8,
    images: u8,
    actions: u8,
    tokens: Option<u64>,
    elapsed: u64,
    approval: Option<Approval>,
    terminal: bool,
}

struct State {
    status: Status,
    epoch: u64,
    heartbeat: Instant,
    started: Instant,
    spent: Duration,
    waiting: Option<Instant>,
    answer: Option<usize>,
    preview: Option<Arc<Vec<u8>>>,
    nav_sent: bool,
    mutation_sent: bool,
    send_dispatched: bool,
}

impl State {
    fn runtime(&self) -> Duration {
        if self.waiting.is_some() || self.status.phase == "paused" || self.status.terminal {
            self.spent
        } else {
            self.spent + self.started.elapsed()
        }
    }
    fn set(&mut self, phase: &'static str, message: &str) {
        self.status.seq += 1;
        self.status.elapsed = self.runtime().as_secs();
        self.status.phase = phase;
        self.status.summary = message.to_owned();
        if self.status.history.last().map_or(true, |s| s != message) {
            if self.status.history.len() == 24 {
                self.status.history.remove(0);
            }
            self.status.history.push(message.to_owned());
        }
    }
    fn clear(&mut self) {
        self.waiting = None;
        self.preview = None;
        self.answer = None;
        self.status.approval = None;
    }
    fn finish(&mut self, phase: &'static str, reason: &str) {
        self.spent = self.runtime();
        self.started = Instant::now();
        self.clear();
        let message = if self.send_dispatched && phase != "complete" {
            format!("{reason}\n已下发一次发送操作，请在手机上核实结果，勿重复发送。")
        } else if self.mutation_sent && phase != "complete" {
            format!("{reason}。修改已下发，结果未核实，请在手机上确认，勿重复点击")
        } else if self.status.actions > 0 && matches!(phase, "stopped" | "taken" | "failed") {
            format!("{reason}。已下发设备操作，请核对当前页面")
        } else {
            reason.to_owned()
        };
        self.set(phase, &message);
        self.status.terminal = true;
        self.epoch += 1;
    }
    fn pause(&mut self, reason: &str) {
        if self.status.terminal || self.status.phase == "paused" {
            return;
        }
        self.spent = self.runtime();
        self.started = Instant::now();
        self.clear();
        self.epoch += 1;
        self.set("paused", reason);
    }
    fn guard(&mut self, epoch: u64) -> Result<()> {
        if !self.status.terminal && self.status.phase != "paused" {
            // 多步视觉操作包含多次截图和推理。延长运行时间，仍沿用原有请求和动作上限。
            let seconds = if self.status.images > 0 && !self.status.view_only {
                420
            } else {
                180
            };
            if self.heartbeat.elapsed() > Duration::from_secs(7) {
                self.pause("助手面板失联，已暂停。继续时将重新核对设备");
            } else if self.runtime() >= Duration::from_secs(seconds) {
                self.finish("failed", BUDGET);
            } else if self
                .waiting
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(30))
            {
                self.finish("stopped", EXPIRED);
            }
        }
        if self.status.terminal || self.status.phase == "paused" || self.epoch != epoch {
            return Err(STOP.into());
        }
        Ok(())
    }
}

struct Job {
    serial: String,
    transport: String,
    inner: Mutex<State>,
}

impl Job {
    fn emit(&self, app: &AppHandle) -> Status {
        let status = self.inner.lock().unwrap().status.clone();
        let _ = app.emit_to("main", "ai-progress", &status);
        status
    }
}

fn current(app: &AppHandle) -> Option<Arc<Job>> {
    app.state::<AppState>().ai.current.lock().unwrap().clone()
}

pub(crate) fn active(app: &AppHandle) -> bool {
    current(app).is_some_and(|job| !job.inner.lock().unwrap().status.terminal)
}

pub(crate) fn interrupt(app: &AppHandle, device: Option<&str>, reason: &str) {
    if let Some(job) = current(app) {
        let mut s = job.inner.lock().unwrap();
        if s.status.terminal || device.is_some_and(|id| id != s.status.device_id) {
            return;
        }
        s.finish("stopped", reason);
        drop(s);
        job.emit(app);
    }
}

pub(crate) fn hidden(app: &AppHandle) {
    if let Some(job) = current(app) {
        job.inner.lock().unwrap().pause("主窗口已隐藏，已暂停任务");
        job.emit(app);
    }
}

pub(crate) fn connections(app: &AppHandle, list: &[Connected]) {
    if let Some(job) = current(app) {
        if !list.iter().any(|c| {
            c.serial == job.serial && c.transport_id == job.transport && c.state == "device"
        }) {
            let mut s = job.inner.lock().unwrap();
            if !s.status.terminal {
                s.finish("stopped", "设备连接已变化，重新连接后请发起新任务");
                drop(s);
                job.emit(app);
            }
        }
    }
}

fn lookup(app: &AppHandle, run_id: &str) -> Result<Arc<Job>> {
    current(app)
        .filter(|j| j.inner.lock().unwrap().status.run_id == run_id)
        .ok_or_else(|| "任务已失效".into())
}

#[tauri::command]
pub fn ai_status(app: AppHandle) -> Option<Status> {
    current(&app).map(|j| j.inner.lock().unwrap().status.clone())
}

#[tauri::command]
pub fn ai_heartbeat(app: AppHandle, run_id: String) -> Result<Status> {
    let job = lookup(&app, &run_id)?;
    let mut s = job.inner.lock().unwrap();
    let epoch = s.epoch;
    let _ = s.guard(epoch);
    s.heartbeat = Instant::now();
    s.status.elapsed = s.runtime().as_secs();
    Ok(s.status.clone())
}

#[tauri::command(async)]
pub fn ai_preview(app: AppHandle, run_id: String, approval_id: String) -> Result<String> {
    let job = lookup(&app, &run_id)?;
    let mut s = job.inner.lock().unwrap();
    let epoch = s.epoch;
    s.guard(epoch)?;
    if s.status
        .approval
        .as_ref()
        .map_or(true, |a| a.id != approval_id)
    {
        return Err(EXPIRED.into());
    }
    let png = s.preview.clone().ok_or(EXPIRED)?;
    drop(s);
    Ok(STANDARD.encode(png.as_slice()))
}

#[tauri::command]
pub fn ai_decide(
    app: AppHandle,
    run_id: String,
    approval_id: String,
    choice: Option<usize>,
) -> Result<Status> {
    let job = lookup(&app, &run_id)?;
    let mut s = job.inner.lock().unwrap();
    let epoch = s.epoch;
    s.guard(epoch)?;
    let pending = s.status.approval.as_ref().ok_or(EXPIRED)?;
    if pending.id != approval_id || choice.is_some_and(|i| i >= pending.choices.len()) {
        return Err(EXPIRED.into());
    }
    if let Some(index) = choice {
        s.clear();
        s.answer = Some(index);
        s.started = Instant::now();
        s.set("review", "已收到选择，正在复核");
    } else {
        s.finish("stopped", "已拒绝本次请求，任务已停止");
    }
    drop(s);
    Ok(job.emit(&app))
}

#[tauri::command]
pub fn ai_control(app: AppHandle, run_id: String, action: String) -> Result<Status> {
    let job = lookup(&app, &run_id)?;
    let mut s = job.inner.lock().unwrap();
    if !s.status.terminal {
        match action.as_str() {
            "stop" => s.finish("stopped", "用户已停止任务"),
            "takeOver" => s.finish("taken", "控制权已交还给你"),
            "pause" => s.pause("已暂停，原授权失效。继续时会重新核对设备"),
            "resume" if s.status.phase == "paused" => {
                s.started = Instant::now();
                s.heartbeat = s.started;
                s.set("checking", "正在重新核对连接和页面");
            }
            _ => return Err("当前任务状态不支持该操作".into()),
        }
    }
    drop(s);
    Ok(job.emit(&app))
}

#[tauri::command(async)]
pub fn ai_set_permission(
    app: AppHandle,
    device_id: String,
    serial: String,
    full_control: bool,
) -> Result<crate::model::Snapshot> {
    let state = app.state::<AppState>();
    let slot = state.ai.current.lock().unwrap();
    if slot.as_ref().is_some_and(|job| {
        let s = job.inner.lock().unwrap();
        !s.status.terminal && s.status.device_id == device_id
    }) {
        return Err("请先结束此设备的 AI 任务再修改权限".into());
    }
    crate::change_store(&app, |store| {
        let device = store
            .devices
            .iter_mut()
            .find(|d| d.id == device_id && d.serial == serial)
            .ok_or("设备档案已变化，请重新打开 AI 助手")?;
        device.ai_full_control = full_control;
        Ok(())
    })?;
    drop(slot);
    Ok(crate::snapshot(&app))
}

#[tauri::command(async)]
pub fn ai_start(app: AppHandle, mut request: Request) -> Result<Status> {
    request.goal = request.goal.trim().to_owned();
    if let Some(effort) = request.reasoning_effort.as_deref().map(str::trim) {
        if !effort.is_empty() && !provider::valid_effort(effort) {
            return Err("思考强度只能是 none、low、medium、high、xhigh 或 max".into());
        }
        request.reasoning_effort = (!effort.is_empty()).then(|| effort.to_owned());
    }
    if matches!(request.shortcut, Some(Shortcut::Screen)) {
        request.goal = "现在手机在什么页面？请根据画面说明当前应用、具体页面和可见的主要内容，只查看，不操作。".into();
    } else if request.shortcut.is_none() {
        if request.goal.is_empty() || request.goal.chars().count() > 500 {
            return Err("请输入 1 至 500 个字符的任务".into());
        }
        if policy::sensitive(&request.goal) {
            return Err("指令疑似包含密码、验证码或其他敏感数据，未发送。请去除后再试".into());
        }
        if request.revision.is_empty()
            && !policy::screen_question(&request.goal)
            && policy::launch_name(&request.goal).is_none()
        {
            return Err(
                "可直接输入「打开微信」或「打开 包名」、询问当前页面或选择本地快捷任务。其他指令请先配置并测试模型。"
                    .into(),
            );
        }
    }
    let device = device_of(&app, &request.device_id)?;
    let state = app.state::<AppState>();
    let tracker = state.tracker.lock().unwrap();
    let conn = tracker
        .connections
        .iter()
        .find(|c| c.serial == device.serial && c.state == "device")
        .ok_or("请先连接设备并授权调试")?;
    let mut slot = state.ai.current.lock().unwrap();
    if slot
        .as_ref()
        .is_some_and(|j| !j.inner.lock().unwrap().status.terminal)
    {
        return Err("已有 AI 任务，请先接管或停止它".into());
    }
    let now = Instant::now();
    let status = Status {
        run_id: id(),
        device_id: device.id.clone(),
        seq: 1,
        phase: "checking",
        summary: "正在核对设备与锁屏状态".into(),
        link: String::new(),
        model: if request.revision.is_empty() {
            String::new()
        } else {
            "正在核对模型".into()
        },
        view_only: matches!(request.shortcut, Some(Shortcut::Screen)),
        history: vec![],
        calls: 0,
        images: 0,
        actions: 0,
        tokens: Some(0),
        elapsed: 0,
        approval: None,
        terminal: false,
    };
    let job = Arc::new(Job {
        serial: conn.serial.clone(),
        transport: conn.transport_id.clone(),
        inner: Mutex::new(State {
            status: status.clone(),
            epoch: 0,
            heartbeat: now,
            started: now,
            spent: Duration::ZERO,
            waiting: None,
            answer: None,
            preview: None,
            nav_sent: false,
            mutation_sent: false,
            send_dispatched: false,
        }),
    });
    *slot = Some(job.clone());
    drop(slot);
    drop(tracker);
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut worker = Worker {
            app: handle,
            job,
            device,
            request,
            epoch: 0,
            provider: None,
            target: None,
            plan: None,
            selected: None,
            settings: None,
            original_focus: None,
            navigation: screen::Navigation::default(),
            visual: visual::Session::default(),
        };
        worker.run();
    });
    Ok(status)
}

struct Worker {
    app: AppHandle,
    job: Arc<Job>,
    device: Device,
    request: Request,
    epoch: u64,
    provider: Option<provider::Provider>,
    target: Option<crate::unlock::AiTarget>,
    settings: Option<crate::model::Settings>,
    plan: Option<Plan>,
    selected: Option<devices::PhoneApp>,
    original_focus: Option<android::Focus>,
    navigation: screen::Navigation,
    visual: visual::Session,
}
use crate::devices;

// 每个非只读命令都必须携带本轮生成的一次性许可。暂停后代次改变，旧许可失效。
enum Effect {
    Read,
    Approved(Action, u64),
}

#[derive(PartialEq, Clone, Copy)]
enum Action {
    Navigate,
    Step,
    Change,
    Send,
}

impl Worker {
    fn run(&mut self) {
        loop {
            let result = self.execute();
            let mut s = self.job.inner.lock().unwrap();
            if s.guard(self.epoch).is_ok() {
                let failure = if s.status.actions > 0 {
                    "partial"
                } else {
                    "failed"
                };
                match result {
                    Ok((phase, summary)) => s.finish(phase, &summary),
                    Err(e) => {
                        crate::track::diag(&format!("ai task ended: {e}"));
                        s.finish(failure, &e)
                    }
                }
            }
            drop(s);
            self.job.emit(&self.app);
            let wait = Instant::now();
            loop {
                let mut s = self.job.inner.lock().unwrap();
                if s.status.terminal {
                    return;
                }
                if s.status.phase != "paused" {
                    self.epoch = s.epoch;
                    break;
                }
                if wait.elapsed() >= Duration::from_secs(300) {
                    s.finish("stopped", "暂停超过 5 分钟，任务已结束");
                    drop(s);
                    self.job.emit(&self.app);
                    return;
                }
                drop(s);
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    fn check(&self) -> Result<()> {
        self.job.inner.lock().unwrap().guard(self.epoch)
    }
    fn note(&self, phase: &'static str, text: &str) -> Result<()> {
        let mut s = self.job.inner.lock().unwrap();
        s.guard(self.epoch)?;
        s.set(phase, text);
        drop(s);
        self.job.emit(&self.app);
        Ok(())
    }
    fn wait(&self, ms: u64) -> Result<()> {
        crate::adb::wait_delay(ms, &|| self.check().is_err());
        self.check()
    }
    fn approve(
        &self,
        title: &str,
        detail: &str,
        choices: Vec<String>,
        preview: Option<Arc<Vec<u8>>>,
    ) -> Result<usize> {
        let mut s = self.job.inner.lock().unwrap();
        s.guard(self.epoch)?;
        s.spent = s.runtime();
        s.waiting = Some(Instant::now());
        s.status.approval = Some(Approval {
            id: id(),
            title: title.into(),
            detail: detail.into(),
            choices,
            image: preview.is_some(),
        });
        s.preview = preview;
        s.set("waiting", title);
        drop(s);
        self.job.emit(&self.app);
        loop {
            self.wait(70)?;
            let mut s = self.job.inner.lock().unwrap();
            s.guard(self.epoch)?;
            if let Some(choice) = s.answer.take() {
                return Ok(choice);
            }
        }
    }
    fn authorize(
        &self,
        action: Action,
        detail: &str,
        preview: Option<Arc<Vec<u8>>>,
    ) -> Result<Effect> {
        self.check()?;
        if self.readonly() || self.job.inner.lock().unwrap().status.view_only {
            return Err(policy::CONTROL_DENIED.into());
        }
        if action == Action::Send {
            let image = preview.ok_or("缺少发送预览，已停止")?;
            self.approve(
                "确认发送消息",
                detail,
                vec!["确认发送一次".into()],
                Some(image),
            )?;
        } else if !self.device.ai_full_control {
            self.approve("请求批准操作", detail, vec!["批准这一次".into()], preview)?;
        }
        Ok(Effect::Approved(action, self.epoch))
    }
    // 取消与实际派发在同一把锁内排序。只在创建子进程时持锁，不等待设备返回。
    fn dispatch(&self, cmd: &mut Command, effect: Effect) -> Result<Child> {
        if matches!(effect, Effect::Approved(..)) && self.readonly() {
            return Err(policy::CONTROL_DENIED.into());
        }
        let mut s = self.job.inner.lock().unwrap();
        s.guard(self.epoch)?;
        if let Effect::Approved(action, epoch) = effect {
            if epoch != s.epoch || s.status.view_only {
                return Err(policy::CONTROL_DENIED.into());
            }
            if s.status.actions >= MAX_ACTIONS
                || s.mutation_sent
                || s.send_dispatched
                || (action == Action::Navigate && s.nav_sent)
            {
                return Err(BUDGET.into());
            }
        }
        let child = cmd.spawn().map_err(|_| "无法启动内置设备工具")?;
        if let Effect::Approved(action, _) = effect {
            s.status.actions += 1;
            s.mutation_sent |= action == Action::Change;
            s.send_dispatched |= action == Action::Send;
            s.nav_sent |= action == Action::Navigate;
        }
        Ok(child)
    }
}

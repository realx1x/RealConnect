// AI 助手：会话 + 聊天框视图。会话保存在 localStorage（仅文字，不保存截图）。
// 模型档案（多个）由 Rust 保存；密钥在 Windows 凭据管理器。
const aiAssistant = (() => {
  const STORAGE_KEY = "rc.ai.sessions";
  const EFFORTS = ["none", "low", "medium", "high", "xhigh", "max"];
  const EFFORT_TEXT = { none: "关闭", low: "低", medium: "中", high: "高", xhigh: "超高", max: "最大" };
  const MAX_CALLS = 20;
  const SHORTCUTS = {
    screen: "现在手机在什么页面？请根据画面说明当前应用、具体页面和可见的主要内容，只查看，不操作。",
    info: "查看手机型号、Android 版本、电量和存储。",
    battery: "查询当前电量、充电状态和电池温度。",
    storage: "查询数据分区可用容量和总容量。",
    lowBattery: "电量低于 30% 且正在放电时，打开省电设置，不修改开关。",
    wechat: "查看微信的系统通知总开关，不更改设置。",
    readDark: "查询系统深色模式设置。",
    darkOn: "开启深色模式。",
    darkOff: "关闭深色模式。",
  };
  const PHASES = {
    checking: "正在核实", reading: "读取中", model: "等待模型", waiting: "等待确认", review: "复核中",
    acting: "操作中", paused: "已暂停", complete: "已核实", advice: "仅供参考", failed: "未完成",
    interpreted: "已解读", visual_done: "模型已完成", partial: "请手动核实", stopped: "已停止", taken: "已接管",
  };

  let profiles = [];
  let sessions = loadSessions();
  // 启动时默认选中最近更新的会话，避免每次打开 AI 页面都新建空会话。
  let currentId = sessions[0]?.id || null;
  let task = null;            // 运行中任务的后端状态
  let taskSession = null;     // 运行中任务所属会话 id
  let pendingShortcut = null; // 通过快捷菜单选择的本地任务
  let starting = false;
  let ticking = false;
  let timer = null;
  let reviewId = null;
  let expires = 0;
  let sending = false;
  let savingPermission = false;
  let configuring = false;
  let editing = null;         // 配置对话框中的模型档案副本

  const uid = () => (crypto.randomUUID ? crypto.randomUUID() : `${Date.now()}-${Math.random().toString(16).slice(2)}`);
  const errorText = (e) => typeof e === "string" ? e : (e?.message || "操作未完成，请重试");

  /* ============================ 会话存储 ============================ */
  function loadSessions() {
    try {
      const raw = JSON.parse(localStorage.getItem(STORAGE_KEY) || "[]");
      if (!Array.isArray(raw)) return [];
      const list = raw.filter(s => s && typeof s.id === "string").map(s => ({
        id: s.id,
        title: typeof s.title === "string" && s.title ? s.title : "新会话",
        deviceId: typeof s.deviceId === "string" ? s.deviceId : "",
        profileId: typeof s.profileId === "string" ? s.profileId : "",
        effort: EFFORTS.includes(s.effort) ? s.effort : "",
        createdAt: Number(s.createdAt) || Date.now(),
        updatedAt: Number(s.updatedAt) || Date.now(),
        messages: Array.isArray(s.messages)
          ? s.messages.filter(m => m && (m.role === "user" || m.role === "assistant") && typeof m.text === "string")
            .map(m => ({ role: m.role, text: m.text, phase: typeof m.phase === "string" ? m.phase : "", meta: typeof m.meta === "string" ? m.meta : "" }))
          : [],
      }));
      // 只保留最新的一个空会话，清理旧版本每次打开页面遗留的空「新会话」。
      const firstEmpty = list.findIndex(s => s.messages.length === 0);
      return list.filter((s, i) => s.messages.length > 0 || i === firstEmpty);
    } catch { return []; }
  }
  function saveSessions() {
    try {
      sessions.sort((a, b) => b.updatedAt - a.updatedAt);
      while (sessions.length > 30) sessions.pop();
      localStorage.setItem(STORAGE_KEY, JSON.stringify(sessions));
    } catch { /* 存储失败不影响当前会话 */ }
  }
  const current = () => sessions.find(s => s.id === currentId) || null;
  function newSession(patch = {}) {
    const now = Date.now();
    const s = { id: uid(), title: "新会话", deviceId: "", profileId: "", effort: "", createdAt: now, updatedAt: now, messages: [], ...patch };
    sessions.unshift(s);
    currentId = s.id;
    saveSessions();
    return s;
  }
  function removeSession(id) {
    if (task && taskSession === id) return;
    sessions = sessions.filter(s => s.id !== id);
    if (currentId === id) currentId = sessions[0]?.id || null;
    saveSessions();
  }

  /* ============================ 模型与设备 ============================ */
  const devices = () => (S.snap?.devices || []);
  const deviceOf = (session) => devices().find(d => d.id === session?.deviceId) || null;
  const profileOf = (session) => profiles.find(p => p.id === session?.profileId) || null;
  const ready = (p) => Boolean(p && p.enabled && p.format !== "untested");
  const visual = (p) => Boolean(ready(p) && p.vision);
  const effortOf = (session) => {
    if (session && EFFORTS.includes(session.effort)) return session.effort;
    const p = profileOf(session);
    return p && EFFORTS.includes(p.reasoningEffort) ? p.reasoningEffort : "none";
  };
  const deviceReadOnly = (dev) => !dev || /(?:^|\s)(?:-n|--no-control|--display-id|--new-display|--otg|--video-source)(?:=|\s|$)/.test(dev.options?.extraArgs || "") ||
    (S.snap?.appWindows || []).some(([id]) => id === dev.id);
  const active = () => starting || Boolean(task && !task.terminal);

  function capabilityText(p) {
    if (!p || p.format === "untested") return "待测试";
    const base = p.format === "text" ? "只读解读和建议" : p.format === "tools" ? "文本 · 工具调用" : "文本 · 结构化任务";
    const suffix = ` · 思考 ${EFFORT_TEXT[p.reasoningEffort] || p.reasoningEffort}`;
    if (!p.vision) return base + " · 未确认识图" + suffix;
    return (p.format === "text" ? "截图解读" : p.visionTools ? "截图解读 · 视觉工具调用" : "截图解读 · 结构化操作") + suffix;
  }

  async function loadProfiles() {
    try { profiles = (await invoke("ai_list_profiles")).profiles || []; }
    catch { profiles = []; }
  }

  /* ============================ 会话列表 ============================ */
  function renderSessionList() {
    const list = $("ai-session-list");
    if (!list) return;
    const ordered = [...sessions].sort((a, b) => b.updatedAt - a.updatedAt);
    list.replaceChildren(...ordered.map(s => {
      const li = document.createElement("li");
      li.className = "ai-session" + (s.id === currentId ? " is-active" : "");
      const pick = document.createElement("button");
      pick.type = "button";
      pick.className = "ai-session__pick";
      const running = task && !task.terminal && taskSession === s.id;
      const dev = devices().find(d => d.id === s.deviceId);
      const p = profiles.find(x => x.id === s.profileId);
      pick.innerHTML = `<strong>${esc(s.title)}</strong><small>${esc(dev?.name || "未选择设备")} · ${esc(p?.name || "未选择模型")}</small>`;
      if (running) {
        const dot = document.createElement("i");
        dot.className = "ai-session__live";
        dot.title = "任务进行中";
        pick.append(dot);
      }
      pick.onclick = () => { if (s.id === currentId) return; currentId = s.id; saveSessions(); renderAll(); };
      const del = document.createElement("button");
      del.type = "button";
      del.className = "ai-session__del";
      del.title = "删除会话";
      del.setAttribute("aria-label", `删除会话 ${s.title}`);
      del.textContent = "×";
      del.disabled = Boolean(running);
      del.onclick = async (event) => {
        event.stopPropagation();
        if (running) return;
        if (s.messages.length && !(await confirmAction({ title: "删除会话？", message: `将移除「${s.title}」的本地对话记录。`, confirmText: "删除" }))) return;
        removeSession(s.id);
        renderAll();
      };
      li.append(pick, del);
      return li;
    }));
  }

  /* ============================ 消息渲染 ============================ */
  function replyText(parent, value) {
    let start = 0;
    for (const match of value.matchAll(/`([^`]+)`|\*\*([^*]+)\*\*|__([^_]+)__|\*([^*\s][^*]*?)\*/g)) {
      parent.append(value.slice(start, match.index));
      const span = document.createElement(match[1] ? "code" : match[4] ? "em" : "strong");
      span.textContent = match[1] || match[2] || match[3] || match[4];
      parent.append(span);
      start = match.index + match[0].length;
    }
    parent.append(value.slice(start));
  }

  // 将模型回复的轻量 Markdown 渲染为固定排版元素，不使用 innerHTML。
  function renderReply(container, text) {
    const lines = text.replace(/\r\n?/g, "\n").split("\n");
    const content = document.createDocumentFragment();
    const caption = document.createElement("div");
    caption.className = "ai-reply-caption";
    caption.textContent = lines.shift() || "";
    content.append(caption);
    const listItem = /^(\s*)(?:[-+*]\s+|[-+](?=\*\*)|•\s*|(\d{1,5})[.)、](?:\s+|(?=[\u4e00-\u9fff*])))(.+)$/;
    const lists = [];
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (!line) continue;
      const item = lines[i].match(listItem);
      const body = item ? item[3] : line;
      const title = body.match(/^#{1,6}\s+(.+)$/);
      const group = /^\*\*[^*]+\*\*[:：]?$/.test(body) &&
        (!item || (!item[1] && lines[i + 1]?.match(listItem)?.[1].length > 0));
      if (item && !group && !title) {
        const level = item[1].replace(/\t/g, "    ").length;
        const type = item[2] ? "ol" : "ul";
        while (lists.length && lists.at(-1).level > level) lists.pop();
        if (lists.at(-1)?.level === level && lists.at(-1).type !== type) lists.pop();
        if (lists.at(-1)?.level !== level) {
          const list = document.createElement(type);
          if (item[2]) list.start = Number(item[2]);
          (lists.at(-1)?.list.lastElementChild || content).append(list);
          lists.push({ level, type, list });
        }
        const row = document.createElement("li");
        replyText(row, body);
        lists.at(-1).list.append(row);
        continue;
      }
      lists.length = 0;
      if (/^```[^`]*$/.test(line)) {
        const pre = document.createElement("pre");
        const start = ++i;
        while (i < lines.length && !lines[i].trim().startsWith("```")) i++;
        pre.textContent = lines.slice(start, i).join("\n");
        content.append(pre);
      } else if (/^(-{3,}|\*{3,})$/.test(line)) {
        content.append(document.createElement("hr"));
      } else {
        const quote = /^>\s+/.test(line);
        const block = document.createElement(title || group ? "h3" : quote ? "blockquote" : "p");
        replyText(block, title ? title[1] : quote ? line.slice(1).trimStart() : body);
        content.append(block);
      }
    }
    container.replaceChildren(content);
  }

  function usageText(t) {
    return `${t.actions} 次设备操作 · ${t.calls} 次模型请求 · ${t.images} 张图片 · ${t.tokens ?? "未知"} tokens · ${t.elapsed} 秒`;
  }

  function messageNode(m) {
    const row = document.createElement("article");
    row.className = `ai-msg ai-msg--${m.role}`;
    if (m.role === "user") {
      const bubble = document.createElement("div");
      bubble.className = "ai-msg__bubble";
      bubble.textContent = m.text;
      row.append(bubble);
      return row;
    }
    const head = document.createElement("div");
    head.className = "ai-msg__head";
    const who = document.createElement("strong");
    who.textContent = "AI 助手";
    head.append(who);
    if (m.phase) {
      const badge = document.createElement("span");
      badge.className = "ai-badge";
      badge.dataset.phase = m.phase;
      badge.textContent = PHASES[m.phase] || m.phase;
      head.append(badge);
    }
    const body = document.createElement("div");
    body.className = "ai-msg__body";
    const formatted = ["interpreted", "visual_done", "advice"].includes(m.phase) && m.text.includes("\n");
    if (formatted) {
      body.classList.add("ai-reply");
      renderReply(body, m.text);
    } else {
      body.textContent = m.text;
    }
    row.append(head, body);
    if (m.meta) {
      const meta = document.createElement("div");
      meta.className = "ai-msg__meta";
      meta.textContent = m.meta;
      row.append(meta);
    }
    return row;
  }

  /* ============================ 运行中任务 ============================ */
  function liveNode() {
    const card = document.createElement("article");
    card.className = "ai-msg ai-msg--assistant ai-live";
    const head = document.createElement("div");
    head.className = "ai-msg__head";
    const who = document.createElement("strong");
    who.textContent = "AI 助手";
    const phase = document.createElement("span");
    phase.className = "ai-badge";
    phase.dataset.phase = task.phase;
    phase.textContent = PHASES[task.phase] || task.phase;
    head.append(who, phase);
    card.append(head);

    const summary = document.createElement("p");
    summary.className = "ai-live__summary";
    summary.textContent = task.summary || "";
    card.append(summary);

    if (task.history?.length > 1) {
      const ol = document.createElement("ol");
      ol.className = "ai-live__history";
      for (const entry of task.history.slice(0, -1).slice(-8)) {
        const li = document.createElement("li");
        li.textContent = entry;
        ol.append(li);
      }
      card.append(ol);
    }

    if (task.approval) {
      const box = document.createElement("section");
      box.className = "ai-review";
      const top = document.createElement("div");
      top.className = "ai-row ai-split";
      const q = document.createElement("strong");
      q.textContent = task.approval.title;
      const left = document.createElement("small");
      left.id = "ai-expiry";
      top.append(q, left);
      box.append(top);
      if (task.approval.detail) {
        const detail = document.createElement("p");
        detail.className = "ai-review__detail";
        detail.textContent = task.approval.detail;
        box.append(detail);
      }
      if (task.approval.image) {
        const img = document.createElement("img");
        img.id = "ai-preview";
        img.alt = "本次操作预览，点击可切换大小";
        img.hidden = true;
        img.setAttribute("data-glass-skip", "");
        box.append(img);
      }
      const choices = document.createElement("div");
      choices.className = "actions";
      choices.id = "ai-choices";
      box.append(choices);
      card.append(box);
    }

    const foot = document.createElement("div");
    foot.className = "ai-live__foot";
    const usage = document.createElement("span");
    usage.className = "ai-msg__meta";
    usage.textContent = usageText(task);
    foot.append(usage);
    const controls = document.createElement("div");
    controls.className = "actions";
    const mk = (label, cls, action) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = `btn ${cls}`;
      b.innerHTML = `<span>${label}</span>`;
      b.onclick = () => control(action);
      return b;
    };
    const paused = task.phase === "paused";
    if (paused) controls.append(mk("继续", "ghost tiny", "resume"));
    else controls.append(mk("暂停", "ghost tiny", "pause"));
    controls.append(mk("我来接管", "ghost tiny", "takeOver"), mk("停止", "danger tiny", "stop"));
    foot.append(controls);
    card.append(foot);
    return card;
  }

  function review(runId, item) {
    reviewId = item?.id || null;
    if (!item) return;
    expires = Date.now() + 30000;
    const choices = $("ai-choices");
    if (!choices) return;
    choices.replaceChildren();
    const options = item.choices.map((label, i) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "btn primary";
      b.innerHTML = `<span>${esc(label)}</span>`;
      b.onclick = () => decide(runId, item.id, i);
      choices.append(b);
      return b;
    });
    const reject = document.createElement("button");
    reject.type = "button";
    reject.className = "btn ghost";
    reject.innerHTML = "<span>拒绝</span>";
    reject.onclick = () => decide(runId, item.id, null);
    choices.append(reject);
    countdown();
    const img = $("ai-preview");
    if (!item.image || !img) return;
    for (const b of options) b.disabled = true;
    invoke("ai_preview", { runId, approvalId: item.id }).then(async data => {
      if (reviewId !== item.id || !$("ai-preview")) return;
      img.src = `data:image/png;base64,${data}`;
      await img.decode();
      if (reviewId !== item.id) return;
      img.hidden = false;
      for (const b of options) b.disabled = false;
      img.onclick = () => {
        const expanded = img.getAttribute("aria-expanded") !== "true";
        img.setAttribute("aria-expanded", String(expanded));
      };
      scrollChat();
    }).catch(() => {
      if (reviewId === item.id) {
        const note = document.createElement("p");
        note.className = "ai-message";
        note.textContent = "无法显示预览，本次请求不会执行。";
        choices.before(note);
        for (const b of options) b.disabled = true;
      }
    });
  }

  function countdown() {
    const el = $("ai-expiry");
    if (el && reviewId) el.textContent = `${Math.max(0, Math.ceil((expires - Date.now()) / 1000))} 秒内确认`;
  }

  async function decide(runId, approvalId, choice) {
    if (sending || !task || task.runId !== runId || reviewId !== approvalId) return;
    sending = true;
    for (const b of $("ai-choices")?.children || []) b.disabled = true;
    try { applyStatus(await invoke("ai_decide", { runId, approvalId, choice })); }
    catch (e) { appendError(current(), errorText(e)); }
    finally { sending = false; }
  }

  async function control(action) {
    if (!task || task.terminal) return;
    try { applyStatus(await invoke("ai_control", { runId: task.runId, action })); }
    catch (e) { appendError(current(), errorText(e)); }
  }

  function startTicker() {
    clearInterval(timer);
    timer = setInterval(async () => {
      countdown();
      if (ticking || !task || task.terminal) return;
      if (document.hidden) { control("pause"); return; }
      ticking = true;
      const runId = task.runId;
      try {
        const status = await invoke("ai_heartbeat", { runId });
        if (task && task.runId === runId) applyStatus(status);
      } catch { /* 任务失效由下一次状态刷新处理 */ }
      finally { ticking = false; }
    }, 1000);
  }

  function applyStatus(status) {
    if (!status) return;
    const changed = !task || task.runId !== status.runId || status.seq !== task.seq;
    if (!task || task.runId !== status.runId || status.seq >= task.seq) task = status;
    if (status.terminal) { finalize(status); return; }
    if (taskSession === null) taskSession = currentId;
    // 心跳与进度事件常重复同一 seq，只在内容变化时重建消息区（避免重复加载预览图）。
    if (!changed) { updateContext(); return; }
    reviewId = null;
    renderChat();
    renderSessionList();
    updateContext();
    updateComposerState();
  }

  function finalize(status) {
    const session = sessions.find(s => s.id === taskSession) || current();
    if (session) {
      session.messages.push({ role: "assistant", text: status.summary, phase: status.phase, meta: usageText(status) });
      session.updatedAt = Date.now();
      saveSessions();
    }
    task = null;
    taskSession = null;
    reviewId = null;
    expires = 0;
    clearInterval(timer);
    renderAll();
  }

  function appendError(session, text) {
    if (!session) return;
    session.messages.push({ role: "assistant", text, phase: "failed", meta: "" });
    session.updatedAt = Date.now();
    saveSessions();
    renderChat();
  }

  function updateContext() {
    const text = $("ai-context-text");
    if (!text) return;
    const calls = task && !task.terminal ? task.calls : 0;
    text.textContent = `${calls}/${MAX_CALLS}`;
    $("ai-context")?.classList.toggle("is-busy", Boolean(task && !task.terminal));
  }

  /* ============================ 渲染 ============================ */
  function scrollChat() {
    const box = $("ai-messages");
    if (box) box.scrollTop = box.scrollHeight;
  }

  function renderChat() {
    const box = $("ai-messages");
    if (!box) return;
    const session = current();
    const name = $("ai-chat-name");
    const sub = $("ai-chat-sub");
    const phaseEl = $("ai-chat-phase");
    if (name) name.textContent = session?.title || "新会话";
    if (sub) {
      const dev = deviceOf(session);
      const p = profileOf(session);
      sub.textContent = session
        ? `${dev ? dev.name : "未选择设备"} · ${p ? `${p.name}（${p.model}）` : "未选择模型"} · 思考 ${EFFORT_TEXT[effortOf(session)] || "关闭"}`
        : "";
    }
    const running = task && !task.terminal && taskSession === (session?.id ?? currentId);
    if (phaseEl) {
      phaseEl.hidden = !running;
      if (running) { phaseEl.dataset.phase = task.phase; phaseEl.textContent = PHASES[task.phase] || task.phase; }
    }
    const nodes = [];
    if (session) {
      for (const m of session.messages) nodes.push(messageNode(m));
    }
    if (running) nodes.push(liveNode());
    if (!nodes.length) {
      const empty = document.createElement("div");
      empty.className = "ai-empty";
      empty.innerHTML = `<strong>开始一段新对话</strong><p>选择执行设备和模型，在下方描述手机要完成的任务。多步任务需要已通过「测试能力」的识图模型；本地快捷任务无需模型。</p>`;
      nodes.push(empty);
    }
    box.replaceChildren(...nodes);
    scrollChat();
    if (running && task.approval) review(task.runId, task.approval);
    else { reviewId = null; expires = 0; }
  }

  function renderAll() {
    renderSessionList();
    renderChat();
    refreshComposer();
  }

  /* ============================ Composer ============================ */
  const deviceOnline = (dev) => S.connections?.get(dev.serial)?.state === "device";

  // 执行设备选择：药丸按钮 + 上浮菜单（与模型菜单同一套平面样式，替代原生 select 下拉）。
  function fillDeviceMenu(session) {
    const list = $("ai-device-list");
    if (!list) return;
    const all = devices();
    if (session && !all.some(d => d.id === session.deviceId)) {
      session.deviceId = all[0]?.id || "";
      saveSessions();
    }
    const selected = session ? all.find(d => d.id === session.deviceId) : null;
    const disabled = active();
    const label = $("ai-device-label");
    if (label) label.textContent = selected ? selected.name : (all.length ? "选择设备" : "未添加设备");
    const btn = $("ai-device-btn");
    if (btn) {
      btn.disabled = disabled || !all.length;
      btn.title = selected ? `${selected.name} · ${selected.serial}` : "执行设备";
    }
    if (!all.length) {
      const empty = document.createElement("div");
      empty.className = "ai-model-item ai-model-item--empty";
      empty.textContent = "还没有添加设备";
      list.replaceChildren(empty);
      return;
    }
    list.replaceChildren(...all.map(item => {
      const on = item.id === selected?.id;
      const online = deviceOnline(item);
      const b = document.createElement("button");
      b.type = "button";
      b.className = "ai-model-item";
      b.setAttribute("role", "menuitemradio");
      b.setAttribute("aria-checked", String(on));
      b.disabled = disabled;
      b.title = item.serial;
      const name = document.createElement("span");
      name.className = "ai-model-item__name";
      name.textContent = item.name;
      const state = document.createElement("small");
      state.textContent = online ? "在线" : "离线";
      state.classList.toggle("is-online", online);
      b.append(name, state);
      if (on) {
        const check = document.createElementNS("http://www.w3.org/2000/svg", "svg");
        check.setAttribute("viewBox", "0 0 24 24");
        check.setAttribute("class", "ai-check");
        check.setAttribute("aria-hidden", "true");
        check.innerHTML = '<path d="m5 12 5 5L20 7" />';
        b.append(check);
      }
      b.onclick = () => {
        const s = current();
        if (!s || active()) return;
        s.deviceId = item.id;
        s.updatedAt = Date.now();
        saveSessions();
        closeMenus();
        refreshComposer();
        renderSessionList();
      };
      return b;
    }));
  }

  const effortLabel = (session) => `${EFFORT_TEXT[effortOf(session)] || "关闭"}${session?.effort ? "" : "（默认）"}`;

  // 模型与推理强度共用一个弹出面板（参照 Deep Agent Composer 的 ModelThinkingSelector）。
  function fillModelMenu(session) {
    const list = $("ai-model-list");
    if (!list) return;
    if (session) {
      const usable = profiles.find(p => p.id === session.profileId) || profiles.find(p => p.enabled) || profiles[0] || null;
      const nextId = usable?.id || "";
      if (session.profileId !== nextId) { session.profileId = nextId; saveSessions(); }
    }
    const p = profileOf(session);
    const disabled = active();
    const label = $("ai-model-label");
    if (label) label.textContent = p ? (p.name || p.model) : "未配置模型";
    const effortText = $("ai-model-effort-label");
    if (effortText) effortText.textContent = EFFORT_TEXT[effortOf(session)] || "关闭";
    const btn = $("ai-model-btn");
    if (btn) {
      btn.disabled = disabled;
      btn.title = p ? `${p.name || p.model} · ${p.model} · ${effortLabel(session)}` : "未配置模型";
    }
    if (!profiles.length) {
      const empty = document.createElement("div");
      empty.className = "ai-model-item ai-model-item--empty";
      empty.textContent = "还没有模型档案";
      list.replaceChildren(empty);
      return;
    }
    list.replaceChildren(...profiles.map(item => {
      const selected = item.id === p?.id;
      const b = document.createElement("button");
      b.type = "button";
      b.className = "ai-model-item";
      b.setAttribute("role", "menuitemradio");
      b.setAttribute("aria-checked", String(selected));
      b.disabled = disabled;
      b.title = item.model;
      const name = document.createElement("span");
      name.className = "ai-model-item__name";
      name.textContent = item.name || item.model;
      b.append(name);
      if (!item.enabled) {
        const off = document.createElement("small");
        off.textContent = "未启用";
        b.append(off);
      }
      if (selected) {
        const check = document.createElementNS("http://www.w3.org/2000/svg", "svg");
        check.setAttribute("viewBox", "0 0 24 24");
        check.setAttribute("class", "ai-check");
        check.setAttribute("aria-hidden", "true");
        check.innerHTML = '<path d="m5 12 5 5L20 7" />';
        b.append(check);
      }
      b.onclick = () => {
        const s = current();
        if (!s || active()) return;
        s.profileId = item.id;
        s.updatedAt = Date.now();
        saveSessions();
        refreshComposer();
        renderSessionList();
      };
      return b;
    }));
  }

  function fillEffort(session) {
    const root = $("ai-effort");
    const range = $("ai-effort-range");
    if (!root || !range) return;
    const effort = effortOf(session);
    const index = Math.max(0, EFFORTS.indexOf(effort));
    const ratio = index / (EFFORTS.length - 1);
    root.style.setProperty("--ratio", ratio.toFixed(4));
    if (index === EFFORTS.length - 1) root.setAttribute("data-maximum", "");
    else root.removeAttribute("data-maximum");
    const disabled = active();
    root.toggleAttribute("data-disabled", disabled);
    range.value = String(index);
    range.disabled = disabled;
    range.setAttribute("aria-valuetext", effort);
    for (const b of $("ai-effort-stops")?.children || []) {
      b.setAttribute("aria-pressed", String(b.dataset.effort === effort));
      b.disabled = disabled;
    }
  }

  function setEffort(effort) {
    const s = current();
    if (!s || active()) return;
    if (!EFFORTS.includes(effort)) return;
    s.effort = effort;
    s.updatedAt = Date.now();
    saveSessions();
    fillEffort(s);
    const text = $("ai-model-effort-label");
    if (text) text.textContent = EFFORT_TEXT[effort] || "关闭";
    renderSessionHeader(s);
  }

  function fillPermission(session) {
    const dev = deviceOf(session);
    const full = Boolean(dev?.aiFullControl);
    const label = $("ai-perm-label");
    const btn = $("ai-perm-btn");
    if (label) label.textContent = full ? "完全控制" : "请求批准";
    if (btn) {
      btn.disabled = active() || !dev || savingPermission;
      btn.classList.toggle("is-full", full);
    }
    for (const item of $("ai-perm-menu")?.querySelectorAll("[data-perm]") || []) {
      item.setAttribute("aria-checked", String((item.dataset.perm === "full") === full));
    }
  }

  function refreshComposer() {
    if (!$("ai-composer")) return;
    let session = current();
    if (!session && sessions.length) {
      currentId = sessions[0].id;
      session = current();
    }
    if (!session) session = newSession();
    fillDeviceMenu(session);
    fillModelMenu(session);
    fillEffort(session);
    fillPermission(session);
    const p = profileOf(session);
    const note = $("ai-composer-note");
    if (note) {
      if (!p) note.textContent = "未配置模型：仅本地快捷任务和「打开应用」可用。点击左侧「模型配置」添加模型。";
      else if (!ready(p)) note.textContent = `模型「${p.name}」尚未通过测试，请在模型配置中点击「测试能力」。`;
      else note.textContent = `${capabilityText(p)} · ${p.baseUrl}/chat/completions · 视觉任务会自动发送主屏截图，请留意屏幕隐私。`;
    }
    updateComposerState();
    updateContext();
    renderSessionHeader(session);
  }

  function renderSessionHeader(session) {
    const name = $("ai-chat-name");
    const sub = $("ai-chat-sub");
    if (name) name.textContent = session?.title || "新会话";
    if (sub && session) {
      const dev = deviceOf(session);
      const p = profileOf(session);
      sub.textContent = `${dev ? dev.name : "未选择设备"} · ${p ? `${p.name}（${p.model}）` : "未选择模型"} · 思考 ${EFFORT_TEXT[effortOf(session)] || "关闭"}`;
    }
  }

  function updateComposerState() {
    const input = $("ai-input");
    const send = $("ai-send");
    const stop = $("ai-stop");
    if (!input || !send || !stop) return;
    const running = active();
    input.disabled = running;
    send.hidden = running;
    stop.hidden = !running;
    const session = current();
    const dev = deviceOf(session);
    send.disabled = running || !input.value.trim() || !dev;
    stop.disabled = !task || task.terminal || starting;
  }

  /* ============================ 发送任务 ============================ */
  async function submit() {
    if (active()) return;
    const input = $("ai-input");
    const goal = input.value.trim();
    if (!goal) return;
    let session = current();
    if (!session) session = newSession();
    const dev = deviceOf(session);
    if (!dev) { appendError(session, "请先添加并选择执行设备。"); return; }
    const shortcut = pendingShortcut;
    const p = profileOf(session);
    const useModel = ready(p) && (!shortcut || (shortcut === "screen" && visual(p)));
    const revision = useModel ? p.revision : "";
    const request = {
      deviceId: dev.id, goal, shortcut: shortcut || null, revision,
      reasoningEffort: session.effort || null,
    };
    if (session.title === "新会话") session.title = goal.length > 24 ? `${goal.slice(0, 24)}…` : goal;
    session.messages.push({ role: "user", text: goal, phase: "", meta: "" });
    session.updatedAt = Date.now();
    saveSessions();
    input.value = "";
    pendingShortcut = null;
    starting = true;
    renderAll();
    try {
      const first = await invoke("ai_start", { request });
      task = first;
      taskSession = session.id;
      reviewId = null;
      startTicker();
      renderAll();
    } catch (e) {
      starting = false;
      appendError(session, errorText(e));
      renderAll();
      return;
    }
    starting = false;
    updateComposerState();
  }

  /* ============================ 模型配置对话框 ============================ */
  function message(text, failed = false) {
    const el = $("ai-config-message");
    if (!el) return;
    el.textContent = text;
    el.toggleAttribute("data-error", failed);
  }

  function blankProfile() {
    return { id: null, name: "", baseUrl: "", model: "", enabled: true, reasoningEffort: "none", hasKey: false, local: false, format: "untested", vision: false, visionTools: false, revision: "" };
  }

  function fromProfile(p) {
    return p ? { id: p.id, name: p.name, baseUrl: p.baseUrl, model: p.model, enabled: p.enabled, reasoningEffort: p.reasoningEffort || "none", hasKey: p.hasKey, local: p.local, format: p.format, vision: p.vision, visionTools: p.visionTools, revision: p.revision } : blankProfile();
  }

  function collect() {
    return {
      name: $("ai-name").value.trim(),
      baseUrl: $("ai-base").value.trim(),
      model: $("ai-model").value.trim(),
      enabled: $("ai-enabled").checked,
      reasoningEffort: $("ai-reasoning").value || "none",
    };
  }

  function isDirty() {
    if (!editing) return false;
    if ($("ai-key").value.trim() !== "") return true;
    const f = collect();
    return f.name !== (editing.name || "") || f.baseUrl !== (editing.baseUrl || "") || f.model !== (editing.model || "") ||
      f.enabled !== Boolean(editing.enabled) || f.reasoningEffort !== (editing.reasoningEffort || "none");
  }

  function renderProfileList() {
    const list = $("ai-profile-list");
    if (!list) return;
    list.replaceChildren(...profiles.map(p => {
      const li = document.createElement("li");
      const b = document.createElement("button");
      b.type = "button";
      b.className = "ai-profile" + (editing?.id === p.id ? " is-active" : "");
      b.innerHTML = `<strong>${esc(p.name)}</strong><small>${esc(p.model)}${p.enabled ? "" : " · 未启用"}</small>`;
      b.onclick = async () => {
        if (editing?.id === p.id) return;
        if (isDirty() && !(await confirmAction({ title: "放弃未保存的修改？", message: "切换模型档案会丢弃当前未保存的编辑。", confirmText: "放弃" }))) return;
        editing = fromProfile(p);
        renderProfileList();
        fillProfileForm();
        message("");
      };
      li.append(b);
      list.append(li);
    }));
    if (!profiles.length) {
      const li = document.createElement("li");
      li.className = "ai-profile-empty";
      li.textContent = "还没有模型档案";
      list.append(li);
    }
  }

  function configButtons() {
    if (!editing) return;
    const dirty = isDirty();
    const saved = Boolean(editing.id);
    $("ai-probe").disabled = configuring || !saved || dirty || !editing.enabled;
    $("ai-save").disabled = configuring;
    $("ai-profile-delete").disabled = configuring || !saved;
    $("ai-forget").disabled = configuring || !editing.hasKey;
    for (const id of ["ai-name", "ai-base", "ai-model", "ai-key", "ai-enabled", "ai-reasoning", "ai-config-close", "ai-profile-new"]) $(id).disabled = configuring;
    const address = $("ai-base").value.trim().replace(/\/+$/, "").replace(/\/chat\/completions$/, "");
    $("ai-endpoint").textContent = address ? `请求目标  ${address}/chat/completions` : "";
    $("ai-capabilities").textContent = dirty ? "修改后需保存" : capabilityText(editing);
    $("ai-key-note").textContent = editing.hasKey
      ? "密钥保存在当前账户的 Windows 凭据管理器。留空保留当前密钥，更换地址需重新输入。"
      : "密钥仅保存到当前账户的 Windows 凭据管理器，不进入设备档案导出。";
  }

  function fillProfileForm() {
    if (!editing) return;
    $("ai-name").value = editing.name || "";
    $("ai-base").value = editing.baseUrl || "";
    $("ai-model").value = editing.model || "";
    $("ai-reasoning").value = editing.reasoningEffort || "none";
    $("ai-enabled").checked = Boolean(editing.enabled);
    $("ai-key").value = "";
    $("ai-key").placeholder = editing.hasKey ? "已保存 · 留空保留原密钥" : "本机服务可留空";
    configButtons();
  }

  async function openConfig(profileId = null) {
    if ($("dlg-ai-config").open) return;
    await loadProfiles();
    const chosen = profiles.find(p => p.id === profileId) || profiles.find(p => p.id === current()?.profileId) || profiles[0] || null;
    editing = fromProfile(chosen);
    message("");
    renderProfileList();
    fillProfileForm();
    $("dlg-ai-config").showModal();
  }

  function bindConfig() {
    const dialog = $("dlg-ai-config");
    $("btn-ai-config").onclick = () => openConfig();
    $("ai-open-models").onclick = () => openConfig();
    $("ai-config-close").onclick = () => dialog.close();
    dialog.oncancel = e => { if (configuring) e.preventDefault(); };
    dialog.onclose = () => { $("ai-key").value = ""; refreshComposer(); };
    $("form-ai-config").oninput = () => { message(""); configButtons(); };
    $("ai-profile-new").onclick = () => {
      editing = blankProfile();
      renderProfileList();
      fillProfileForm();
      message("");
      $("ai-name").focus();
    };
    $("form-ai-config").onsubmit = async (event) => {
      event.preventDefault();
      if (configuring || !editing) return;
      const before = new Set(profiles.map(p => p.id));
      const form = collect();
      const key = $("ai-key").value.trim() || null;
      $("ai-key").value = "";
      configuring = true;
      configButtons();
      message("正在保存…");
      try {
        const result = await invoke("ai_save_profile", {
          id: editing.id || null, name: form.name, baseUrl: form.baseUrl, model: form.model,
          enabled: form.enabled, key, reasoningEffort: form.reasoningEffort,
        });
        profiles = result.profiles || [];
        const saved = profiles.find(p => !before.has(p.id)) || profiles.find(p => p.id === editing.id) || profiles[0] || null;
        editing = fromProfile(saved);
        renderProfileList();
        fillProfileForm();
        message(editing.enabled ? (editing.format === "untested" ? "配置已保存，请点击「测试能力」。" : "配置已保存。") : "配置已保存，模型处于关闭状态。");
        refreshComposer();
      } catch (e) {
        message(errorText(e), true);
      } finally {
        configuring = false;
        configButtons();
      }
    };
    $("ai-probe").onclick = async () => {
      if (configuring || !editing?.id) return;
      configuring = true;
      configButtons();
      message("正在测试工具调用、结构化任务和图片输入，最多 4 次请求…");
      try {
        const result = await invoke("ai_probe", { revision: editing.revision });
        profiles = result.profiles || [];
        editing = fromProfile(profiles.find(p => p.id === editing.id) || null);
        renderProfileList();
        fillProfileForm();
        message(`测试完成 · ${capabilityText(editing)}`);
        refreshComposer();
      } catch (e) {
        message(errorText(e), true);
      } finally {
        configuring = false;
        configButtons();
      }
    };
    $("ai-forget").onclick = async () => {
      if (configuring || !editing?.id || !editing.hasKey) return;
      if (!(await confirmAction({ title: "清除 AI 密钥？", message: `将移除「${editing.name}」的本机密钥并停用该模型。`, confirmText: "清除" }))) return;
      configuring = true;
      configButtons();
      message("正在清除…");
      try {
        const result = await invoke("ai_forget_key", { id: editing.id });
        profiles = result.profiles || [];
        editing = fromProfile(profiles.find(p => p.id === editing.id) || null);
        renderProfileList();
        fillProfileForm();
        message("已清除密钥并停用模型。");
        refreshComposer();
      } catch (e) {
        message(errorText(e), true);
      } finally {
        configuring = false;
        configButtons();
      }
    };
    $("ai-profile-delete").onclick = async () => {
      if (configuring || !editing?.id) return;
      if (!(await confirmAction({ title: "删除模型档案？", message: `将移除「${editing.name}」及其本机保存的密钥。`, confirmText: "删除" }))) return;
      configuring = true;
      configButtons();
      message("正在删除…");
      try {
        const result = await invoke("ai_delete_profile", { id: editing.id });
        profiles = result.profiles || [];
        editing = fromProfile(profiles[0] || null);
        renderProfileList();
        fillProfileForm();
        message("已删除模型档案。");
        refreshComposer();
      } catch (e) {
        message(errorText(e), true);
      } finally {
        configuring = false;
        configButtons();
      }
    };
  }

  /* ============================ 权限与事件绑定 ============================ */
  async function setPermission(full) {
    const session = current();
    const dev = deviceOf(session);
    if (!dev || savingPermission || active()) return;
    savingPermission = true;
    refreshComposer();
    try {
      const snap = await invoke("ai_set_permission", { deviceId: dev.id, serial: dev.serial, fullControl: full });
      await applySnap(snap);
      report(full ? `「${dev.name}」已切换为完全控制` : `「${dev.name}」已切换为请求批准`);
    } catch (e) {
      report(errorText(e), "warn");
    } finally {
      savingPermission = false;
      refreshComposer();
    }
  }

  function closeMenus() {
    for (const [menuId, btnId] of [["ai-perm-menu", "ai-perm-btn"], ["ai-quick-menu", "ai-quick-btn"], ["ai-model-menu", "ai-model-btn"], ["ai-device-menu", "ai-device-btn"]]) {
      const menu = $(menuId);
      if (menu && !menu.hidden) {
        menu.hidden = true;
        $(btnId)?.setAttribute("aria-expanded", "false");
      }
    }
  }

  function toggleMenu(menuId, btnId) {
    const menu = $(menuId);
    const open = menu.hidden;
    closeMenus();
    menu.hidden = !open;
    $(btnId).setAttribute("aria-expanded", String(open));
    return open;
  }

  function bind() {
    bindConfig();
    const input = $("ai-input");
    $("btn-ai-view").onclick = () => {
      if (currentView() === "ai") showView("main");
      else open();
    };
    $("ai-new-session").onclick = () => {
      if (active()) return;
      const dev = deviceOf(current());
      newSession(dev ? { deviceId: dev.id } : {});
      renderAll();
      input.focus();
    };
    $("ai-device-btn").onclick = (e) => {
      e.stopPropagation();
      if ($("ai-device-btn").disabled) return;
      if (toggleMenu("ai-device-menu", "ai-device-btn")) fillDeviceMenu(current());
    };
    $("ai-device-menu").onclick = (e) => e.stopPropagation();
    $("ai-model-btn").onclick = (e) => {
      e.stopPropagation();
      if ($("ai-model-btn").disabled) return;
      if (toggleMenu("ai-model-menu", "ai-model-btn")) fillModelMenu(current());
    };
    $("ai-model-menu").onclick = (e) => e.stopPropagation();
    $("ai-effort-range").oninput = (e) => setEffort(EFFORTS[Number(e.target.value)] || "none");
    $("ai-effort-stops").onclick = (e) => {
      const b = e.target.closest("[data-effort]");
      if (b && !b.disabled) setEffort(b.dataset.effort);
    };
    $("ai-perm-btn").onclick = (e) => {
      e.stopPropagation();
      if ($("ai-perm-btn").disabled) return;
      toggleMenu("ai-perm-menu", "ai-perm-btn");
    };
    $("ai-perm-menu").onclick = (e) => {
      const item = e.target.closest("[data-perm]");
      if (!item) return;
      closeMenus();
      setPermission(item.dataset.perm === "full");
    };
    $("ai-quick-btn").onclick = (e) => {
      e.stopPropagation();
      const menu = $("ai-quick-menu");
      if (!toggleMenu("ai-quick-menu", "ai-quick-btn")) return;
      const dev = deviceOf(current());
      const locked = deviceReadOnly(dev);
      for (const item of menu.querySelectorAll("[data-shortcut]")) item.disabled = Boolean(item.hasAttribute("data-requires-control") && locked);
    };
    $("ai-quick-menu").onclick = (e) => {
      const item = e.target.closest("[data-shortcut]");
      if (!item || item.disabled) return;
      const key = item.dataset.shortcut;
      pendingShortcut = key;
      input.value = SHORTCUTS[key] || "";
      closeMenus();
      updateComposerState();
      input.focus();
    };
    document.addEventListener("click", closeMenus);
    input.oninput = () => { pendingShortcut = null; updateComposerState(); };
    input.onkeydown = (e) => {
      if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
        e.preventDefault();
        submit();
      }
    };
    $("ai-composer").onsubmit = (e) => { e.preventDefault(); submit(); };
    $("ai-stop").onclick = () => control("stop");
    document.addEventListener("visibilitychange", () => {
      if (document.hidden && task && !task.terminal) control("pause");
    });
    listen("ai-progress", event => {
      if (task && event.payload?.runId === task.runId) applyStatus(event.payload);
    }).catch(() => { /* 心跳仍会同步完整状态 */ });
  }

  async function ensureProfiles() {
    if (!profiles.length) await loadProfiles();
  }

  function openForDevice(dev) {
    if ($("dlg-detail").open) closeDetail();
    showView("ai");
    const cur = current();
    if (!cur || cur.messages.length > 0) newSession({ deviceId: dev.id });
    else { cur.deviceId = dev.id; cur.updatedAt = Date.now(); saveSessions(); }
    renderAll();
    $("ai-input")?.focus();
  }

  function open() {
    showView("ai");
    if (!current()) newSession();
    ensureProfiles().then(() => renderAll());
    renderAll();
    $("ai-input")?.focus();
  }

  // 设备列表、权限或模型能力变化时由 app.js 的 render() 调用。
  function sync() {
    if (!$("ai-composer") || $("view-ai").hidden) return;
    renderSessionList();
    refreshComposer();
    if (task && !task.terminal) updateContext();
  }

  return { bind, open, openForDevice, active, sync, onShow: () => { renderAll(); ensureProfiles().then(() => renderAll()); } };
})();

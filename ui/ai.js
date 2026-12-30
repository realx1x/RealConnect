// 任务状态由 Rust 维护。进度事件只更新当前任务，心跳同时用于补齐丢失的事件。
const phoneAssistant = (() => {
  let config, device, task, shortcut, starting = false, configuring = false, savingPermission = false;
  let heartbeat, ticking = false, reviewId, expires, sending = false, opening = 0;
  const shortcuts = {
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
  const phases = {
    checking: "正在核实", reading: "读取中", model: "等待模型", waiting: "等待确认", review: "复核中",
    acting: "操作中", paused: "已暂停", complete: "已核实", advice: "仅供参考", failed: "未完成",
    interpreted: "已解读", visual_done: "模型已完成", partial: "请手动核实", stopped: "已停止", taken: "已接管",
  };
  const active = () => starting || savingPermission || Boolean(task && !task.terminal);
  const readOnly = () => /(?:^|\s)(?:-n|--no-control|--display-id|--new-display|--otg|--video-source)(?:=|\s|$)/.test(device.options.extraArgs) ||
    S.snap.appWindows.some(([id]) => id === device.id);
  const text = (id, value) => { $(id).textContent = value; };
  const error = (e) => text("ai-error", typeof e === "string" ? e : "操作未完成，请重新打开 AI 助手。");
  const ready = () => config?.config.enabled && config.config.format !== "untested";
  const visual = () => Boolean(ready() && config.config.vision);
  const useModel = () => Boolean(ready() && (!shortcut || (shortcut === "screen" && visual())));
  const capabilities = () => {
    const c = config?.config;
    if (!c || c.format === "untested") return "待测试";
    const base = c.format === "text" ? "只读解读和建议" : c.format === "tools" ? "文本 · 工具调用" : "文本 · 结构化任务";
    const effort = { none: "思考关闭", low: "思考低", medium: "思考中", high: "思考高" }[c.reasoningEffort];
    const suffix = effort ? ` · ${effort}` : "";
    if (!c.vision) return base + " · 未确认识图" + suffix;
    return (c.format === "text" ? "截图解读" : c.visionTools ? "截图解读 · 视觉工具调用" : "截图解读 · 结构化操作") + suffix;
  };
  const message = (value, failed = false) => {
    text("ai-config-message", value);
    $("ai-config-message").toggleAttribute("data-error", failed);
  };
  function configButtons() {
    const c = config?.config;
    const dirty = !c || $("ai-base").value.trim() !== c.baseUrl || $("ai-model").value.trim() !== c.model ||
      $("ai-key").value !== "" || $("ai-enabled").checked !== c.enabled ||
      $("ai-reasoning").value !== (c.reasoningEffort || "");
    $("ai-probe").disabled = configuring || dirty || !c?.enabled;
    $("ai-save").disabled = configuring;
    $("ai-forget").disabled = configuring || !config?.hasKey;
    for (const id of ["ai-base", "ai-key", "ai-model", "ai-enabled", "ai-config-close"]) $(id).disabled = configuring;
    const address = $("ai-base").value.trim().replace(/\/+$/, "").replace(/\/chat\/completions$/, "");
    text("ai-endpoint", address ? `请求目标  ${address}/chat/completions` : "");
    text("ai-capabilities", dirty ? "修改后需保存" : capabilities());
    text("ai-key-note", config?.hasKey
      ? "密钥保存在当前账户的 Windows 凭据管理器。留空保留当前密钥，更换地址需重新输入。"
      : "密钥仅保存到当前账户的 Windows 凭据管理器，不进入设备档案。");
  }
  function fillConfig(result) {
    config = result;
    $("ai-base").value = result.config.baseUrl;
    $("ai-model").value = result.config.model;
    $("ai-reasoning").value = result.config.reasoningEffort || "";
    $("ai-key").value = "";
    $("ai-key").placeholder = result.hasKey ? "已保存 · 留空保留原密钥" : "本机服务可留空";
    $("ai-enabled").checked = result.config.enabled;
    configButtons();
  }
  async function configCommand(name, args, pending, success) {
    if (configuring) return;
    configuring = true;
    configButtons();
    message(pending);
    try {
      fillConfig(await invoke(name, args));
      message(typeof success === "function" ? success() : success);
    } catch (e) {
      message(typeof e === "string" ? e : "操作失败，请检查配置。", true);
    } finally {
      configuring = false;
      configButtons();
    }
  }
  async function configure() {
    if (active() || $("dlg-ai-config").open) return;
    $("dlg-ai-config").showModal();
    await configCommand("ai_get_config", {}, "正在读取配置…", "");
  }
  function bindConfig() {
    $("btn-ai-config").onclick = $("ai-configure").onclick = configure;
    $("dlg-ai-config").oncancel = e => { if (configuring) e.preventDefault(); };
    $("dlg-ai-config").onclose = () => {
      $("ai-key").value = "";
      if ($("dlg-ai").open && !task) updateCompose();
    };
    $("ai-config-close").onclick = () => $("dlg-ai-config").close();
    $("form-ai-config").oninput = () => { message(""); configButtons(); };
    $("form-ai-config").onsubmit = async event => {
      event.preventDefault();
      const key = $("ai-key").value.trim() || null;
      const args = { baseUrl: $("ai-base").value.trim(), model: $("ai-model").value.trim(),
        enabled: $("ai-enabled").checked, key, reasoningEffort: $("ai-reasoning").value };
      $("ai-key").value = "";
      await configCommand("ai_save_config", args, "正在保存…", () =>
        !config.config.enabled ? "已保存，模型处于关闭状态。" : ready() ? "配置已保存。" : "配置已保存，请点击「测试能力」。");
    };
    $("ai-probe").onclick = () => configCommand("ai_probe", { revision: config.config.revision },
      "正在测试工具调用、结构化任务和图片输入，最多 4 次请求…", () => `测试完成 · ${capabilities()}`);
    $("ai-forget").onclick = async () => {
      if (await confirmAction({title: "清除 AI 密钥？", message: "将移除本机 AI 密钥并停用模型，保留地址和模型 ID。", confirmText: "清除"})) {
        await configCommand("ai_forget_key", {}, "正在清除…", "已清除密钥并停用模型。");
      }
    };
  }
  function updateCompose() {
    const c = config?.config;
    const offline = !useModel();
    const screen = shortcut === "screen";
    const locked = readOnly();
    const full = Boolean(device.aiFullControl);
    if (!savingPermission) {
      $("ai-ask").checked = !full;
      $("ai-full-control").checked = full;
    }
    $("ai-ask").disabled = $("ai-close").disabled = $("ai-configure").disabled = active();
    $("ai-full-control").disabled = active() || locked;
    const readOnlyNote = "当前连接仅允许查看";
    text("ai-permission-note", savingPermission ? "正在保存…" : locked ? readOnlyNote :
      full ? "自动操作，发送消息前仍会确认" : "每次操作手机前请求批准 · 按设备保存");
    let blocked = false;
    for (const el of $("ai-shortcuts").children) {
      const chosen = el.dataset.shortcut === shortcut;
      const restricted = el.hasAttribute("data-requires-control") && locked;
      el.disabled = active() || restricted;
      el.title = restricted ? readOnlyNote : "";
      el.classList.toggle("is-active", chosen);
      el.setAttribute("aria-pressed", String(chosen));
      if (chosen && restricted) blocked = true;
    }
    $("ai-go").disabled = active() || blocked || !$("ai-goal").value.trim();
    $("ai-go").querySelector("span").textContent = offline ? "执行本地任务" : screen ? "截图并识别" : "开始任务";
    text("ai-shortcut-note", visual() ? "识别当前页面使用模型，其余在本机执行" : "在本机执行，不调用模型");
    text("ai-model-state", !offline ? c.model : "仅本机");
    text("ai-target", !offline ? `模型地址 ${c.baseUrl}/chat/completions · ${capabilities()}` :
      screen ? "未启用可识图的模型，仅在本机识别前台应用和可用控件。" :
      shortcut ? "任务和结果均在本机处理" : "可直接问「现在手机在什么页面？」或选择快捷任务。其他复杂指令需配置并测试模型。");
    const launch = !shortcut && !locked ? "可输入「打开美团」或指定包名，优先用 ADB 启动。" +
      (visual() && c.format !== "text" ? "未能确认启动时，会让模型在桌面截图中查找图标。" : "") : "";
    const scope = offline ? "" : visual() ?
      (screen ? "仅识别当前页面，不操作手机。" : c.format === "text" ? "当前模型只支持看图解读。" :
        locked ? "" : "可连续搜索、进入页面和输入文字。发送消息前请核对收件人和正文。") +
      "视觉任务会自动向以上模型发送主屏截图，无需逐张确认。请留意屏幕隐私。" :
      "按需向模型发送指令和筛选后的页面摘要。";
    text("ai-help", `请先解锁手机。${launch}${scope}请勿输入敏感内容。`);
  }
  async function savePermission() {
    const fullControl = $("ai-full-control").checked;
    if (active() || fullControl === Boolean(device.aiFullControl)) return;
    savingPermission = true;
    text("ai-error", "");
    updateCompose();
    try {
      const snap = await invoke("ai_set_permission", { deviceId: device.id, serial: device.serial, fullControl });
      const saved = snap.devices.find(d => d.id === device.id && d.serial === device.serial);
      if (!saved) throw "设备档案已变化，请重新打开 AI 助手。";
      device = saved;
      await applySnap(snap);
    } catch (e) {
      error(e);
    } finally {
      savingPermission = false;
      updateCompose();
    }
  }
  function reset() {
    clearInterval(heartbeat);
    task = shortcut = reviewId = null;
    $("ai-goal").value = "";
    $("ai-run").hidden = true;
    $("ai-compose").hidden = false;
    for (const id of ["ai-pause","ai-resume","ai-stop","ai-take","ai-again","ai-review"]) $(id).hidden = true;
    $("ai-go").hidden = false;
    $("ai-close").disabled = $("ai-configure").disabled = false;
    $("ai-preview").removeAttribute("src");
    $("ai-history").replaceChildren();
    $("ai-choices").replaceChildren();
    for (const id of ["ai-error","ai-result","ai-task","ai-detail","ai-bound"]) text(id, "");
    text("ai-footnote","主屏 · 单设备 · 随时接管");
    updateCompose();
  }
  async function open(dev) {
    if ($("dlg-ai").open) return;
    device = dev;
    const generation = ++opening;
    text("ai-device", `${device.name} · ${device.serial}`);
    config = null;
    reset();
    $("dlg-ai").showModal();
    try {
      const [saved, running] = await Promise.all([invoke("ai_get_config"), invoke("ai_status")]);
      if (generation !== opening || !$("dlg-ai").open || starting || task) return;
      config = saved;
      if (running && !running.terminal) {
        if (running.deviceId !== dev.id) {
          error("另一台设备有活动任务，请回到原设备处理。");
        } else {
          text("ai-task", "恢复当前设备的任务");
          render(running);
          monitor();
        }
      }
      updateCompose();
    } catch (e) { error(e); }
  }
  function actionButton(label, fn, primary = false) {
    const el = document.createElement("button");
    el.type = "button";
    el.className = `btn ${primary ? "primary" : "ghost"}`;
    const span = document.createElement("span");
    span.textContent = label;
    el.append(span);
    el.onclick = fn;
    $("ai-choices").append(el);
    return el;
  }
  async function decide(runId, approvalId, choice) {
    if (sending || task?.runId !== runId || reviewId !== approvalId) return;
    sending = true;
    for (const btn of $("ai-choices").children) btn.disabled = true;
    try {
      render(await invoke("ai_decide", { runId, approvalId, choice }));
    } catch (e) { error(e); }
    finally { sending = false; }
  }
  async function review(runId, item) {
    if (reviewId === item?.id) return;
    reviewId = item?.id;
    const img = $("ai-preview");
    img.hidden = true;
    img.setAttribute("aria-expanded", "false");
    img.removeAttribute("src");
    $("ai-choices").replaceChildren();
    $("ai-review").hidden = !item;
    text("ai-detail", item?.detail || "");
    text("ai-question", item?.title || "");
    if (!item) return;
    expires = Date.now() + 30000;
    countdown();
    const options = item.choices.map((choice, i) => actionButton(choice, () => decide(runId, item.id, i), true));
    actionButton("拒绝", () => decide(runId, item.id, null));
    if (!item.image) return;
    for (const button of options) button.disabled = true;
    try {
      const data = await invoke("ai_preview", { runId, approvalId: item.id });
      if (reviewId !== item.id) return;
      img.src = `data:image/png;base64,${data}`;
      await img.decode();
      if (reviewId !== item.id) return;
      img.hidden = false;
      if (!sending) for (const button of options) button.disabled = false;
      reveal();
    } catch (e) { if (reviewId === item.id) error("无法显示预览，本次请求不会执行。"); }
  }
  // 只创建固定的排版元素。模型返回的 HTML、链接和图片始终是普通文字。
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
  function renderResult({ phase, summary }) {
    const result = $("ai-result");
    const formatted = ["interpreted", "visual_done", "advice"].includes(phase) && summary.includes("\n");
    result.classList.toggle("ai-reply", formatted);
    if (!formatted) {
      result.textContent = summary;
      return;
    }

    const content = document.createDocumentFragment();
    const lines = summary.replace(/\r\n?/g, "\n").split("\n");
    // 旧版控件摘要会在模型回复前附上本机核实的页面信息，保持原文。
    const facts = phase === "advice" && lines[0].startsWith("前台应用：")
      ? lines.indexOf("模型解读（基于控件摘要）") : -1;
    if (facts > 0) {
      const info = document.createElement("p");
      info.textContent = lines.splice(0, facts).join("\n").trim();
      content.append(info);
    }
    const caption = document.createElement("div");
    caption.className = "ai-reply-caption";
    caption.textContent = lines.shift();
    content.append(caption);

    const listItem = /^(\s*)(?:[-+*]\s+|[-+](?=\*\*)|•\s*|(\d{1,5})[.)、](?:\s+|(?=[\u4e00-\u9fff*])))(.+)$/;
    const lists = [];
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (!line) continue;
      const item = lines[i].match(listItem);
      const body = item ? item[3] : line;
      const title = body.match(/^#{1,6}\s+(.+)$/);
      // “- **分组名**”下有缩进列表时，用分组标题代替多余的一级圆点。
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
    result.replaceChildren(content);
  }
  function reveal() {
    const body = $("dlg-ai").querySelector(".ai-body");
    const result = $("ai-result");
    if (!result.hidden && result.classList.contains("ai-reply")) {
      body.scrollTop += result.getBoundingClientRect().top - body.getBoundingClientRect().top - 16;
    } else {
      body.scrollTop = body.scrollHeight;
    }
  }
  function render(next) {
    if (!next || !$("dlg-ai").open || next.deviceId !== device?.id) return;
    if (task && (task.runId !== next.runId || next.seq < task.seq)) return;
    const changed = !task || next.seq !== task.seq;
    task = next;
    const paused = next.phase === "paused", ended = next.terminal;
    text("ai-usage", `${next.actions} 次设备操作 · ${next.calls} 次模型请求 · ${next.images} 张图片 · ${next.tokens ?? "未知"} tokens · ${next.elapsed} 秒`);
    if (!changed) return;
    text("ai-error", "");
    $("ai-compose").hidden = $("ai-go").hidden = true;
    $("ai-run").hidden = false;
    $("ai-close").disabled = $("ai-configure").disabled = !ended;
    $("ai-pause").hidden = ended || paused;
    $("ai-resume").hidden = ended || !paused;
    $("ai-stop").hidden = $("ai-take").hidden = ended;
    $("ai-again").hidden = !ended;
    text("ai-footnote", ended ? "任务结束" : "停止后不再派发新动作");
    text("ai-phase", phases[next.phase] || next.phase);
    $("ai-phase").dataset.phase = next.phase;
    const path = [next.link, next.model || "本地任务",
      next.viewOnly || readOnly() ? "仅查看" : device.aiFullControl ? "完全控制" : "请求批准"];
    text("ai-bound", path.filter(Boolean).join(" · "));
    $("ai-history").replaceChildren(...next.history.slice(0, -1).map(entry => {
      const row = document.createElement("li");
      row.textContent = entry;
      return row;
    }));
    renderResult(next);
    $("ai-result").hidden = !!next.approval;
    review(next.runId, next.approval);
    if (ended) {
      clearInterval(heartbeat);
    }
    reveal();
  }
  function countdown() {
    if (reviewId) text("ai-expiry", `${Math.max(0, Math.ceil((expires - Date.now()) / 1000))} 秒内确认`);
  }
  function monitor() {
    clearInterval(heartbeat);
    if (!task || task.terminal) return;
    heartbeat = setInterval(async () => {
      countdown();
      if (ticking || !task || task.terminal || !$("dlg-ai").open || document.hidden) return;
      ticking = true;
      const runId = task.runId;
      try { render(await invoke("ai_heartbeat", { runId })); }
      catch (e) { if (task?.runId === runId) error(e); }
      finally { ticking = false; }
    }, 1000);
  }
  async function start() {
    if (active() || $("ai-go").disabled) return;
    starting = true;
    const request = { deviceId: device.id, goal: $("ai-goal").value.trim(), shortcut: shortcut || null,
      revision: useModel() ? config.config.revision : "" };
    updateCompose();
    text("ai-error", "");
    text("ai-task", request.goal);
    try {
      const first = await invoke("ai_start", { request });
      render(first);
      monitor();
      if (document.hidden) await control("pause");
    } catch (e) {
      error(e);
    } finally {
      starting = false;
      if (!task) updateCompose();
    }
  }
  async function control(action) {
    if (!task || task.terminal) return;
    try { render(await invoke("ai_control", { runId: task.runId, action })); }
    catch (e) { error(e); }
  }
  function bind() {
    bindConfig();
    const img = $("ai-preview");
    img.onclick = () => {
      const expanded = img.getAttribute("aria-expanded") !== "true";
      img.setAttribute("aria-expanded", String(expanded));
      if (expanded) img.scrollIntoView({ block: "start" });
      else reveal();
    };
    img.onkeydown = e => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        img.click();
      }
    };
    $("ai-permission").onchange = savePermission;
    $("ai-shortcuts").onclick = e => {
      const key = e.target.closest("[data-shortcut]")?.dataset.shortcut;
      if (!key || active()) return;
      shortcut = key;
      $("ai-goal").value = shortcuts[key];
      text("ai-error", "");
      updateCompose();
    };
    $("ai-goal").oninput = () => { shortcut = null; updateCompose(); };
    $("ai-go").onclick = start;
    $("ai-again").onclick = reset;
    $("ai-pause").onclick = () => control("pause");
    $("ai-resume").onclick = () => control("resume");
    $("ai-take").onclick = () => control("takeOver");
    $("ai-stop").onclick = () => control("stop");
    $("ai-close").onclick = () => { if (!active()) $("dlg-ai").close(); };
    $("dlg-ai").oncancel = e => {
      if (active()) { e.preventDefault(); control("pause"); }
    };
    $("dlg-ai").onclose = () => {
      opening++;
      if (active()) control("stop");
      reset();
      device = null;
    };
    document.addEventListener("visibilitychange", () => {
      if (document.hidden && active()) control("pause");
    });
    listen("ai-progress", event => {
      if (task && task.runId === event.payload.runId) render(event.payload);
    }).catch(() => { /* 心跳仍会同步完整状态。 */ });
  }
  return { open, bind, active };
})();

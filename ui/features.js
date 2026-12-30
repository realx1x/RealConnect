// 轻量反馈会显示在当前对话框上方，完整内容保留在设置页日志。
let feedbackTimer;
function report(message, kind = "ok") {
  log(message, kind);
  const feedback = $("feedback");
  if (typeof feedback.showPopover !== "function") return;
  feedback.dataset.kind = kind;
  feedback.textContent = message;
  if (!feedback.matches(":popover-open")) feedback.showPopover();
  clearTimeout(feedbackTimer);
  feedbackTimer = setTimeout(() => feedback.hidePopover(), kind === "err" ? 7000 : 3600);
}

const metrics = new Map();
function deckMetricsHTML(id) {
  const item = metrics.get(id);
  if (!item) return "";
  const signal = item.running ? `<span class="deck-card__latency" title="ADB 往返延迟" hidden>
    <svg width="15" height="12" viewBox="0 0 15 12" fill="currentColor" aria-hidden="true">
      <rect y="9" width="3" height="3" rx=".7"/>
      <rect x="4" y="6" width="3" height="6" rx=".7"/>
      <rect x="8" y="3" width="3" height="9" rx=".7"/>
      <rect x="12" width="3" height="12" rx=".7"/>
    </svg>
    <span></span>
  </span>` : "";
  return `${signal}<span class="deck-battery" hidden>
    <span></span>
    <svg width="23" height="12" viewBox="0 0 23 12" fill="currentColor" aria-hidden="true">
      <rect x=".5" y=".5" width="19" height="11" rx="2.5" fill="none" stroke="currentColor"/>
      <rect x="21" y="4" width="2" height="4" rx="1"/>
      <rect class="deck-battery__fill" x="2" y="2" height="8" rx="1"/>
    </svg>
  </span>`;
}

function paintMetrics(item, updateInfo = true) {
  const card = item.card;
  if (!card) return;
  const info = item.info;
  const battery = updateInfo && card.querySelector(".deck-battery");
  if (battery) {
    battery.hidden = info?.percent == null;
    if (!battery.hidden) {
      battery.querySelector("span").textContent = `${info.charging === "充电中" ? "充电中 " : ""}${info.percent}%`;
      battery.querySelector(".deck-battery__fill").setAttribute("width", 16 * info.percent / 100);
      battery.title = `电量 ${info.percent}% · ${info.charging}`;
    }
  }
  const latency = card.querySelector(".deck-card__latency");
  if (latency) {
    const ms = item.latency;
    latency.hidden = !Number.isFinite(ms);
    if (latency.hidden) return;
    const label = latency.querySelector("span");
    const text = `${ms < 1 ? "<1" : Math.round(ms)} ms`;
    if (label.textContent !== text) label.textContent = text;
    latency.dataset.level = ms <= 30 ? "low" : ms <= 60 ? "medium" : ms <= 100 ? "high" : "very-high";
  }
}

function infoHTML(id) {
  const item = metrics.get(id);
  const info = item?.info;
  if (!info) return `<small>${item?.failed ? "暂时无法读取设备信息" : "正在读取设备信息…"}</small>`;
  const gib = n => (n / 1048576).toFixed(1);
  const values = [
    ["电池", info.percent != null ? `${info.percent}% ${info.charging}` : "未知"],
    ["电池温度", info.temperature != null ? `${info.temperature.toFixed(1)} °C` : "未知"],
    ["系统", info.android ? `Android ${info.android}` : "未知"],
    ["存储可用 / 总计", info.totalKib && info.freeKib != null ? `${gib(info.freeKib)} / ${gib(info.totalKib)} GiB` : "未知"],
  ];
  return values.map(([key, value]) => `<div><small>${key}</small><strong>${esc(value)}</strong></div>`).join("");
}

// 卡片离开可见范围时保留最近的数据，回到前台后只补采到期的项目。
async function sampleMetrics(id, item) {
  if (!item.active || item.sampling) return;
  item.sampling = true;
  const now = performance.now();
  const readInfo = now >= item.nextInfo;
  const readLatency = item.running && now >= item.nextLatency;
  const [info, latency] = await Promise.all([
    readInfo ? invoke("device_info", { id }).catch(() => null) : item.info,
    readLatency ? invoke("mirror_latency_ms", { id }).catch(() => null) : item.latency,
  ]);
  if (metrics.get(id) !== item) return;
  Object.assign(item, { info, latency, failed: !info, sampling: false });
  if (readInfo) {
    item.nextInfo = performance.now() + 30000;
    if (S.selectedId === id && $("device-metrics")) $("device-metrics").innerHTML = infoHTML(id);
  }
  if (readLatency) item.nextLatency = performance.now() + 3000;
  if (readInfo || readLatency) paintMetrics(item, readInfo);
  if (item.active) {
    const delay = Math.max(0, Math.min(item.nextInfo, item.nextLatency) - performance.now());
    item.timer = setTimeout(() => sampleMetrics(id, item), delay);
  }
}

function syncMetricSampling() {
  const visible = !document.hidden && !$("view-main").hidden;
  for (const [id, item] of metrics) {
    const active = visible && (inDeckRange(item.index) || S.selectedId === id);
    if (active === item.active) continue;
    item.active = active;
    clearTimeout(item.timer);
    if (active) sampleMetrics(id, item);
  }
}

function syncMetrics() {
  const running = new Set(S.snap.scrcpyRunning);
  const online = new Set();
  S.snap.devices.forEach(({ id, serial }, index) => {
    if (connOf(serial)?.state !== "device") return;
    online.add(id);
    const previous = metrics.get(id);
    if (previous?.serial === serial && previous.running === running.has(id)) {
      previous.index = index;
      return;
    }
    clearTimeout(previous?.timer);
    const cached = previous?.serial === serial ? previous : null;
    metrics.set(id, {
      serial, index, running: running.has(id), active: false,
      nextLatency: running.has(id) ? 0 : Infinity,
      info: cached?.info, nextInfo: cached?.nextInfo || 0, failed: cached?.failed,
    });
  });
  for (const [id, item] of metrics) {
    if (!online.has(id)) {
      clearTimeout(item.timer);
      metrics.delete(id);
    }
  }
}

const qualityPresets = { smooth: [854, 30, "2M"], balanced: [1280, 60, "4M"], hd: [1920, 60, "8M"] };
const qualityFields = ["f-maxsize", "f-maxfps", "f-bitrate"];
function syncPreset() {
  for (const btn of $("presets").querySelectorAll("[data-preset]")) {
    const selected = qualityPresets[btn.dataset.preset].every((value, i) => String(value) === $(qualityFields[i]).value);
    btn.classList.toggle("is-active", selected);
    btn.setAttribute("aria-pressed", selected);
  }
}

function deviceToolsHTML(dev, online) {
  const rec = S.snap.recording.includes(dev.id);
  const windows = S.snap.appWindows.filter(([id]) => id === dev.id).length;
  const options = [
    ["ai", "AI 助手", online && !S.snap.pending.includes(dev.id)],
    ["shot", "截图", online],
    ["record", rec ? "停止录屏" : "开始录屏", online || rec],
    ["files", "文件传输", online],
    ["apps", windows ? `应用 · ${windows}` : "应用列表", online || windows],
    ["unlock", "自动解锁", true],
    ["folder", "打开目录", true],
  ];
  if (dev.serial.includes(":")) {
    options.push(["repair", "修复无线连接", !S.snap.pending.includes(dev.id)]);
  }
  return `<div class="card">
    <h3>设备工具</h3>
    <div class="actions tool-actions">${options.map(([tool, label, enabled]) =>
      `<button class="btn ${rec && tool === "record" ? "danger" : "ghost"}" data-act="tools" data-tool="${tool}" ${enabled ? "" : "disabled"}><span>${label}</span></button>`
    ).join("")}</div>
    <div class="field-note">${online ? "截图和静音录屏保存到「图片 / RealConnect」。关闭录屏预览即可保存。" : "设备上线后可使用截图、录屏、文件传输和应用窗口。"}</div>
  </div>`;
}

async function disconnectDevice(dev) {
  const ok = await confirmAction({
    title: "断开无线连接？",
    message: `将停止「${dev.name}」的镜像、录屏和应用窗口，保留档案与配对授权。`,
    confirmText: "断开",
  });
  if (!ok) return;
  await withBusy(async () => {
    try {
      await invoke("disconnect_wireless", { id: dev.id });
      report(`已断开 ${dev.name}`);
    } finally { await reload(); }
  }, "正在断开无线连接…");
}

async function useTool(dev, tool) {
  const id = dev.id;
  if (tool === "ai") return phoneAssistant.open(dev);
  if (tool === "files" || tool === "apps") return openLibrary(dev, tool);
  if (tool === "unlock") return openUnlock(dev);
  if (tool === "repair") return openWirelessRepair(dev);
  await withBusy(async () => {
    if (tool === "folder") await invoke("open_captures");
    if (tool === "shot") report(`截图已保存到 ${await invoke("screenshot", { id })}`);
    if (tool === "record") {
      const start = !S.snap.recording.includes(id);
      await applySnap(invoke("set_recording", { id, start }));
      if (start) report("正在启动静音录屏预览", "info");
    }
  }, "正在处理…");
}

function openWirelessRepair(dev) {
  const dialog = $("dlg-repair");
  const input = $("repair-debug-port");
  const target = `${dev.serial.slice(0, dev.serial.lastIndexOf(":"))}:${wirelessPort(dev)}`;
  $("repair-target").textContent = `先尝试连接「${dev.name}」的 ${target}。若连接失败，将通过同一手机已配对的无线调试或已授权的 USB 恢复固定端口。修复不会启动镜像或解锁手机。`;
  input.value = "";
  $("repair-cancel").onclick = () => dialog.close();
  $("form-repair").onsubmit = (event) => {
    event.preventDefault();
    const port = input.valueAsNumber;
    dialog.close();
    return actConnect(dev, { repair: true, debugPort: Number.isNaN(port) ? null : port });
  };
  dialog.showModal();
}

async function openUnlock(dev) {
  await withBusy(async () => {
    const state = await invoke("unlock_status", { id: dev.id }).catch(() => "unknown");
    if (S.selectedId !== dev.id) return;
    const online = connOf(dev.serial)?.state === "device";
    const dialog = $("dlg-unlock");
    dialog.dataset.id = dev.id;
    $("unlock-device").textContent = `${dev.name} · ${dev.serial}`;
    $("unlock-status").textContent = {
      off: "未保存", enabled: "已启用", enabled_lan: "已启用 · 已允许局域网",
      paused: "已暂停，请重新保存", unknown: "无法读取凭据",
    }[state];
    $("unlock-clear").hidden = state === "off";
    $("unlock-save").disabled = $("unlock-password").disabled = $("unlock-confirm").disabled = !online;
    $("unlock-hint").textContent = online
      ? "使用私网 IPv4 地址保存即允许这台手机在所有私网地址上解锁，包括 Wi-Fi 和 VPN。普通 ADB TCP 会明文传输密码，请仅在可信内网使用。也支持 USB、已配对的无线调试和经验证的 Tailscale IP:5555。不支持图案锁。"
      : "手机当前离线。请先连接设备再保存密码，已保存的密码可离线清除。";
    dialog.showModal();
  }, "正在读取解锁设置…");
}

function bindUnlock() {
  const dialog = $("dlg-unlock");
  const form = $("form-unlock");
  const password = $("unlock-password");
  const confirm = $("unlock-confirm");
  const reset = () => {
    form.reset();
    confirm.setCustomValidity("");
  };
  dialog.onclose = () => {
    reset();
    delete dialog.dataset.id;
  };
  $("unlock-cancel").onclick = () => dialog.close();
  password.oninput = confirm.oninput = () => confirm.setCustomValidity("");
  form.onsubmit = e => {
    e.preventDefault();
    if (password.value !== confirm.value) {
      confirm.setCustomValidity("两次输入的密码不一致");
      confirm.reportValidity();
      return;
    }
    const id = dialog.dataset.id;
    withBusy(async () => {
      const saved = invoke("save_unlock", { id, password: password.value });
      reset();
      await saved;
      dialog.close();
      report("已为这台手机启用自动解锁");
    }, "正在核对设备并保存密码…", { delay: 0 });
  };
  $("unlock-clear").onclick = async () => {
    const id = dialog.dataset.id;
    const ok = await confirmAction({
      title: "清除锁屏密码？",
      message: "将删除这台设备在本机保存的密码并关闭自动解锁，手机上的密码保持不变。",
      confirmText: "清除",
    });
    if (!ok) return;
    await withBusy(async () => {
      await invoke("clear_unlock", { id });
      dialog.close();
      report("已清除本机保存的密码并关闭自动解锁");
    }, "正在清除密码…");
  };
}

function bindFeatures() {
  phoneAssistant.bind();
  bindUnlock();
  bindLibrary();
  bindPreferences();
  $("presets").onclick = e => {
    const preset = e.target.closest("[data-preset]")?.dataset.preset;
    if (!preset) return;
    qualityFields.forEach((field, i) => { $(field).value = qualityPresets[preset][i]; });
    syncPreset();
  };
  qualityFields.forEach(field => $(field).addEventListener("input", syncPreset));
}

let library = null;
let activeTransfers = 0;
const PAGE_SIZE = 20;

function openLibrary(dev, mode) {
  const files = mode === "files";
  library = { id: dev.id, files, folder: "", entries: [], page: 0, busy: false };
  $("library-title").textContent = `${files ? "文件传输" : "应用列表"} · ${dev.name}`;
  $("library-search").value = "";
  $("library-search").placeholder = files ? "搜索当前目录" : "搜索应用名或包名";
  $("library-up").hidden = $("library-upload").hidden = !files;
  $("library-list").replaceChildren();
  $("dlg-library").showModal();
  loadLibrary();
}

function renderLibrary() {
  if (!library) return;
  const { id, entries, files, folder, busy } = library;
  const keyword = $("library-search").value.trim().toLowerCase();
  // 翻页和操作按钮状态变化都复用当前搜索结果，重新读取目录后自动失效。
  if (library.source !== entries || library.keyword !== keyword) {
    library.source = entries;
    library.keyword = keyword;
    library.results = keyword
      ? entries.filter(item => `${item.name} ${item.package || ""}`.toLowerCase().includes(keyword))
      : entries;
  }
  const results = library.results;
  const count = Math.max(1, Math.ceil(results.length / PAGE_SIZE));
  const page = library.page = Math.max(0, Math.min(library.page, count - 1));
  const visible = results.slice(page * PAGE_SIZE, (page + 1) * PAGE_SIZE);
  const list = $("library-list");
  const path = files ? `/sdcard/${folder}` : "独立窗口沿用设备档案中的镜像参数。修改档案后，重新打开窗口即可生效。";
  if ($("library-path").textContent !== path) $("library-path").textContent = path;
  const html = visible.map((item, index) => {
    const button = (action, label) => `<button type="button" class="btn ghost tiny" data-index="${index}" data-op="${action}"><span>${label}</span></button>`;
    const open = !files && S.snap.appWindows.some(([key, name]) => key === id && name === item.package);
    const detail = files ? (item.directory ? "文件夹" : "文件") : `${item.system ? "系统 · " : ""}${item.package}`;
    const actions = files
      ? (item.directory ? button("enter", "打开") : button("download", "下载"))
      : button("launch", "手机启动") + (open ? button("close", "关闭窗口") : button("window", "独立窗口"));
    return `<div class="discovery-item">
      <div class="discovery-item__info"><strong>${esc(item.name)}</strong><small>${esc(detail)}</small></div>
      ${actions}</div>`;
  }).join("") || `<div class="library-empty">${busy ? "正在读取…" : keyword ? "无匹配项" : files ? "此目录为空" : "暂无应用"}</div>`;
  library.visible = visible;
  if (html !== library.html) {
    const scroll = list.scrollTop;
    list.innerHTML = html;
    library.html = html;
    list.scrollTop = scroll;
  }
  $("library-up").disabled = busy || !folder;
  $("library-prev").disabled = busy || page === 0;
  $("library-next").disabled = busy || page + 1 >= count;
  $("library-refresh").disabled = $("library-upload").disabled = busy;
  list.inert = busy;
  if (!busy) {
    $("library-status").dataset.tone = "";
    $("library-status").textContent = `共 ${results.length} 项 · ${page + 1} / ${count} 页`;
  }
}

async function libraryJob(message, task) {
  const current = library;
  if (!current || current.busy) return;
  current.busy = true;
  $("library-status").dataset.tone = "";
  $("library-status").textContent = message;
  renderLibrary();
  let error;
  try {
    await task(current);
  } catch (e) {
    error = String(e);
    report(error, "err");
  } finally {
    current.busy = false;
    if (current === library) {
      renderLibrary();
      if (error) {
        $("library-status").textContent = error;
        $("library-status").dataset.tone = "err";
      }
    }
  }
}

function loadLibrary(folder = library.folder) {
  return libraryJob("正在读取…", async current => {
    const { id, files } = current;
    current.entries = await invoke(files ? "list_files" : "list_apps", { id, folder });
    if (current !== library) return;
    current.folder = folder;
    current.page = 0;
    $("library-search").value = "";
    $("library-list").scrollTop = 0;
  });
}

function transferFile(name = null) {
  return libraryJob(name ? "正在下载到电脑…" : "正在发送到手机…", async current => {
    const { id, folder } = current;
    activeTransfers++;
    let message;
    try {
      message = await invoke("transfer", { id, folder, name });
    } finally { activeTransfers--; }
    if (!message) return;
    report(message);
    if (!name && current === library) current.entries = await invoke("list_files", { id, folder });
  });
}

function bindLibrary() {
  $("library-close").onclick = () => $("dlg-library").close();
  $("dlg-library").onclose = () => { library = null; };
  $("library-refresh").onclick = () => loadLibrary();
  $("library-up").onclick = () => loadLibrary(library.folder.split("/").slice(0, -1).join("/"));
  $("library-upload").onclick = () => transferFile();
  function page(index) {
    library.page = index;
    $("library-list").scrollTop = 0;
    renderLibrary();
  }
  $("library-prev").onclick = () => page(library.page - 1);
  $("library-next").onclick = () => page(library.page + 1);
  $("library-search").oninput = () => page(0);
  $("library-list").onclick = e => {
    const btn = e.target.closest("[data-op]");
    if (!btn || !library || library.busy) return;
    const item = library.visible[btn.dataset.index];
    const action = btn.dataset.op;
    if (action === "enter") return loadLibrary([library.folder, item.name].filter(Boolean).join("/"));
    if (action === "download") return transferFile(item.name);
    return libraryJob("正在操作应用…", async ({ id }) => {
      let allowControl = false;
      const dev = S.snap.devices.find(d => d.id === id);
      if (action === "window" && dev && splitMirrorOptions(dev.options).enabled.has("--no-control")) {
        allowControl = await confirmAction({
          title: "允许本次独立窗口控制手机？",
          message: `「${dev.name}」已开启只读镜像。启动「${item.name}」需要本次控制权限，如已启用自动解锁也会尝试解锁。档案保持只读。`,
          confirmText: "本次允许",
        });
        if (!allowControl) return;
      }
      const result = await invoke("phone_app", { id, package: item.package, action, allowControl });
      await applySnap(result.snapshot);
      if (result.warning) return report(`${item.name} · 正在打开独立窗口。${result.warning}`, "warn");
      report(`${item.name} · ${action === "launch" ? "已发送启动请求" : action === "window" ? "正在打开独立窗口" : "已关闭窗口"}`);
    });
  };
}

function syncCaptionColor() {
  const custom = $("s-caption-custom").checked;
  const color = $("s-caption-color");
  color.disabled = !custom;
  $("s-caption-value").textContent = custom ? color.value.toUpperCase() : "跟随主题";
}

function openPreferences() {
  const settings = S.snap.settings;
  $("app-version").textContent = `RealConnect v${S.snap.appVersion}`;
  $("s-tray").checked = settings.minimizeToTray;
  $("s-autostart").checked = settings.autostart;
  $("s-caption-custom").checked = !!settings.mirrorTitlebarColor;
  $("s-caption-color").value = settings.mirrorTitlebarColor ||
    getComputedStyle(document.documentElement).getPropertyValue("--surface").trim();
  syncCaptionColor();
  $("s-auto-update").checked = settings.autoUpdate;
  $("s-auto-install").checked = settings.autoUpdate && settings.autoInstall;
  updatePreferenceHint();
  $("s-update-url").value = settings.updateUrl;
  $("s-update-key").value = settings.updateKey;
  const options = $("startup-options") || $("s-startup");
  options.replaceChildren(new Option("不自动连接", ""), ...S.snap.devices.map(d => new Option(`${d.name} · ${d.serial}`, d.id)));
  $("s-startup").value = settings.startupDevice || "";
  $("dlg-preferences").showModal();
}

function updatePreferenceHint() {
  const install = $("s-auto-install");
  install.disabled = !$("s-auto-update").checked;
  if (install.disabled) install.checked = false;
  $("update-status").textContent = install.checked
    ? "启动时若无设备任务，会自动下载、验签并退出程序安装。已设置启动投屏时暂缓。"
    : "填写可信的 HTTPS 更新源和公钥后保存。安装前会请求确认并验证签名。";
}

let checking = false;
async function checkUpdate(automatic) {
  if (checking) return;
  const settings = S.snap.settings;
  const status = $("update-status");
  if (!automatic && ($("s-update-url").value.trim() !== settings.updateUrl ||
      $("s-update-key").value.trim() !== settings.updateKey || !settings.updateKey)) {
    status.textContent = "请先填写更新地址与签名公钥并保存。";
    return;
  }
  checking = true;
  $("btn-check-update").disabled = true;
  status.textContent = "正在检查更新…";
  try {
    const update = await invoke("check_update");
    if (!update) {
      status.textContent = "当前已是最新版本。";
      if (!automatic) report(status.textContent);
      return;
    }
    const [version, notes] = update;
    status.textContent = `发现新版本 ${version}`;
    const snap = S.snap;
    const active = snap.pending.length || snap.scrcpyRunning.length || snap.recording.length || snap.appWindows.length;
    const unattended = automatic && snap.settings.autoInstall;
    if (activeTransfers || phoneAssistant.active() || (automatic && (document.querySelector("dialog[open]") || busyDepth || active ||
        currentView() !== "main" || snap.settings.startupDevice || !snap.settings.autoUpdate))) {
      report(`发现新版本 ${version}，可在「设置 → 偏好与更新」中安装`, "info");
      return;
    }
    const ok = unattended || await confirmAction({
      title: `更新到 ${version}？`,
      message: `${notes ? notes.slice(0, 350) + "\n\n" : ""}验签通过后会退出程序并安装。请先完成文件传输和录屏。`,
      confirmText: "下载并安装",
    });
    if (!ok) return;
    await withBusy(() => invoke("install_update", { version, automatic: unattended }),
      "正在下载并验证安装包…", { delay: 0, modal: true });
  } catch (e) {
    status.textContent = String(e);
    if (automatic) log(String(e), "warn");
    else report(String(e), "err");
  } finally {
    checking = false;
    $("btn-check-update").disabled = false;
  }
}

function bindPreferences() {
  $("s-caption-custom").onchange = $("s-caption-color").oninput = syncCaptionColor;
  $("s-auto-update").onchange = $("s-auto-install").onchange = updatePreferenceHint;
  $("btn-preferences").onclick = openPreferences;
  $("preferences-cancel").onclick = () => $("dlg-preferences").close();
  $("btn-check-update").onclick = () => checkUpdate(false);
  $("form-preferences").onsubmit = async event => {
    event.preventDefault();
    const settings = {
      ...S.snap.settings,
      minimizeToTray: $("s-tray").checked,
      autostart: $("s-autostart").checked,
      startupDevice: $("s-startup").value,
      mirrorTitlebarColor: $("s-caption-custom").checked ? $("s-caption-color").value : "",
      autoUpdate: $("s-auto-update").checked,
      autoInstall: $("s-auto-update").checked && $("s-auto-install").checked,
      updateUrl: $("s-update-url").value.trim(),
      updateKey: $("s-update-key").value.trim(),
    };
    $("preferences-save").disabled = true;
    try {
      await applySnap(invoke("save_settings", { settings }));
      $("dlg-preferences").close();
      report("偏好设置已保存");
    } catch (e) {
      $("update-status").textContent = String(e);
      report(String(e), "err");
    } finally {
      $("preferences-save").disabled = false;
    }
  };
  $("btn-export").onclick = () => withBusy(async () => {
    const path = await invoke("export_devices");
    if (path) report(`档案已导出到 ${path}`);
  }, "正在导出档案…");
  $("btn-import").onclick = async () => {
    const ok = await confirmAction({
      title: "导入设备档案？",
      message: "将合并设备和镜像参数，跳过重复地址，保留本机设置。请仅导入可信的 JSON 文件。",
      confirmText: "选择文件",
    });
    if (!ok) return;
    await withBusy(async () => {
      const result = await invoke("import_devices");
      if (!result) return;
      await reload();
      report(`已导入 ${result[0]} 台设备，跳过 ${result[1]} 条重复或无效的档案`);
    }, "正在导入档案…");
  };
}

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const appWindow = window.__TAURI__.window.getCurrentWindow();

const $ = (id) => document.getElementById(id);
const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
const esc = (s) =>
  String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));

const S = {
  snap: null,
  selectedId: null,
  connections: new Map(),
  ips: {}, // serial -> InterfaceIp[]
};

const STATE_TEXT = {
  device: ["在线", "ok"],
  offline: ["离线", "warn"],
  unauthorized: ["未授权", "warn"],
  "no permissions": ["无权限", "warn"],
  bootloader: ["引导模式", "warn"],
  recovery: ["恢复模式", "warn"],
  sideload: ["侧载模式", "warn"],
  authorizing: ["待授权", "warn"],
  connecting: ["连接中", "warn"],
  resync: ["同步中", "warn"],
};

/* ============================ 日志 ============================ */
function log(msg, kind = "info") {
  const el = $("log");
  const row = document.createElement("div");
  const t = new Date().toLocaleTimeString("zh-CN", { hour12: false });
  row.innerHTML = `<span class="t">${t}</span><span class="${kind}">${esc(msg)}</span>`;
  el.appendChild(row);
  while (el.childElementCount > 300) el.removeChild(el.firstChild);
  if (!$("view-settings").hidden) el.scrollTop = el.scrollHeight;
}

/* =============== 点阵呼吸加载（改编自 LeiBox · Dot Grid Loader） ===============
 * 15×15 点阵，两个沿 Lissajous 轨道移动的焦点，
 * 强度 = (1 - d/radius)^1.4 × 权重，叠加后夹到 1，驱动缩放与颜色插值。
 * ========================================================================== */
const DotGrid = (() => {
  const COLS = 15;
  const ROWS = 15;
  const CELL = 9;
  const DOT = 6;
  const RADIUS = 92;
  const ORBS = [
    { rx: 72, ry: 56, sx: 0.7, sy: 1.1, px: 0, py: 0, speed: 0 },
    { rx: 56, ry: 76, sx: -1.2, sy: 0.8, px: 2, py: 1.5, speed: 0.35 },
  ];

  const canvas = $("dotgrid");
  const ctx = canvas.getContext("2d");
  let raf = 0;
  const dots = Array.from({ length: ROWS * COLS }, (_, i) => ({
    x: (i % COLS - (COLS - 1) / 2) * CELL,
    y: (Math.floor(i / COLS) - (ROWS - 1) / 2) * CELL,
  }));

  function tick(ts) {
    const w = COLS * CELL, h = ROWS * CELL;
    ctx.clearRect(-w / 2, -h / 2, w, h);
    const t = ts * 0.0012;
    const focuses = ORBS.map((o) => ({
      x: Math.sin(t * o.sx + o.px) * o.rx,
      y: Math.cos(t * o.sy + o.py) * o.ry,
      w: o.speed > 0 ? (Math.sin(t * o.speed) + 1) / 2 : 1,
    }));

    for (const d of dots) {
      let acc = 0;
      for (const f of focuses) {
        const dx = f.x - d.x;
        const dy = f.y - d.y;
        const dist = Math.sqrt(dx * dx + dy * dy);
        if (dist < RADIUS) acc += Math.pow(1 - dist / RADIUS, 1.4) * f.w;
      }
      const k = Math.min(1, acc);
      ctx.globalAlpha = 0.16 + 0.84 * k;
      ctx.beginPath();
      ctx.arc(d.x, d.y, DOT / 2 * (0.34 + 0.3 * k), 0, 2 * Math.PI);
      ctx.fill();
    }
    raf = reduceMotion.matches ? 0 : requestAnimationFrame(tick);
  }

  return {
    start() {
      if (!ctx) return;
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      const width = Math.round(COLS * CELL * dpr), height = Math.round(ROWS * CELL * dpr);
      if (canvas.width !== width) canvas.width = width;
      if (canvas.height !== height) canvas.height = height;
      ctx.setTransform(width / (COLS * CELL), 0, 0, height / (ROWS * CELL), width / 2, height / 2);
      ctx.fillStyle = getComputedStyle(canvas).color;
      if (!raf) tick(performance.now());
    },
    stop() {
      if (raf) cancelAnimationFrame(raf);
      raf = 0;
    },
  };
})();

/* ============================ 忙碌遮罩 ============================ */
let busyDepth = 0;
const busyVeil = $("veil");
const veilCancel = $("veil-cancel");
reduceMotion.addEventListener("change", () => { if (busyVeil.open) DotGrid.start(); });
busyVeil.addEventListener("cancel", (e) => {
  e.preventDefault();
  if (!veilCancel.hidden) veilCancel.click();
});

/**
 * 默认延迟 220ms 显示遮罩，避免快速操作闪烁。
 * 用引用计数支持并发调用。
 */
async function withBusy(fn, text = "处理中…", { delay = 220, modal = false } = {}) {
  busyDepth++;
  document.body.style.cursor = "progress";
  const show = () => {
    $("veil-text").textContent = text;
    if (busyVeil.open) return;
    // 已打开的模态弹窗位于顶层，遮罩也需要进入顶层才能盖住它。
    if (modal || document.querySelector("dialog:modal")) busyVeil.showModal();
    else busyVeil.show();
    DotGrid.start();
  };
  const timer = delay > 0 ? setTimeout(show, delay) : undefined;

  try {
    if (delay === 0) show();
    await fn();
  } catch (e) {
    report(typeof e === "string" ? e : (e?.message ?? String(e)), "err");
  } finally {
    clearTimeout(timer);
    busyDepth--;
    if (busyDepth === 0) {
      busyVeil.close();
      DotGrid.stop();
      document.body.style.cursor = "";
    }
  }
}

/* ============================ 状态计算 ============================ */
const connOf = (serial) => S.connections.get(serial);

function statusOf(dev) {
  if (S.snap?.pending.includes(dev.id)) return ["连接中", "warn"];
  if (S.snap?.scrcpyRunning.includes(dev.id)) return ["镜像中", "live"];
  if (S.snap?.recording.includes(dev.id)) return ["录屏中", "live"];
  const c = connOf(dev.serial);
  if (!c) return ["未连接", ""];
  return STATE_TEXT[c.state] || [c.state, "warn"];
}

const wirelessPort = (dev) => dev?.wirelessPort || 5555;

/* ============================ 渲染 ============================ */
/** 运行状态渲染到设置页里（顶栏不再放这些指示器） */
function renderStatus() {
  const el = $("status-list");
  if (!el) return;
  const s = S.snap;
  if (!s) {
    el.innerHTML = `<div class="st-row"><span class="st-k">—</span><span class="st-v">加载中…</span></div>`;
    return;
  }
  const live = s.scrcpyRunning.length;
  el.innerHTML = `
    <div class="st-row">
      <span class="st-dot ${s.adbError ? "bad" : "ok"}"></span>
      <span class="st-k">ADB 版本</span>
      <span class="st-v">${esc(s.adbVersion)}</span>
    </div>
    <div class="st-row">
      <span class="st-dot"></span>
      <span class="st-k">服务端口</span>
      <span class="st-v">:${esc(s.settings.serverPort)}</span>
    </div>
    <div class="st-row">
      <span class="st-dot ${s.toolsOk ? "ok" : "bad"}"></span>
      <span class="st-k">工具状态</span>
      <span class="st-v">${s.toolsOk ? "就绪" : "缺失"}</span>
    </div>
    <div class="st-row">
      <span class="st-dot ${live ? "on" : ""}"></span>
      <span class="st-k">镜像状态</span>
      <span class="st-v">${live || s.recording.length || s.appWindows.length ? `${live} 镜像 · ${s.recording.length} 录屏 · ${s.appWindows.length} 应用` : "空闲"}</span>
    </div>`;
}

function renderBanner() {
  const s = S.snap;
  const el = $("banner");
  if (!s) {
    el.hidden = true;
    return;
  }
  if (!s.toolsOk) {
    el.hidden = false;
    el.innerHTML = `<span>未找到 adb.exe / scrcpy.exe，功能不可用。</span>
      <button class="btn tiny" id="banner-set"><span>去设置</span></button>`;
    $("banner-set").onclick = openSettingsPage;
    return;
  }
  if (s.adbError) {
    el.hidden = false;
    el.innerHTML = `<span>adb 状态异常：${esc(s.adbError)}</span>`;
    return;
  }
  el.hidden = true;
}

/* -------- 设备卡组（弧形排布，参照 LeiBox 品牌信念卡牌） -------- */
const deckState = { index: 0, count: 0, inited: false };
let deckDragged = false;

/* ---- 设备卡面：像素湖景 ----
 * 每组依次为深空、霞光、天际线、远山、中景、前景和高光。 */
const CARD_PALETTES = [
  ["#272454", "#e66a75", "#ffc575", "#af5467", "#673e65", "#252042", "#fff1b5"],
  ["#112c50", "#278f9f", "#ffdb99", "#3e7982", "#24516b", "#112643", "#fff6cc"],
  ["#141452", "#635fcb", "#ffadbc", "#7156a6", "#40377b", "#171843", "#fff3dc"],
  ["#4a224c", "#ec6278", "#ffcf98", "#ba5672", "#823e68", "#391f45", "#fff6ce"],
  ["#0a1c49", "#347ed2", "#8eeaff", "#3b7dc0", "#255297", "#101f4c", "#edffff"],
  ["#352457", "#9966cf", "#ffb79b", "#985eaa", "#543d88", "#211d4b", "#fff1cc"],
  ["#092949", "#0e8791", "#8df1c6", "#328698", "#16566b", "#0b253f", "#e1ffde"],
  ["#351c55", "#b74e97", "#ffb59f", "#ae5795", "#713a83", "#2a1b4c", "#ffe8dc"],
];

const INK_WIDTH = 96;
const INK_HEIGHT = 112;
const INK_WATER = 78;
const inkScenes = new WeakMap();
const INK_KINDS = 4;
const INK_STORAGE_KEY = "rc.deckInk";
const deckInk = { timer: 0, time: 0, targets: [], visible: [], looks: new Map() };

try {
  deckInk.looks = new Map(JSON.parse(localStorage.getItem(INK_STORAGE_KEY)));
} catch {
  // 本地数据不可用时，仍可在当前窗口中保留花纹。
}

function saveInkLooks() {
  try {
    localStorage.setItem(INK_STORAGE_KEY, JSON.stringify([...deckInk.looks]));
  } catch {
    // 存储空间不足时继续使用内存中的选择。
  }
}

// 从当前选项之后随机前进 1 到 count - 1 步，确保连续两次不同。
function randomInkIndex(count, current) {
  if (current === undefined) return Math.floor(Math.random() * count);
  return (current + 1 + Math.floor(Math.random() * (count - 1))) % count;
}

function inkLook(id, shuffle = false) {
  const saved = deckInk.looks.get(id);
  const valid = Number.isInteger(saved?.variant) && CARD_PALETTES[saved.variant] &&
    Number.isInteger(saved.kind) && saved.kind >= 0 && saved.kind < INK_KINDS &&
    Number.isFinite(saved.offset);
  if (valid && !shuffle) return saved;

  const previous = valid ? saved : null;
  const look = {
    variant: randomInkIndex(CARD_PALETTES.length, previous?.variant),
    kind: randomInkIndex(INK_KINDS, previous?.kind),
    offset: Math.random() * Math.PI * 2,
  };
  deckInk.looks.set(id, look);
  saveInkLooks();
  return look;
}

function createInkCanvas() {
  const canvas = document.createElement("canvas");
  canvas.width = INK_WIDTH;
  canvas.height = INK_HEIGHT;
  return canvas;
}

function drawInkBody(ctx, kind, cx, cy, palette) {
  const [, dusk, glow, , mid, , light] = palette;
  ctx.fillStyle = light;
  // 用整行像素勾出圆弧，星环分前后两段穿过行星。
  function ring(side) {
    ctx.fillStyle = light;
    for (let x = -30; x <= 30; x++) {
      const y = -0.34 * x + side * 7 * Math.sqrt(1 - (x / 30) ** 2);
      ctx.fillRect(cx + x, cy + Math.round(y), 1, 2);
    }
  }
  if (kind === 3) {
    // 流星
    const meteors = [[cx - 8, cy + 6, 36], [cx - 24, cy - 9, 18], [cx + 21, cy + 12, 13]];
    for (const [x, y, length] of meteors) {
      for (let i = 0; i < length; i++) {
        ctx.globalAlpha = 1 - i / length;
        ctx.fillRect(x + i, y - Math.round(i * 0.7), 1, i < 5 ? 2 : 1);
      }
      ctx.globalAlpha = 1;
      ctx.fillRect(x - 2, y, 5, 1);
      ctx.fillRect(x, y - 2, 1, 5);
    }
  } else {
    // 落日、弯月、行星
    if (kind === 2) ring(-1);
    const r = [18, 13, 16][kind];
    const fill = ctx.createLinearGradient(cx - 5, cy - r, cx + 5, cy + r);
    fill.addColorStop(0, light);
    if (kind === 2) {
      fill.addColorStop(0.36, glow);
      fill.addColorStop(0.37, light);
      fill.addColorStop(0.44, glow);
      fill.addColorStop(0.48, glow);
      fill.addColorStop(0.49, dusk);
    }
    fill.addColorStop(1, [glow, light, mid][kind]);
    ctx.fillStyle = fill;
    const arc = y => Math.round(Math.sqrt((r + 0.3) ** 2 - y * y));
    for (let y = -r; y <= r; y++) {
      if (kind === 0 && y > 0 && y % 4 === 0) continue;
      const dx = arc(y);
      let right = dx;
      if (kind === 1 && y + 5 <= r) {
        right = Math.min(dx, 6 - arc(y + 5));
      }
      if (right >= -dx) ctx.fillRect(cx - dx, cy + y, dx + right + 1, 1);
    }
    if (kind === 2) ring(1);
  }
}

// 用已保存的相位确定构图。只有换图时才需要重新绘制山脊和天空。
function createInkScene({ variant, kind, offset }) {
  const canvas = createInkCanvas();
  const ctx = canvas.getContext("2d");
  const [sky, dusk, glow, far, mid, near, light] = CARD_PALETTES[variant];
  const cx = INK_WIDTH / 2 + Math.round(8 * Math.sin(offset));
  const cy = [48, 29, 30, 31][kind];
  const stars = [];
  let seed = Math.floor(offset * 1e8);
  const random = () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed / 4294967296;
  };

  const skyFill = ctx.createLinearGradient(0, 0, 0, 70);
  skyFill.addColorStop(0, sky);
  skyFill.addColorStop(0.61, dusk);
  skyFill.addColorStop(1, glow);
  ctx.fillStyle = skyFill;
  ctx.fillRect(0, 0, INK_WIDTH, INK_WATER);
  const halo = ctx.createRadialGradient(cx, cy, 0, cx, cy, 37);
  halo.addColorStop(0, light + "70");
  halo.addColorStop(1, glow + "00");
  ctx.fillStyle = halo;
  ctx.fillRect(0, 0, INK_WIDTH, INK_WATER);

  ctx.fillStyle = light;
  for (let i = 0; i < 56; i++) {
    const x = 2 + Math.floor(random() * (INK_WIDTH - 4));
    const y = 2 + Math.floor(random() * 37);
    if (kind !== 3 && Math.hypot(x - cx, y - cy) < (kind === 2 ? 31 : 20)) continue;
    ctx.globalAlpha = 0.2 + random() * 0.55;
    ctx.fillRect(x, y, 1, 1);
    if (i % 7 === 0) stars.push({ x, y });
  }
  ctx.globalAlpha = 1;

  drawInkBody(ctx, kind, cx, cy, CARD_PALETTES[variant]);

  // 远处的薄云
  ctx.fillStyle = light;
  ctx.globalAlpha = 0.22;
  for (let i = 0; i < 12; i++) {
    const x = Math.floor(random() * 40) + (i % 2 ? 54 : -12);
    const y = Math.floor(37 + random() * 20);
    ctx.fillRect(x, y, 4 + Math.floor(random() * 20), 1);
  }
  ctx.globalAlpha = 1;

  const lake = ctx.createLinearGradient(0, INK_WATER, 0, INK_HEIGHT);
  lake.addColorStop(0, glow);
  lake.addColorStop(0.32, dusk);
  lake.addColorStop(1, mid);
  ctx.fillStyle = lake;
  ctx.fillRect(0, INK_WATER, INK_WIDTH, INK_HEIGHT - INK_WATER);

  // 三层山脊向湖心收低，水中的倒影沿竖直方向压缩。
  for (const [layer, color] of [far, mid, near].entries()) {
    ctx.fillStyle = color;
    const phase = offset + layer * 2;
    for (let x = 0; x < INK_WIDTH; x++) {
      const slope = Math.abs(x - cx) / (INK_WIDTH / 2);
      const ridge = 57 + layer * 10 - slope * 16 +
        Math.abs(Math.sin(x * 0.068 + phase)) * 8 + Math.sin(x * 0.35 + phase) * 1.7;
      const y = Math.round(ridge + random() * 1.4);
      if (y >= INK_WATER) continue;
      ctx.fillRect(x, y, 1, INK_WATER - y);
      ctx.globalAlpha = 0.58;
      ctx.fillRect(x, INK_WATER, 1, Math.round((INK_WATER - y) * 0.48));
      ctx.globalAlpha = 1;
    }
  }

  // 水面碎光和岸边的松林
  for (let i = 0; i < 85; i++) {
    ctx.globalAlpha = 0.08 + random() * 0.14;
    ctx.fillStyle = i % 3 ? light : mid;
    const x = Math.floor(random() * INK_WIDTH);
    const y = INK_WATER + Math.floor(random() * (INK_HEIGHT - INK_WATER - 2));
    ctx.fillRect(x, y, 1 + Math.floor(random() * 8), 1);
  }
  ctx.globalAlpha = 1;
  ctx.fillStyle = near;
  for (let x = 0; x < INK_WIDTH; x++) {
    const edge = Math.abs(2 * x / INK_WIDTH - 1);
    const bank = (23 + 5 * Math.sin(offset + x * 0.04)) * edge ** 2;
    const y = Math.round(118 - bank + Math.sin(x * 0.3 + offset) * 2 + random() * 2);
    if (y >= INK_HEIGHT) continue;
    ctx.fillRect(x, y, 1, INK_HEIGHT - y);
    if (x % 6 !== 3 || edge < 0.62) continue;
    const h = Math.round(edge * (14 + random() * 21));
    for (let i = 0; i < h; i++) {
      const w = Math.floor(i * 0.1 + (i % 5) * 0.4);
      ctx.fillRect(x - w, y - h + i, 2 * w + 1, 1);
    }
  }
  return { canvas, stars, cx, light };
}

function paintInk(ctx, look, time) {
  if (!inkScenes.has(look)) inkScenes.set(look, createInkScene(look));
  const { canvas, stars, cx, light } = inkScenes.get(look);
  ctx.drawImage(canvas, 0, 0);
  ctx.fillStyle = light;
  const phase = time * 1.6 + look.offset;
  for (const { x, y } of stars) {
    ctx.globalAlpha = 0.45 + 0.4 * Math.sin(phase + x);
    ctx.fillRect(x - 1, y, 3, 1);
    ctx.fillRect(x, y - 1, 1, 3);
  }
  for (let i = 0; i < 26; i++) {
    const w = Math.round((14 - i * 0.44) * (0.7 + 0.3 * Math.cos(i * 5 + phase)));
    const x = Math.round(cx + (3 + i * 0.16) * Math.sin(i * 4 + phase) - w / 2);
    ctx.globalAlpha = (0.6 + Math.sin(i * 2.3) * 0.35) * (1 - i / 30);
    ctx.fillRect(x, INK_WATER + i, w, 1);
  }
  ctx.globalAlpha = 1;
}

/** 仅绘制当前卡片和两边各三张，隐藏窗口、进入设置或清空卡组时停止计时。 */
function syncInkLoop() {
  const play = deckInk.visible.length && !document.hidden && !$("view-main").hidden && !reduceMotion.matches;
  if (!play && deckInk.timer) {
    clearInterval(deckInk.timer);
    deckInk.timer = 0;
  } else if (play && !deckInk.timer) {
    deckInk.timer = setInterval(() => {
      deckInk.time = performance.now() * 0.001;
      for (const t of deckInk.visible) paintInk(t.ctx, t.look, deckInk.time);
    }, 1000 / 12);
  }
}
reduceMotion.addEventListener("change", syncInkLoop);

const DECK_STEP = 224; // 相邻卡片的横向位移
const DECK_TILT = 7; // 相邻卡片的倾角（度）
const inDeckRange = i => Math.abs(i - deckState.index) <= 3;

function deckCardHTML(d) {
  const [text, tone] = statusOf(d);
  return `<div class="deck-card ${tone === "live" ? "is-live" : ""}" data-id="${esc(d.id)}">
    <button type="button" class="deck-card__main">
      <span class="deck-card__metrics">${deckMetricsHTML(d.id)}</span>
      <span class="deck-card__face"></span>
      <span class="deck-card__info">
        <span class="deck-card__name">${esc(d.name)}</span>
        <span class="deck-card__state ${tone}">${esc(text)}</span>
      </span>
    </button>
    <button type="button" class="deck__btn deck-card__shuffle" title="随机更换卡面"
        aria-label="为${esc(d.name)}随机更换卡面">
      <svg viewBox="0 0 24 24" aria-hidden="true">
        <rect x="3" y="3" width="18" height="18" rx="2"/>
        <path d="M15 15h.01M9 15h.01M9 9h.01M15 9h.01M12 12h.01"/>
      </svg>
    </button>
  </div>`;
}

/** 按当前 index 摆位：中间正向、两侧随距离倾斜缩小 */
function layoutDeck() {
  const cards = deckInk.targets;
  deckInk.visible = [];
  cards.forEach((target, i) => {
    const { card } = target;
    const visible = inDeckRange(i);
    if (!visible && card.style.opacity === "0") return;
    if (visible) {
      if (!target.ctx) {
        const canvas = createInkCanvas();
        target.ctx = canvas.getContext("2d");
        target.look = inkLook(card.dataset.id);
        card.querySelector(".deck-card__face").appendChild(canvas);
        paintInk(target.ctx, target.look, deckInk.time);
      }
      deckInk.visible.push(target);
    }
    const d = i - deckState.index;
    const abs = Math.abs(d);
    const scale = Math.max(0.62, 1 - abs * 0.11);
    card.style.transform = `translateX(${d * DECK_STEP}px) rotate(${d * DECK_TILT}deg) scale(${scale})`;
    card.style.zIndex = String(100 - abs);
    card.style.opacity = visible ? "1" : "0";
    card.style.pointerEvents = visible ? "" : "none";
    card.classList.toggle("is-active", d === 0);
  });
  const count = $("deck-count");
  if (count) count.textContent = cards.length ? `${deckState.index + 1} / ${cards.length}` : "";
  $("deck-prev").disabled = deckState.index <= 0;
  $("deck-next").disabled = deckState.index >= cards.length - 1;
  syncInkLoop();
  syncMetricSampling();
}

function setDeckIndex(i) {
  if (!deckState.count) return;
  const next = Math.max(0, Math.min(deckState.count - 1, i));
  if (next === deckState.index) return;
  deckState.index = next;
  layoutDeck();
}

function renderDeck() {
  const s = S.snap;
  const rail = $("deck-rail");
  if (!s || !rail) return;
  const items = s.devices;
  const oldIndex = deckState.index;
  const rebuild = items.length !== deckInk.targets.length ||
    items.some((d, i) => d.id !== deckInk.targets[i].card.dataset.id);
  deckState.count = items.length;
  syncMetrics();

  if (items.length === 0) {
    if (rebuild || !rail.querySelector(".empty-hint")) rail.innerHTML = `<div class="empty-hint">还没有设备</div>`;
    rail.removeAttribute("aria-busy");
    deckState.index = 0;
    deckInk.targets = [];
    layoutDeck();
    return;
  }

  // 详情弹窗打开时保持在同一台，否则沿用上次的位置
  if (S.selectedId) {
    const i = items.findIndex((d) => d.id === S.selectedId);
    if (i >= 0) deckState.index = i;
  } else if (!deckState.inited) {
    // 首次进入时停在中间，让卡片向两侧铺开（和演示的构图一致）
    deckState.index = Math.floor((items.length - 1) / 2);
    deckState.inited = true;
  }
  deckState.index = Math.max(0, Math.min(items.length - 1, deckState.index));

  // 在线状态、名称和镜像变化时复用卡面、焦点和玻璃按钮，仅增删或重排设备时重建。
  if (rebuild) {
    rail.innerHTML = items.map(deckCardHTML).join("");
    deckInk.targets = Array.from(rail.children, card => ({ card }));
  }
  deckInk.targets.forEach((target, i) => {
    const { card } = target;
    const dev = items[i];
    const item = metrics.get(dev.id);
    if (!rebuild) {
      const [text, tone] = statusOf(dev);
      const state = card.querySelector(".deck-card__state");
      if (state.textContent !== text) state.textContent = text;
      if (state.className !== `deck-card__state ${tone}`) state.className = `deck-card__state ${tone}`;
      card.classList.toggle("is-live", tone === "live");
      const name = card.querySelector(".deck-card__name");
      if (name.textContent !== dev.name) {
        name.textContent = dev.name;
        card.querySelector(".deck-card__shuffle").setAttribute("aria-label", `为${dev.name}随机更换卡面`);
      }
      if (target.metrics !== item) card.querySelector(".deck-card__metrics").innerHTML = deckMetricsHTML(dev.id);
    }
    if (item && target.metrics !== item) {
      item.card = card;
      paintMetrics(item);
    }
    target.metrics = item;
  });
  if (rebuild || oldIndex !== deckState.index) layoutDeck();
  else syncMetricSampling();

  // 只在首屏占位卡被替换时播放，后续连接状态刷新不会打断入场。
  if (rail.hasAttribute("aria-busy")) {
    rail.removeAttribute("aria-busy");
    if (!reduceMotion.matches) {
      rail.animate(
        [{ opacity: 0.65, translate: "0 8px" }, { opacity: 1, translate: "0 0" }],
        { duration: 280, easing: "ease-out" }
      );
    }
  }
}

/** 打开某台设备的详情弹窗 */
function openDetail(id) {
  S.selectedId = id;
  renderDetail();
  const dlg = $("dlg-detail");
  if (!dlg.open) dlg.showModal();
  syncDeviceIps();
}

function closeDetail() {
  const dlg = $("dlg-detail");
  if (dlg.open) dlg.close();
  S.selectedId = null;
  $("detail").replaceChildren();
}

// 原有三个开关沿用档案字段，其余开关与自定义参数共用 extraArgs。
const MIRROR_SWITCHES = [
  { id: "f-noaudio", label: "禁用音频", arg: "--no-audio", field: "noAudio" },
  { id: "f-stayawake", label: "保持唤醒", arg: "--stay-awake", alias: "-w", field: "stayAwake", control: true },
  { id: "f-screnoff", label: "熄屏镜像", arg: "--turn-screen-off", alias: "-S", field: "turnScreenOff", control: true },
  { id: "f-keyboard", label: "UHID 键盘", arg: "--keyboard=uhid", alias: "-K", control: true },
  { id: "f-mouse", label: "UHID 鼠标", arg: "--mouse=uhid", alias: "-M", control: true },
  { id: "f-readonly", label: "只读镜像", arg: "--no-control", alias: "-n" },
  { id: "f-touches", label: "显示触点", arg: "--show-touches", alias: "-t", control: true },
  { id: "f-poweroff", label: "退出熄屏", arg: "--power-off-on-close", control: true },
  { id: "f-screensaver", label: "禁用电脑屏保", arg: "--disable-screensaver" },
  { id: "f-top", label: "窗口置顶", arg: "--always-on-top" },
  { id: "f-fullscreen", label: "全屏启动", arg: "--fullscreen", alias: "-f" },
  { id: "f-borderless", label: "无边框", arg: "--window-borderless" },
];

$("mirror-switches").innerHTML = MIRROR_SWITCHES.map(({ id, label, arg }) => `
  <label class="pxswitch" title="${arg}">
    <input type="checkbox" role="switch" id="${id}" />
    <span class="pxswitch__track"><span class="pxswitch__knob"></span></span>
    <span class="pxswitch__text">${label}</span>
  </label>`).join("");

function splitMirrorOptions(options) {
  const enabled = new Set();
  const other = [];
  // 与后端 build_args 的空白分隔规则一致，只匹配完整参数。
  const args = (options.extraArgs || "").match(/\S+/g) || [];
  const otg = args.includes("--otg");
  for (let i = 0; i < args.length; i++) {
    let token = args[i];
    if ((token === "--keyboard" || token === "--mouse") && args[i + 1] === "uhid") {
      token += "=" + args[++i];
    }
    // OTG 下 -K 和 -M 表示 AOA，保留其原义。
    const isOtgInput = otg && (token === "-K" || token === "-M");
    const item = MIRROR_SWITCHES.find((s) => s.arg === token || (!isOtgInput && s.alias === token));
    if (item) enabled.add(item.arg);
    else other.push(token);
  }
  for (const { field, arg } of MIRROR_SWITCHES) {
    if (field && options[field]) enabled.add(arg);
  }
  return { enabled, other: other.join(" ") };
}

function renderDetail() {
  const el = $("detail");
  const s = S.snap;
  if (!s) {
    el.innerHTML = `<div class="empty-hint">加载中…</div>`;
    return;
  }
  const dev = s.devices.find((d) => d.id === S.selectedId);
  if (!dev) {
    el.innerHTML = `<div class="empty-hint">选择设备卡片开始操作。<br/>没有设备？点「添加设备」导入或发现设备。</div>`;
    return;
  }

  const [text, tone] = statusOf(dev);
  const c = connOf(dev.serial);
  const running = s.scrcpyRunning.includes(dev.id);
  const pending = s.pending.includes(dev.id);
  const online = c?.state === "device";
  const isTcp = dev.serial.includes(":");
  const ips = S.ips[dev.serial] || [];
  const o = dev.options;
  const { enabled, other } = splitMirrorOptions(o);
  const switches = MIRROR_SWITCHES.filter((s) => enabled.has(s.arg)).map((s) => s.label);
  const port = wirelessPort(dev);

  const ipCard = ips.length
    ? `<div class="card">
         <h3>设备网络地址</h3>
         <div class="ips">${ips
           .map(
             (i) => `<button type="button" class="ip-chip" data-act="useip" data-ip="${esc(i.ip)}">
               <span class="tag">${esc(i.label)}</span>${esc(i.ip)}</button>`
           )
           .join("")}</div>
         <div class="field-note">点一下即可把该地址设为连接地址（端口 ${port}）。</div>
       </div>`
    : "";

  const infoRows = c
    ? `<div class="row"><label>adb 状态</label><span class="val">${esc(c.state)}</span></div>
       ${c.model ? `<div class="row"><label>型号</label><span class="val">${esc(c.model)}</span></div>` : ""}
       ${c.product ? `<div class="row"><label>产品</label><span class="val">${esc(c.product)}</span></div>` : ""}
       ${c.transportId ? `<div class="row"><label>transport</label><span class="val">${esc(c.transportId)}</span></div>` : ""}`
    : `<div class="row"><label>adb 状态</label><span class="val">未出现在 adb 设备列表</span></div>`;

  el.innerHTML = `
    <div class="detail-head">
      <div>
        <div class="detail-title">${esc(dev.name)}</div>
        <div class="detail-serial">${esc(dev.serial)}</div>
      </div>
      <div class="state-badge ${tone}">${esc(text)}</div>
      <button class="btn ghost icon" data-act="close-detail" title="关闭" aria-label="关闭详情">
        <span>
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18" /></svg>
        </span>
      </button>
    </div>

    <div class="card ${running ? "is-live" : ""}">
      <h3>操作</h3>
      <div class="actions">
        ${pending ? "" : `<button class="btn primary" data-act="connect"><span>${running ? "重新连接" : "一键连接"}</span></button>`}
        ${!isTcp && !pending && !dev.serial.includes("_adb-tls-connect._tcp") ? `<button class="btn" data-act="tcpip" ${online ? "" : "disabled"}><span>开启无线连接</span></button>` : ""}
        ${running || pending ? `<button class="btn danger" data-act="stop"><span>${pending ? "取消连接" : "停止镜像"}</span></button>` : ""}
        ${(isTcp || dev.serial.includes("_adb-tls-connect._tcp")) && (c || pending || running) ? `<button class="btn ghost" data-act="disconnect"><span>断开无线</span></button>` : ""}
      </div>
    </div>

    ${deviceToolsHTML(dev, online)}
    ${ipCard}

    <div class="card">
      <h3>连接信息</h3>
      <div class="device-metrics" id="device-metrics" ${online ? "" : "hidden"}>${infoHTML(dev.id)}</div>
      ${infoRows}
      ${dev.note ? `<div class="row"><label>备注</label><span class="val">${esc(dev.note)}</span></div>` : ""}
    </div>

    <div class="card">
      <h3>镜像参数</h3>
      <div class="row"><label>分辨率</label><span class="val">${o.maxSize > 0 ? o.maxSize + " px" : "原始"}</span></div>
      <div class="row"><label>帧率</label><span class="val">${o.maxFps > 0 ? o.maxFps + " fps" : "不限"}</span></div>
      <div class="row"><label>码率</label><span class="val">${esc(o.bitRate || "默认")}</span></div>
      <div class="row"><label>编码</label><span class="val">${esc(o.codec)}</span></div>
      <div class="row"><label>已开启</label><span class="val mirror-args">${switches.join(" · ") || "无"}</span></div>
      ${other ? `<div class="row"><label>其他参数</label><span class="val mirror-args">${esc(other)}</span></div>` : ""}
      <div class="actions" style="margin-top:13px">
        <button class="btn ghost" data-act="edit"><span>编辑档案</span></button>
        <button class="btn ghost danger" data-act="delete"><span>删除设备</span></button>
      </div>
    </div>`;
}

function render() {
  syncDeviceIps();
  renderBanner();
  if ($("view-main").hidden) renderStatus();
  else renderDeck();
  if ($("dlg-detail").open) renderDetail();
  if (library && !library.files && !library.busy) renderLibrary();
  if (typeof aiAssistant !== "undefined") aiAssistant.sync();
}

/* ============================ 数据刷新 ============================ */
function reload() {
  return applySnap(invoke("get_snapshot"));
}

async function applySnap(promiseLike) {
  const before = S.connections;
  const snap = await promiseLike;
  if (!snap?.devices) return;
  // 请求期间若已收到设备推送，快照中的旧列表不能覆盖它。
  if (S.connections === before) S.connections = new Map(snap.connected.map(d => [d.serial, d]));
  else snap.connected = [...S.connections.values()];
  S.snap = snap;
  if (S.selectedId && !snap.devices.some((d) => d.id === S.selectedId)) closeDetail();
  render();
}

/* ============================ 操作 ============================ */
async function actConnect(dev, { repair = false, debugPort = null } = {}) {
  if (!veilCancel.hidden) return;
  log(`${repair ? "修复无线连接" : "启动镜像"}：${dev.name}（${dev.serial}）`, "cmd");
  if (repair) log(`正在检查固定端口 ${wirelessPort(dev)}`, "info");
  const requestId = crypto.randomUUID();
  const message = repair ? "正在检查并修复无线连接…" : "正在连接设备…";
  veilCancel.hidden = false;
  veilCancel.disabled = false;
  veilCancel.onclick = async function cancelLaunch() {
    veilCancel.disabled = true;
    $("veil-text").textContent = "正在取消连接…";
    try {
      const accepted = await invoke("cancel_launch", { id: dev.id, requestId });
      if (accepted || veilCancel.onclick !== cancelLaunch) return;
    } catch (error) {
      if (veilCancel.onclick !== cancelLaunch) return;
      log(`取消连接失败：${error}`, "err");
    }
    veilCancel.disabled = false;
    $("veil-text").textContent = message;
  };
  await withBusy(async () => {
    try {
      const snap = repair
        ? await invoke("repair_wireless", { requestId, id: dev.id, debugPort })
        : await invoke("launch_scrcpy", { requestId, id: dev.id });
      if (snap === null) {
        log(`已取消连接：${dev.name}`, "info");
        reload().catch(() => {});
        return;
      }
      await applySnap(Promise.resolve(snap));
      const connected = snap.devices.find((d) => d.id === dev.id);
      if (repair) {
        if (connected) report(`无线连接正常 · ${connected.serial}`);
        return;
      }
      if (!connected || !snap.scrcpyRunning.includes(dev.id)) return;
      if (S.selectedId === dev.id) closeDetail();
      detectDeviceIps(connected, true);
      log("镜像窗口已启动", "ok");
    } catch (error) {
      await reload().catch(() => {});
      throw error;
    } finally {
      veilCancel.hidden = true;
      veilCancel.onclick = null;
    }
  }, message, { delay: 0 });
}

async function actTcpip(dev) {
  const port = wirelessPort(dev);
  log(`开启无线连接：adb -s ${dev.serial} tcpip ${port}`, "cmd");
  await withBusy(async () => {
    const res = await invoke("refresh_wireless", { id: dev.id });
    log(res.message.trim() || "无线端口已开启", "ok");
    if (res.address) {
      await reload();
      report(`已自动选择 ${res.address}`);
      return;
    }
    if (res.ips?.length) {
      S.ips[dev.serial] = res.ips;
      if ($("dlg-detail").open && S.selectedId === dev.id) renderDetail();
      log("可用地址：" + res.ips.map((i) => `${i.ip}(${i.label})`).join("、"), "info");
    }
    report(dev.autoRoute ? "暂未确认自动连接地址，请点选设备网络地址" : "无线端口已开启，请点选设备网络地址", "info");
  }, "正在开启无线连接…");
}

const pendingIpDetections = new Set();
const ipQueue = new Map();

// 多台设备同时上线时限制后台探测并发，避免集中创建 ADB 进程。
function detectDeviceIps(dev, force = false) {
  if ((!force && S.ips[dev.serial]) || pendingIpDetections.has(dev.serial)) return;
  ipQueue.set(dev.serial, dev.id);
  drainIpQueue();
}

function drainIpQueue() {
  while (pendingIpDetections.size < 3 && ipQueue.size) {
    const [serial, id] = ipQueue.entries().next().value;
    ipQueue.delete(serial);
    const transport = connOf(serial)?.transportId;
    pendingIpDetections.add(serial);
    invoke("detect_ips", { serial })
      .then(ips => {
        const current = connOf(serial);
        if (current?.state !== "device" || current.transportId !== transport ||
            !S.snap?.devices.some(d => d.id === id && d.serial === serial)) return;
        S.ips[serial] = ips;
        if ($("dlg-detail").open && S.selectedId === id) renderDetail();
      })
      .catch(() => {})
      .finally(() => {
        pendingIpDetections.delete(serial);
        drainIpQueue();
      });
  }
}

function syncDeviceIps() {
  const devices = S.snap?.devices || [];
  const online = new Set();
  for (const dev of devices) {
    if (connOf(dev.serial)?.state !== "device") continue;
    online.add(dev.serial);
    if (!S.ips[dev.serial]) detectDeviceIps(dev);
  }
  for (const serial of ipQueue.keys()) if (!online.has(serial)) ipQueue.delete(serial);
  for (const serial of Object.keys(S.ips)) if (!online.has(serial)) delete S.ips[serial];
}

async function actStop(dev) {
  await withBusy(async () => {
    await applySnap(invoke("stop_scrcpy", { id: dev.id }));
    log(`${dev.name} · 已停止连接与镜像`, "warn");
  }, "正在停止镜像…");
}

async function actUseIp(dev, ip) {
  const port = wirelessPort(dev);
  const serial = `${ip}:${port}`;
  if (serial === dev.serial) {
    log("已经是该地址", "info");
    return;
  }
  await withBusy(async () => {
    await applySnap(invoke("upsert_device", { device: { ...dev, serial, wirelessPort: port } }));
    log(`已把连接地址改为 ${serial}`, "ok");
  }, "正在更新地址…");
}

async function actDelete(dev) {
  const ok = await confirmAction({
    title: "删除设备？",
    message: `确定删除「${dev.name}」？会停止镜像、断开无线连接，并清除本机为此档案保存的锁屏密码。手机上的调试授权会保留。`,
    confirmText: "删除",
  });
  if (!ok) return;
  await withBusy(async () => {
    const result = await invoke("remove_device", { id: dev.id });
    if (deckInk.looks.delete(dev.id)) saveInkLooks();
    await applySnap(result.snapshot);
    log(`已删除 ${dev.name}`, "warn");
    if (result.warning) report(result.warning, "warn");
  }, "正在删除…");
}

/* ============================ 设备档案弹窗 ============================ */
let discoveredDevices = [];
let discoveredServices = [];
let deviceDiscoveryBusy = false;
let pendingPair = null;

function clearPairRetry() {
  pendingPair = null;
  $("pair-retry").hidden = true;
  $("retry-debug-port").value = "";
}

function discoveryStatus(message, tone = "info") {
  const status = $("device-discovery-status");
  status.textContent = message;
  status.dataset.tone = tone;
  status.hidden = !message;
}

function setDeviceDiscoveryBusy(busy) {
  deviceDiscoveryBusy = busy;
  $("f-serial").readOnly = busy;
  $("f-port").readOnly = busy;
  for (const id of ["btn-discover", "btn-pair", "btn-device-save", "btn-pair-retry", "retry-debug-port"]) {
    $(id).disabled = busy;
  }
  $("device-discovery-results").querySelectorAll("button").forEach((button) => { button.disabled = busy; });
}

async function runDeviceDiscovery(message, action) {
  if (deviceDiscoveryBusy) return;
  setDeviceDiscoveryBusy(true);
  discoveryStatus(message);
  try {
    await action();
  } catch (error) {
    const message = typeof error === "string" ? error : (error?.message ?? String(error));
    discoveryStatus(message, "err");
    log(message, "err");
  } finally {
    setDeviceDiscoveryBusy(false);
  }
}

function syncMirrorControls() {
  const readOnly = $("f-readonly").checked;
  const custom = new Set($("f-extra").value.split(/\s+/).map((token) => token.split("=", 1)[0]));
  for (const { id, control, arg } of MIRROR_SWITCHES) {
    if (!control) continue;
    const input = $(id);
    const mode = arg.split("=", 1)[0];
    const reason = readOnly ? "只读镜像下不可用"
      : custom.has(mode) ? `其他参数中已指定 ${mode}` : "";
    input.disabled = !!reason;
    input.closest("label").title = reason || arg;
  }
}

function loadMirrorSwitches(options) {
  const { enabled, other } = splitMirrorOptions(options);
  for (const { id, arg } of MIRROR_SWITCHES) $(id).checked = enabled.has(arg);
  $("f-extra").value = other;
  $("extra-options").open = !!other;
  syncMirrorControls();
}

// 手动填入已支持的参数时也归入开关，防止保存后出现重复或无法关闭的选项。
function mergeExtraSwitches() {
  const { enabled, other } = splitMirrorOptions({ extraArgs: $("f-extra").value });
  for (const { id, arg } of MIRROR_SWITCHES) {
    if (enabled.has(arg)) $(id).checked = true;
  }
  $("f-extra").value = other;
  syncMirrorControls();
}

function readMirrorSwitches() {
  mergeExtraSwitches();
  const options = {};
  const args = [];
  for (const { id, arg, field } of MIRROR_SWITCHES) {
    const input = $(id);
    const on = input.checked && !input.disabled;
    if (field) options[field] = on;
    else if (on) args.push(arg);
  }
  if ($("f-extra").value) args.push($("f-extra").value);
  return { ...options, extraArgs: args.join(" ") };
}

$("f-readonly").addEventListener("change", syncMirrorControls);
$("f-extra").addEventListener("change", mergeExtraSwitches);

function openDeviceDialog(dev) {
  if (deviceDiscoveryBusy) return;
  clearPairRetry();
  $("device-discovery").hidden = !!dev;
  discoveryStatus("");
  discoveredDevices = [];
  discoveredServices = [];
  $("device-discovery-results").replaceChildren();
  $("device-discovery-results").hidden = true;
  $("dlg-device-title").textContent = dev ? "编辑设备" : "添加设备";
  $("f-id").value = dev?.id || `dev-${Date.now()}`;
  $("f-name").value = dev?.name || "";
  $("f-serial").value = dev?.serial || "";
  $("f-note").value = dev?.note || "";
  $("f-reconnect").checked = dev?.autoReconnect ?? true;
  $("f-route").checked = dev?.autoRoute ?? false;
  $("f-port").value = wirelessPort(dev);
  const o = dev?.options || {
    maxSize: 1280,
    maxFps: 60,
    bitRate: "4M",
    codec: "h264",
    noAudio: true,
    stayAwake: true,
    turnScreenOff: false,
    extraArgs: "",
  };
  $("f-maxsize").value = o.maxSize;
  $("f-maxfps").value = o.maxFps;
  $("f-bitrate").value = o.bitRate;
  $("f-codec").value = o.codec || "h264";
  syncPreset();
  loadMirrorSwitches(o);
  $("dlg-device").showModal();
}

$("form-device").addEventListener("submit", async (e) => {
  e.preventDefault();
  if (deviceDiscoveryBusy) return;
  const device = {
    id: $("f-id").value,
    name: $("f-name").value.trim() || "未命名设备",
    serial: $("f-serial").value.trim(),
    note: $("f-note").value.trim(),
    wirelessPort: Number($("f-port").value),
    autoReconnect: $("f-reconnect").checked,
    autoRoute: $("f-route").checked,
    options: {
      maxSize: Number($("f-maxsize").value) || 0,
      maxFps: Number($("f-maxfps").value) || 0,
      bitRate: $("f-bitrate").value.trim(),
      codec: $("f-codec").value,
      ...readMirrorSwitches(),
    },
  };
  if (!device.serial) {
    log("连接地址不能为空", "err");
    return;
  }
  $("dlg-device").close();
  await withBusy(async () => {
    const snap = await invoke("upsert_device", { device });
    delete S.ips[device.serial];
    S.selectedId = device.id;
    await applySnap(snap);
    log(`已保存设备 ${device.name}`, "ok");
  }, "正在保存档案…");
});

$("btn-device-cancel").onclick = () => $("dlg-device").close();
$("btn-device-close").onclick = () => $("dlg-device").close();
$("f-serial").addEventListener("input", () => {
  if (pendingPair) {
    clearPairRetry();
    discoveryStatus("");
  }
});

async function importDevices(devices) {
  let snap;
  for (const d of devices) {
    snap = await invoke("upsert_device", {
      device: {
        id: crypto.randomUUID(),
        name: d.model || d.serial,
        serial: d.serial,
        note: d.product ? `product: ${d.product}` : "",
        options: {
          maxSize: 1280, maxFps: 60, bitRate: "4M", codec: "h264",
          noAudio: true, stayAwake: true, turnScreenOff: false, extraArgs: "",
        },
      },
    });
    log(`已导入设备：${d.model || d.serial}`, "ok");
  }
  await applySnap(snap);
  $("dlg-device").close();
}

function discoveryRow(title, detail, action, label) {
  return `<div class="discovery-item"><div class="discovery-item__info">
    <strong>${esc(title)}</strong><small>${esc(detail)}</small></div>
    <button type="button" class="btn ghost tiny" ${action}><span>${label}</span></button></div>`;
}

$("btn-discover").onclick = () => runDeviceDiscovery("正在查找 ADB 设备和局域网服务…", async () => {
  const results = $("device-discovery-results");
  results.hidden = true;
  const [adb, mdns] = await Promise.allSettled([invoke("refresh_connections"), invoke("discover_mdns")]);
  if (!$("dlg-device").open) return;
  const devices = adb.value || [];
  const known = new Set((S.snap?.devices || []).map((d) => d.serial));
  discoveredDevices = devices.filter((d) => !known.has(d.serial));
  // 同一调试地址优先显示为 ADB 设备，配对端口仍单独保留。
  const serials = new Set([...known, ...devices.map((d) => d.serial)]);
  const seen = new Set();
  discoveredServices = (mdns.value || []).filter((svc) => {
    const key = `${svc.service}@${svc.address}`;
    if (!svc.service.includes("_adb-tls-pairing") && !svc.service.includes("_adb-tls-connect")) return false;
    if (svc.service.includes("_adb-tls-connect") && serials.has(svc.address)) return false;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  }).sort((a, b) => Number(b.service.includes("_adb-tls-pairing")) - Number(a.service.includes("_adb-tls-pairing")));

  const rows = [];
  if (discoveredDevices.length) {
    const all = discoveredDevices.length > 1
      ? '<button type="button" class="btn ghost tiny" data-import="all"><span>全部导入</span></button>' : "";
    rows.push(`<div class="discovery-group">ADB 已识别 · ${discoveredDevices.length}${all}</div>`);
    discoveredDevices.forEach((d, i) => {
      const state = STATE_TEXT[d.state]?.[0] || d.state;
      rows.push(discoveryRow(d.model || d.serial, d.model ? `${state} · ${d.serial}` : state, `data-import="${i}"`, "导入"));
    });
  }
  if (discoveredServices.length) {
    rows.push(`<div class="discovery-group">局域网服务 · ${discoveredServices.length}</div>`);
    discoveredServices.forEach((svc, i) => {
      const pairing = svc.service.includes("_adb-tls-pairing");
      rows.push(discoveryRow(pairing ? "可配对设备" : "无线调试服务", svc.address,
        `data-discovery-index="${i}"`, pairing ? "配对" : "填入地址"));
    });
  }
  results.innerHTML = rows.join("");
  results.hidden = !rows.length;
  results.scrollTop = 0;
  const errors = [];
  if (adb.status === "rejected") errors.push(`ADB 设备读取失败：${adb.reason}`);
  if (mdns.status === "rejected") errors.push(`局域网发现失败：${mdns.reason}`);
  if (errors.length) discoveryStatus(errors.join("。"), "err");
  else discoveryStatus(rows.length ? "" : "未发现可导入的新设备或局域网服务。");
});

$("device-discovery-results").onclick = (event) => {
  if (deviceDiscoveryBusy) return;
  const button = event.target.closest("[data-import], [data-discovery-index]");
  if (!button) return;
  clearPairRetry();
  if (button.hasAttribute("data-import")) {
    const index = button.dataset.import;
    const devices = index === "all" ? discoveredDevices : [discoveredDevices[Number(index)]];
    return runDeviceDiscovery("正在导入设备…", () => importDevices(devices));
  }
  const svc = discoveredServices[Number(button.dataset.discoveryIndex)];
  if (!svc) return;
  if (svc.service.includes("_adb-tls-pairing")) openPairDialog(null, svc.address);
  else {
    $("f-serial").value = svc.address;
    if (!$("f-name").value.trim()) $("f-name").value = "无线设备";
    discoveryStatus("已填入无线调试地址，请确认名称后保存；首次使用需先配对。");
  }
};
$("btn-pair").onclick = () => openPairDialog(null);

/* ============================ 主页背景 ============================ */
// LeiBox「蓝色棱纹流动背景」的着色器，挂在 #fluted-bg 上。
// 只在主页显示时运行：切到设置页就销毁，避免看不见的 rAF 一直空转。
const fluted = { instance: null, mounting: false };

async function mountFluted() {
  if (fluted.instance || fluted.mounting) return;
  const host = $("fluted-bg");
  if (!host) return;
  fluted.mounting = true;
  try {
    const mod = await import("./fluted-bg.js");
    // 等待期间可能已经打开设置页。
    if ($("view-main").hidden) return;
    fluted.instance = mod.mountFlutedGlass(host);
  } catch (e) {
    log("背景动画加载失败，已降级为纯色：" + (e?.message ?? e), "warn");
  } finally {
    fluted.mounting = false;
  }
}

function unmountFluted() {
  if (!fluted.instance) return;
  fluted.instance.destroy();
  fluted.instance = null;
}

/* ============================ 设置页 ============================ */
const currentView = () => ($("view-ai") && !$("view-ai").hidden ? "ai" : $("view-settings").hidden ? "main" : "settings");

/** 在设备、AI 助手和设置视图之间切换（均为独立页面，不是弹窗） */
function showView(name) {
  const isSettings = name === "settings";
  const isAi = name === "ai";
  $("view-main").hidden = isSettings || isAi;
  $("view-settings").hidden = !isSettings;
  $("view-ai").hidden = !isAi;
  $("btn-settings").classList.toggle("is-active", isSettings);
  $("btn-ai-view").classList.toggle("is-active", isAi);
  if (isSettings) {
    unmountFluted();
    renderStatus();
    const logEl = $("log");
    logEl.scrollTop = logEl.scrollHeight;
  } else if (isAi) {
    unmountFluted();
    aiAssistant.onShow();
  } else {
    mountFluted();
    renderDeck();
  }
  syncInkLoop();
  syncMetricSampling();
}

function openSettingsPage() {
  const s = S.snap.settings;
  $("s-adb").value = s.adbPath || "";
  $("s-scrcpy").value = s.scrcpyPath || "";
  $("s-port").value = s.serverPort || 5037;
  showView("settings");
}

$("btn-settings").onclick = () => {
  if (currentView() === "settings") showView("main");
  else openSettingsPage();
};
$("btn-settings-back").onclick = () => showView("main");

$("btn-settings-save").onclick = async () => {
  const settings = {
    ...S.snap.settings,
    adbPath: $("s-adb").value.trim(),
    scrcpyPath: $("s-scrcpy").value.trim(),
    serverPort: Number($("s-port").value) || 5037,
  };
  await withBusy(async () => {
    const toolsChanged = settings.adbPath !== S.snap.settings.adbPath || settings.serverPort !== S.snap.settings.serverPort;
    await applySnap(invoke("save_settings", { settings }));
    report("工具设置已保存");
    if (toolsChanged) syncConnections();
  }, "正在应用设置…");
};

$("btn-autodetect").onclick = async () => {
  const s = await invoke("autodetect_tools");
  $("s-adb").value = s.adbPath || "";
  $("s-scrcpy").value = s.scrcpyPath || "";
  log(s.adbPath ? `探测到：${s.adbPath}` : "没探测到 scrcpy 安装目录", s.adbPath ? "ok" : "warn");
};

/* ============================ 配对弹窗 ============================ */
const pairDialog = $("dlg-pair");
// 旧版 WebView 会忽略 select 内的分组容器。
const pairOptions = $("p-services-options") || $("p-services");
let pairingFromAdd = false;
let pairingPort;
let pairSearch = 0;

function syncPairMode() {
  const qr = $("pair-mode-qr").checked;
  $("pair-code-panel").hidden = qr;
  $("pair-code-panel").disabled = qr;
  $("pair-qr-panel").hidden = !qr;
  $("btn-mdns").hidden = qr;
  $("btn-pair-submit").hidden = qr;
  $("btn-pair-submit").disabled = qr;
  $("btn-pair-qr-refresh").hidden = !qr;
  if (qr) {
    cancelServiceSearch();
    startQrScan();
  } else {
    stopQrScan();
  }
}

$("pair-modes").onchange = syncPairMode;

function openPairDialog(dev, address = "") {
  pairingFromAdd = !dev && $("dlg-device").open;
  if (pairingFromAdd && !$("f-port").reportValidity()) return;
  pairingPort = pairingFromAdd ? $("f-port").valueAsNumber : wirelessPort(dev);
  $("pair-target-port").textContent = pairingPort;
  const ips = dev ? S.ips[dev.serial] || [] : [];
  const guess = ips.find((i) => i.kind === "wifi") || ips[0];
  $("p-addr").value = address || (guess ? `${guess.ip}:` : dev?.serial.includes(":") ? dev.serial.split(":")[0] + ":" : "");
  $("p-code").value = "";
  $("p-debug-port").value = "";
  $("pair-status").hidden = true;
  $("p-services-label").hidden = true;
  pairOptions.replaceChildren();
  $("pair-mode-code").checked = true;
  syncPairMode();
  pairDialog.showModal();
  $(address ? "p-code" : "p-addr").focus();
}

$("form-pair").addEventListener("submit", async (e) => {
  e.preventDefault();
  if ($("pair-mode-qr").checked) return;
  const address = $("p-addr").value.trim();
  const code = $("p-code").value.trim();
  const debugPort = $("p-debug-port").valueAsNumber;
  if (debugPort === Number(address.split(":").pop())) {
    $("pair-status").hidden = false;
    $("pair-status").textContent = "两个端口不能相同，请核对「无线调试」主页的调试端口。";
    $("p-debug-port").focus();
    return;
  }
  $("p-code").value = "";
  pairDialog.close();
  await submitPair(address, code, pairingFromAdd, Number.isNaN(debugPort) ? null : debugPort);
});

async function submitPair(address, code, fromAdd, debugPort = null) {
  const pair = async () => {
    clearPairRetry();
    log(`配对：adb pair ${address}`, "cmd");
    const { message, host, guid } = await invoke("pair_device", { address, code, debugPort });
    log(message.trim(), "ok");
    if (fromAdd && !$("dlg-device").open) return;
    await configurePairedDevice({ host, guid, pairPort: Number(address.split(":").pop()) }, debugPort, fromAdd);
  };
  if (fromAdd) await runDeviceDiscovery("正在配对设备…", pair);
  else await withBusy(pair, "正在配对…");
}

async function configurePairedDevice(pair, debugPort, fromAdd) {
  const { host, guid } = pair;
  const port = fromAdd ? $("f-port").valueAsNumber : pairingPort;
  const progress = `已配对 ${host}，正在检查 ADB 端口 ${port} 并验证连接…`;
  if (fromAdd) discoveryStatus(progress);
  log(progress, "info");
  let address;
  try {
    address = await invoke("configure_paired_wireless", { host, guid, debugPort, port });
  } catch (error) {
    if (fromAdd && $("dlg-device").open) {
      pendingPair = pair;
      $("retry-debug-port").value = debugPort ?? "";
      $("pair-retry").hidden = false;
    }
    throw new Error(`已配对 ${host}。${error?.message ?? error} 可补填手机「无线调试」主页的当前端口后重试。`);
  }
  log(`已连接 ${address}`, "ok");
  if (fromAdd && $("dlg-device").open) {
    clearPairRetry();
    $("f-serial").value = address;
    if (!$("f-name").value.trim()) $("f-name").value = "无线设备";
    discoveryStatus(`已连接 ${address}，请确认设备名称后保存。`);
  }
  await syncConnections();
}

$("form-pair-retry").addEventListener("submit", (e) => {
  e.preventDefault();
  if (!pendingPair || deviceDiscoveryBusy || !$("dlg-device").open) return;
  if (!$("f-port").reportValidity()) return;
  const input = $("retry-debug-port");
  const port = input.valueAsNumber;
  if (port === pendingPair.pairPort) {
    discoveryStatus("请填写「无线调试」主页的调试端口，不能使用配对端口。", "err");
    input.focus();
    return;
  }
  runDeviceDiscovery("正在重试…", () =>
    configurePairedDevice(pendingPair, Number.isNaN(port) ? null : port, true));
});

let qrScan = null;

function randomHex(length) {
  return Array.from(crypto.getRandomValues(new Uint8Array(length)), (b) => b.toString(16).padStart(2, "0")).join("");
}

function stopQrScan() {
  clearTimeout(qrScan?.timeout);
  clearTimeout(qrScan?.hint);
  qrScan = null;
  $("pair-qr-image").hidden = true;
  $("pair-qr-image").removeAttribute("src");
}

async function startQrScan() {
  stopQrScan();
  const scan = {};
  qrScan = scan;
  const active = () => qrScan === scan && pairDialog.open && $("pair-mode-qr").checked && $("dlg-device").open;
  const status = $("pair-qr-status");
  status.dataset.tone = "info";
  status.textContent = "正在生成二维码…";
  const expire = () => {
    if (!active()) return;
    stopQrScan();
    status.textContent = "二维码已过期。2 分钟内未发现本次扫码的配对服务。仅通过 Tailscale 互通时，请改用配对码。";
  };
  try {
    const name = "studio-" + randomHex(5);
    const code = randomHex(16);
    const svg = await invoke("pairing_qr", { name, code });
    if (!active()) return;
    const image = $("pair-qr-image");
    image.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(svg);
    image.hidden = false;
    status.textContent = "等待手机扫码，二维码 2 分钟内有效。";
    scan.hint = setTimeout(() => {
      if (active()) status.textContent = "仍在等待配对服务。若已扫码且仅通过 Tailscale 互通，请改用配对码。";
    }, 12000);
    const expiresAt = Date.now() + 120000;
    scan.timeout = setTimeout(expire, 120000);
    while (active()) {
      const services = await invoke("discover_mdns");
      // 刷新或关窗前发出的查询可能较晚返回，不能再触发旧二维码的配对。
      if (!active()) return;
      if (Date.now() >= expiresAt) return expire();
      const target = services.find((svc) => svc.name === name && svc.service === "_adb-tls-pairing._tcp");
      if (target) {
        stopQrScan();
        pairDialog.close();
        return submitPair(target.address, code, true);
      }
      await new Promise((resolve) => setTimeout(resolve, 1000));
    }
  } catch (error) {
    if (!active()) return;
    stopQrScan();
    status.dataset.tone = "err";
    status.textContent = error?.message ?? String(error);
  }
}

$("btn-pair-qr-refresh").onclick = startQrScan;
pairDialog.onclose = () => {
  stopQrScan();
  cancelServiceSearch();
  $("p-code").value = "";
};

function cancelServiceSearch() {
  pairSearch++;
  if ($("btn-mdns").disabled) $("pair-status").hidden = true;
  $("btn-mdns").disabled = false;
}

$("btn-pair-cancel").onclick = () => pairDialog.close();
$("btn-mdns").onclick = async () => {
  const search = ++pairSearch;
  const button = $("btn-mdns");
  button.disabled = true;
  $("pair-status").hidden = false;
  $("pair-status").textContent = "正在发现可配对设备…";
  $("p-services-label").hidden = true;
  try {
    const list = (await invoke("discover_mdns")).filter((svc) => svc.service.includes("_adb-tls-pairing"));
    if (search !== pairSearch || !pairDialog.open) return;
    pairOptions.innerHTML = list.map((svc) => `<option value="${esc(svc.address)}">${esc(svc.address)}</option>`).join("");
    $("p-services-label").hidden = !list.length;
    if (list.length) {
      $("p-addr").value = list[0].address;
      $("p-debug-port").value = "";
    }
    $("pair-status").textContent = list.length ? `发现 ${list.length} 台可配对设备，请确认地址并填写手机上的配对码。`
      : "未发现可配对设备。请在手机上打开「使用配对码配对设备」，或手动填写地址。";
  } catch (error) {
    if (search !== pairSearch || !pairDialog.open) return;
    $("pair-status").textContent = typeof error === "string" ? error : (error?.message ?? String(error));
  } finally {
    if (search === pairSearch) button.disabled = false;
  }
};
$("p-services").onchange = () => {
  $("p-addr").value = $("p-services").value;
  $("p-debug-port").value = "";
};

/* ============================ 二次确认 ============================ */
let confirmResolve = null;

/** 弹出确认框，返回 Promise<boolean>。取消 / Esc / 点遮罩关闭都返回 false */
function confirmAction({ title, message, confirmText = "确认" }) {
  $("confirm-title").textContent = title;
  $("confirm-message").textContent = message;
  $("confirm-ok-text").textContent = confirmText;
  return new Promise((resolve) => {
    confirmResolve = resolve;
    $("dlg-confirm").showModal();
  });
}

function settleConfirm(result) {
  if ($("dlg-confirm").open) $("dlg-confirm").close();
  const fn = confirmResolve;
  confirmResolve = null;
  fn?.(result);
}

$("form-confirm").addEventListener("submit", (e) => {
  e.preventDefault();
  settleConfirm(true);
});
$("btn-confirm-cancel").onclick = () => settleConfirm(false);
// Esc 关闭时 dialog 会触发 cancel，按取消处理
$("dlg-confirm").addEventListener("cancel", (e) => {
  e.preventDefault();
  settleConfirm(false);
});

/* ============================ 事件绑定 ============================ */
$("btn-add").onclick = () => openDeviceDialog(null);

$("btn-adb").onclick = async () => {
  const ok = await confirmAction({
    title: "重启 ADB？",
    message:
      "会结束当前 adb server 并重新启动。正在进行的设备连接和镜像会短暂中断，通常几秒内自动恢复。",
    confirmText: "重启",
  });
  if (!ok) return;
  await withBusy(async () => {
    log("重启 adb server…", "cmd");
    const msg = await invoke("restart_adb");
    if (msg) log(msg, "info");
    await reload();
    log("adb 已重启", "ok");
  }, "正在重启 adb…");
};

$("btn-clear-log").onclick = () => ($("log").innerHTML = "");

/* ============================ 卡组交互 ============================ */
// 点中间那张开详情，点两侧的先把它转到中间
$("deck-rail").addEventListener("click", (e) => {
  if (deckDragged) return; // 刚拖过，别当成点击
  const card = e.target.closest(".deck-card");
  if (!card) return;
  const idx = [...$("deck-rail").querySelectorAll(".deck-card")].indexOf(card);
  if (idx < 0) return;
  if (idx !== deckState.index) return setDeckIndex(idx);
  if (e.target.closest(".deck-card__shuffle")) {
    const target = deckInk.targets[idx];
    target.look = inkLook(card.dataset.id, true);
    paintInk(target.ctx, target.look, deckInk.time);
    return;
  }
  openDetail(card.dataset.id);
});

$("deck-prev").onclick = () => setDeckIndex(deckState.index - 1);
$("deck-next").onclick = () => setDeckIndex(deckState.index + 1);

// 横向拖动 / 横向滚轮 / 方向键切换
(function bindDeckGestures() {
  const deck = $("device-deck");
  const rail = $("deck-rail");
  let dragging = false;
  let startX = 0;
  let baseIndex = 0;
  const CLICK_SLOP = 8; // 超过这么多才算拖拽，避免误伤点击
  const MAX_OVERDRAG = DECK_STEP * 0.6; // 视觉上最多拖出这么多，防止边缘拖飞

  /** 拖动时轨道跟手的位移上限 */
  const clampOver = (v) => Math.max(-MAX_OVERDRAG, Math.min(MAX_OVERDRAG, v));

  deck.addEventListener("pointerdown", (e) => {
    if (!deckState.count) return;
    if (e.target.closest(".deck__nav, .deck-card__shuffle")) return;
    if (e.button !== undefined && e.button !== 0) return;
    dragging = true;
    deckDragged = false;
    startX = e.clientX;
    baseIndex = deckState.index;
    deck.classList.add("is-dragging"); // CSS 里会临时关掉过渡，实现瞬时跟手
  });

  window.addEventListener("pointermove", (e) => {
    if (!dragging) return;
    const dx = e.clientX - startX;
    if (Math.abs(dx) > CLICK_SLOP) deckDragged = true;

    // 越过半格就换一张，剩下的零头由轨道位移补上，保证视觉连续
    setDeckIndex(baseIndex - Math.round(dx / DECK_STEP));
    const actual = baseIndex - deckState.index; // 实际生效的步数（端点会被夹住）
    rail.style.transform = `translateX(${clampOver(dx - actual * DECK_STEP)}px)`;
  });

  /** 结束拖动：撤掉跟手位移，交给 CSS 的弹簧过渡做吸附 */
  function endDrag() {
    if (!dragging) return;
    dragging = false;
    deck.classList.remove("is-dragging");
    rail.style.transform = "";
    // 让紧随其后的 click 事件先读到标记，再复位
    setTimeout(() => {
      deckDragged = false;
    }, 0);
  }

  window.addEventListener("pointerup", endDrag);
  window.addEventListener("pointercancel", endDrag);

  deck.addEventListener(
    "wheel",
    (e) => {
      if (Math.abs(e.deltaX) <= Math.abs(e.deltaY)) return;
      e.preventDefault();
      setDeckIndex(deckState.index + (e.deltaX > 0 ? 1 : -1));
    },
    { passive: false }
  );

  window.addEventListener("keydown", (e) => {
    if (currentView() !== "main" || document.querySelector("dialog[open]")) return;
    if (e.key === "ArrowLeft") {
      e.preventDefault();
      setDeckIndex(deckState.index - 1);
    } else if (e.key === "ArrowRight") {
      e.preventDefault();
      setDeckIndex(deckState.index + 1);
    }
  });
})();

// 详情弹窗：Esc / 点遮罩关闭
$("dlg-detail").addEventListener("cancel", (e) => {
  e.preventDefault();
  closeDetail();
});
$("dlg-detail").addEventListener("click", (e) => {
  if (e.target === $("dlg-detail")) closeDetail();
});

$("detail").addEventListener("click", async (e) => {
  const btn = e.target.closest("[data-act]");
  if (!btn) return;
  const act = btn.dataset.act;
  if (act === "close-detail") return closeDetail();
  const dev = S.snap.devices.find((d) => d.id === S.selectedId);
  if (!dev) return;
  if (act === "edit") return openDeviceDialog(dev);
  if (act === "connect") return actConnect(dev);
  if (act === "tcpip") return actTcpip(dev);
  if (act === "stop") return actStop(dev);
  if (act === "disconnect") return disconnectDevice(dev);
  if (act === "tools") return useTool(dev, btn.dataset.tool);
  if (act === "useip") return actUseIp(dev, btn.dataset.ip);
  if (act === "delete") return actDelete(dev);
});

/* ============================ 主题 ============================ */
const THEME_KEY = "rc.theme";
const mediaDark = window.matchMedia("(prefers-color-scheme: dark)");

const currentTheme = () =>
  document.documentElement.dataset.theme === "light" ? "light" : "dark";

/** 应用主题并同步窗口与像素开关。persist=true 时记住用户选择。 */
function applyTheme(theme, persist) {
  document.documentElement.dataset.theme = theme;
  if (persist) localStorage.setItem(THEME_KEY, theme);
  appWindow.setTheme(theme).catch((e) =>
    log("窗口主题切换失败：" + (e?.message ?? e), "warn")
  );
  syncSceneToTheme();
  if (busyVeil.open) DotGrid.start();
}

/* ---- 顶栏主题开关：LeiBox · Pixel Day–Night Toggle ---- */
// 组件画布 720×540。着色器在轨道外还画了约 140 单位宽的地板底色，
// 那圈底色要去掉，所以挂载后按 .pixel-switch 的真实矩形把裁剪框收紧（见 calibrateClip）。
const SCENE_W = 96; // 缩放基准：画布宽度（CSS px）
const EDGE_PAD = 2; // 裁剪框四周预留的像素，给滑块光晕
const scene = { instance: null, mounting: false, fallbackButton: null };

const loadThemeTurn = () => import("./vendor/leibox/liquid-glass-theme-toggle/theme-turn.js");

/** 只有用户操作开关时播放光带，启动和跟随系统主题仍直接应用。 */
async function toggleTheme(next = currentTheme() === "light" ? "dark" : "light") {
  if (next === currentTheme()) return;
  const change = () => {
    applyTheme(next, true);
    log(`已切换到${next === "dark" ? "黑夜" : "白天"}模式`, "info");
  };
  const control = $("theme-switch");
  if (!document.hidden && !reduceMotion.matches && document.startViewTransition) {
    try {
      const { turnGlassTheme } = await loadThemeTurn();
      if (turnGlassTheme(next, control, change)) return;
    } catch (e) {
      control.inert = false;
      log("昼夜光带加载失败：" + (e?.message ?? e), "warn");
    }
  }
  change();
}

/** 开关的语义是「白天 = checked」，与我们的主题字符串互转 */
const isLightTheme = () => currentTheme() === "light";

/** 把当前主题同步给开关（主题从别处变化时用） */
function syncSceneToTheme() {
  const dark = currentTheme() === "dark";
  if (scene.fallbackButton) {
    scene.fallbackButton.textContent = dark ? "黑夜" : "白天";
  }
  if (scene.instance && scene.instance.checked !== isLightTheme()) {
    scene.instance.update({ checked: isLightTheme() });
  }
}

/**
 * 把裁剪框收紧到组件真实的轨道矩形上。
 * 轨道外还有约 140 画布单位的着色器地板底色，只有按真实矩形裁才去得掉，
 * 硬算缩放比例的误差会让那圈底色露出来。
 */
function calibrateClip(clip, host) {
  const btn = host.firstElementChild?.shadowRoot?.querySelector(".pixel-switch");
  if (!btn) return;
  const hr = host.getBoundingClientRect();
  const br = btn.getBoundingClientRect();
  if (!hr.width || !br.width || !br.height) return;

  const bx = br.left - hr.left; // 轨道在缩放基准容器里的位置
  const by = br.top - hr.top;

  clip.style.width = `${Math.round(br.width + EDGE_PAD * 2)}px`;
  clip.style.height = `${Math.round(br.height + EDGE_PAD * 2)}px`;
  clip.style.borderRadius = `${Math.round(br.height / 2)}px`;
  host.style.left = `${Math.round(-bx + EDGE_PAD)}px`;
  host.style.top = `${Math.round(-by + EDGE_PAD)}px`;
}

async function mountScene() {
  if (scene.instance || scene.mounting) return;
  const clip = $("theme-switch");
  const host = $("theme-switch-inner");
  if (!clip || !host) return;
  scene.mounting = true;
  scene.settling = true; // 挂载期间的 notify 一律忽略
  const warm = () => {
    if (!reduceMotion.matches && document.startViewTransition) loadThemeTurn().catch(() => {});
  };
  clip.addEventListener("pointerenter", warm, { once: true });
  clip.addEventListener("focusin", warm, { once: true });

  // 先给个预估尺寸避免 0×0；挂载后再按组件里 .pixel-switch 的真实矩形校准
  const scale = SCENE_W / 720;
  const surfaceH = Math.round(540 * scale);
  clip.style.width = `${Math.round(SCENE_W * 0.62)}px`;
  clip.style.height = `${Math.round(surfaceH * 0.45)}px`;
  host.style.width = `${SCENE_W}px`;
  host.style.height = `${surfaceH}px`;
  host.style.left = "0";
  host.style.top = "0";

  try {
    const mod = await import("./vendor/leibox/pixel-toggle/PixelToggleEngine.js");
    scene.instance = mod.mountPixelToggle(host, {
      // 组件内部 theme = Number(checked)，checked 为 true 即白天
      checked: isLightTheme(),
      sound: false,
      onCheckedChange: (checked) => {
        if (scene.settling) return;
        toggleTheme(checked ? "light" : "dark");
      },
    });
    // 开关本身交给组件处理；点到周围的光晕区域则直接切换
    clip.addEventListener("click", (e) => {
      if (e.composedPath().some((n) => n && n.tagName === "BUTTON")) return;
      toggleTheme();
    });
    requestAnimationFrame(() => calibrateClip(clip, host));
    setTimeout(() => {
      calibrateClip(clip, host);
      scene.settling = false;
      syncSceneToTheme();
    }, 600);
  } catch (e) {
    log("像素开关加载失败，已降级：" + (e?.message ?? e), "warn");
    clip.style.width = "auto";
    clip.style.height = "auto";
    clip.innerHTML = "";
    const btn = document.createElement("button");
    btn.className = "theme-switch__fallback";
    btn.textContent = currentTheme() === "dark" ? "黑夜" : "白天";
    btn.onclick = () => toggleTheme();
    clip.appendChild(btn);
    scene.fallbackButton = btn;
  } finally {
    scene.mounting = false;
  }
}

// 用户没手动选过时，跟随系统主题变化
mediaDark.addEventListener("change", (e) => {
  if (!localStorage.getItem(THEME_KEY)) applyTheme(e.matches ? "dark" : "light", false);
});

/* ============================ 窗口控制 ============================ */
const maximizeButton = $("window-maximize");
const [maximizeIcon, restoreIcon] = maximizeButton.querySelectorAll("svg");

async function syncMaximizeButton() {
  const maximized = await appWindow.isMaximized();
  const label = maximized ? "还原" : "最大化";
  maximizeIcon.toggleAttribute("hidden", maximized);
  restoreIcon.toggleAttribute("hidden", !maximized);
  maximizeButton.title = label;
  maximizeButton.setAttribute("aria-label", label);
}

const reportWindowError = (e) => log("窗口操作失败：" + (e?.message ?? e), "warn");
$("window-minimize").onclick = () => (S.snap?.settings.minimizeToTray
  ? invoke("hide_to_tray") : appWindow.minimize()).catch(reportWindowError);
$("window-close").onclick = () => appWindow.close().catch(reportWindowError);
maximizeButton.onclick = () => appWindow.toggleMaximize().then(syncMaximizeButton).catch(reportWindowError);

let windowResizeTimer;
window.addEventListener("resize", () => {
  clearTimeout(windowResizeTimer);
  windowResizeTimer = setTimeout(() => syncMaximizeButton().catch(reportWindowError), 80);
});
syncMaximizeButton().catch(reportWindowError);

/* ============================ 启动 ============================ */
function updateConnections(list) {
  if (list.length === S.connections.size && list.every(d => {
    const old = connOf(d.serial);
    return old && old.state === d.state && old.model === d.model && old.product === d.product &&
      old.device === d.device && old.transportId === d.transportId;
  })) return;
  S.connections = new Map(list.map(d => [d.serial, d]));
  if (!S.snap) return;
  S.snap.connected = list;
  syncDeviceIps();
  if (!$("view-main").hidden) renderDeck();
  if ($("dlg-detail").open) renderDetail();
}

// 监听持续运行。主动对账只保留一个在途请求，失败后交给下一轮重试。
let connectionRequest;
function syncConnections() {
  if (!connectionRequest) {
    const before = S.connections;
    connectionRequest = invoke("refresh_connections")
      .then(list => {
        if (S.connections !== before) return;
        updateConnections(list);
        // 即使连接列表没有变化，仍为上次探测失败的设备补查 IP。
        if (S.connections === before) syncDeviceIps();
      })
      .catch(() => {})
      .finally(() => { connectionRequest = null; });
  }
  return connectionRequest;
}

async function listenForDeviceEvents() {
  let reloadTimer;
  await listen("devices-changed", ev => updateConnections(ev.payload));
  await listen("session-change", (ev) => {
    report(...ev.payload);
    // 同一轮退出的多个窗口共用一次刷新，保留每条通知。
    clearTimeout(reloadTimer);
    reloadTimer = setTimeout(() => reload().catch(() => {}), 50);
  });
  await listen("track-error", (ev) => log(String(ev.payload), "err"));
}

(async function boot() {
  bindFeatures();
  mountFluted();
  try {
    await listenForDeviceEvents();
    await reload();
    syncConnections();
    applyTheme(currentTheme(), false);
    await mountScene(); // 内嵌像素日夜开关
    log("RealConnect 就绪", "ok");
    if (S.snap.settings.autoUpdate) checkUpdate(true);
  } catch (e) {
    const rail = $("deck-rail");
    if (rail.hasAttribute("aria-busy")) {
      rail.innerHTML = `<div class="empty-hint" role="alert">设备加载失败，请重新打开应用</div>`;
      rail.removeAttribute("aria-busy");
    }
    log("初始化失败：" + (e?.message ?? e), "err");
  }

  let checkTimer;
  function scheduleChecks() {
    clearInterval(checkTimer);
    if (!document.hidden) checkTimer = setInterval(syncConnections, 15000);
  }
  scheduleChecks();
  document.addEventListener("visibilitychange", () => {
    syncInkLoop();
    syncMetricSampling();
    scheduleChecks();
    if (!document.hidden) syncConnections();
  });
  window.addEventListener("focus", () => {
    if (!document.hidden) syncConnections();
  });
})();









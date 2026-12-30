// LeiBox · GlassSelect / GlassPopup（Bilal Abdullah Gürşen，MIT，见 liquid-glass-button/LICENSE）。
// https://leibox.pantoria.cn/docs/animations/liquid-glass-select
import {
  DESIGN_HEIGHT, GOOEY, QUICK, clamp, getGlassEngine, lerp, rgbCss, smooth, surfaceColorOf,
} from "./vendor/leibox/liquid-glass-button/engine.js";
import { drawAround } from "./vendor/leibox/liquid-glass-button/dom-snapshot.js";

const engine = getGlassEngine();
const tempo = QUICK.stretch;

// 沿同一条临界阻尼曲线往返，快速开合时从当前形状继续。
function stretch(phase) {
  const t = 6 * phase;
  return (1 - (1 + t) * Math.exp(-t)) / (1 - 7 * Math.exp(-6));
}

function attach(host) {
  const select = host.querySelector("select");
  const list = select.querySelector(".glass-options");
  const dialog = host.closest("dialog");
  if (!list) return;
  const canvas = document.createElement("canvas");
  const ctx = engine && canvas.getContext("2d");
  let hasGlass = !!ctx;
  const events = new AbortController();
  const { signal } = events;
  canvas.className = "glass-button__layer";
  canvas.setAttribute("aria-hidden", "true");
  if (hasGlass) host.append(canvas);

  let panel, surface, tint, dark;
  let phase = 0, expanded = false, keyboard = false;
  let picture = "";

  function refresh() {
    view.dirty = true;
    engine.wake();
  }

  // WebView 在模态框中可能丢失原生弹层的隐式锚点。顶层弹层和控件都使用视口坐标。
  function measure() {
    const anchor = select.getBoundingClientRect();
    const bounds = dialog.getBoundingClientRect();
    if (anchor.width) {
      const gap = 10;
      select.style.setProperty("--picker-left", anchor.left + "px");
      select.style.setProperty("--picker-width", anchor.width + "px");
      const height = list.offsetHeight;
      const below = Math.min(bounds.bottom, window.innerHeight) - anchor.bottom - gap;
      const above = anchor.top - Math.max(0, bounds.top) - gap;
      const top = height > below && above > below ? anchor.top - gap - height : anchor.bottom + gap;
      select.style.setProperty("--picker-top", top + "px");
    }
    if (!hasGlass) return;

    // 弹层超出可滚动对话框时保留顶层 CSS 毛玻璃。
    const rect = list.getBoundingClientRect();
    const wasOpen = expanded;
    view.visible = anchor.width > 0;
    expanded = view.visible && rect.height > 0 && rect.top >= bounds.top && rect.bottom <= bounds.bottom;
    if (expanded) {
      const above = rect.top < anchor.top;
      panel = {
        direction: above ? -1 : 1,
        gap: above ? anchor.top - rect.bottom : rect.top - anchor.bottom,
        height: rect.height,
      };
      if (!wasOpen) {
        host.dataset.glassPopup = keyboard || phase === 1 ? "instant" : "opening";
        list.style.setProperty("--fade", GOOEY.itemsFade / tempo.open + "s");
        for (const [i, option] of Array.from(select.options).entries()) {
          option.style.setProperty("--delay", Math.min(i, 5) * GOOEY.itemsGap / tempo.open + "s");
        }
      }
    } else if (!view.visible || rect.height > 0) {
      phase = 0;
      panel = null;
      delete host.dataset.glassPopup;
    }
    refresh();
  }

  const view = {
    canvas, ctx, dirty: true, visible: false,
    step(dt, still) {
      if (!panel) return false;
      const goal = expanded ? 1 : 0;
      if (expanded && phase === 1) return false;
      const speed = expanded ? GOOEY.openSpeed * tempo.open : -GOOEY.closeSpeed * tempo.close;
      phase = still || keyboard ? goal : clamp(phase + dt * speed / 6);
      if (!phase && !expanded) {
        panel = null;
        delete host.dataset.glassPopup;
        view.dirty = true;
      } else if (expanded && host.dataset.glassPopup === "opening" && stretch(phase) >= GOOEY.itemsAt) {
        host.dataset.glassPopup = still || keyboard ? "instant" : "open";
      }
      return true;
    },
    lens(dirty) {
      const rect = select.getBoundingClientRect();
      const w = select.offsetWidth, h = select.offsetHeight;
      if (!w || !h) return null;
      if (dirty) {
        surface = engine.resolveColor(surfaceColorOf(host)).slice(0, 3);
        dark = getComputedStyle(select).colorScheme === "dark";
        tint = dark ? [0, 0, 0] : [1, 1, 1];
        picture = "";
      }
      const dir = panel?.direction ?? 1;
      const reach = panel ? panel.gap + panel.height : 0;
      const top = 12 + (dir < 0 ? reach : 0);
      const width = w + 24, height = h + reach + 24;
      const box = { left: rect.left - 12, top: rect.top - top, width, height };
      const t = stretch(phase);
      const bridge = 1 - smooth(GOOEY.detachAt, 1, phase);
      const hold = bridge * smooth(0, .6, t);
      const sag = GOOEY.triggerSag * hold;
      let blob;
      if (panel) {
        // 列表从胶囊内部展开，近端先抵达，连接处随拉伸变窄、分离。
        const near = lerp(-6, panel.gap - GOOEY.neckPull * bridge, smooth(0, .3, t));
        const far = lerp(-1, reach, t);
        const hy = Math.max(.5, (far - near) / 2);
        blob = {
          x: 0, y: dir * (h / 2 + (near + far) / 2 - sag),
          hx: w * lerp(.3, .5, t), hy, r: Math.min(lerp(20, 36, bridge), hy),
          k: Math.max(.05, GOOEY.neckSoftness * bridge * smooth(0, 90, far)),
          neck: { x: 0, w: w * lerp(.2, .6, bridge) },
          material: {
            color: tint, frost: .6, blur: 10.25, saturation: 1.5, bendCurve: 12, bendDepth: .7,
            borderWidth: .3, borderAlpha: dark ? .79 : .08, borderShade: dark ? 1 : 0,
          },
        };
      }
      return {
        left: -12, top: select.offsetTop - top, width, height, unit: h / DESIGN_HEIGHT,
        cx: width / 2, cy: top + h / 2 + dir * sag, bodyX: 0,
        hx: w / 2 - 1.5 * hold, hy: h / 2 + hold, radius: 999, blob,
        screenX: rect.left + w / 2, screenY: rect.top + h / 2 + dir * sag,
        color: surface, surface, edgeClear: .2, strength: 1, bevel: DESIGN_HEIGHT * .42,
        shadow: .09, shadowSoftness: 24, shadowOffset: 14, cursorLight: true,
        refraction: {
          refract: 44, magnify: 0, dispersion: .12, blurCenter: .35, blurEdge: 2.2,
          frost: .35, blurMix: .89,
          paint(back) {
            const key = [box.left, box.top, width, height].join();
            if (key === picture) return false;
            picture = key;
            back.fillStyle = rgbCss(surface);
            back.fillRect(0, 0, width, height);
            drawAround(back, dialog, box, 0, { skip: el => el === host, onStale: refresh });
          },
        },
      };
    },
    drawn() { host.dataset.glassReady = ""; },
    lost() {
      hasGlass = false;
      delete host.dataset.glassReady;
      delete host.dataset.glassPopup;
    },
  };
  select.addEventListener("keydown", () => { keyboard = true; }, { signal });
  select.addEventListener("pointerdown", () => { keyboard = false; }, { signal });
  const size = new ResizeObserver(measure);
  size.observe(select);
  size.observe(list);
  size.observe(dialog);
  dialog.addEventListener("animationend", e => { if (e.target === dialog) measure(); }, { signal });
  dialog.addEventListener("scroll", measure, { passive: true, signal });
  window.addEventListener("resize", measure, { signal });
  if (hasGlass) engine.add(view);
  window.addEventListener("pagehide", e => {
    if (e.persisted) return;
    size.disconnect();
    events.abort();
    view.lost();
    if (ctx) engine.remove(view);
  });
}

if (CSS.supports("appearance", "base-select")) {
  document.querySelectorAll(".glass-select").forEach(attach);
}

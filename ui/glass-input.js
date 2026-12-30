// LeiBox · Liquid Glass Input，原生 DOM 适配。© Bilal Abdullah Gürşen
// MIT，见 vendor/leibox/liquid-glass-button/LICENSE。
import {
  DESIGN_HEIGHT, SPRINGS, clamp, getGlassEngine, lerp, rgbCss, smooth, stepSpring, surfaceColorOf,
} from "./vendor/leibox/liquid-glass-button/engine.js";
import { drawAround } from "./vendor/leibox/liquid-glass-button/dom-snapshot.js";

const engine = getGlassEngine();
const reduced = matchMedia("(prefers-reduced-motion: reduce)");

function mountGlass(host, input) {
  const canvas = document.createElement("canvas");
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  canvas.setAttribute("aria-hidden", "true");
  host.prepend(canvas);
  const root = host.closest("dialog, .settings-panel") || document.body;
  const drop = { x: 0, v: 0 };
  let apart = false, closing = 1;
  let w, h, surface, picture;
  const refresh = () => {
    view.dirty = true;
    engine.wake();
  };
  const options = { skip: el => el === host, onStale: refresh };
  const view = {
    canvas, ctx, visible: false, dirty: true, choices: false,
    step(dt, still) {
      if (still || !view.visible) {
        drop.x = Number(apart);
        drop.v = 0;
        closing = 1 - drop.x;
        return false;
      }
      closing = clamp(closing + (apart ? -1 : 1) * dt * 12);
      return stepSpring(drop, Number(apart), apart ? SPRINGS.dropletOut : SPRINGS.dropletIn, dt);
    },
    lens(measure) {
      if (measure) {
        w = host.offsetWidth;
        h = host.offsetHeight;
        surface = engine.resolveColor(surfaceColorOf(host)).slice(0, 3);
        picture = "";
      }
      if (!w || !h) return null;
      // 左端固定，右端让出一个直径和四分之一直径的间隙。回融时只补齐两圆间的凹陷。
      const t = clamp(drop.x, 0, 1.06);
      const pull = 1.25 * h * t;
      const radius = h / 2;
      const bridge = h * .34 * smooth(0, .15, t) * (1 - smooth(.8, 1, t));
      const dip = Math.hypot(radius, pull / 2) - radius;
      const rect = host.getBoundingClientRect();
      const width = w + 24, height = h + 24;
      const box = { left: rect.left - 12, top: rect.top - 12, width, height };
      return {
        left: -12, top: -12, width, height, cx: width / 2, cy: height / 2,
        hx: (w - pull) / 2, hy: radius, radius: 999, bodyX: -pull / 2,
        droplet: t > .001 ? {
          x: w / 2 - radius, r: radius, k: lerp(bridge, Math.min(bridge, 4 * dip), closing),
        } : undefined,
        screenX: rect.left + rect.width / 2, screenY: rect.top + rect.height / 2, scale: rect.width / w,
        // 输入框和水滴沿用玻璃下拉框收起时的材质。
        unit: h / DESIGN_HEIGHT, bevel: DESIGN_HEIGHT * .42, strength: 1, color: surface, surface, edgeClear: .2,
        shadow: .09, shadowSoftness: 24, shadowOffset: 14, cursorLight: input.matches(":enabled"),
        refraction: {
          refract: 44, magnify: 0, dispersion: .12, blurCenter: .35, blurEdge: 2.2,
          frost: .35, blurMix: .89,
          paint(back) {
            const key = [box.left, box.top, width, height].join();
            if (picture === key) return false;
            picture = key;
            back.fillStyle = rgbCss(surface);
            back.fillRect(0, 0, width, height);
            drawAround(back, root, box, 0, options);
          },
        },
      };
    },
    drawn() { host.dataset.glassReady = ""; },
    lost() { delete host.dataset.glassReady; },
  };

  // :placeholder-shown 也会随代码回填、表单重置和只读状态改变输入区宽度。
  // 仅在分离目标变化或容器改尺寸时唤醒引擎，避免逐帧重拍背景。
  const size = new ResizeObserver(entries => {
    const next = input.matches(":enabled:not([readonly], :placeholder-shown)");
    if (apart === next && !entries.some(entry => entry.target === host)) return;
    apart = next;
    refresh();
  });
  const visibility = new IntersectionObserver(([entry]) => {
    view.visible = entry.isIntersecting;
    if (!view.visible) view.lost();
    refresh();
  });
  size.observe(host);
  size.observe(input);
  visibility.observe(host);
  engine.add(view);
  return () => {
    size.disconnect();
    visibility.disconnect();
    engine.remove(view);
    canvas.remove();
    view.lost();
  };
}

class GlassInput extends HTMLElement {
  connectedCallback() {
    const input = this.querySelector("input");
    if (!input) return;
    if (!input.hasAttribute("placeholder")) input.placeholder = " ";
    const clear = document.createElement("button");
    clear.type = "button";
    clear.className = "glass-input__clear";
    const name = input.labels[0]?.textContent.trim() || input.getAttribute("aria-label") || "输入内容";
    clear.setAttribute("aria-label", "清空" + name);
    clear.innerHTML = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.25" stroke-linecap="round" aria-hidden="true"><path d="M7 7l10 10M17 7 7 17"/></svg>';
    clear.addEventListener("mousedown", event => event.preventDefault());
    clear.addEventListener("click", () => {
      if (input.matches(":disabled, [readonly]")) return;
      input.value = "";
      input.focus({ preventScroll: true });
      input.dispatchEvent(new Event("input", { bubbles: true }));
      input.dispatchEvent(new Event("change", { bubbles: true }));
    });
    this.append(clear);
    input.addEventListener("invalid", this.shake);
    const unmount = engine && mountGlass(this, input);
    this.cleanup = () => {
      unmount?.();
      clear.remove();
      input.removeEventListener("invalid", this.shake);
    };
  }

  shake(event) {
    if (reduced.matches) return;
    event.target.parentElement.animate(
      [0, -2, 2, -2, 2, 0].map(x => ({ transform: "translateX(" + x + "px)", easing: "cubic-bezier(.42,0,1,1)" })),
      { duration: 200 },
    );
  }

  disconnectedCallback() {
    this.cleanup?.();
    this.cleanup = null;
  }
}

customElements.define("glass-input", GlassInput);

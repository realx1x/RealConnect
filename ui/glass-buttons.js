// LeiBox · Liquid Glass Button，原生 DOM 适配自 GlassLayer（MIT，见 vendor 下的 LICENSE）。
import {
  DESIGN_HEIGHT, PULL, SPRINGS, clamp, getGlassEngine, lerp, rgbCss, stepSpring, surfaceColorOf,
} from "./vendor/leibox/liquid-glass-button/engine.js";
import { drawAround } from "./vendor/leibox/liquid-glass-button/dom-snapshot.js";

// AI 助手视图里的会话、菜单、滑块档位等按钮使用平面样式（参照 Deep Agent Composer），不套液态玻璃。
const selector = "button:not(#btn-add, #veil-cancel, .titlebar__button, .glass-input__clear, #view-ai button, #dlg-ai-config .ai-profile)";
const engine = getGlassEngine();
const views = new Map();

function refresh(host) {
  const view = views.get(host);
  if (!view) return;
  view.dirty = true;
  if (view.visible) engine.wake();
}

function createView(host, canvas, ctx) {
  // 卡面沿用自己的圆角，拖动由卡组处理。
  const card = host.matches(".deck-card__main");
  const root = host.closest("dialog, .settings-panel, .deck-card, .banner, .app") || document.body;
  const press = { x: 0, v: 0 };
  const growX = { x: 0, v: 0 };
  const growY = { x: 0, v: 0 };
  const scale = { x: 1, v: 0 };
  let w = 0, h = 0, radius = 0, frost = 0, color, surface;
  let lastPicture = "";
  const options = {
    skip: (el) => el === host || view.near?.includes(el) || el.hasAttribute("data-glass-skip"),
    onStale: () => refresh(host),
  };
  const view = {
    canvas, ctx, dirty: true, visible: false, button: !card, pull: !card, grow: 1,
    step(dt, still) {
      if (card) return false;
      if (still || !view.visible) {
        press.x = press.v = growX.x = growX.v = growY.x = growY.v = scale.v = 0;
        view.grow = scale.x = 1;
        return false;
      }
      const hover = host.matches(":enabled:hover") ? 1 : 0;
      const down = !host.disabled && (view.held || host.matches(":active"));
      const target = Math.min(down ? 1.08 : hover ? 1.04 : 1, 1 + 12 / Math.max(1, w));
      const moving = [
        stepSpring(press, down ? 1 : 0, SPRINGS.press, dt),
        stepSpring(growX, hover, SPRINGS.hoverX, dt),
        stepSpring(growY, hover, SPRINGS.hoverY, dt),
        stepSpring(scale, target, SPRINGS.press, dt),
      ];
      view.grow = scale.x;
      return moving.some(Boolean);
    },
    lens(measure) {
      if (measure) {
        w = host.offsetWidth;
        h = host.offsetHeight;
        const style = getComputedStyle(host);
        radius = card ? parseFloat(style.borderTopLeftRadius) : 999;
        color = engine.resolveColor(style.getPropertyValue("--glass-fill").trim()).slice(0, 3);
        frost = parseFloat(style.getPropertyValue("--glass-frost"));
        surface = engine.resolveColor(surfaceColorOf(host.parentElement)).slice(0, 3);
        lastPicture = "";
      }
      if (w < 2 || h < 2) return null;

      // 宿主随指针缩放。抵消画布拉伸，把形变交给镜片计算，保持胶囊两端圆润。
      const sx = view.pulled?.sx ?? 1, sy = view.pulled?.sy ?? 1;
      const pulling = sx !== 1 || sy !== 1;
      const stretch = !pulling ? 0 : Math.max(w, h) <= PULL.smallUntil ? PULL.smallStretchMax : PULL.stretchMax;
      const p = clamp(press.x);
      const k = lerp(1, Math.min(1.08, 1 + 12 / w), clamp(press.x, -.12, 1.15)) / scale.x;
      const grow = h * .08 / scale.x;
      const hx = w / 2 * k + grow * growX.x;
      const hy = h / 2 * k + grow * growY.x;
      const padX = card ? 0 : Math.max(10, Math.ceil(hx * (1 + stretch) - w / 2 + 2));
      const padY = card ? 0 : Math.max(10, Math.ceil(hy * (1 + stretch) - h / 2 + 2));
      const width = w + 2 * padX;
      const height = h + padY + (card ? 0 : Math.max(padY, Math.round(h * .8 + 4)));
      const cx = padX + w / 2, cy = padY + h / 2;
      if (pulling) canvas.style.transformOrigin = cx + "px " + cy + "px";
      const undo = pulling ? (1 / sx) + " " + (1 / sy) : "";
      if (canvas.style.scale !== undo) canvas.style.scale = undo;
      const rect = host.getBoundingClientRect();
      const screenX = rect.left + rect.width / 2, screenY = rect.top + rect.height / 2;
      const box = { left: screenX - cx, top: screenY - cy, width, height };
      const clear = frost < 1;
      return {
        left: -padX, top: -padY, width, height, cx, cy, hx: hx * sx, hy: hy * sy, radius,
        bodyX: 0, // 无分离液滴时，玻璃主体与画布中的镜片中心重合。
        screenX, screenY, scale: rect.width / (w * sx), unit: Math.min(h, 44) / DESIGN_HEIGHT,
        bevel: lerp(DESIGN_HEIGHT * .42, 62, p), strength: 1, color, surface, edgeClear: .2,
        shadow: card ? 0 : .12 * lerp(.55, 1, p),
        shadowSoftness: 34 * lerp(.6, 1, p), shadowOffset: 22 * lerp(.5, 1, p),
        cursorLight: !host.disabled, pointerLight: !host.disabled,
        reflection: clear ? {
          height: h,
          paint: (around, reach) => drawAround(around, root, box, reach, options),
        } : undefined,
        refraction: clear ? {
          paint(back) {
            // 弹簧运动时若背景采样区域未变，可复用已上传的纹理。
            const key = [Math.round(box.left), Math.round(box.top), width, height].join();
            if (key === lastPicture) return false;
            lastPicture = key;
            back.fillStyle = rgbCss(surface);
            back.fillRect(0, 0, width, height);
            drawAround(back, root, box, 0, options);
          },
          refract: lerp(44, 37, p), magnify: 0, dispersion: .12,
          blurCenter: .35, blurEdge: 2.2, frost,
        } : undefined,
      };
    },
    drawn() {
      if (!host.hasAttribute("data-glass-ready")) host.dataset.glassReady = "";
    },
    lost() {
      delete host.dataset.glassReady;
      view.grow = 1;
    },
  };
  return view;
}

function install() {
  const visibility = new IntersectionObserver((entries) => {
    for (const { target, isIntersecting } of entries) {
      if (!target.isConnected) continue;
      if (isIntersecting && !views.has(target)) attach(target);
      const view = views.get(target);
      if (!view || view.visible === isIntersecting) continue;
      view.visible = isIntersecting;
      if (isIntersecting) {
        view.dirty = true;
        engine.add(view);
      } else {
        // 收起弹窗或切换页面后释放纹理，不再参与每次指针移动的光照计算。
        engine.remove(view);
        view.step(0, true);
      }
    }
  });
  const size = new ResizeObserver((entries) => entries.forEach(({ target }) => refresh(target)));
  function attach(host) {
    if (views.has(host) || !host.isConnected) return;
    const canvas = document.createElement("canvas");
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    canvas.className = "glass-button__layer";
    canvas.setAttribute("aria-hidden", "true");
    host.prepend(canvas);
    const view = createView(host, canvas, ctx);
    views.set(host, view);
    size.observe(host);
  }
  function detach(host) {
    visibility.unobserve(host);
    const view = views.get(host);
    if (!view) return;
    size.unobserve(host);
    if (view.visible) engine.remove(view);
    views.delete(host);
    view.canvas.remove();
    delete host.dataset.glassReady;
  }

  function observe(host) {
    if (host.isConnected) visibility.observe(host);
  }

  // 只检查变动的子树。电量、延迟和日志文字改变时无需遍历所有按钮。
  const changes = new MutationObserver((records) => {
    for (const { target, addedNodes, removedNodes } of records) {
      for (const node of removedNodes) {
        if (!(node instanceof Element) || node.isConnected) continue;
        if (node.matches(selector)) detach(node);
        node.querySelectorAll(selector).forEach(detach);
      }
      for (const node of addedNodes) {
        if (!(node instanceof Element) || node instanceof HTMLCanvasElement) continue;
        if (node.matches(selector)) observe(node);
        node.querySelectorAll(selector).forEach(observe);
      }
      const view = views.get(target);
      if (view && target.isConnected) {
        // 主题开关降级为文字按钮时，更新 textContent 会移除画布。
        if (view.canvas.parentElement !== target) target.prepend(view.canvas);
        refresh(target);
      }
      if (target.id === "fluted-bg" || target.id === "view-main") views.forEach((_, host) => refresh(host));
    }
  });
  document.querySelectorAll(selector).forEach(observe);
  changes.observe(document.body, {
    subtree: true, childList: true, attributes: true, attributeFilter: ["class", "disabled", "hidden", "open"],
  });
  const onHover = (e) => refresh(e.target);
  document.addEventListener("pointerenter", onHover, true);
  document.addEventListener("pointerleave", onHover, true);
  window.addEventListener("pagehide", (e) => {
    if (e.persisted) return;
    changes.disconnect();
    visibility.disconnect();
    size.disconnect();
    document.removeEventListener("pointerenter", onHover, true);
    document.removeEventListener("pointerleave", onHover, true);
    for (const host of views.keys()) detach(host);
  });
}

if (engine) install();

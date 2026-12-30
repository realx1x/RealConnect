import { mountLiquidCallCta } from "./vendor/leibox/liquid-call-cta/LiquidCallCtaEngine.js";

// LeiBox Liquid Call CTA：https://leibox.pantoria.cn/docs/animations/liquid-call-cta
// 保留原生按钮作为操作入口和加载失败时的后备，仅嵌入演示中的液态胶囊。
const embeddedStyles = `
  .motion-frame, .motion-body, .stage { overflow: visible; }
  .motion-body { background: transparent; }
  .stage { padding: 0; }
  .cta-row { width: 287px; gap: 0; transform: scale(.5) !important; }
  .icon-btn, .feedback-toast { display: none; }
  .liquid-label {
    max-width: none;
    font-family: "Microsoft YaHei UI", "Segoe UI", system-ui, sans-serif;
    font-size: 24px;
    letter-spacing: 0;
  }
`;

const instances = [];
for (const host of document.querySelectorAll("[data-liquid-action]")) {
  const button = document.getElementById(host.dataset.liquidAction);
  if (!button) continue;
  let instance;
  try {
    host.hidden = false;
    instance = mountLiquidCallCta(host, {
      height: 56,
      label: button.textContent.trim(),
      onAction: (action) => {
        if (action === "book") button.click();
      },
    });
    const style = document.createElement("style");
    style.textContent = embeddedStyles;
    instance.root.appendChild(style);
    instance.root.getElementById("liquidCta").setAttribute("aria-label", button.textContent.trim());
    instance.element.style.overflow = "visible";
    button.hidden = true;
    instances.push(instance);
  } catch (error) {
    instance?.destroy();
    host.replaceChildren();
    host.hidden = true;
    button.hidden = false;
    console.warn("液态按钮加载失败，使用原生按钮：", error);
  }
}

window.addEventListener("pagehide", () => {
  for (const instance of instances) instance.destroy();
}, { once: true });

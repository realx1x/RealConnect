import { mountLiquidCallCta, type LiquidCallCtaOptions } from "./LiquidCallCtaEngine.js";
import type { MotionController } from "./motion-runtime";

/** Mount into any DOM node. Call update() for options and destroy() on removal. */
export function mount(target: HTMLElement, options: LiquidCallCtaOptions = {}): ReturnType<typeof mountLiquidCallCta> {
  return mountLiquidCallCta(target, options);
}
export type { LiquidCallCtaOptions };

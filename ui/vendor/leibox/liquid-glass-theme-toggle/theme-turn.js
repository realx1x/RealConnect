// LeiBox · Liquid Glass Theme Toggle, Bilal Abdullah Gürşen (MIT, see LICENSE).
// Original theme switch: bilalgursen/liquid-glass, MIT. Preserve palette and timing.
import { sweepFrom, sweepPage } from "./glass-sweep.js";

const THEME_TURN = {
  look: "band",
  gather: 620, hold: 1, strike: 1, snap: 440, release: 220, run: 2700,
  tight: 28, curve: .12, alpha: 1.1, brightness: 1.15, dim: 1.15,
  swell: .15, tones: 0, soft: 1.2, dusk: .09,
};
const THEME_PALETTE = {
  dark: { a: [.6845, .4668, .5485], b: [.3523, .3275, .4449], c: [.5, .5, .5], d: [.8777, .2144, .525] },
  light: { a: [.2145, .5587, .8347], b: [.258, .2285, .173], c: [.5, .5, .5], d: [.3511, .9302, .6401] },
};

// 页面向开关中心收拢，光带从窗口上缘扫过。返回 false 时由调用方直接切换。
export function turnGlassTheme(next, control, change) {
  const { at, keep, above } = sweepFrom(control, "center");
  return sweepPage({
    at, keep, above, from: "top", colors: null,
    tune: { ...THEME_TURN, palette: THEME_PALETTE[next] },
    work: Promise.resolve(), change,
  });
}

/**
 * 把 vendor 目录里的 LeiBox 组件资源整理成浏览器可直接加载的 ES 模块。
 *
 * 为什么需要这步：
 *   LeiBox 的 vanilla 包是给打包器用的（入口是 .ts，相对导入不带扩展名），
 *   而本项目没有构建步骤，直接由 Tauri 提供静态文件，所以这里做三件事：
 *     1. 用 Node 内置的 stripTypeScriptTypes 把 motion-runtime.ts 去掉类型注解
 *     2. 把不带扩展名的相对导入补成 .js
 *     3. 按 COMPONENTS 里的 patch 规则改掉组件自带的背景色，让它能嵌进界面
 *
 * 用法：node tools/leibox-vendor.mjs
 * 只在升级 / 更换 LeiBox 组件时需要重跑，产物已随仓库提交。
 */
import fs from "node:fs";
import path from "node:path";
import { stripTypeScriptTypes } from "node:module";

/**
 * 每个内嵌组件一项。
 * patches 里是“把组件自带的底色改成透明”之类的定点替换，找不到时会提示人工确认。
 */
const COMPONENTS = [
  {
    dir: path.join("ui", "vendor", "leibox", "pixel-toggle"),
    engine: "PixelToggleEngine.js",
    patches: [
      {
        // 场景原本是 radial-gradient 光晕底色，顶栏里只想要开关本身
        from:
          "background: radial-gradient(ellipse 140% 155% at 92% -8%, var(--halo), var(--background) 84%);",
        to: "background: transparent;",
        label: "场景底色",
      },
    ],
  },
  {
    dir: path.join("ui", "vendor", "leibox", "liquid-call-cta"),
    engine: "LiquidCallCtaEngine.js",
  },
];

const BANNER = "// 由 tools/leibox-vendor.mjs 从 motion-runtime.ts 生成，请勿手工编辑。\n";

function fail(msg) {
  console.error("✗ " + msg);
  process.exit(1);
}

for (const comp of COMPONENTS) {
  const { dir, engine: engineName, patches = [] } = comp;
  console.log(`\n== ${dir} ==`);
  if (!fs.existsSync(dir)) fail(`找不到目录 ${dir}`);

  // 1) motion-runtime.ts -> motion-runtime.js
  const srcPath = path.join(dir, "motion-runtime.ts");
  const outPath = path.join(dir, "motion-runtime.js");
  if (!fs.existsSync(srcPath)) fail(`找不到 ${srcPath}`);
  let js;
  try {
    js = stripTypeScriptTypes(fs.readFileSync(srcPath, "utf8"), { mode: "strip" });
  } catch (e) {
    fail(`类型擦除失败：${e.message}`);
  }
  fs.writeFileSync(outPath, BANNER + js, "utf8");
  console.log(`✓ motion-runtime.js  (${(js.length / 1024).toFixed(1)} KB)`);

  // 2) 修掉无扩展名的相对导入
  const enginePath = path.join(dir, engineName);
  if (!fs.existsSync(enginePath)) fail(`找不到 ${enginePath}`);
  let engine = fs.readFileSync(enginePath, "utf8");
  const before = engine;
  engine = engine.replace(/(from\s+["'])\.\/motion-runtime(["'])/g, "$1./motion-runtime.js$2");
  console.log(
    engine !== before
      ? "✓ 已把 ./motion-runtime 补成 ./motion-runtime.js"
      : "· 导入无需修改"
  );

  // 3) 组件的定点改写
  let patched = false;
  for (const { from, to, label } of patches) {
    if (engine.includes(from)) {
      engine = engine.replace(from, to);
      console.log(`✓ ${label}已改为透明`);
      patched = true;
    } else if (engine.includes(to)) {
      console.log(`· ${label}已是透明`);
    } else {
      console.log(`! 未找到${label}声明，组件可能已升级，请人工确认`);
    }
  }
  if (patched || engine !== before) fs.writeFileSync(enginePath, engine, "utf8");

  // 4) 自检：产物里不应再有裸相对导入
  const code = fs.readFileSync(enginePath, "utf8");
  const bad = [...code.matchAll(/from\s+["'](\.[^"']*)["']/g)]
    .map((m) => m[1])
    .filter((p) => !/\.(js|mjs|json|css)$/.test(p));
  if (bad.length) console.log(`  ! 仍有非 JS 扩展名导入：${[...new Set(bad)].join(", ")}`);
}

console.log("\n完成。");

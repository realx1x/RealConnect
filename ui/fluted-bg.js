/* RealConnect · 主页背景：蓝色棱纹流动背景
 *
 * 设计参考：sasha birukoff
 *   https://x.com/sashabirukoff/status/2113002960892649916/video/1
 * 取自 LeiBox「蓝色棱纹流动背景」（blue-fluted-glass）的着色器：
 *   https://leibox.pantoria.cn/docs/animations/blue-fluted-glass
 * 独立程序化重建，未取得原站源码与其许可。
 *
 * 与组件的差别：这里只保留流体 + 竖向棱纹折射，去掉中央 LeiBox wordmark
 * 和点击暂停交互 —— 它要铺在整个主页后面当背景，不该抢走指针事件。
 */

const VERTEX = `
attribute vec2 position;
void main() { gl_Position = vec4(position, 0.0, 1.0); }
`;

const FRAGMENT = `
precision highp float;
uniform vec2 resolution;
uniform float time;

float blob(vec2 p, vec2 center, vec2 radius, float angle) {
  p -= center;
  float c = cos(angle), s = sin(angle);
  p = mat2(c, -s, s, c) * p / radius;
  return exp(-dot(p, p));
}

vec3 fluid(vec2 p, float t) {
  float s = sin(t), c = cos(t);
  p.x += 0.025 * sin(p.y * 7.0 + t * 2.0);
  float trunk = blob(p, vec2(0.52 + 0.15 * s - 0.07 * sin(t * 2.0), 0.76), vec2(0.235, 0.46), -0.12 - 0.52 * s);
  float crown = blob(p, vec2(0.77 - 0.55 * s, 0.20 - 0.10 * sin(t * 2.0)), vec2(0.235, 0.23), -0.50 + 0.45 * s);
  float baseY = 1.045 - 0.17 * p.x + 0.075 * sin(p.x * 5.0 + t * 2.0);
  float dy = (p.y - baseY) / 0.092;
  float base = exp(-dy * dy);
  float hole = blob(p, vec2(0.85 - 0.55 * s, 0.59 - 0.13 * s), vec2(0.19 + 0.025 * c, 0.32), 0.1 + 0.5 * s);
  float density = (trunk + 0.56 * crown + 0.90 * base) * (1.0 - 0.78 * hole);
  vec3 color = mix(vec3(0.957), vec3(0.66, 0.80, 0.89), smoothstep(0.015, 0.20, density));
  color = mix(color, vec3(0.10, 0.48, 0.73), smoothstep(0.16, 0.49, density));
  color = mix(color, vec3(0.015, 0.135, 0.28), smoothstep(0.40, 0.73, density));
  color = mix(color, vec3(0.008, 0.025, 0.087), smoothstep(0.62, 0.93, density));
  return color;
}

void main() {
  vec2 uv = vec2(gl_FragCoord.x / resolution.x, 1.0 - gl_FragCoord.y / resolution.y);
  // 棱纹折射的是流体本身，不是盖一层条纹
  float rib = fract(uv.x * 71.0) - 0.5;
  vec2 refracted = uv + vec2(rib * 0.018, (rib * rib - 0.0833) * 0.034);
  float t = time * 6.28318530718 / 28.0;
  vec3 color = fluid(refracted, t) * 0.40;
  color += fluid(refracted + vec2(0.0, 0.025), t) * 0.24;
  color += fluid(refracted - vec2(0.0, 0.025), t) * 0.24;
  color += fluid(refracted + vec2(0.0, 0.055), t) * 0.06;
  color += fluid(refracted - vec2(0.0, 0.055), t) * 0.06;
  float edge = pow(abs(rib) * 2.0, 10.0);
  float blue = (1.0 - color.r) * smoothstep(0.02, 0.18, color.b - color.r);
  color += vec3(0.018, 0.025, 0.03) * (rib * 0.65 + edge * 0.24) * blue;
  gl_FragColor = vec4(clamp(color, 0.0, 1.0), 1.0);
}
`;

function compile(gl, type, source) {
  const shader = gl.createShader(type);
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    gl.deleteShader(shader);
    return null;
  }
  return shader;
}

/** 静态降级：WebGL 不可用时画一张同样色调的径向渐变 */
function paintFallback(canvas) {
  const w = 960;
  const h = 666;
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext("2d");
  ctx.fillStyle = "#f4f4f4";
  ctx.fillRect(0, 0, w, h);
  const g = ctx.createRadialGradient(525, 520, 20, 525, 520, 440);
  g.addColorStop(0, "#020820");
  g.addColorStop(0.45, "#073d69");
  g.addColorStop(0.7, "#378fbe");
  g.addColorStop(1, "#f4f4f4");
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, w, h);
}

/**
 * 把流动背景挂到 host 元素上（host 会被塞进一张铺满的 canvas）。
 * 返回 { destroy }，切换视图/卸载时调用即可停掉 rAF 并释放 GL。
 */
export function mountFlutedGlass(host, options = {}) {
  const canvas = document.createElement("canvas");
  canvas.className = "fluted-canvas";
  canvas.setAttribute("aria-hidden", "true");
  host.appendChild(canvas);

  const gl = canvas.getContext("webgl", {
    alpha: false,
    antialias: false,
    depth: false,
    preserveDrawingBuffer: true,
  });

  if (!gl) {
    paintFallback(canvas);
    host.dataset.renderer = "fallback";
    return { destroy: () => canvas.remove(), renderer: "fallback" };
  }

  let program;
  let timeLocation;
  let sizeLocation;
  let frame = 0;
  let last = 0;
  let next = 0;
  let elapsed = 0;
  let destroyed = false;
  let visible = true;

  const vertex = compile(gl, gl.VERTEX_SHADER, VERTEX);
  const fragment = compile(gl, gl.FRAGMENT_SHADER, FRAGMENT);
  if (!vertex || !fragment) {
    if (vertex) gl.deleteShader(vertex);
    if (fragment) gl.deleteShader(fragment);
    paintFallback(canvas);
    host.dataset.renderer = "fallback";
    return { destroy: () => canvas.remove(), renderer: "fallback" };
  }

  program = gl.createProgram();
  gl.attachShader(program, vertex);
  gl.attachShader(program, fragment);
  gl.linkProgram(program);
  gl.deleteShader(vertex);
  gl.deleteShader(fragment);

  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    gl.deleteProgram(program);
    paintFallback(canvas);
    host.dataset.renderer = "fallback";
    return { destroy: () => canvas.remove(), renderer: "fallback" };
  }

  gl.useProgram(program);
  const buffer = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
  gl.bufferData(
    gl.ARRAY_BUFFER,
    new Float32Array([-1, -1, 1, -1, -1, 1, -1, 1, 1, -1, 1, 1]),
    gl.STATIC_DRAW
  );
  const position = gl.getAttribLocation(program, "position");
  gl.enableVertexAttribArray(position);
  gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 0, 0);
  timeLocation = gl.getUniformLocation(program, "time");
  sizeLocation = gl.getUniformLocation(program, "resolution");

  host.dataset.renderer = "webgl";

  const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

  function render() {
    if (!gl || destroyed) return;
    gl.uniform1f(timeLocation, elapsed);
    gl.drawArrays(gl.TRIANGLES, 0, 6);
  }

  function running() {
    return !destroyed && !reduceMotion.matches && visible && !document.hidden;
  }

  function tick(now) {
    frame = 0;
    if (!running()) {
      last = 0;
      return;
    }
    // 背景每 28 秒循环一周。按经过时间推进，避免高刷屏每个刷新周期都绘制全窗。
    if (now + 0.5 >= next) {
      const interval = 1000 / 30;
      next = Math.max(next + interval, now + interval / 2);
      if (last) elapsed += Math.min((now - last) / 1000, 0.05);
      last = now;
      render();
    }
    frame = requestAnimationFrame(tick);
  }

  function sync() {
    cancelAnimationFrame(frame);
    frame = 0;
    last = 0;
    if (destroyed || !visible || document.hidden) return;
    render();
    next = performance.now() + 1000 / 30;
    if (running()) frame = requestAnimationFrame(tick);
  }

  function resize(entries) {
    const rect = entries?.[0].contentRect || host.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    // 仅限制模糊背景的像素预算，文字、卡片和镜像视频仍保持原分辨率。
    const dpr = Math.min(window.devicePixelRatio || 1, 1.5, Math.sqrt(1500000 / (rect.width * rect.height)));
    const width = Math.max(1, Math.round(rect.width * dpr));
    const height = Math.max(1, Math.round(rect.height * dpr));
    if (width === canvas.width && height === canvas.height && next) return;
    if (width !== canvas.width) canvas.width = width;
    if (height !== canvas.height) canvas.height = height;
    gl.viewport(0, 0, width, height);
    gl.uniform2f(sizeLocation, width, height);
    sync();
  }

  const resizeObserver = new ResizeObserver(resize);
  resizeObserver.observe(host);

  const intersection = new IntersectionObserver((entries) => {
    if (visible === entries[0].isIntersecting) return;
    visible = entries[0].isIntersecting;
    sync();
  });
  intersection.observe(host);

  document.addEventListener("visibilitychange", sync);
  reduceMotion.addEventListener("change", sync);

  resize();

  return {
    destroy() {
      destroyed = true;
      cancelAnimationFrame(frame);
      resizeObserver.disconnect();
      intersection.disconnect();
      document.removeEventListener("visibilitychange", sync);
      reduceMotion.removeEventListener("change", sync);
      if (program) gl.deleteProgram(program);
      if (buffer) gl.deleteBuffer(buffer);
      gl.getExtension("WEBGL_lose_context")?.loseContext();
      canvas.remove();
    },
    renderer: "webgl",
  };
}

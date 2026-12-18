// Pixelated Swirling Liquid + CRT Scanlines + Vignette WebGL Background
(() => {
  const canvas = document.createElement('canvas');
  canvas.id = 'ambient-canvas';
  canvas.className = 'ambient-bg';
  document.body.prepend(canvas);

  const gl = canvas.getContext('webgl');
  if (!gl) return; // Falls back cleanly to solid --bg-color

  const vertexShaderSource = `
    attribute vec2 position;
    void main() {
      gl_Position = vec4(position, 0.0, 1.0);
    }
  `;

  const fragmentShaderSource = `
    precision highp float;
    uniform vec2 u_resolution;
    uniform float u_time;

    // Time-of-day palette (base / accent A / accent B), set from JS.
    uniform vec3 color1;
    uniform vec3 color2;
    uniform vec3 color3;

    void main() {
      // 4px pixelation quantization
      float pixelSize = 4.0;
      vec2 fragCoord = floor(gl_FragCoord.xy / pixelSize) * pixelSize;

      vec2 uv = fragCoord / u_resolution.xy;
      vec2 p = uv * 2.0 - 1.0;
      p.x *= u_resolution.x / u_resolution.y;

      float t = u_time * 0.3;

      // Iterative cosine liquid domain warp
      vec2 pos = p;
      for (float i = 1.0; i < 5.0; i++) {
        pos.x += 0.6 / i * cos(i * 2.5 * pos.y + t);
        pos.y += 0.6 / i * cos(i * 1.5 * pos.x + t);
      }

      // 3-color blend damped into midnight base
      vec3 col = mix(color1, color2, sin(pos.x * 2.0 + t) * 0.5 + 0.5);
      col = mix(col, color3, cos(pos.y * 2.0 - t) * 0.5 + 0.5);
      col = mix(color1, col, 0.35);

      // Subtle CRT scanline overlay
      float scanline = sin(gl_FragCoord.y * 1.5) * 0.04;
      col -= scanline;

      // Radial edge vignette
      float vignette = 1.0 - smoothstep(0.5, 1.5, length(p));
      col *= vignette + 0.3;

      gl_FragColor = vec4(col, 1.0);
    }
  `;

  function createShader(type, source) {
    const shader = gl.createShader(type);
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
      console.error(gl.getShaderInfoLog(shader));
      gl.deleteShader(shader);
      return null;
    }
    return shader;
  }

  const vs = createShader(gl.VERTEX_SHADER, vertexShaderSource);
  const fs = createShader(gl.FRAGMENT_SHADER, fragmentShaderSource);
  if (!vs || !fs) return;

  const program = gl.createProgram();
  gl.attachShader(program, vs);
  gl.attachShader(program, fs);
  gl.linkProgram(program);
  gl.useProgram(program);

  const buffer = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
  gl.bufferData(
    gl.ARRAY_BUFFER,
    new Float32Array([-1, -1, 1, -1, -1, 1, -1, 1, 1, -1, 1, 1]),
    gl.STATIC_DRAW
  );

  const posLoc = gl.getAttribLocation(program, 'position');
  gl.enableVertexAttribArray(posLoc);
  gl.vertexAttribPointer(posLoc, 2, gl.FLOAT, false, 0, 0);

  const resLoc = gl.getUniformLocation(program, 'u_resolution');
  const timeLoc = gl.getUniformLocation(program, 'u_time');
  const colorLocs = [
    gl.getUniformLocation(program, 'color1'),
    gl.getUniformLocation(program, 'color2'),
    gl.getUniformLocation(program, 'color3')
  ];

  // ── Time-of-day gradient ─────────────────────────────────────────
  // Keyframes by the visitor's local hour; colours blend smoothly between them.
  // [hour, base, accentA, accentB] as hex. Hour 0 and 24 are identical (wrap).
  // Blue morning -> orange afternoon -> purple night -> black midnight.
  const MIDNIGHT = ['#030407', '#262b40', '#1a3333'];
  const TOD_KEYFRAMES = [
    [0, ...MIDNIGHT],
    [3, ...MIDNIGHT],
    [7, '#0a1428', '#6fa8ff', '#74d4eb'],     // morning: blue sky, cyan
    [11, '#0a1428', '#6fa8ff', '#74d4eb'],
    [13.5, '#1a0f08', '#ff9a4d', '#ffcf70'],  // afternoon: orange, warm gold
    [17, '#1a0f08', '#ff9a4d', '#ffcf70'],
    [19.5, '#120a20', '#b07cff', '#e07cff'],  // night: purple, orchid
    [22, '#120a20', '#b07cff', '#e07cff'],
    [24, ...MIDNIGHT]
  ];

  function hexToRgb(hex) {
    const n = parseInt(hex.slice(1), 16);
    return [((n >> 16) & 255) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255];
  }
  const TOD_RGB = TOD_KEYFRAMES.map(([h, ...cols]) => [h, cols.map(hexToRgb)]);

  // Optional ?tod=HH(.5) override to preview a time of day.
  const todOverride = (() => {
    const raw = new URLSearchParams(window.location.search).get('tod');
    const v = raw === null ? NaN : Number(raw);
    return Number.isFinite(v) ? ((v % 24) + 24) % 24 : null;
  })();

  function localHour() {
    if (todOverride !== null) return todOverride;
    const d = new Date();
    return d.getHours() + d.getMinutes() / 60 + d.getSeconds() / 3600;
  }

  function smooth(t) {
    return t * t * (3 - 2 * t);
  }

  function paletteAt(hour) {
    for (let i = 0; i < TOD_RGB.length - 1; i++) {
      const [h0, c0] = TOD_RGB[i];
      const [h1, c1] = TOD_RGB[i + 1];
      if (hour >= h0 && hour <= h1) {
        const t = h1 > h0 ? smooth((hour - h0) / (h1 - h0)) : 0;
        return c0.map((col, k) => col.map((v, j) => v + (c1[k][j] - v) * t));
      }
    }
    return TOD_RGB[0][1];
  }

  let currentPalette = paletteAt(localHour());
  function refreshPalette() {
    currentPalette = paletteAt(localHour());
    // Keep the solid (shader off) background in step with the gradient base.
    const [r, g, b] = currentPalette[0].map(v => Math.round(v * 255));
    document.documentElement.style.setProperty('--bg-color', `rgb(${r}, ${g}, ${b})`);
  }
  refreshPalette();
  setInterval(() => {
    refreshPalette();
    if (enabled && (prefersReducedMotion || document.hidden)) drawFrame(0);
  }, 60 * 1000);

  function resize() {
    const isMobile = window.innerWidth <= 860;
    const scale = isMobile ? 0.5 : 1.0;
    canvas.width = Math.max(1, Math.floor(window.innerWidth * scale));
    canvas.height = Math.max(1, Math.floor(window.innerHeight * scale));
    canvas.style.width = '100%';
    canvas.style.height = '100%';
    gl.viewport(0, 0, canvas.width, canvas.height);
  }
  window.addEventListener('resize', resize);
  resize();

  const prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  let rafId = null;
  let enabled = localStorage.getItem('hvn_bg_fx') !== 'off';

  function drawFrame(ms) {
    gl.uniform2f(resLoc, canvas.width, canvas.height);
    gl.uniform1f(timeLoc, ms * 0.001);
    for (let k = 0; k < 3; k++) gl.uniform3fv(colorLocs[k], currentPalette[k]);
    gl.drawArrays(gl.TRIANGLES, 0, 6);
  }

  function render(ms) {
    if (!enabled) {
      rafId = null;
      return;
    }
    drawFrame(ms);
    if (!prefersReducedMotion && !document.hidden) {
      rafId = requestAnimationFrame(render);
    } else {
      rafId = null;
    }
  }

  function applyEnabledState() {
    canvas.style.display = enabled ? '' : 'none';
    if (!enabled) {
      if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
      }
      return;
    }
    resize();
    if (prefersReducedMotion) {
      drawFrame(0);
    } else if (!document.hidden && rafId === null) {
      rafId = requestAnimationFrame(render);
    }
  }

  // Copy the current background into a 2D context. The frame is drawn and read
  // in the same task, so the WebGL context does not need preserveDrawingBuffer
  // (which forces an extra buffer copy on every animation frame).
  window.captureAmbientBg = function captureAmbientBg(ctx2d, width, height) {
    if (!enabled || canvas.width === 0 || canvas.height === 0) return false;
    try {
      drawFrame(prefersReducedMotion ? 0 : performance.now());
      ctx2d.drawImage(canvas, 0, 0, width, height);
      return true;
    } catch {
      return false;
    }
  };

  window.setAmbientBgEnabled = function setAmbientBgEnabled(next) {
    enabled = Boolean(next);
    applyEnabledState();
  };

  document.addEventListener('visibilitychange', () => {
    if (enabled && !document.hidden && !prefersReducedMotion && rafId === null) {
      rafId = requestAnimationFrame(render);
    }
  });

  applyEnabledState();
})();

// Pixelated Swirling Liquid + Subtle Spirals + Spatial Time-of-Day Takeover WebGL Background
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

    // Current and next time-of-day palettes + spatial takeover progress [0, 1].
    uniform vec3 u_currBase;
    uniform vec3 u_currA;
    uniform vec3 u_currB;
    uniform vec3 u_nextBase;
    uniform vec3 u_nextA;
    uniform vec3 u_nextB;
    uniform float u_blend;

    void main() {
      // 4px pixelation quantization
      float pixelSize = 4.0;
      vec2 fragCoord = floor(gl_FragCoord.xy / pixelSize) * pixelSize;

      vec2 uv = fragCoord / u_resolution.xy;
      vec2 p = uv * 2.0 - 1.0;
      p.x *= u_resolution.x / u_resolution.y;

      float t = u_time * 0.32;
      float speed = t * 1.15;

      // Gentle Balatro-style swirl + 3 soft paint folds (organic eddies & collisions)
      float len = length(p);
      float ang = -len * 0.75 + sin(speed * 0.22 + len * 0.6) * 0.4 + 0.12 * speed;
      float cs = cos(ang), sn = sin(ang);
      vec2 swirl = mat2(cs, -sn, sn, cs) * p * 0.95;
      vec2 swirl2 = vec2(swirl.x + swirl.y);
      for (int j = 0; j < 3; j++) {
        swirl2 += sin(max(swirl.x, swirl.y)) + swirl;
        swirl += 0.45 * vec2(
          cos(5.1123314 + 0.353 * swirl2.y + speed * 0.131121),
          sin(swirl2.x - 0.113 * speed)
        );
        swirl -= 0.75 * (cos(swirl.x + swirl.y) - sin(swirl.x * 0.711 - swirl.y));
      }

      // Feed the swirled liquid field into the original up/down & side/side wave warp
      vec2 pos = mix(p, swirl * 0.42, 0.42);
      for (float i = 1.0; i < 5.0; i++) {
        pos.x += 0.6 / i * cos(i * 2.5 * pos.y + t);
        pos.y += 0.6 / i * cos(i * 1.5 * pos.x + t);
      }

      // Blend original wave bands with Balatro marbled ribbons
      float paintRes = clamp(length(swirl) * 0.34, 0.0, 1.5);
      float ribbon = clamp(1.0 - 1.4 * abs(0.75 - paintRes), 0.0, 1.0);
      float wx = clamp(sin(pos.x * 2.0 + t) * 0.5 + 0.5, 0.0, 1.0);
      float wy = clamp(cos(pos.y * 2.0 - t) * 0.5 + 0.5, 0.0, 1.0);

      vec3 currCol = mix(u_currBase, u_currA, mix(wx, ribbon, 0.38));
      currCol = mix(currCol, u_currB, wy);
      currCol = mix(u_currBase, currCol, 0.40);

      vec3 nextCol = mix(u_nextBase, u_nextA, mix(wx, ribbon, 0.38));
      nextCol = mix(nextCol, u_nextB, wy);
      nextCol = mix(u_nextBase, nextCol, 0.40);

      // Spatial takeover flows along both the waves and colliding liquid eddies
      float field = clamp(
        0.5 +
        0.28 * sin(pos.x * 1.25 - pos.y * 0.9 + t * 0.35) +
        0.22 * sin(swirl2.x * 0.22 - swirl2.y * 0.16 + paintRes),
        0.0,
        1.0
      );
      float edge = 0.16;
      float threshold = mix(-edge, 1.0 + edge, u_blend);
      float mask = 1.0 - smoothstep(threshold - edge, threshold + edge, field);
      vec3 col = mix(currCol, nextCol, mask);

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
  const currLocs = [
    gl.getUniformLocation(program, 'u_currBase'),
    gl.getUniformLocation(program, 'u_currA'),
    gl.getUniformLocation(program, 'u_currB')
  ];
  const nextLocs = [
    gl.getUniformLocation(program, 'u_nextBase'),
    gl.getUniformLocation(program, 'u_nextA'),
    gl.getUniformLocation(program, 'u_nextB')
  ];
  const blendLoc = gl.getUniformLocation(program, 'u_blend');

  // ── Time-of-day spatial takeover schedule ─────────────────────────
  // [hour, label, base, accentA, accentB]. Hour 0 and 24 wrap identically.
  const TOD_ANCHORS = [
    [0,  'Dark Blue',     '#04091a', '#16316e', '#1e4280'],
    [3,  'Black',         '#020203', '#161824', '#0e131a'],
    [6,  'Blue',          '#0a1428', '#5fa4ff', '#74d4eb'],
    [9,  'Light Green',   '#0a1c13', '#7de68f', '#b2f2a0'],
    [12, 'Yellow',        '#1c1a06', '#ffe45e', '#fff08a'],
    [15, 'Golden Orange', '#1c1106', '#ff9d2e', '#ffc857'],
    [18, 'Red',           '#1d0709', '#f04a4a', '#ff7066'],
    [21, 'Purple',        '#120821', '#a65cff', '#d270ff'],
    [24, 'Dark Blue',     '#04091a', '#16316e', '#1e4280']
  ];

  function hexToRgb(hex) {
    const n = parseInt(hex.slice(1), 16);
    return [((n >> 16) & 255) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255];
  }
  const TOD_RGB = TOD_ANCHORS.map(([h, label, ...cols]) => ({
    h,
    label,
    cols: cols.map(hexToRgb)
  }));

  function wrapHour(h) {
    return ((h % 24) + 24) % 24;
  }

  // Optional ?tod=HH(.5) override to preview a time of day.
  let todOverride = (() => {
    const raw = new URLSearchParams(window.location.search).get('tod');
    const v = raw === null ? NaN : Number(raw);
    return Number.isFinite(v) ? wrapHour(v) : null;
  })();

  function localHour() {
    if (todOverride !== null) return todOverride;
    const d = new Date();
    return d.getHours() + d.getMinutes() / 60 + d.getSeconds() / 3600;
  }

  function segmentAt(hour) {
    const h = wrapHour(hour);
    for (let i = 0; i < TOD_RGB.length - 1; i++) {
      const a = TOD_RGB[i];
      const b = TOD_RGB[i + 1];
      if (h >= a.h && h < b.h) {
        return {
          hour: h,
          curr: a.cols,
          next: b.cols,
          currLabel: a.label,
          nextLabel: b.label,
          currHour: a.h,
          nextHour: b.h % 24,
          blend: (h - a.h) / (b.h - a.h)
        };
      }
    }
    const a = TOD_RGB[0];
    const b = TOD_RGB[1];
    return {
      hour: h,
      curr: a.cols,
      next: b.cols,
      currLabel: a.label,
      nextLabel: b.label,
      currHour: a.h,
      nextHour: b.h % 24,
      blend: 0
    };
  }

  let currentSeg = segmentAt(localHour());
  function refreshPalette() {
    currentSeg = segmentAt(localHour());
    // Keep the solid (shader off) background in step with the base takeover.
    const r = Math.round((currentSeg.curr[0][0] + (currentSeg.next[0][0] - currentSeg.curr[0][0]) * currentSeg.blend) * 255);
    const g = Math.round((currentSeg.curr[0][1] + (currentSeg.next[0][1] - currentSeg.curr[0][1]) * currentSeg.blend) * 255);
    const b = Math.round((currentSeg.curr[0][2] + (currentSeg.next[0][2] - currentSeg.curr[0][2]) * currentSeg.blend) * 255);
    document.documentElement.style.setProperty('--bg-color', `rgb(${r}, ${g}, ${b})`);
  }
  refreshPalette();
  setInterval(() => {
    refreshPalette();
    if (enabled && (prefersReducedMotion || document.hidden)) drawFrame();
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
  let animTimeSec = 0;
  let animTimeScale = 1;
  let lastFrameMs = null;

  function drawFrame() {
    gl.uniform2f(resLoc, canvas.width, canvas.height);
    gl.uniform1f(timeLoc, animTimeSec);
    for (let k = 0; k < 3; k++) {
      gl.uniform3fv(currLocs[k], currentSeg.curr[k]);
      gl.uniform3fv(nextLocs[k], currentSeg.next[k]);
    }
    gl.uniform1f(blendLoc, currentSeg.blend);
    gl.drawArrays(gl.TRIANGLES, 0, 6);
  }

  function render(ms) {
    if (!enabled) {
      rafId = null;
      lastFrameMs = null;
      return;
    }
    if (lastFrameMs === null) {
      lastFrameMs = ms;
    } else if (ms >= lastFrameMs) {
      const dt = Math.min(0.1, (ms - lastFrameMs) / 1000);
      animTimeSec += dt * animTimeScale;
      lastFrameMs = ms;
    }
    drawFrame();
    if (!prefersReducedMotion && !document.hidden) {
      rafId = requestAnimationFrame(render);
    } else {
      rafId = null;
      lastFrameMs = null;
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
      drawFrame();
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
      drawFrame();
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

  // Lightweight preview hook used by local animation demos (no production impact).
  window.ambientBgDebug = {
    setHour(h) {
      const v = Number(h);
      if (!Number.isFinite(v)) return;
      todOverride = wrapHour(v);
      refreshPalette();
      if (enabled && (prefersReducedMotion || document.hidden)) drawFrame();
    },
    clearHour() {
      todOverride = null;
      refreshPalette();
      if (enabled && (prefersReducedMotion || document.hidden)) drawFrame();
    },
    setTimeScale(scale) {
      const v = Number(scale);
      if (!Number.isFinite(v) || v < 0) return;
      animTimeScale = v;
    },
    getState() {
      return {
        hour: currentSeg.hour,
        currLabel: currentSeg.currLabel,
        nextLabel: currentSeg.nextLabel,
        currHour: currentSeg.currHour,
        nextHour: currentSeg.nextHour,
        blend: currentSeg.blend,
        timeScale: animTimeScale,
        anchors: TOD_ANCHORS.slice(0, -1).map(([h, label, base, a, b]) => ({ h, label, base, a, b }))
      };
    }
  };

  document.addEventListener('visibilitychange', () => {
    if (enabled && !document.hidden && !prefersReducedMotion && rafId === null) {
      lastFrameMs = null;
      rafId = requestAnimationFrame(render);
    }
  });

  applyEnabledState();
})();

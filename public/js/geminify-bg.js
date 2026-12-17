// Subtle random background Geminify pixel-morph easter egg
// Scatters pixels across the full viewport (no square box), swirls them into the
// 4-color Gemini star behind the glass UI, holds, and dissolves back out.
// Triggered randomly on page load (1.5% chance), via ?geminify=1, or window.triggerGeminifyBg().
(() => {
  const TRIGGER_CHANCE = 0.015;
  const GRID_SIZE = 72;
  const TARGET_OPACITY = 0.48;

  const GEMINI_SVG =
    'data:image/svg+xml;charset=utf-8,' +
    encodeURIComponent(
      `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000" width="512" height="512">
        <defs>
          <clipPath id="gClip">
            <path d="M 495 18 Q 500 2 505 18 C 590 290, 710 410, 982 495 Q 998 500 982 505 C 710 590, 590 710, 505 982 Q 500 998 495 982 C 410 710, 290 590, 18 505 Q 2 500 18 495 C 290 410, 410 290, 495 18 Z"/>
          </clipPath>
          <linearGradient id="bBlue" x1="20%" y1="15%" x2="95%" y2="55%">
            <stop offset="0%" stop-color="#4B8DF8"/>
            <stop offset="55%" stop-color="#2E7AF6"/>
            <stop offset="100%" stop-color="#6AA6FB"/>
          </linearGradient>
          <radialGradient id="tRed" cx="47%" cy="10%" r="48%" fx="48%" fy="6%">
            <stop offset="0%" stop-color="#EE6C7F" stop-opacity="1"/>
            <stop offset="32%" stop-color="#EA4335" stop-opacity="0.98"/>
            <stop offset="68%" stop-color="#EA4335" stop-opacity="0.45"/>
            <stop offset="100%" stop-color="#EA4335" stop-opacity="0"/>
          </radialGradient>
          <radialGradient id="lYel" cx="10%" cy="49%" r="48%" fx="6%" fy="50%">
            <stop offset="0%" stop-color="#E5C736" stop-opacity="1"/>
            <stop offset="30%" stop-color="#F6B01A" stop-opacity="0.98"/>
            <stop offset="62%" stop-color="#F3922B" stop-opacity="0.55"/>
            <stop offset="100%" stop-color="#F3922B" stop-opacity="0"/>
          </radialGradient>
          <radialGradient id="bGrn" cx="46%" cy="90%" r="48%" fx="48%" fy="94%">
            <stop offset="0%" stop-color="#5FD195" stop-opacity="1"/>
            <stop offset="32%" stop-color="#34A853" stop-opacity="0.98"/>
            <stop offset="66%" stop-color="#48B85C" stop-opacity="0.45"/>
            <stop offset="100%" stop-color="#34A853" stop-opacity="0"/>
          </radialGradient>
          <radialGradient id="lBrg" cx="28%" cy="68%" r="30%">
            <stop offset="0%" stop-color="#9BD34A" stop-opacity="0.82"/>
            <stop offset="100%" stop-color="#9BD34A" stop-opacity="0"/>
          </radialGradient>
          <radialGradient id="trBl" cx="72%" cy="48%" r="44%">
            <stop offset="0%" stop-color="#2D7CF6" stop-opacity="0.85"/>
            <stop offset="65%" stop-color="#4E8FF8" stop-opacity="0.4"/>
            <stop offset="100%" stop-color="#4E8FF8" stop-opacity="0"/>
          </radialGradient>
        </defs>
        <g clip-path="url(#gClip)">
          <rect width="1000" height="1000" fill="url(#bBlue)"/>
          <rect width="1000" height="1000" fill="url(#tRed)"/>
          <rect width="1000" height="1000" fill="url(#bGrn)"/>
          <rect width="1000" height="1000" fill="url(#lYel)"/>
          <rect width="1000" height="1000" fill="url(#lBrg)"/>
          <rect width="1000" height="1000" fill="url(#trBl)"/>
        </g>
      </svg>`
    );

  function loadImage(src) {
    return new Promise((resolve, reject) => {
      const img = new Image();
      img.onload = () => resolve(img);
      img.onerror = reject;
      img.src = src;
    });
  }

  function easeInOutCubic(x) {
    return x < 0.5 ? 4 * x * x * x : 1 - Math.pow(-2 * x + 2, 3) / 2;
  }

  let activeCleanup = null;

  async function runGeminifyBackground(customOpts) {
    if (activeCleanup) activeCleanup();

    const opts = Object.assign(
      {
        grid: GRID_SIZE,
        opacity: TARGET_OPACITY,
        durationMs: 2800,
        holdMs: 1700,
        pingPong: true,
      },
      customOpts || {}
    );

    const N = opts.grid;
    const count = N * N;

    let targetImg;
    try {
      targetImg = await loadImage(GEMINI_SVG);
    } catch {
      return null;
    }

    // Full-viewport canvas so pixels swirl in from across the entire background (no square box)
    const vw = Math.max(320, window.innerWidth);
    const vh = Math.max(320, window.innerHeight);
    const starBox = Math.min(vw, vh) * 0.62;
    const starLeft = (vw - starBox) * 0.5;
    const starTop = (vh - starBox) * 0.5;

    // Sample N*N target pixels strictly inside the transparent Gemini star
    let M = Math.ceil(N * 1.84);
    let opaque = [];
    let tRaw = null;
    while (M <= 260) {
      const tOff = document.createElement('canvas');
      tOff.width = M;
      tOff.height = M;
      const tCtx = tOff.getContext('2d', { willReadFrequently: true });
      tCtx.clearRect(0, 0, M, M);
      tCtx.drawImage(targetImg, 0, 0, M, M);
      tRaw = tCtx.getImageData(0, 0, M, M).data;
      opaque = [];
      for (let i = 0; i < M * M; i++) {
        if (tRaw[i * 4 + 3] >= 170) opaque.push(i);
      }
      if (opaque.length >= count) break;
      M += 4;
    }

    const txArr = new Float32Array(count);
    const tyArr = new Float32Array(count);
    const pR = new Uint8Array(count);
    const pG = new Uint8Array(count);
    const pB = new Uint8Array(count);
    const scaleM = starBox / M;
    const halfM = scaleM * 0.5;

    for (let i = 0; i < count; i++) {
      const pick = opaque[Math.min(opaque.length - 1, Math.floor((i * opaque.length) / count))];
      txArr[i] = starLeft + (pick % M) * scaleM + halfM;
      tyArr[i] = starTop + ((pick / M) | 0) * scaleM + halfM;
      const so = pick * 4;
      pR[i] = tRaw[so];
      pG[i] = tRaw[so + 1];
      pB[i] = tRaw[so + 2];
    }

    // Scatter starting positions organically across the entire viewport (with subtle radial ring)
    const sxArr = new Float32Array(count);
    const syArr = new Float32Array(count);
    const arcXArr = new Float32Array(count);
    const arcYArr = new Float32Array(count);
    const delayArr = new Float32Array(count);

    let seed = ((Date.now() & 0xffffffff) ^ 0x9e3779b9) || 123456789;
    const rand = () => {
      seed ^= seed << 13;
      seed ^= seed >>> 17;
      seed ^= seed << 5;
      return (seed >>> 0) / 4294967296;
    };

    const cx = vw * 0.5;
    const cy = vh * 0.5;

    for (let i = 0; i < count; i++) {
      const sx = rand() * vw;
      const sy = rand() * vh;
      sxArr[i] = sx;
      syArr[i] = sy;

      const dx = txArr[i] - sx;
      const dy = tyArr[i] - sy;
      const dist = Math.hypot(dx, dy) + 0.001;
      const cross = (sx - cx) * dy - (sy - cy) * dx;
      const sign = cross >= 0 ? 1 : -1;
      const mag = Math.min(dist * 0.32, 130) * (0.6 + 0.4 * rand());
      arcXArr[i] = (-dy / dist) * mag * sign;
      arcYArr[i] = (dx / dist) * mag * sign;
      delayArr[i] = rand();
    }

    const canvas = document.createElement('canvas');
    canvas.id = 'geminify-bg-canvas';
    canvas.className = 'geminify-bg-canvas';
    canvas.width = vw;
    canvas.height = vh;
    canvas.setAttribute('aria-hidden', 'true');
    document.body.appendChild(canvas);

    const gl =
      canvas.getContext('webgl', { alpha: true, antialias: false, premultipliedAlpha: false }) ||
      canvas.getContext('experimental-webgl', { alpha: true, antialias: false, premultipliedAlpha: false });
    const ctx2d = gl ? null : canvas.getContext('2d', { alpha: true });

    const tileStart = Math.max(2.5, (starBox / M) * 0.8);
    const tileEnd = (starBox / M) * 1.32 + 0.75;

    let glLoc = null;
    if (gl) {
      const vs = gl.createShader(gl.VERTEX_SHADER);
      gl.shaderSource(vs, `
        attribute vec2 aStart;
        attribute vec2 aEnd;
        attribute vec2 aArc;
        attribute float aDelay;
        attribute vec3 aColor;
        uniform float uProgress;
        uniform vec2 uViewport;
        uniform float uPointSize;
        varying vec3 vColor;
        varying float vAlpha;
        float ease(float x) {
          return x < 0.5 ? 4.0 * x * x * x : 1.0 - pow(-2.0 * x + 2.0, 3.0) / 2.0;
        }
        void main() {
          float lt = clamp((uProgress - aDelay * 0.22) / 0.78, 0.0, 1.0);
          float e = ease(lt);
          vec2 pos = mix(aStart, aEnd, e) + aArc * sin(3.14159265 * e);
          vec2 clip = (pos / uViewport) * 2.0 - 1.0;
          gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
          gl_PointSize = uPointSize;
          vColor = aColor;
          // Fade particles in smoothly as they coalesce from the background
          vAlpha = smoothstep(0.0, 0.22, uProgress);
        }
      `);
      gl.compileShader(vs);

      const fs = gl.createShader(gl.FRAGMENT_SHADER);
      gl.shaderSource(fs, `
        precision mediump float;
        varying vec3 vColor;
        varying float vAlpha;
        void main() { gl_FragColor = vec4(vColor, vAlpha); }
      `);
      gl.compileShader(fs);

      const prog = gl.createProgram();
      gl.attachShader(prog, vs);
      gl.attachShader(prog, fs);
      gl.linkProgram(prog);
      gl.useProgram(prog);

      const stride = 10;
      const verts = new Float32Array(count * stride);
      for (let i = 0; i < count; i++) {
        const o = i * stride;
        verts[o] = sxArr[i];
        verts[o + 1] = syArr[i];
        verts[o + 2] = txArr[i];
        verts[o + 3] = tyArr[i];
        verts[o + 4] = arcXArr[i];
        verts[o + 5] = arcYArr[i];
        verts[o + 6] = delayArr[i];
        verts[o + 7] = pR[i] / 255;
        verts[o + 8] = pG[i] / 255;
        verts[o + 9] = pB[i] / 255;
      }

      const buf = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, buf);
      gl.bufferData(gl.ARRAY_BUFFER, verts, gl.STATIC_DRAW);
      const B = stride * 4;
      const bind = (name, size, offset) => {
        const loc = gl.getAttribLocation(prog, name);
        gl.enableVertexAttribArray(loc);
        gl.vertexAttribPointer(loc, size, gl.FLOAT, false, B, offset);
      };
      bind('aStart', 2, 0);
      bind('aEnd', 2, 8);
      bind('aArc', 2, 16);
      bind('aDelay', 1, 24);
      bind('aColor', 3, 28);

      gl.enable(gl.BLEND);
      gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);

      glLoc = {
        uProgress: gl.getUniformLocation(prog, 'uProgress'),
        uViewport: gl.getUniformLocation(prog, 'uViewport'),
        uPointSize: gl.getUniformLocation(prog, 'uPointSize'),
      };
      gl.viewport(0, 0, vw, vh);
    }

    function draw(t) {
      const drawSize = tileStart + (tileEnd - tileStart) * easeInOutCubic(t);
      if (gl && glLoc) {
        gl.clearColor(0, 0, 0, 0);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.uniform1f(glLoc.uProgress, t);
        gl.uniform2f(glLoc.uViewport, vw, vh);
        gl.uniform1f(glLoc.uPointSize, drawSize);
        gl.drawArrays(gl.POINTS, 0, count);
      } else if (ctx2d) {
        ctx2d.clearRect(0, 0, vw, vh);
        ctx2d.globalAlpha = Math.min(1, t / 0.22);
        const halfDraw = drawSize * 0.5;
        for (let i = 0; i < count; i++) {
          const lt = Math.max(0, Math.min(1, (t - delayArr[i] * 0.22) / 0.78));
          const e = easeInOutCubic(lt);
          const inv = 1 - e;
          const arc = Math.sin(Math.PI * e);
          const x = sxArr[i] * inv + txArr[i] * e + arcXArr[i] * arc;
          const y = syArr[i] * inv + tyArr[i] * e + arcYArr[i] * arc;
          ctx2d.fillStyle = `rgb(${pR[i]},${pG[i]},${pB[i]})`;
          ctx2d.fillRect(x - halfDraw, y - halfDraw, drawSize, drawSize);
        }
      }
    }

    let progress = 0;
    let dir = 1;
    let hold = 0;
    let last = 0;
    let stopped = false;
    let rafId = null;

    function destroy() {
      if (stopped) return;
      stopped = true;
      if (rafId) cancelAnimationFrame(rafId);
      canvas.style.opacity = '0';
      setTimeout(() => canvas.remove(), 850);
      if (activeCleanup === destroy) activeCleanup = null;
    }
    activeCleanup = destroy;

    function step(now) {
      if (stopped) return;
      if (document.hidden) {
        last = now;
        rafId = requestAnimationFrame(step);
        return;
      }
      if (!last) last = now;
      const dt = Math.min(50, now - last);
      last = now;

      if (hold > 0) {
        hold -= dt;
      } else {
        progress += (dt / opts.durationMs) * dir;
        if (dir > 0 && progress >= 1) {
          progress = 1;
          if (opts.pingPong) {
            dir = -1;
            hold = opts.holdMs;
          } else {
            draw(1);
            setTimeout(destroy, opts.holdMs);
            return;
          }
        } else if (dir < 0 && progress <= 0) {
          progress = 0;
          draw(0);
          destroy();
          return;
        }
      }
      draw(progress);
      rafId = requestAnimationFrame(step);
    }

    draw(0);
    requestAnimationFrame(() => {
      canvas.style.opacity = String(opts.opacity);
    });
    rafId = requestAnimationFrame(step);
    return destroy;
  }

  window.triggerGeminifyBg = runGeminifyBackground;

  const prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const bgFxEnabled = localStorage.getItem('hvn_bg_fx') !== 'off';
  const forceTrigger = new URLSearchParams(window.location.search).get('geminify') === '1';

  if (!prefersReducedMotion && (forceTrigger || (bgFxEnabled && Math.random() < TRIGGER_CHANCE))) {
    const delay = forceTrigger ? 150 : 900;
    setTimeout(() => {
      runGeminifyBackground();
    }, delay);
  }
})();

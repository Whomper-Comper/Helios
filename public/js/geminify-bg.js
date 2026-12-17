// Subtle random background Geminify pixel-morph easter egg
// Renders a transparent, star-only pixel rearrangement into the 4-color Gemini logo
// behind the glass UI (100% self-contained & CSP-safe).
// Triggered randomly on page load (1.5% chance), via ?geminify=1, or window.triggerGeminifyBg().
(() => {
  const TRIGGER_CHANCE = 0.015;
  const GRID_SIZE = 64;
  const CANVAS_RES = 512;
  const TARGET_OPACITY = 0.42;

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

  // Generate a vibrant Helios-themed source graphic (aurora bands + shield emblem)
  // so every pixel rearranges vividly into all 4 colors of the Gemini star.
  function buildHeliosSource(size) {
    const c = document.createElement('canvas');
    c.width = size;
    c.height = size;
    const g = c.getContext('2d');

    const grad = g.createLinearGradient(0, 0, size, size);
    grad.addColorStop(0, '#3b82f6');
    grad.addColorStop(0.28, '#9face6');
    grad.addColorStop(0.55, '#ef4444');
    grad.addColorStop(0.78, '#fbbf24');
    grad.addColorStop(1, '#34d399');
    g.fillStyle = grad;
    g.fillRect(0, 0, size, size);

    // Subtle geometric aurora rings
    const rad = g.createRadialGradient(size * 0.65, size * 0.35, 16, size * 0.5, size * 0.5, size * 0.52);
    rad.addColorStop(0, 'rgba(116, 235, 213, 0.9)');
    rad.addColorStop(0.5, 'rgba(59, 130, 246, 0.5)');
    rad.addColorStop(1, 'rgba(11, 13, 23, 0)');
    g.fillStyle = rad;
    g.fillRect(0, 0, size, size);

    // Stylized HvN shield silhouette in warm gold/coral
    g.save();
    g.translate(size * 0.5, size * 0.5);
    g.scale(size / 32, size / 32);
    g.beginPath();
    g.moveTo(0, -10);
    g.lineTo(9, -5);
    g.lineTo(9, 1);
    g.quadraticCurveTo(9, 8, 0, 12);
    g.quadraticCurveTo(-9, 8, -9, 1);
    g.lineTo(-9, -5);
    g.closePath();
    const shieldGrad = g.createLinearGradient(-9, -10, 9, 12);
    shieldGrad.addColorStop(0, '#f43f5e');
    shieldGrad.addColorStop(0.5, '#fbbf24');
    shieldGrad.addColorStop(1, '#34d399');
    g.fillStyle = shieldGrad;
    g.fill();
    g.restore();

    return c;
  }

  function colorCost(r1, g1, b1, r2, g2, b2) {
    const dr = r1 - r2;
    const dg = g1 - g2;
    const db = b1 - b2;
    return 2 * dr * dr + 4 * dg * dg + 3 * db * db;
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
        durationMs: 3000,
        holdMs: 1600,
        pingPong: true,
        motion: 'swirl',
      },
      customOpts || {}
    );

    const N = opts.grid;
    const count = N * N;
    const W = CANVAS_RES;

    let targetImg;
    try {
      targetImg = await loadImage(GEMINI_SVG);
    } catch {
      return null;
    }

    const srcCanvas = buildHeliosSource(W);
    const sOff = document.createElement('canvas');
    sOff.width = N;
    sOff.height = N;
    const sCtx = sOff.getContext('2d', { willReadFrequently: true });
    sCtx.drawImage(srcCanvas, 0, 0, N, N);
    const srcData = sCtx.getImageData(0, 0, N, N).data;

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

    const tgtData = new Uint8ClampedArray(count * 4);
    const txArr = new Float32Array(count);
    const tyArr = new Float32Array(count);
    const scaleM = W / M;
    const halfM = scaleM * 0.5;

    for (let i = 0; i < count; i++) {
      const pick = opaque[Math.min(opaque.length - 1, Math.floor((i * opaque.length) / count))];
      txArr[i] = (pick % M) * scaleM + halfM;
      tyArr[i] = ((pick / M) | 0) * scaleM + halfM;
      const so = pick * 4;
      const d = i * 4;
      tgtData[d] = tRaw[so];
      tgtData[d + 1] = tRaw[so + 1];
      tgtData[d + 2] = tRaw[so + 2];
      tgtData[d + 3] = 255;
    }

    // Luminance-sorted initial bijection
    const srcIdx = new Int32Array(count);
    const tgtIdx = new Int32Array(count);
    const srcKey = new Float32Array(count);
    const tgtKey = new Float32Array(count);
    for (let i = 0; i < count; i++) {
      srcIdx[i] = i;
      tgtIdx[i] = i;
      const o = i * 4;
      srcKey[i] = 0.299 * srcData[o] + 0.587 * srcData[o + 1] + 0.114 * srcData[o + 2];
      tgtKey[i] = 0.299 * tgtData[o] + 0.587 * tgtData[o + 1] + 0.114 * tgtData[o + 2];
    }
    srcIdx.sort((a, b) => srcKey[a] - srcKey[b]);
    tgtIdx.sort((a, b) => tgtKey[a] - tgtKey[b]);

    const assign = new Int32Array(count);
    for (let i = 0; i < count; i++) assign[tgtIdx[i]] = srcIdx[i];

    // Fast 2-opt optimal transport refinement
    const spatialWeight = 18.0 * (64 / N) * (64 / N);
    const invScale = N / W;
    let seed = ((Date.now() & 0xffffffff) ^ 0x9e3779b9) || 123456789;
    const iters = 260000;
    for (let it = 0; it < iters; it++) {
      seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5;
      const t1 = (seed >>> 0) % count;
      seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5;
      const t2 = (seed >>> 0) % count;
      if (t1 === t2) continue;

      const s1 = assign[t1], s2 = assign[t2];
      const t1o = t1 * 4, t2o = t2 * 4, s1o = s1 * 4, s2o = s2 * 4;
      const t1x = txArr[t1] * invScale, t1y = tyArr[t1] * invScale;
      const t2x = txArr[t2] * invScale, t2y = tyArr[t2] * invScale;
      const s1x = s1 % N, s1y = (s1 / N) | 0;
      const s2x = s2 % N, s2y = (s2 / N) | 0;

      const c11 = colorCost(srcData[s1o], srcData[s1o + 1], srcData[s1o + 2], tgtData[t1o], tgtData[t1o + 1], tgtData[t1o + 2]) +
        spatialWeight * ((s1x - t1x) * (s1x - t1x) + (s1y - t1y) * (s1y - t1y));
      const c22 = colorCost(srcData[s2o], srcData[s2o + 1], srcData[s2o + 2], tgtData[t2o], tgtData[t2o + 1], tgtData[t2o + 2]) +
        spatialWeight * ((s2x - t2x) * (s2x - t2x) + (s2y - t2y) * (s2y - t2y));
      const c12 = colorCost(srcData[s1o], srcData[s1o + 1], srcData[s1o + 2], tgtData[t2o], tgtData[t2o + 1], tgtData[t2o + 2]) +
        spatialWeight * ((s1x - t2x) * (s1x - t2x) + (s1y - t2y) * (s1y - t2y));
      const c21 = colorCost(srcData[s2o], srcData[s2o + 1], srcData[s2o + 2], tgtData[t1o], tgtData[t1o + 1], tgtData[t1o + 2]) +
        spatialWeight * ((s2x - t1x) * (s2x - t1x) + (s2y - t1y) * (s2y - t1y));

      if (c12 + c21 < c11 + c22) {
        assign[t1] = s2;
        assign[t2] = s1;
      }
    }

    // Mount transparent canvas behind .app-container and above #ambient-canvas
    const canvas = document.createElement('canvas');
    canvas.id = 'geminify-bg-canvas';
    canvas.className = 'geminify-bg-canvas';
    canvas.width = W;
    canvas.height = W;
    canvas.setAttribute('aria-hidden', 'true');
    document.body.appendChild(canvas);

    const gl =
      canvas.getContext('webgl', { alpha: true, antialias: false, premultipliedAlpha: false }) ||
      canvas.getContext('experimental-webgl', { alpha: true, antialias: false, premultipliedAlpha: false });
    const ctx2d = gl ? null : canvas.getContext('2d', { alpha: true });

    const scale = W / N;
    const half = scale * 0.5;
    const cx = W * 0.5;
    const cy = W * 0.5;
    const tileStart = W / N + 0.9;
    const tileEnd = (W / M) * 1.28 + 0.75;

    let glLoc = null;
    let pStartX, pStartY, pArcX, pArcY, pDelay, pColors;

    if (gl) {
      const vs = gl.createShader(gl.VERTEX_SHADER);
      gl.shaderSource(vs, `
        attribute vec2 aStart;
        attribute vec2 aEnd;
        attribute vec2 aArc;
        attribute float aDelay;
        attribute vec3 aColor;
        uniform float uProgress;
        uniform float uCanvasSize;
        uniform float uPointSize;
        varying vec3 vColor;
        float ease(float x) {
          return x < 0.5 ? 4.0 * x * x * x : 1.0 - pow(-2.0 * x + 2.0, 3.0) / 2.0;
        }
        void main() {
          float lt = clamp((uProgress - aDelay * 0.18) / 0.82, 0.0, 1.0);
          float e = ease(lt);
          vec2 pos = mix(aStart, aEnd, e) + aArc * sin(3.14159265 * e);
          vec2 clip = (pos / uCanvasSize) * 2.0 - 1.0;
          gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
          gl_PointSize = uPointSize;
          vColor = aColor;
        }
      `);
      gl.compileShader(vs);

      const fs = gl.createShader(gl.FRAGMENT_SHADER);
      gl.shaderSource(fs, `
        precision mediump float;
        varying vec3 vColor;
        void main() { gl_FragColor = vec4(vColor, 1.0); }
      `);
      gl.compileShader(fs);

      const prog = gl.createProgram();
      gl.attachShader(prog, vs);
      gl.attachShader(prog, fs);
      gl.linkProgram(prog);
      gl.useProgram(prog);

      const stride = 10;
      const verts = new Float32Array(count * stride);
      for (let t = 0; t < count; t++) {
        const s = assign[t];
        const sx = (s % N) * scale + half;
        const sy = ((s / N) | 0) * scale + half;
        const tx = txArr[t], ty = tyArr[t];
        const dx = tx - sx, dy = ty - sy;
        const dist = Math.hypot(dx, dy) + 0.001;
        const sign = (sx - cx) * dy - (sy - cy) * dx >= 0 ? 1 : -1;
        const mag = Math.min(dist * 0.34, 90);
        const so = s * 4;
        const o = t * stride;
        verts[o] = sx;
        verts[o + 1] = sy;
        verts[o + 2] = tx;
        verts[o + 3] = ty;
        verts[o + 4] = (-dy / dist) * mag * sign;
        verts[o + 5] = (dx / dist) * mag * sign;
        verts[o + 6] = ((s % N) + ((s / N) | 0)) / (2 * N);
        verts[o + 7] = srcData[so] / 255;
        verts[o + 8] = srcData[so + 1] / 255;
        verts[o + 9] = srcData[so + 2] / 255;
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

      glLoc = {
        uProgress: gl.getUniformLocation(prog, 'uProgress'),
        uCanvasSize: gl.getUniformLocation(prog, 'uCanvasSize'),
        uPointSize: gl.getUniformLocation(prog, 'uPointSize'),
      };
      gl.viewport(0, 0, W, W);
    } else {
      pStartX = new Float32Array(count);
      pStartY = new Float32Array(count);
      pArcX = new Float32Array(count);
      pArcY = new Float32Array(count);
      pDelay = new Float32Array(count);
      pColors = new Array(count);
      for (let t = 0; t < count; t++) {
        const s = assign[t];
        const sx = (s % N) * scale + half;
        const sy = ((s / N) | 0) * scale + half;
        const tx = txArr[t], ty = tyArr[t];
        const dx = tx - sx, dy = ty - sy;
        const dist = Math.hypot(dx, dy) + 0.001;
        const sign = (sx - cx) * dy - (sy - cy) * dx >= 0 ? 1 : -1;
        const mag = Math.min(dist * 0.34, 90);
        const so = s * 4;
        pStartX[t] = sx;
        pStartY[t] = sy;
        pArcX[t] = (-dy / dist) * mag * sign;
        pArcY[t] = (dx / dist) * mag * sign;
        pDelay[t] = ((s % N) + ((s / N) | 0)) / (2 * N);
        pColors[t] = `rgb(${srcData[so]},${srcData[so + 1]},${srcData[so + 2]})`;
      }
    }

    function draw(t) {
      const drawSize = tileStart + (tileEnd - tileStart) * easeInOutCubic(t);
      if (gl && glLoc) {
        gl.clearColor(0, 0, 0, 0);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.uniform1f(glLoc.uProgress, t);
        gl.uniform1f(glLoc.uCanvasSize, W);
        gl.uniform1f(glLoc.uPointSize, drawSize);
        gl.drawArrays(gl.POINTS, 0, count);
      } else if (ctx2d) {
        ctx2d.clearRect(0, 0, W, W);
        const halfDraw = drawSize * 0.5;
        for (let i = 0; i < count; i++) {
          const lt = Math.max(0, Math.min(1, (t - pDelay[i] * 0.18) / 0.82));
          const e = easeInOutCubic(lt);
          const inv = 1 - e;
          const arc = Math.sin(Math.PI * e);
          const x = pStartX[i] * inv + txArr[i] * e + pArcX[i] * arc;
          const y = pStartY[i] * inv + tyArr[i] * e + pArcY[i] * arc;
          ctx2d.fillStyle = pColors[i];
          ctx2d.fillRect(x - halfDraw, y - halfDraw, drawSize, drawSize);
        }
      }
    }

    let progress = 0;
    let dir = 1;
    let hold = 450;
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
        if (progress >= 1) {
          progress = 1;
          if (opts.pingPong) {
            dir = -1;
            hold = opts.holdMs;
          } else {
            draw(1);
            setTimeout(destroy, opts.holdMs);
            return;
          }
        } else if (progress <= 0) {
          progress = 0;
          draw(0);
          setTimeout(destroy, 350);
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
    const delay = forceTrigger ? 150 : 1200;
    setTimeout(() => {
      runGeminifyBackground();
    }, delay);
  }
})();

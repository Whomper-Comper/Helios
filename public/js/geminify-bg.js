// Random background Geminify easter egg:
// Captures the live #ambient-canvas background pixels, rips/eats them across the entire
// viewport leaving dark void behind, swirls them into the 4-color Gemini logo, holds,
// and releases them back into the background.
// Triggered randomly on page load (1.5% chance), via ?geminify=1, or window.triggerGeminifyBg().
(() => {
  const TRIGGER_CHANCE = 0.015;
  const TARGET_PARTICLES = 5400;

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

  function colorCost(r1, g1, b1, r2, g2, b2) {
    const dr = r1 - r2;
    const dg = g1 - g2;
    const db = b1 - b2;
    return 2 * dr * dr + 4 * dg * dg + 3 * db * db;
  }

  function easeInOutCubic(x) {
    return x < 0.5 ? 4 * x * x * x : 1 - Math.pow(-2 * x + 2, 3) / 2;
  }

  // Resolve any CSS color (hex, rgb/rgba, oklab, CSS var) to [r, g, b]
  function resolveCssRgb(colorStr, fallback) {
    if (!colorStr) return fallback;
    try {
      const c = document.createElement('canvas');
      c.width = 1;
      c.height = 1;
      const g = c.getContext('2d', { willReadFrequently: true });
      g.fillStyle = `rgb(${fallback[0]},${fallback[1]},${fallback[2]})`;
      g.fillRect(0, 0, 1, 1);
      g.fillStyle = colorStr;
      g.fillRect(0, 0, 1, 1);
      const d = g.getImageData(0, 0, 1, 1).data;
      return [d[0], d[1], d[2]];
    } catch {
      return fallback;
    }
  }

  // Reconstruct the live CSS background (gradient / grid / solid) using active theme variables
  function paintActualCssBackground(ctx, cols, rows, vw, vh) {
    const rootStyle = getComputedStyle(document.documentElement);
    const bodyStyle = getComputedStyle(document.body);
    const bgMode = document.documentElement.dataset.bgMode || 'solid';

    const bgRgb = resolveCssRgb(
      rootStyle.getPropertyValue('--bg-color').trim() || bodyStyle.backgroundColor,
      [11, 13, 23]
    );
    const cardRgb = resolveCssRgb(
      rootStyle.getPropertyValue('--card-bg-solid').trim(),
      bgRgb
    );
    const acc1Rgb = resolveCssRgb(
      rootStyle.getPropertyValue('--accent-blue').trim(),
      [116, 235, 213]
    );
    const acc2Rgb = resolveCssRgb(
      rootStyle.getPropertyValue('--accent-purp').trim(),
      [159, 172, 230]
    );

    const toRgb = (c, a = 1) =>
      a < 1 ? `rgba(${c[0]},${c[1]},${c[2]},${a})` : `rgb(${c[0]},${c[1]},${c[2]})`;

    if (bgMode === 'gradient') {
      const angleDeg = parseFloat(rootStyle.getPropertyValue('--bg-gradient-angle')) || 135;
      const rad = ((angleDeg - 90) * Math.PI) / 180;
      const cx = cols * 0.5;
      const cy = rows * 0.5;
      const len = Math.hypot(cols, rows) * 0.5;
      const dx = Math.cos(rad) * len;
      const dy = Math.sin(rad) * len;
      const mixRgb = [
        Math.round(cardRgb[0] * 0.65 + bgRgb[0] * 0.35),
        Math.round(cardRgb[1] * 0.65 + bgRgb[1] * 0.35),
        Math.round(cardRgb[2] * 0.65 + bgRgb[2] * 0.35),
      ];
      const lin = ctx.createLinearGradient(cx - dx, cy - dy, cx + dx, cy + dy);
      lin.addColorStop(0, toRgb(bgRgb));
      lin.addColorStop(1, toRgb(mixRgb));
      ctx.fillStyle = lin;
      ctx.fillRect(0, 0, cols, rows);

      const maxDim = Math.max(cols, rows);
      const r1 = ctx.createRadialGradient(cols * 0.18, rows * 0.12, 0, cols * 0.18, rows * 0.12, maxDim * 0.46);
      r1.addColorStop(0, toRgb(acc1Rgb, 0.22));
      r1.addColorStop(1, toRgb(acc1Rgb, 0));
      ctx.fillStyle = r1;
      ctx.fillRect(0, 0, cols, rows);

      const r2 = ctx.createRadialGradient(cols * 0.82, rows * 0.88, 0, cols * 0.82, rows * 0.88, maxDim * 0.48);
      r2.addColorStop(0, toRgb(acc2Rgb, 0.2));
      r2.addColorStop(1, toRgb(acc2Rgb, 0));
      ctx.fillStyle = r2;
      ctx.fillRect(0, 0, cols, rows);
      return;
    }

    ctx.fillStyle = toRgb(bgRgb);
    ctx.fillRect(0, 0, cols, rows);

    if (bgMode === 'grid') {
      const stepX = Math.max(2, (32 / vw) * cols);
      const stepY = Math.max(2, (32 / vh) * rows);
      ctx.strokeStyle = toRgb(acc1Rgb, 0.14);
      ctx.lineWidth = 1;
      ctx.beginPath();
      for (let x = 0; x < cols; x += stepX) {
        ctx.moveTo(x, 0);
        ctx.lineTo(x, rows);
      }
      for (let y = 0; y < rows; y += stepY) {
        ctx.moveTo(0, y);
        ctx.lineTo(cols, y);
      }
      ctx.stroke();
    }
  }

  // Derive a harmonious void backdrop color from the actual stolen background pixels
  function computeAdaptiveVoid(srcData, count) {
    let sumR = 0, sumG = 0, sumB = 0;
    const step = Math.max(1, (count / 512) | 0);
    let n = 0;
    for (let i = 0; i < count; i += step) {
      const o = i * 4;
      sumR += srcData[o];
      sumG += srcData[o + 1];
      sumB += srcData[o + 2];
      n++;
    }
    const avgR = sumR / n;
    const avgG = sumG / n;
    const avgB = sumB / n;
    const lum = (0.299 * avgR + 0.587 * avgG + 0.114 * avgB) / 255;

    // Dark themes: deeper void matching the theme hue; Light themes: softly shaded tinted void
    const factor = lum < 0.5 ? 0.42 : 0.84;
    return [
      Math.max(0, Math.min(255, Math.round(avgR * factor))),
      Math.max(0, Math.min(255, Math.round(avgG * factor))),
      Math.max(0, Math.min(255, Math.round(avgB * factor))),
    ];
  }

  let activeCleanup = null;

  async function runGeminifyBackground(customOpts) {
    if (activeCleanup) activeCleanup();

    const opts = Object.assign(
      {
        durationMs: 3600,
        holdMs: 1800,
        pingPong: true,
      },
      customOpts || {}
    );

    let targetImg;
    try {
      targetImg = await loadImage(GEMINI_SVG);
    } catch {
      return null;
    }

    const vw = Math.max(320, window.innerWidth);
    const vh = Math.max(320, window.innerHeight);
    const aspect = vw / vh;
    const rows = Math.max(42, Math.min(72, Math.round(Math.sqrt(TARGET_PARTICLES / aspect))));
    const cols = Math.max(42, Math.min(128, Math.round(rows * aspect)));
    const count = cols * rows;

    // 1. Steal the live pixels straight from #ambient-canvas
    const sOff = document.createElement('canvas');
    sOff.width = cols;
    sOff.height = rows;
    const sCtx = sOff.getContext('2d', { willReadFrequently: true });
    const ambientCanvas = document.getElementById('ambient-canvas');
    let stoleAmbient = false;

    if (ambientCanvas && ambientCanvas.style.display !== 'none' && ambientCanvas.width > 0 && ambientCanvas.height > 0) {
      if (typeof window.captureAmbientBg === 'function') {
        stoleAmbient = window.captureAmbientBg(sCtx, cols, rows);
      } else {
        try {
          sCtx.drawImage(ambientCanvas, 0, 0, cols, rows);
          stoleAmbient = true;
        } catch {
          stoleAmbient = false;
        }
      }
    }

    if (!stoleAmbient) {
      // Sample the actual live CSS theme background (gradient, grid, or solid — dark or light)
      paintActualCssBackground(sCtx, cols, rows, vw, vh);
    }
    const srcData = sCtx.getImageData(0, 0, cols, rows).data;
    const voidRgb = computeAdaptiveVoid(srcData, count);
    const voidCss = `rgb(${voidRgb[0]},${voidRgb[1]},${voidRgb[2]})`;

    // 2. Sample `count` target coordinates strictly inside the Gemini star
    const starBox = Math.min(vw, vh) * 0.6;
    const starLeft = (vw - starBox) * 0.5;
    const starTop = (vh - starBox) * 0.5;

    let M = Math.ceil(Math.sqrt(count) * 1.85);
    let opaque = [];
    let tRaw = null;
    while (M <= 300) {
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
    const scaleM = starBox / M;
    const halfM = scaleM * 0.5;

    for (let i = 0; i < count; i++) {
      const pick = opaque[Math.min(opaque.length - 1, Math.floor((i * opaque.length) / count))];
      txArr[i] = starLeft + (pick % M) * scaleM + halfM;
      tyArr[i] = starTop + ((pick / M) | 0) * scaleM + halfM;
      const so = pick * 4;
      const d = i * 4;
      tgtData[d] = tRaw[so];
      tgtData[d + 1] = tRaw[so + 1];
      tgtData[d + 2] = tRaw[so + 2];
      tgtData[d + 3] = 255;
    }

    // 3. Match stolen background pixels to Gemini star positions (luminance + 2-opt spatial coherence)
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

    const cellW = vw / cols;
    const cellH = vh / rows;
    const spatialWeight = 0.08;
    let seed = ((Date.now() & 0xffffffff) ^ 0x9e3779b9) || 123456789;
    const rand = () => {
      seed ^= seed << 13;
      seed ^= seed >>> 17;
      seed ^= seed << 5;
      return (seed >>> 0) / 4294967296;
    };

    const iters = 180000;
    for (let it = 0; it < iters; it++) {
      const t1 = (rand() * count) | 0;
      const t2 = (rand() * count) | 0;
      if (t1 === t2) continue;

      const s1 = assign[t1], s2 = assign[t2];
      const t1o = t1 * 4, t2o = t2 * 4, s1o = s1 * 4, s2o = s2 * 4;
      const s1x = (s1 % cols) * cellW, s1y = ((s1 / cols) | 0) * cellH;
      const s2x = (s2 % cols) * cellW, s2y = ((s2 / cols) | 0) * cellH;

      const c11 = colorCost(srcData[s1o], srcData[s1o + 1], srcData[s1o + 2], tgtData[t1o], tgtData[t1o + 1], tgtData[t1o + 2]) +
        spatialWeight * ((s1x - txArr[t1]) * (s1x - txArr[t1]) + (s1y - tyArr[t1]) * (s1y - tyArr[t1]));
      const c22 = colorCost(srcData[s2o], srcData[s2o + 1], srcData[s2o + 2], tgtData[t2o], tgtData[t2o + 1], tgtData[t2o + 2]) +
        spatialWeight * ((s2x - txArr[t2]) * (s2x - txArr[t2]) + (s2y - tyArr[t2]) * (s2y - tyArr[t2]));
      const c12 = colorCost(srcData[s1o], srcData[s1o + 1], srcData[s1o + 2], tgtData[t2o], tgtData[t2o + 1], tgtData[t2o + 2]) +
        spatialWeight * ((s1x - txArr[t2]) * (s1x - txArr[t2]) + (s1y - tyArr[t2]) * (s1y - tyArr[t2]));
      const c21 = colorCost(srcData[s2o], srcData[s2o + 1], srcData[s2o + 2], tgtData[t1o], tgtData[t1o + 1], tgtData[t1o + 2]) +
        spatialWeight * ((s2x - txArr[t1]) * (s2x - txArr[t1]) + (s2y - tyArr[t1]) * (s2y - tyArr[t1]));

      if (c12 + c21 < c11 + c22) {
        assign[t1] = s2;
        assign[t2] = s1;
      }
    }

    // 4. Build particle arrays (start = exact screen cell, delay = radial eating wave from center outward)
    const cx = vw * 0.5;
    const cy = vh * 0.5;
    const maxDist = Math.hypot(cx, cy) + 1;

    const sxArr = new Float32Array(count);
    const syArr = new Float32Array(count);
    const arcXArr = new Float32Array(count);
    const arcYArr = new Float32Array(count);
    const delayArr = new Float32Array(count);
    const srArr = new Uint8Array(count);
    const sgArr = new Uint8Array(count);
    const sbArr = new Uint8Array(count);
    const trArr = new Uint8Array(count);
    const tgArr = new Uint8Array(count);
    const tbArr = new Uint8Array(count);

    for (let t = 0; t < count; t++) {
      const s = assign[t];
      const sx = (s % cols) * cellW + cellW * 0.5;
      const sy = ((s / cols) | 0) * cellH + cellH * 0.5;
      const tx = txArr[t];
      const ty = tyArr[t];

      sxArr[t] = sx;
      syArr[t] = sy;

      const dx = tx - sx;
      const dy = ty - sy;
      const dist = Math.hypot(dx, dy) + 0.001;
      const cross = (sx - cx) * dy - (sy - cy) * dx;
      const sign = cross >= 0 ? 1 : -1;
      const mag = Math.min(dist * 0.34, 150) * (0.65 + 0.35 * rand());
      arcXArr[t] = (-dy / dist) * mag * sign;
      arcYArr[t] = (dx / dist) * mag * sign;

      // Ripples outward from center so the star literally eats the background around it
      const distNorm = Math.hypot(sx - cx, sy - cy) / maxDist;
      delayArr[t] = Math.min(1, distNorm * 0.72 + rand() * 0.28);

      const so = s * 4;
      const to = t * 4;
      srArr[t] = srcData[so];
      sgArr[t] = srcData[so + 1];
      sbArr[t] = srcData[so + 2];
      trArr[t] = tgtData[to];
      tgArr[t] = tgtData[to + 1];
      tbArr[t] = tgtData[to + 2];
    }

    // 5. Mount full-viewport canvas right on top of #ambient-canvas (seamless takeover!)
    const canvas = document.createElement('canvas');
    canvas.id = 'geminify-bg-canvas';
    canvas.className = 'geminify-bg-canvas';
    canvas.width = vw;
    canvas.height = vh;
    canvas.style.background = voidCss;
    canvas.setAttribute('aria-hidden', 'true');
    document.body.appendChild(canvas);

    const gl =
      canvas.getContext('webgl', { alpha: false, antialias: false }) ||
      canvas.getContext('experimental-webgl', { alpha: false, antialias: false });
    const ctx2d = gl ? null : canvas.getContext('2d', { alpha: false });

    const tileStart = Math.max(cellW, cellH) + 1.5;
    const tileEnd = (starBox / M) * 1.34 + 0.85;

    let glLoc = null;
    if (gl) {
      const vs = gl.createShader(gl.VERTEX_SHADER);
      gl.shaderSource(vs, `
        attribute vec2 aStart;
        attribute vec2 aEnd;
        attribute vec2 aArc;
        attribute float aDelay;
        attribute vec3 aSrcColor;
        attribute vec3 aTgtColor;
        uniform float uProgress;
        uniform vec2 uViewport;
        uniform float uTileStart;
        uniform float uTileEnd;
        varying vec3 vColor;
        float ease(float x) {
          return x < 0.5 ? 4.0 * x * x * x : 1.0 - pow(-2.0 * x + 2.0, 3.0) / 2.0;
        }
        void main() {
          float span = 0.58;
          float lt = clamp((uProgress - aDelay * (1.0 - span)) / span, 0.0, 1.0);
          float e = ease(lt);
          vec2 pos = mix(aStart, aEnd, e) + aArc * sin(3.14159265 * e);
          vec2 clip = (pos / uViewport) * 2.0 - 1.0;
          gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
          gl_PointSize = mix(uTileStart, uTileEnd, e);
          // Stolen background pixel ignites into its Gemini color as it gets pulled into the star
          float colorShift = smoothstep(0.18, 0.92, e);
          vColor = mix(aSrcColor, aTgtColor, colorShift);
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

      const stride = 13;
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
        verts[o + 7] = srArr[i] / 255;
        verts[o + 8] = sgArr[i] / 255;
        verts[o + 9] = sbArr[i] / 255;
        verts[o + 10] = trArr[i] / 255;
        verts[o + 11] = tgArr[i] / 255;
        verts[o + 12] = tbArr[i] / 255;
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
      bind('aSrcColor', 3, 28);
      bind('aTgtColor', 3, 40);

      glLoc = {
        uProgress: gl.getUniformLocation(prog, 'uProgress'),
        uViewport: gl.getUniformLocation(prog, 'uViewport'),
        uTileStart: gl.getUniformLocation(prog, 'uTileStart'),
        uTileEnd: gl.getUniformLocation(prog, 'uTileEnd'),
      };
      gl.viewport(0, 0, vw, vh);
    }

    function draw(t) {
      if (gl && glLoc) {
        gl.clearColor(voidRgb[0] / 255, voidRgb[1] / 255, voidRgb[2] / 255, 1);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.uniform1f(glLoc.uProgress, t);
        gl.uniform2f(glLoc.uViewport, vw, vh);
        gl.uniform1f(glLoc.uTileStart, tileStart);
        gl.uniform1f(glLoc.uTileEnd, tileEnd);
        gl.drawArrays(gl.POINTS, 0, count);
      } else if (ctx2d) {
        ctx2d.fillStyle = voidCss;
        ctx2d.fillRect(0, 0, vw, vh);
        const span = 0.58;
        for (let i = 0; i < count; i++) {
          const lt = Math.max(0, Math.min(1, (t - delayArr[i] * (1 - span)) / span));
          const e = easeInOutCubic(lt);
          const inv = 1 - e;
          const arc = Math.sin(Math.PI * e);
          const x = sxArr[i] * inv + txArr[i] * e + arcXArr[i] * arc;
          const y = syArr[i] * inv + tyArr[i] * e + arcYArr[i] * arc;
          const sz = tileStart + (tileEnd - tileStart) * e;
          const half = sz * 0.5;
          const cs = Math.max(0, Math.min(1, (e - 0.18) / 0.74));
          const r = (srArr[i] + (trArr[i] - srArr[i]) * cs) | 0;
          const g = (sgArr[i] + (tgArr[i] - sgArr[i]) * cs) | 0;
          const b = (sbArr[i] + (tbArr[i] - sbArr[i]) * cs) | 0;
          ctx2d.fillStyle = `rgb(${r},${g},${b})`;
          ctx2d.fillRect(x - half, y - half, sz, sz);
        }
      }
    }

    let progress = 0;
    let dir = 1;
    let hold = 180;
    let last = 0;
    let stopped = false;
    let rafId = null;

    function destroy() {
      if (stopped) return;
      stopped = true;
      if (rafId) cancelAnimationFrame(rafId);
      canvas.style.opacity = '0';
      setTimeout(() => canvas.remove(), 500);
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
    rafId = requestAnimationFrame(step);
    return destroy;
  }

  window.triggerGeminifyBg = runGeminifyBackground;

  const prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const bgFxEnabled = localStorage.getItem('hvn_bg_fx') !== 'off';
  const forceTrigger = new URLSearchParams(window.location.search).get('geminify') === '1';

  if (!prefersReducedMotion && (forceTrigger || (bgFxEnabled && window.__hvnGeminifyEnabled !== false && Math.random() < TRIGGER_CHANCE))) {
    const delay = forceTrigger ? 250 : 1200;
    setTimeout(() => {
      runGeminifyBackground();
    }, delay);
  }
})();

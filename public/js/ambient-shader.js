// Pixelated Swirling Liquid + CRT Scanlines + Vignette WebGL Background
(() => {
  const canvas = document.createElement('canvas');
  canvas.id = 'ambient-canvas';
  canvas.className = 'ambient-bg';
  document.body.prepend(canvas);

  const gl = canvas.getContext('webgl', { preserveDrawingBuffer: true });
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

    // 1:1 Midnight / Lavender / Mint-Cyan Palette
    const vec3 color1 = vec3(11.0 / 255.0, 13.0 / 255.0, 23.0 / 255.0);
    const vec3 color2 = vec3(159.0 / 255.0, 172.0 / 255.0, 230.0 / 255.0);
    const vec3 color3 = vec3(116.0 / 255.0, 235.0 / 255.0, 213.0 / 255.0);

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

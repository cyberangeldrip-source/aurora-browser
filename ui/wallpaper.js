'use strict';

(() => {
  const canvas = document.getElementById('live-wallpaper');
  if (!canvas) return;

  const root = document.documentElement;
  const history = document.body.classList.contains('history-page');
  const reduce = matchMedia('(prefers-reduced-motion: reduce)');
  const photo = new Image();
  const photoUrl = new URL('aurora-glass.jpg', document.currentScript.src).href;
  const surfaceSelector = '.search-form, .shortcuts, .protection-stats, .section-head a, .back-link, .history-filter, .history-group, #history-message';
  const optical = () => !root.classList.contains('classic-glass');
  const moving = () => canvas.dataset.enabled === 'true' && !canvas.hasAttribute('data-covered') && !reduce.matches;
  const vertex = `
    attribute vec2 corner;
    varying vec2 uv;
    void main() {
      uv = vec2(corner.x + 1.0, 1.0 - corner.y) * .5;
      gl_Position = vec4(corner, 0.0, 1.0);
    }
  `;
  const fragment = `
    precision highp float;
    varying vec2 uv;
    uniform sampler2D photo;
    uniform vec4 crop;
    uniform vec2 screen;
    uniform float phase;
    uniform float motion;
    uniform float light;
    uniform float history;
    uniform vec4 pane;
    uniform vec2 material;
    uniform float radius;

    ${glassProfile}

    vec3 wallpaper(vec2 screenPoint, float blur) {
      vec2 uv = crop.xy + screenPoint * crop.zw;
      vec2 edge = smoothstep(vec2(0.0), vec2(.036), min(uv, 1.0 - uv));
      float wave = uv.x * 6.4 - uv.y * 3.1;
      vec2 drift = vec2(sin(wave + phase) * .0032, sin(wave * 1.18 - phase) * .0068);
      vec3 color = texture2D(photo, uv + drift * edge * motion, blur).rgb;
      if (motion > 0.0) {
        float rim = smoothstep(.15, .62, dot(color, vec3(.21, .52, .27)));
        float glint = pow(.5 + .5 * sin(wave * 1.61 - phase * 2.0), 9.0);
        color += rim * glint * mix(vec3(.035,.099,.135), vec3(.121,.037,.102),
                                  .5 + .5 * sin(phase)) * .73 * motion;
      }
      float diagonal = clamp(dot(screenPoint, vec2(.44, .56)), 0.0, 1.0);
      vec3 dark = mix(color, vec3(.021, .034, .085), .18 * (1.0 - smoothstep(.03, .68, screenPoint.x)));
      vec3 bright = mix(color, mix(vec3(.964, .962, 1.0), vec3(.897, .899, .995), diagonal),
                       mix(.94, .77, diagonal));
      vec3 darkHistory = mix(color, vec3(.033, .045, .104), mix(.86, .51, diagonal));
      vec3 lightHistory = mix(color, vec3(.925, .94, 1.0), mix(.93, .66, diagonal));
      return mix(mix(dark, darkHistory, history), mix(bright, lightHistory, history), light);
    }

    void main() {
      vec2 point = uv * screen;
      if (pane.z <= 0.0) {
        gl_FragColor = vec4(wallpaper(uv, 0.0), 1.0);
        return;
      }
      vec3 edge = glassContour(point - pane.xy, pane.zw, radius);
      float coverage = smoothstep(-.4, .75, -edge.z);
      if (coverage <= 0.0) discard;
      float slope;
      vec3 bevel = glassBevel(edge, pane.zw, slope);
      vec2 bend = bevel.xy / screen;
      vec3 color = wallpaper(uv + bend, material.x * (1.0 - .66 * slope));
      vec3 substrate = mix(vec3(.068, .087, .146), vec3(.977, .982, 1.0), light);
      color = mix(color, substrate, material.y * (1.0 - .46 * slope));
      if (slope > .01) {
        vec3 reflection = wallpaper(uv + edge.xy * 5.0 / screen, 0.0);
        float fresnel = .04 + .96 * pow(1.0 - bevel.z, 3.0);
        color = mix(color, reflection, fresnel * slope * .29);
        color = lightGlassEdge(color, edge, 0.0, .85);
      }
      gl_FragColor = vec4(color, coverage);
    }
  `;

  let renderer;
  let surfaces = [];
  let boxes = [];
  let dirty = true;
  let frame = 0;
  let timer = 0;
  let previous = 0;
  let elapsed = 0;
  let pageMotionUntil = 0;
  let width, height, densityX, densityY;
  let light, blur, tint;

  function makeRenderer() {
    const gl = canvas.getContext('webgl', { alpha: false, antialias: false, depth: false, powerPreference: 'low-power' });
    if (!gl) return null;
    const program = gl.createProgram();
    for (const [kind, source] of [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment]]) {
      const shader = gl.createShader(kind);
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      const compiled = gl.getShaderParameter(shader, gl.COMPILE_STATUS);
      if (compiled) gl.attachShader(program, shader);
      const error = compiled ? '' : gl.getShaderInfoLog(shader);
      gl.deleteShader(shader);
      if (!compiled) throw new Error(error);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return null;
    gl.useProgram(program);
    const buffer = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    const corner = gl.getAttribLocation(program, 'corner');
    gl.enableVertexAttribArray(corner);
    gl.vertexAttribPointer(corner, 2, gl.FLOAT, false, 0, 0);

    // A mip chain gives all panes inexpensive blur at any scale, including a sharp zero.
    const source = document.createElement('canvas');
    const pot = size => 2 ** Math.round(Math.log2(Math.min(size, 2048)));
    source.width = pot(photo.naturalWidth);
    source.height = pot(photo.naturalHeight);
    source.getContext('2d').drawImage(photo, 0, 0, source.width, source.height);
    const texture = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);
    gl.generateMipmap(gl.TEXTURE_2D);
    const uniforms = Object.fromEntries(['crop', 'screen', 'phase', 'motion', 'light', 'history',
      'pane', 'material', 'radius'].map(key => [key, gl.getUniformLocation(program, key)]));
    gl.uniform1f(uniforms.history, Number(history));
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);

    return {
      draw(light, blur, tint, motion) {
        const cover = Math.max(width / photo.naturalWidth, height / photo.naturalHeight);
        const drawnWidth = photo.naturalWidth * cover;
        const drawnHeight = photo.naturalHeight * cover;
        gl.uniform4f(uniforms.crop, (drawnWidth - width) * .5 / drawnWidth,
          (drawnHeight - height) * (light && !history ? .49 : .55) / drawnHeight,
          width / drawnWidth, height / drawnHeight);
        gl.uniform2f(uniforms.screen, width, height);
        gl.uniform1f(uniforms.light, Number(light));
        gl.uniform1f(uniforms.phase, elapsed * Math.PI * 2 / 16000);
        gl.uniform1f(uniforms.motion, motion);
        gl.viewport(0, 0, canvas.width, canvas.height);
        gl.uniform4f(uniforms.pane, 0, 0, 0, 0);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        if (!boxes.length) return;
        gl.enable(gl.BLEND);
        gl.enable(gl.SCISSOR_TEST);
        const bias = Math.log2(1 + blur * Math.min(densityX, densityY) * .70);
        gl.uniform2f(uniforms.material, bias, Math.min(.86, tint * 1.68));
        for (const [box, radius] of boxes) {
          const x = Math.max(0, Math.floor(box.left * densityX));
          const y = Math.max(0, Math.floor((height - box.bottom) * densityY));
          const right = Math.min(canvas.width, Math.ceil(box.right * densityX));
          const top = Math.min(canvas.height, Math.ceil((height - box.top) * densityY));
          gl.scissor(x, y, right - x, top - y);
          gl.uniform4f(uniforms.pane, box.left, box.top, box.width, box.height);
          gl.uniform1f(uniforms.radius, radius);
          gl.drawArrays(gl.TRIANGLES, 0, 3);
        }
        gl.disable(gl.SCISSOR_TEST);
        gl.disable(gl.BLEND);
      },
    };
  }

  function layout() {
    width = root.clientWidth;
    height = window.innerHeight;
    if (!width || !height) return;
    const density = Math.min(window.devicePixelRatio || 1, 1.5, Math.sqrt(1_200_000 / (width * height)));
    const w = Math.max(1, Math.round(width * density));
    const h = Math.max(1, Math.round(height * density));
    if (canvas.width !== w) canvas.width = w;
    if (canvas.height !== h) canvas.height = h;
    densityX = w / width;
    densityY = h / height;
    boxes = [];
    if (!optical()) return;
    for (const node of surfaces) {
      const box = node.getBoundingClientRect();
      if (!box.width || !box.height || box.bottom <= 0 || box.top >= height || box.right <= 0 || box.left >= width) continue;
      const radius = Number.parseFloat(getComputedStyle(node).borderTopLeftRadius);
      boxes.push([box, Math.min(radius, box.width / 2, box.height / 2)]);
    }
  }

  function draw(now) {
    frame = 0;
    if (!renderer || document.hidden || (!optical() && !moving())) return;
    const animate = moving();
    if (animate && previous) elapsed = (elapsed + Math.min(now - previous, 65)) % 16000;
    previous = animate ? now : 0;
    const transitions = now < pageMotionUntil;
    if (dirty || transitions) layout();
    dirty = transitions;
    if (!width || !height) return;
    renderer.draw(light, blur, tint, Number(canvas.dataset.enabled === 'true' && !reduce.matches));
    canvas.hidden = false;
    if (transitions) frame = requestAnimationFrame(draw);
    else if (animate) {
      timer = setTimeout(() => {
        timer = 0;
        schedule();
      }, 23);
    }
  }

  function stop() {
    clearTimeout(timer);
    cancelAnimationFrame(frame);
    timer = frame = previous = 0;
  }

  function schedule() {
    if (renderer && !document.hidden && !frame) frame = requestAnimationFrame(draw);
  }

  function invalidate() {
    dirty = true;
    clearTimeout(timer);
    timer = 0;
    schedule();
  }

  const resize = new ResizeObserver(invalidate);
  function collect() {
    resize.disconnect();
    resize.observe(root);
    surfaces = [...document.querySelectorAll(surfaceSelector)];
    surfaces.forEach(node => resize.observe(node));
    invalidate();
  }

  function start() {
    stop();
    const style = getComputedStyle(root);
    light = root.dataset.theme === 'light';
    blur = Number.parseFloat(style.getPropertyValue('--blur'));
    tint = Number.parseFloat(style.getPropertyValue('--alpha'));
    canvas.hidden = !renderer || (!optical() && !moving());
    if (canvas.hidden && !optical() && !moving()) return;
    if (!photo.getAttribute('src')) photo.src = photoUrl;
    if (!photo.complete || !photo.naturalWidth) return;
    if (renderer === undefined) {
      try { renderer = makeRenderer(); } catch { renderer = null; }
    }
    invalidate();
  }

  canvas.addEventListener('webglcontextlost', e => {
    e.preventDefault();
    stop();
    canvas.hidden = true;
    renderer = undefined;
  });
  canvas.addEventListener('webglcontextrestored', start);
  window.addEventListener('resize', invalidate);
  window.addEventListener('scroll', invalidate, { passive: true });
  window.addEventListener('pagehide', stop);
  window.addEventListener('pageshow', start);
  document.addEventListener('visibilitychange', start);
  document.addEventListener('animationstart', e => {
    if (e.animationName !== 'page-content-in') return;
    pageMotionUntil = performance.now() + 260;
    invalidate();
  });
  reduce.addEventListener('change', start);
  new MutationObserver(start).observe(canvas, { attributeFilter: ['data-enabled', 'data-covered'] });
  new MutationObserver(start).observe(root, { attributeFilter: ['data-theme', 'class', 'style'] });
  const historyList = document.getElementById('history-list');
  if (historyList) new MutationObserver(collect).observe(historyList, { childList: true });
  photo.addEventListener('load', start, { once: true });
  collect();
  start();
})();

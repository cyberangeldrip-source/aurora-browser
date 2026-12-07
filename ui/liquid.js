'use strict';

const liquidGlass = (() => {
  const vertex = `
    attribute vec2 position;
    varying vec2 uv;
    void main() {
      uv = position * 0.5 + 0.5;
      gl_Position = vec4(position, 0.0, 1.0);
    }
  `;
  const prefilter = `
    precision highp float;
    varying vec2 uv;
    uniform sampler2D source;
    uniform vec2 footprint;
    void main() {
      vec3 sum = vec3(0.0);
      for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
          vec2 offset = (vec2(float(x), float(y)) - 1.5) * 0.25 * footprint;
          sum += texture2D(source, uv + offset).rgb;
        }
      }
      gl_FragColor = vec4(sum * 0.0625, 1.0);
    }
  `;
  const gaussian = `
    precision highp float;
    varying vec2 uv;
    uniform sampler2D source;
    uniform vec2 texel;
    uniform float centerWeight;
    uniform vec2 taps[10];
    void main() {
      vec3 sum = texture2D(source, uv).rgb * centerWeight;
      for (int i = 0; i < 10; i++) {
        vec2 offset = texel * taps[i].x;
        sum += (texture2D(source, uv + offset).rgb + texture2D(source, uv - offset).rgb) * taps[i].y;
      }
      gl_FragColor = vec4(sum, 1.0);
    }
  `;
  const glass = `
    precision highp float;
    varying vec2 uv;
    uniform sampler2D scene;
    uniform sampler2D softScene;
    uniform vec2 viewport;
    uniform vec4 bounds;
    uniform vec4 surface;
    uniform vec4 material;
    uniform vec2 pointer;
    uniform float radius;

    vec2 sceneUV(vec2 point) { return vec2(point.x / viewport.x, 1.0 - point.y / viewport.y); }

    vec3 sampleScene(vec2 point) { return texture2D(scene, sceneUV(point)).rgb; }
    float luminance(vec3 color) { return dot(color, vec3(0.2126, 0.7152, 0.0722)); }

    // Signed distance to a rounded rectangle and its outward normal.
    vec3 contour(vec2 point, vec2 size) {
      vec2 centered = point - size * 0.5;
      vec2 q = abs(centered) - (size * 0.5 - radius);
      vec2 corner = max(q, vec2(0.0));
      float d = length(corner) + min(max(q.x, q.y), 0.0) - radius;
      vec2 side = q.x > q.y ? vec2(1.0, 0.0) : vec2(0.0, 1.0);
      vec2 normal = max(q.x, q.y) > 0.0 ? normalize(corner) : side;
      return vec3(normal * sign(centered), d);
    }

    vec3 classicGlass(vec2 point, vec2 center, vec3 soft) {
      if (material.z > 0.5) return soft;
      vec3 edge = contour(point, surface.zw);
      float lower = smoothstep(0.24, 0.89, edge.y)
                  * smoothstep(surface.w * 0.47, surface.w * 0.85, point.y);
      float lens = (1.0 - smoothstep(0.0, min(21.0, radius), -edge.z)) * lower;
      if (lens < 0.01) return soft;
      vec2 pointR = center + edge.xy * (4.0 + 16.0 * lens * lens);
      vec2 neighbor = edge.xy * 3.5;
      vec2 red = pointR + edge.xy * (lens * 8.0);
      vec2 blue = pointR - edge.xy * (lens * 7.0);
      vec3 direct = vec3(sampleScene(red).r, sampleScene(pointR).g, sampleScene(blue).b);
      vec3 positive = vec3(sampleScene(red + neighbor).r, sampleScene(pointR + neighbor).g, sampleScene(blue + neighbor).b);
      vec3 negative = vec3(sampleScene(red - neighbor).r, sampleScene(pointR - neighbor).g, sampleScene(blue - neighbor).b);
      vec3 transmitted = direct * 0.5 + (positive + negative) * 0.25;
      return mix(soft, transmitted, lens * 0.94);
    }

    vec3 opticalGlass(vec2 point, vec2 center, vec3 soft) {
      vec3 edge = contour(point, surface.zw);
      float depth = -edge.z;
      float coverage = smoothstep(-0.65, 0.65, depth);
      if (coverage <= 0.0) return soft;

      // The pane is flat at the center. A smooth bevel steepens toward all four edges.
      float bevel = clamp(min(surface.z, surface.w) * 0.18, 8.0, 25.0);
      float slope = 1.0 - smoothstep(0.0, bevel, depth);
      float facing = sqrt(1.0 - pow(slope * 0.97, 2.0));
      vec3 normal = vec3(edge.xy * slope * 0.97, facing);
      vec3 ray = refract(vec3(0.0, 0.0, -1.0), normal, 1.0 / 1.49);
      vec2 shift = -ray.xy * ((10.0 + bevel) / max(0.35, -ray.z));

      float tint = material.x;
      float light = material.y;
      vec3 substrate = mix(vec3(0.044, 0.059, 0.105), vec3(0.976, 0.981, 1.0), light);
      float bodyTint = clamp(0.41 + tint * 0.82
          + mix(luminance(soft), 1.0 - luminance(soft), light) * 0.19
          + material.z * 0.04 - material.w * 0.07, 0.33, 0.92);
      vec3 color = mix(soft, substrate, bodyTint);

      if (slope > 0.01) {
        vec2 lensPoint = center + shift;
        vec2 separation = edge.xy * (0.95 * slope * slope);
        vec3 transmitted = vec3(sampleScene(lensPoint + separation).r,
                                sampleScene(lensPoint).g,
                                sampleScene(lensPoint - separation).b);
        vec3 scatter = texture2D(softScene, sceneUV(lensPoint)).rgb;
        float detail = slope * (0.30 + 0.34 * slope) * (1.0 - tint * 0.6);
        vec3 lens = mix(mix(scatter, transmitted, detail), substrate,
                        max(0.18, bodyTint - 0.38 * slope));
        color = mix(color, lens, slope);

        vec3 reflected = sampleScene(center + edge.xy * (3.0 + 8.0 * slope));
        float fresnel = 0.04 + 0.96 * pow(1.0 - facing, 3.0);
        color = mix(color, reflected, fresnel * (0.34 - light * 0.13) * slope);

        float upper = pow(max(0.0, dot(edge.xy, normalize(vec2(-0.58, -0.81)))), 2.6);
        float lower = pow(max(0.0, dot(edge.xy, normalize(vec2(0.66, 0.75)))), 3.7);
        float stroke = 1.0 - smoothstep(0.45, 1.9, depth);
        float innerRim = (depth - 2.5) / 2.8;
        float bevelLight = exp(-innerRim * innerRim);
        float interaction = exp(-length(center - pointer) / 105.0);
        float brightness = 0.64 + 0.36 * luminance(reflected);
        color *= 1.0 - (0.045 + 0.12 * lower) * bevelLight;
        color = mix(color, vec3(0.77, 0.90, 1.0), brightness * upper * bevelLight * 0.17);
        color = mix(color, vec3(0.94, 0.97, 1.0),
                    stroke * (0.13 + 0.53 * upper + 0.19 * lower + 0.22 * interaction));
      }

      return mix(soft, color, coverage);
    }

    void main() {
      vec2 center = bounds.xy + vec2(uv.x, 1.0 - uv.y) * bounds.zw;
      vec2 point = center - surface.xy;
      vec3 soft = texture2D(softScene, sceneUV(center)).rgb;
      vec3 color = material.x < 0.0 ? classicGlass(point, center, soft) : opticalGlass(point, center, soft);
      // Dither the final 8-bit conversion without introducing visible stripes.
      float noise = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715))));
      gl_FragColor = vec4(color + (noise - 0.5) / 255.0, 1.0);
    }
  `;

  let renderer;
  let owner;
  let key;
  let frame;
  let cache;
  let request;
  let motion;
  let closing;
  let idleTimer;
  let pendingDraw;
  let highlight;
  const sampleAge = 3500;
  const resize = new ResizeObserver(() => queueDraw());
  const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)');
  const animated = () => !document.documentElement.classList.contains('no-motion') && !reducedMotion.matches;
  const closed = { transform: 'translateY(-6px) scale(.962, .94)', opacity: 0 };
  const opened = { transform: 'none', opacity: 1 };
  const ease = 'cubic-bezier(.18,.82,.24,1)';

  document.addEventListener('pointermove', event => {
    if (!owner || !frame || !animated() || document.documentElement.classList.contains('classic-glass')) return;
    const next = event.pointerType !== 'touch' && owner.contains(event.target) ? [event.clientX, event.clientY] : null;
    if (!highlight && !next) return;
    highlight = next;
    queueDraw();
  }, { passive: true });
  document.documentElement.addEventListener('pointerleave', () => {
    if (!highlight) return;
    highlight = null;
    queueDraw();
  });

  function layoutBox(element) {
    const style = getComputedStyle(element);
    const rect = { left: 0, top: 0, width: parseFloat(style.width), height: parseFloat(style.height) };
    for (let node = element; node; node = node.offsetParent) {
      rect.left += node.offsetLeft + (node.offsetParent?.clientLeft ?? 0);
      rect.top += node.offsetTop + (node.offsetParent?.clientTop ?? 0);
    }
    return rect;
  }

  function makeRenderer() {
    const canvas = document.createElement('canvas');
    canvas.className = 'glass-optics';
    canvas.setAttribute('aria-hidden', 'true');
    const gl = canvas.getContext('webgl', { alpha: false, antialias: false, depth: false, powerPreference: 'low-power' });
    if (!gl) return null;
    canvas.addEventListener('webglcontextlost', () => {
      if (renderer?.canvas !== canvas) return;
      owner?.classList.remove('glass-ready');
      owner?.closest('#panel-overlay')?.classList.remove('glass-scene-ready');
      canvas.remove();
      renderer = undefined;
    });

    function program(source, uniforms) {
      const result = gl.createProgram();
      const shaders = [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, source]].map(([type, code]) => {
        const shader = gl.createShader(type);
        gl.shaderSource(shader, code);
        gl.compileShader(shader);
        if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(shader));
        gl.attachShader(result, shader);
        return shader;
      });
      gl.linkProgram(result);
      for (const shader of shaders) gl.deleteShader(shader);
      if (!gl.getProgramParameter(result, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(result));
      return {
        program: result,
        position: gl.getAttribLocation(result, 'position'),
        uniforms: Object.fromEntries(uniforms.map(name => [name, gl.getUniformLocation(result, name)])),
      };
    }

    function texture() {
      const target = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, target);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
      return target;
    }

    function target() {
      const textureId = texture();
      const fbo = gl.createFramebuffer();
      gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, textureId, 0);
      return { textureId, fbo };
    }

    function drawWith(shader) {
      gl.useProgram(shader.program);
      gl.enableVertexAttribArray(shader.position);
      gl.vertexAttribPointer(shader.position, 2, gl.FLOAT, false, 0, 0);
      return shader.uniforms;
    }

    function useTexture(unit, item) {
      gl.activeTexture(gl.TEXTURE0 + unit);
      gl.bindTexture(gl.TEXTURE_2D, item);
    }

    const prefilterProgram = program(prefilter, ['source', 'footprint']);
    const blurProgram = program(gaussian, ['source', 'texel', 'centerWeight', 'taps[0]']);
    const glassProgram = program(glass, ['scene', 'softScene', 'viewport', 'bounds', 'surface', 'material', 'pointer', 'radius']);
    const buffer = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    const original = texture();
    const horizontal = target();
    const vertical = target();
    const halfFloat = gl.getExtension('OES_texture_half_float');
    let targetType = halfFloat && gl.getExtension('OES_texture_half_float_linear')
      && gl.getExtension('EXT_color_buffer_half_float') ? halfFloat.HALF_FLOAT_OES : gl.UNSIGNED_BYTE;
    const taps = new Float32Array(20);
    let uploaded;
    let blurred;
    let previousBlur;
    let width;
    let height;

    function allocateTargets(w, h) {
      for (const layer of [horizontal, vertical]) {
        useTexture(0, layer.textureId);
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, w, h, 0, gl.RGBA, targetType, null);
        gl.bindFramebuffer(gl.FRAMEBUFFER, layer.fbo);
        if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) {
          if (targetType === gl.UNSIGNED_BYTE) return false;
          targetType = gl.UNSIGNED_BYTE;
          return allocateTargets(w, h);
        }
      }
      return true;
    }

    function gaussianPass(source, destination, x, y, sigma) {
      // A linear lookup combines two adjacent texels. The kernel leaves no gaps
      // between samples, even at the strongest blur setting.
      const falloff = -0.5 / (sigma * sigma);
      let total = 1;
      for (let pair = 0; pair < 10; pair++) {
        const i = pair * 2 + 1;
        const first = Math.exp(falloff * i * i);
        const second = Math.exp(falloff * (i + 1) * (i + 1));
        const weight = first + second;
        taps[pair * 2] = weight ? i + second / weight : i;
        taps[pair * 2 + 1] = weight;
        total += 2 * weight;
      }
      for (let i = 1; i < taps.length; i += 2) taps[i] /= total;
      const uniforms = drawWith(blurProgram);
      gl.bindFramebuffer(gl.FRAMEBUFFER, destination.fbo);
      useTexture(0, source);
      gl.uniform1i(uniforms.source, 0);
      gl.uniform2f(uniforms.texel, x, y);
      gl.uniform1f(uniforms.centerWeight, 1 / total);
      gl.uniform2fv(uniforms['taps[0]'], taps);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
    }

    function soften(sample, blur) {
      if (uploaded !== sample) {
        useTexture(0, original);
        gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true);
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, sample.image);
        uploaded = sample;
        blurred = null;
      }
      if (blurred === sample && previousBlur === blur) return true;
      let scale = Math.min(.8, 960 / Math.max(sample.width, sample.height));
      const sigma = blur * .82;
      while (scale * sigma > 6.5) scale *= .5;
      const w = Math.max(1, Math.round(sample.width * scale));
      const h = Math.max(1, Math.round(sample.height * scale));
      if (w !== width || h !== height) {
        if (!allocateTargets(w, h)) return false;
        width = w;
        height = h;
      }
      const uniforms = drawWith(prefilterProgram);
      gl.uniform1i(uniforms.source, 0);
      gl.viewport(0, 0, width, height);
      gl.bindFramebuffer(gl.FRAMEBUFFER, vertical.fbo);
      useTexture(0, original);
      gl.uniform2f(uniforms.footprint, 1 / width, 1 / height);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      gaussianPass(vertical.textureId, horizontal, 1 / width, 0, sigma * width / sample.width);
      gaussianPass(horizontal.textureId, vertical, 0, 1 / height, sigma * height / sample.height);
      blurred = sample;
      previousBlur = blur;
      return true;
    }

    return {
      canvas,
      draw(sample, rect, surface, radius, blur, material) {
        if (!soften(sample, blur)) return false;
        const ratio = Math.min(window.devicePixelRatio || 1, 2, 1500 / Math.max(rect.width, rect.height));
        const outputWidth = Math.max(1, Math.round(rect.width * ratio));
        const outputHeight = Math.max(1, Math.round(rect.height * ratio));
        if (canvas.width !== outputWidth) canvas.width = outputWidth;
        if (canvas.height !== outputHeight) canvas.height = outputHeight;
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        gl.viewport(0, 0, outputWidth, outputHeight);
        const uniforms = drawWith(glassProgram);
        useTexture(0, original);
        useTexture(1, vertical.textureId);
        gl.uniform1i(uniforms.scene, 0);
        gl.uniform1i(uniforms.softScene, 1);
        gl.uniform2f(uniforms.viewport, sample.width, sample.height);
        gl.uniform4f(uniforms.bounds, rect.left, rect.top - sample.top, rect.width, rect.height);
        gl.uniform4f(uniforms.surface, surface.left, surface.top - sample.top, surface.width, surface.height);
        gl.uniform4fv(uniforms.material, material);
        gl.uniform2f(uniforms.pointer, highlight?.[0] ?? -10000, (highlight?.[1] ?? -10000) - sample.top);
        gl.uniform1f(uniforms.radius, radius);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        return true;
      },
      release() {
        if (!uploaded) return;
        for (const item of [original, horizontal.textureId, vertical.textureId]) {
          useTexture(0, item);
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
        }
        blurred = uploaded = null;
        width = height = undefined;
      },
    };
  }

  function paint() {
    if (!owner || !frame || !renderer || closing) return;
    const scene = owner.closest('#panel-overlay');
    // The full-window canvas cannot follow the pane's entrance transform.
    if (scene && motion) return;
    const surface = layoutBox(owner);
    const rect = scene ? layoutBox(scene) : surface;
    if (surface.width < 4 || surface.height < 4 || rect.width < 4 || rect.height < 4) return;
    const style = getComputedStyle(owner);
    const radius = Math.min(parseFloat(style.borderTopLeftRadius) || 16, surface.height / 2, surface.width / 2);
    const blur = parseFloat(style.getPropertyValue('--blur')) || 22;
    const root = document.documentElement;
    const tint = root.classList.contains('classic-glass') ? -1 : parseFloat(style.getPropertyValue('--alpha')) || 0.16;
    const clear = owner.matches('#find-panel, #suggest, #tab-preview');
    const material = [tint, Number(root.dataset.theme === 'light'), Number(Boolean(scene)), Number(clear)];
    if (!renderer.draw(frame, rect, surface, radius, blur, material)) return;
    owner.classList.add('glass-ready');
    scene?.classList.add('glass-scene-ready');
  }

  function queueDraw() {
    if (!owner || !frame || pendingDraw || closing) return;
    pendingDraw = requestAnimationFrame(() => {
      pendingDraw = null;
      paint();
    });
  }

  function fresh(pageKey) {
    return cache?.key === pageKey && performance.now() - cache.time < sampleAge ? cache.frame : null;
  }

  function releaseWhenIdle() {
    clearTimeout(idleTimer);
    idleTimer = setTimeout(() => {
      if (owner) return;
      cache = null;
      renderer?.release();
    }, sampleAge);
  }

  function setPage(pageKey) {
    if (cache?.key !== pageKey) {
      cache = null;
      if (!owner) renderer?.release();
    }
    if (request?.key !== pageKey) request = null;
  }

  async function prepare(pageKey, readFrame) {
    if (!pageKey || !readFrame || renderer === null || fresh(pageKey) || request?.key === pageKey) return;
    const job = { key: pageKey };
    request = job;
    try {
      const sample = await readFrame();
      if (request !== job || !sample?.image) return;
      const image = new Image();
      image.src = 'data:image/jpeg;base64,' + sample.image;
      await image.decode();
      if (request !== job) return;
      const decoded = { image, width: sample.width, height: sample.height, top: sample.top };
      cache = { key: pageKey, time: performance.now(), frame: decoded };
      if (owner && key === pageKey && !closing && !frame) {
        frame = decoded;
        queueDraw();
      }
      if (!owner) releaseWhenIdle();
    } catch {
      // The translucent CSS surface still works if WebGL or the page sample is unavailable.
    } finally {
      if (request === job) request = null;
    }
  }

  function clearSurface() {
    motion?.cancel();
    motion = null;
    if (!owner) return;
    resize.unobserve(owner);
    owner.classList.remove('glass-ready');
    const layer = owner.closest('#panel-overlay') ?? owner;
    layer.classList.remove('glass-leaving', 'glass-scene-ready');
    layer.inert = false;
    renderer?.canvas.remove();
    owner = null;
    highlight = null;
    closing = false;
    frame = null;
    releaseWhenIdle();
  }

  function hide() {
    if (!owner || closing) return;
    if (!animated()) return clearSurface();
    const target = owner;
    const layer = target.closest('#panel-overlay') ?? target;
    layer.classList.add('glass-leaving');
    layer.classList.remove('glass-scene-ready');
    layer.inert = true;
    const style = getComputedStyle(target);
    const from = { transform: style.transform, opacity: style.opacity };
    motion?.cancel();
    closing = true;
    const exit = target.animate([from, closed], { duration: 126, easing: ease });
    motion = exit;
    exit.finished.then(() => { if (motion === exit) clearSurface(); }, () => {});
  }

  function enter(from) {
    motion?.cancel();
    motion = null;
    if (!animated()) return;
    const animation = owner.animate([from, opened], { duration: 197, easing: ease });
    motion = animation;
    animation.finished.then(() => {
      if (motion !== animation) return;
      motion = null;
      if (owner?.closest('#panel-overlay')) queueDraw();
    }, () => {});
  }

  function replay(surface) {
    if (owner !== surface || closing) return;
    paint();
    enter(closed);
  }

  function show(surface, pageKey, readFrame) {
    if (!surface) return hide();
    if (owner === surface && !closing) {
      if (key !== pageKey) {
        owner.classList.remove('glass-ready');
        owner.closest('#panel-overlay')?.classList.remove('glass-scene-ready');
        frame = null;
        key = pageKey;
        prepare(pageKey, readFrame);
      }
      return;
    }
    let from = closed;
    const reopening = owner === surface && closing && key === pageKey;
    if (reopening) {
      const style = getComputedStyle(surface);
      from = { transform: style.transform, opacity: style.opacity };
      const layer = owner.closest('#panel-overlay') ?? owner;
      layer.classList.remove('glass-leaving');
      layer.inert = false;
      motion?.cancel();
      motion = null;
      closing = false;
    } else {
      clearSurface();
      owner = surface;
      key = pageKey;
    }
    if (renderer === undefined) {
      try { renderer = makeRenderer(); } catch { renderer = null; }
    }
    enter(from);
    if (renderer) {
      if (!reopening) {
        (owner.closest('#panel-overlay') ?? owner).prepend(renderer.canvas);
        resize.observe(owner);
      }
      if (!reopening) frame = readFrame ? fresh(pageKey) : null;
      if (!frame) prepare(pageKey, readFrame);
      else if (!owner.classList.contains('glass-ready') || owner.closest('#panel-overlay')) paint();
    }
  }

  return { show, replay, prepare, setPage, animated, active: () => Boolean(owner), repaint: queueDraw };
})();

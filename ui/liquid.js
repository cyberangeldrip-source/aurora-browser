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
    uniform vec4 area;
    void main() {
      vec3 sum = vec3(0.0);
      vec2 center = area.xy + uv * area.zw;
      for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
          vec2 offset = (vec2(float(x), float(y)) - 1.5) * 0.25 * footprint;
          sum += texture2D(source, center + offset).rgb;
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
    uniform vec4 blurBounds;
    uniform vec4 surface;
    uniform vec4 material;
    uniform vec3 pointer;
    uniform float radius;

    ${glassProfile}

    vec2 sceneUV(vec2 point) { return vec2(point.x / viewport.x, 1.0 - point.y / viewport.y); }

    vec3 sampleScene(vec2 point) { return texture2D(scene, sceneUV(point)).rgb; }
    vec3 sampleSoft(vec2 point) {
      vec2 local = (point - blurBounds.xy) / blurBounds.zw;
      return texture2D(softScene, vec2(local.x, 1.0 - local.y)).rgb;
    }
    float luminance(vec3 color) { return dot(color, vec3(0.2126, 0.7152, 0.0722)); }

    vec3 classicGlass(vec2 point, vec2 center, vec3 soft) {
      vec3 edge = glassContour(point, surface.zw, radius);
      float lower = smoothstep(0.24, 0.89, edge.y)
                  * smoothstep(surface.w * 0.47, surface.w * 0.85, point.y);
      float lens = (1.0 - smoothstep(0.0, clamp(radius, 1.0, 21.0), -edge.z)) * lower;
      if (lens < 0.01) return soft;
      vec2 pointR = center + edge.xy * (4.0 + 16.0 * lens * lens);
      vec2 neighbor = edge.xy * 3.5;
      vec2 red = pointR + edge.xy * (lens * 8.0);
      vec2 blue = pointR - edge.xy * (lens * 7.0);
      vec3 direct = vec3(sampleScene(red).r, sampleScene(pointR).g, sampleScene(blue).b);
      if (material.z > 0.5) return mix(soft, direct, lens * 0.94);
      vec3 positive = vec3(sampleScene(red + neighbor).r, sampleScene(pointR + neighbor).g, sampleScene(blue + neighbor).b);
      vec3 negative = vec3(sampleScene(red - neighbor).r, sampleScene(pointR - neighbor).g, sampleScene(blue - neighbor).b);
      vec3 transmitted = direct * 0.5 + (positive + negative) * 0.25;
      return mix(soft, transmitted, lens * 0.94);
    }

    vec3 opticalGlass(vec2 point, vec2 center, vec3 soft) {
      vec3 edge = glassContour(point, surface.zw, radius);
      float depth = -edge.z;
      float coverage = smoothstep(-0.65, 0.65, depth);
      if (coverage <= 0.0) return soft;

      float tint = material.x;
      float light = material.y;
      vec3 substrate = mix(vec3(0.073, 0.091, 0.145), vec3(0.976, 0.981, 1.0), light);
      float contrast = mix(luminance(soft), 1.0 - luminance(soft), light);
      float adaptive = smoothstep(0.14, 0.83, contrast) * (0.30 + material.z * 0.10);
      float bodyTint = clamp(tint * (1.60 - material.w * 0.22)
          + smoothstep(0.0, 0.16, tint) * adaptive, 0.0, 0.94);
      vec3 color = mix(soft, substrate, bodyTint);

      float slope;
      vec3 bevel = glassBevel(edge, surface.zw, slope);
      if (slope > 0.01) {
        vec2 lensPoint = center + bevel.xy;
        vec2 separation = edge.xy * (0.95 * slope * slope);
        vec3 transmitted = vec3(sampleScene(lensPoint + separation).r,
                                sampleScene(lensPoint).g,
                                sampleScene(lensPoint - separation).b);
        vec3 scatter = sampleSoft(lensPoint);
        float detail = slope * (0.30 + 0.34 * slope) * (1.0 - tint * 0.6);
        vec3 lens = mix(mix(scatter, transmitted, detail), substrate,
                        bodyTint * (1.0 - 0.54 * slope));
        color = mix(color, lens, slope);

        vec3 reflected = sampleScene(center + edge.xy * (3.0 + 8.0 * slope));
        float fresnel = 0.04 + 0.96 * pow(1.0 - bevel.z, 3.0);
        color = mix(color, reflected, fresnel * (0.34 - light * 0.13) * slope);
        vec2 toPointer = (center - pointer.xy) / 108.0;
        float interaction = exp(-dot(toPointer, toPointer)) * pointer.z;
        float brightness = 0.64 + 0.36 * luminance(reflected);
        color = lightGlassEdge(color, edge, interaction, brightness);
      }

      return mix(soft, color, coverage);
    }

    void main() {
      vec2 center = bounds.xy + vec2(uv.x, 1.0 - uv.y) * bounds.zw;
      vec2 point = center - surface.xy;
      vec3 soft = sampleSoft(center);
      vec3 color = material.x < 0.0 ? classicGlass(point, center, soft) : opticalGlass(point, center, soft);
      // Dither the final 8-bit conversion without introducing visible stripes.
      float noise = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715))));
      gl_FragColor = vec4(color + (noise - 0.5) / 255.0, 1.0);
    }
  `;

  let renderer;
  let warmTask;
  let owner;
  let key;
  let frame;
  let cache;
  let request;
  let source;
  let dirty = false;
  let captureTimer;
  let lastCapture = -Infinity;
  let opening;
  let motion;
  let closing;
  let idleTimer;
  let pendingDraw;
  let highlight;
  let liveFrameAt = -Infinity;
  let livePending;
  let liveDecoding = false;
  let generation = 0;
  let fallbackOnly = false;
  const sampleAge = 3500;
  const resize = new ResizeObserver(() => queueDraw());
  const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)');
  const animated = () => !document.documentElement.classList.contains('no-motion') && !reducedMotion.matches;
  const closed = { transform: 'translateY(-5px) scale(.98, .97)', opacity: 0 };
  const closedPane = { transform: 'translateY(8px) scale(.992)', opacity: 0 };
  const opened = { transform: 'none', opacity: 1 };
  const ease = 'cubic-bezier(.18,.82,.24,1)';

  document.addEventListener('pointermove', event => {
    if (!owner || !frame || !animated() || document.documentElement.classList.contains('classic-glass')) return;
    if (event.pointerType === 'touch') return;
    const box = owner.getBoundingClientRect();
    const edge = Math.min(event.clientX - box.left, box.right - event.clientX,
      event.clientY - box.top, box.bottom - event.clientY);
    const next = edge >= 0 && edge < 92 && owner.contains(event.target)
      ? [event.clientX, event.clientY, 1 - edge / 92] : null;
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
    canvas.addEventListener('webglcontextlost', event => {
      event.preventDefault();
      if (renderer?.canvas !== canvas) return;
      owner?.classList.remove('glass-ready');
      canvas.remove();
      renderer = null;
      canvas.addEventListener('webglcontextrestored', () => {
        renderer = undefined;
        warm();
      }, { once: true });
    }, { once: true });
    canvas.addEventListener('webglcontextlost', () => {
      if (renderer?.canvas !== canvas) return;
      owner?.classList.remove('glass-ready');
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

    const prefilterProgram = program(prefilter, ['source', 'footprint', 'area']);
    const blurProgram = program(gaussian, ['source', 'texel', 'centerWeight', 'taps[0]']);
    const glassProgram = program(glass, ['scene', 'softScene', 'viewport', 'bounds', 'blurBounds', 'surface', 'material', 'pointer', 'radius']);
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
    let imageWidth;
    let imageHeight;
    let blurred;
    let previousBlur;
    let region;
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

    function soften(sample, blur, rect) {
      if (uploaded !== sample) {
        useTexture(0, original);
        gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, !sample.live);
        if (imageWidth === sample.image.width && imageHeight === sample.image.height) {
          gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, sample.image);
        } else {
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, sample.image);
          imageWidth = sample.image.width;
          imageHeight = sample.image.height;
        }
        uploaded = sample;
        blurred = null;
      }
      if (blur === 0) return [0, 0, sample.width, sample.height];
      const pad = Math.ceil(blur * 2.7 + 38);
      const snap = 16;
      const x = Math.max(0, Math.floor((rect.left - pad) / snap) * snap);
      const y = Math.max(0, Math.floor((rect.top - sample.top - pad) / snap) * snap);
      const right = Math.min(sample.width, Math.ceil((rect.left + rect.width + pad) / snap) * snap);
      const bottom = Math.min(sample.height, Math.ceil((rect.top - sample.top + rect.height + pad) / snap) * snap);
      const crop = [x, y, Math.max(1, right - x), Math.max(1, bottom - y)];
      if (blurred === sample && previousBlur === blur && region.every((value, i) => value === crop[i])) return region;
      const [, , cropWidth, cropHeight] = crop;
      let scale = blur <= 2 ? Math.min(1, 1500 / Math.max(cropWidth, cropHeight))
        : Math.min(.72, (sample.live ? 660 : 760) / Math.max(cropWidth, cropHeight));
      const sigma = blur * .82;
      while (scale * sigma > 6.5) scale *= .5;
      const w = Math.max(1, Math.round(cropWidth * scale));
      const h = Math.max(1, Math.round(cropHeight * scale));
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
      gl.uniform2f(uniforms.footprint, cropWidth / (width * sample.width), cropHeight / (height * sample.height));
      gl.uniform4f(uniforms.area, x / sample.width, 1 - bottom / sample.height,
        cropWidth / sample.width, cropHeight / sample.height);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      gaussianPass(vertical.textureId, horizontal, 1 / width, 0, sigma * width / cropWidth);
      gaussianPass(horizontal.textureId, vertical, 0, 1 / height, sigma * height / cropHeight);
      blurred = sample;
      previousBlur = blur;
      region = crop;
      return region;
    }

    return {
      canvas,
      draw(sample, rect, surface, radius, blur, material) {
        const crop = soften(sample, blur, rect);
        if (!crop) return false;
        const ratio = Math.min(window.devicePixelRatio || 1, 2, Math.sqrt(900_000 / (rect.width * rect.height)));
        const outputWidth = Math.max(1, Math.round(rect.width * ratio));
        const outputHeight = Math.max(1, Math.round(rect.height * ratio));
        if (canvas.width !== outputWidth) canvas.width = outputWidth;
        if (canvas.height !== outputHeight) canvas.height = outputHeight;
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        gl.viewport(0, 0, outputWidth, outputHeight);
        const uniforms = drawWith(glassProgram);
        useTexture(0, original);
        useTexture(1, blur === 0 ? original : vertical.textureId);
        gl.uniform1i(uniforms.scene, 0);
        gl.uniform1i(uniforms.softScene, 1);
        gl.uniform2f(uniforms.viewport, sample.width, sample.height);
        gl.uniform4f(uniforms.bounds, rect.left, rect.top - sample.top, rect.width, rect.height);
        gl.uniform4fv(uniforms.blurBounds, crop);
        gl.uniform4f(uniforms.surface, surface.left, surface.top - sample.top, surface.width, surface.height);
        gl.uniform4fv(uniforms.material, material);
        gl.uniform3f(uniforms.pointer, highlight?.[0] ?? 0, (highlight?.[1] ?? 0) - sample.top, highlight?.[2] ?? 0);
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
        imageWidth = imageHeight = undefined;
        width = height = undefined;
      },
    };
  }

  function warm() {
    if (renderer !== undefined || (warmTask && !opening)) return;
    if (warmTask) cancelIdleCallback(warmTask);
    warmTask = requestIdleCallback(() => {
      warmTask = 0;
      try {
        renderer = makeRenderer();
        if (renderer) {
          // Trigger deferred driver compilation away from the first interaction.
          const image = Object.assign(document.createElement('canvas'), { width: 16, height: 16 });
          const box = { left: 0, top: 0, width: 16, height: 16 };
          renderer.draw({ image, width: 16, height: 16, top: 0 }, box, box, 5, 6, [.16, 0, 0, 0]);
          renderer.release();
        }
      } catch {
        renderer = null;
      }
      if (renderer && owner && source && !closing) {
        owner.prepend(renderer.canvas);
        resize.observe(owner);
        queueDraw();
        scheduleCapture();
      }
    }, { timeout: opening ? 16 : 1250 });
  }

  function paint() {
    if (!owner || !frame || !renderer || closing || fallbackOnly) return;
    const box = layoutBox(owner);
    if (box.width < 4 || box.height < 4 || box.top + box.height <= frame.top) return;
    const style = getComputedStyle(owner);
    const radius = Math.min(parseFloat(style.borderTopLeftRadius) || 16, box.height / 2, box.width / 2);
    const blur = Number.parseFloat(style.getPropertyValue('--blur'));
    const root = document.documentElement;
    const classic = root.classList.contains('classic-glass');
    const tint = classic ? -1 : Number.parseFloat(style.getPropertyValue('--alpha'));
    const clear = owner.matches('#find-panel, #suggest, #tab-preview');
    const material = [tint, Number(root.dataset.theme === 'light'),
      Number(classic ? blur === 0 : owner.matches('.panel, [data-store-install]')), Number(clear)];
    const border = parseFloat(style.borderLeftWidth);
    const canvasBox = { left: box.left + border, top: box.top + border,
      width: box.width - 2 * border, height: box.height - 2 * border };
    renderer.canvas.style.setProperty('--glass-page-inset', Math.max(0, frame.top - canvasBox.top) + 'px');
    if (!renderer.draw(frame, canvasBox, box, radius, blur, material)) return;
    owner.classList.add('glass-ready');
    reveal();
  }

  function queueDraw() {
    if (!owner || !frame || pendingDraw || closing) return;
    // The first decoded image may arrive while the chrome WebView is being
    // resized. Waiting for its next animation frame can miss the reveal.
    if (opening?.layoutReady && renderer) return paint();
    pendingDraw = requestAnimationFrame(() => {
      pendingDraw = null;
      paint();
    });
  }

  function fresh(pageKey, maximumAge = sampleAge) {
    return cache?.key === pageKey && performance.now() - cache.time < maximumAge ? cache.frame : null;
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
    if (cache?.key !== pageKey) cache = null;
    if (!owner) renderer?.release();
  }

  async function prepare(pageKey, readFrame, refresh = false) {
    if (!pageKey || !readFrame || renderer === null || request || (!refresh && fresh(pageKey))) return;
    warm();
    const job = { key: pageKey, generation };
    request = job;
    lastCapture = performance.now();
    try {
      const sample = await readFrame();
      if (!sample?.image || document.hidden || job.generation !== generation) return;
      const image = new Image();
      image.src = 'data:image/jpeg;base64,' + sample.image;
      await image.decode();
      if (job.generation !== generation || (owner && key !== pageKey) || document.hidden || liveFrameAt >= lastCapture) return;
      const decoded = { image, width: sample.width, height: sample.height, top: sample.top };
      cache = { key: pageKey, time: performance.now(), frame: decoded };
      if (owner && source && key === pageKey && !closing) {
        frame = decoded;
        queueDraw();
      }
      if (!owner) releaseWhenIdle();
    } catch {
      // The CSS material remains visible if WebGL or the page sample is unavailable.
    } finally {
      request = null;
      scheduleCapture();
    }
  }

  function live(pageKey, packet) {
    if (key !== pageKey || !owner || !source || closing || fallbackOnly || document.hidden) return;
    livePending = { pageKey, packet, generation };
    if (!liveDecoding) decodeLive();
  }

  async function decodeLive() {
    liveDecoding = true;
    const { pageKey, packet, generation: started } = livePending;
    livePending = null;
    try {
      const bytes = packet instanceof ArrayBuffer ? packet : Uint8Array.from(packet).buffer;
      const header = new DataView(bytes);
      const width = header.getFloat64(0, true);
      const height = header.getFloat64(8, true);
      const top = header.getFloat64(16, true);
      const image = await createImageBitmap(new Blob([new Uint8Array(bytes, 24)], { type: 'image/jpeg' }),
        { imageOrientation: 'flipY' });
      if (generation !== started || key !== pageKey || !owner || !source || closing || fallbackOnly || document.hidden) {
        image.close();
        return;
      }
      liveFrameAt = performance.now();
      const previous = frame;
      frame = { image, width, height, top, live: true };
      previous?.live && previous.image.close();
      queueDraw();
    } catch {
      // A missed compositor frame can be replaced by the next frame or the single-frame path.
    } finally {
      liveDecoding = false;
      if (livePending) decodeLive();
    }
  }

  function scheduleCapture(delay = 20) {
    if (captureTimer || request || !dirty || !owner || !source || closing || !renderer || document.hidden) return;
    captureTimer = setTimeout(() => {
      captureTimer = null;
      if (!owner || !source || closing || fallbackOnly || document.hidden) return;
      dirty = false;
      if (performance.now() - liveFrameAt < 175) return;
      prepare(key, source, true);
    }, Math.max(delay, 112 - (performance.now() - lastCapture)));
  }

  function pageMoved(pageKey) {
    if (cache?.key === pageKey) cache = null;
    if (key !== pageKey || !owner || !source || closing || fallbackOnly) return;
    dirty = true;
    scheduleCapture();
  }

  function resetOpening() {
    clearTimeout(opening?.timer);
    opening?.surface.removeAttribute('data-glass-opening');
    opening = null;
  }

  function reveal() {
    if (!opening?.layoutReady || (!owner.classList.contains('glass-ready') && !opening.expired)) return;
    fallbackOnly = !owner.classList.contains('glass-ready');
    if (fallbackOnly) owner.dispatchEvent(new Event('glass-fallback', { bubbles: true }));
    const from = opening.from;
    resetOpening();
    enter(from);
    owner.dispatchEvent(new Event('glass-reveal'));
  }

  function clearSurface(keepFrame = false) {
    motion?.cancel();
    motion = null;
    resetOpening();
    clearTimeout(captureTimer);
    captureTimer = null;
    dirty = false;
    if (!owner) return;
    generation++;
    resize.unobserve(owner);
    owner.classList.remove('glass-ready');
    const layer = owner.closest('#panel-overlay') ?? owner;
    layer.classList.remove('glass-leaving');
    layer.inert = false;
    renderer?.canvas.remove();
    owner = null;
    highlight = null;
    closing = false;
    if (!keepFrame && frame?.live) frame.image.close();
    frame = null;
    livePending = null;
    fallbackOnly = false;
    source = null;
    releaseWhenIdle();
  }

  function hide() {
    if (!owner || closing) return;
    if (opening || !animated()) return clearSurface();
    const target = owner;
    const layer = target.closest('#panel-overlay') ?? target;
    layer.classList.add('glass-leaving');
    layer.inert = true;
    const style = getComputedStyle(target);
    const from = { transform: style.transform, opacity: style.opacity };
    motion?.cancel();
    closing = true;
    const exit = target.animate([from, target.classList.contains('panel') ? closedPane : closed],
      { duration: 148, easing: ease, fill: 'both' });
    motion = exit;
    exit.finished.then(() => { if (motion === exit) clearSurface(); }, () => {});
  }

  function enter(from) {
    motion?.cancel();
    motion = null;
    if (!animated()) return;
    const animation = owner.animate([from, opened],
      { duration: owner.classList.contains('panel') ? 245 : 210, easing: ease });
    motion = animation;
    animation.finished.then(() => {
      if (motion !== animation) return;
      motion = null;
    }, () => {});
  }

  function replay(surface) {
    if (owner !== surface || closing) return;
    paint();
    enter(closed);
  }

  function show(surface, pageKey, readFrame, ready, liveExpected = false) {
    if (!surface) return hide();
    if (owner === surface && !closing) {
      if (key !== pageKey || Boolean(source) !== Boolean(readFrame)) {
        generation++;
        livePending = null;
        fallbackOnly = false;
        owner.classList.remove('glass-ready');
        if (frame?.live) frame.image.close();
        liveFrameAt = -Infinity;
        key = pageKey;
        source = readFrame;
        frame = source ? fresh(key) : null;
        dirty = Boolean(source && !frame);
        if (frame) queueDraw();
        else scheduleCapture();
      }
      return;
    }
    let from = surface.classList.contains('panel') ? closedPane : closed;
    const reopening = owner === surface && closing && key === pageKey && !fallbackOnly;
    const sharedFrame = key === pageKey && source ? frame : null;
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
      if (key !== pageKey) liveFrameAt = -Infinity;
      clearSurface(Boolean(readFrame && sharedFrame));
      owner = surface;
      key = pageKey;
    }
    source = readFrame;
    if (ready && !reopening) {
      surface.setAttribute('data-glass-opening', '');
      const pending = opening = { surface, from, layoutReady: false, expired: !source || renderer === null };
      ready.then(() => {
        if (opening !== pending) return;
        pending.layoutReady = true;
        // Only count time spent waiting for pixels once the overlay has bounds.
        pending.timer = setTimeout(() => {
          if (opening !== pending) return;
          pending.expired = true;
          paint();
          reveal();
        }, 280);
        paint();
        reveal();
      });
    }
    if (renderer) {
      if (!reopening) {
        owner.prepend(renderer.canvas);
        resize.observe(owner);
      }
    }
    if (!reopening) frame = source ? sharedFrame ?? fresh(key, liveExpected ? 100 : sampleAge) : null;
    if (source) {
      warm();
      if (frame) paint();
      else if (liveExpected || (request && (request.key !== key || request.generation !== generation))) {
        dirty = true;
        scheduleCapture(24);
      }
      else prepare(key, source);
    }
    if (reopening || (!ready && !(surface instanceof HTMLDialogElement))) enter(from);
  }

  function usingFallback(surface, pageKey) {
    return owner === surface && key === pageKey && fallbackOnly && !closing;
  }

  return { show, replay, warm, prepare, setPage, pageMoved, live, animated, usingFallback,
    active: () => Boolean(owner), repaint: queueDraw };
})();

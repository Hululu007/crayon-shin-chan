// The video remains the decoder, audio clock, caption and PiP source. Only its visible image is replaced.
window.__crayonAttachSuperResolution = function attachSuperResolution(art, options = {}) {
  const video = art.video
  const parent = video.parentElement
  let plan = { mode: options.mode || 'auto', tier: 'off', reason: 'awaiting-context', bypass: true, maxTier: 'low' }
  let lastSample = -Infinity
  const resetPlan = () => {
    plan = { ...plan, tier: 'off', reason: 'awaiting-context', bypass: true }
    lastSample = -Infinity
    options.onReset?.()
  }
  const canvas = document.createElement('canvas')
  canvas.className = 'crayon-super-resolution'
  canvas.setAttribute('aria-hidden', 'true')
  // ArtPlayer places video at 10 and subtitles at 20. Keep its controls above the effect.
  Object.assign(canvas.style, { position: 'absolute', pointerEvents: 'none', display: 'none', zIndex: '11' })
  parent.appendChild(canvas)
  const removers = []
  const programs = []
  const textures = []
  const queries = []
  const fpsSamples = []
  let gl, timer, vao, framebuffer, sourceTexture, intermediate, low, easu, rcas
  let destroyed = false, failure = '', pending = null, pendingVideo = false
  let sourceWidth = 0, sourceHeight = 0, width = 0, height = 0, frameCount = 0
  let layoutDirty = true, lastMediaTime = -1, hdrChecked = false
  let fps = 60, mediaBaseline = null, mediaWindowStart = 0, cadenceStart = 0, cadenceFrames = 0, frameIntervalMs
  let timing = null, lastStatus = '', status = { ...plan }
  const now = () => performance.now()
  const active = () => !destroyed && (!options.isCurrent || options.isCurrent())
  const publish = (state, reason) => {
    if (!active()) return
    status = { ...state, ...(reason ? { tier: 'off', bypass: true, reason } : {}), width, height, fps, frameCount, timerAvailable: !!timer, visible: canvas.style.display !== 'none' }
    const key = [status.mode, status.tier, status.reason, width, height].join(':')
    if (key !== lastStatus) { lastStatus = key; options.onStatus?.({ ...status }) }
  }
  const hide = (reason) => { canvas.style.display = 'none'; publish(plan, reason) }
  const on = (target, event, callback) => {
    target.addEventListener(event, callback)
    removers.push(() => target.removeEventListener(event, callback))
  }
  const cancel = () => {
    if (pending !== null) {
      if (pendingVideo) video.cancelVideoFrameCallback(pending)
      else window.cancelAnimationFrame(pending)
      pending = null
    }
  }
  const shader = (type, source) => {
    const result = gl.createShader(type)
    if (!result) throw new Error('shader-allocation')
    gl.shaderSource(result, source); gl.compileShader(result)
    if (!gl.getShaderParameter(result, gl.COMPILE_STATUS)) { gl.deleteShader(result); throw new Error('shader-compile') }
    return result
  }
  const header = `#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
uniform sampler2D u_in;
uniform vec2 u_outSize;
out vec4 fragColor;
vec2 outPos() { return gl_FragCoord.xy; }
bool splitCompare(vec2 p) { return false; }
float luma(vec3 c) { return c.b * 0.5 + c.r * 0.5 + c.g; }
vec3 dither(vec3 c) { return c; }
`
  const program = (fragment) => {
    const vertex = shader(gl.VERTEX_SHADER, `#version 300 es
void main() {
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}`)
    let pixel, result
    try {
      pixel = shader(gl.FRAGMENT_SHADER, header + fragment)
      result = gl.createProgram()
      if (!result) throw new Error('program-allocation')
      programs.push(result)
      gl.attachShader(result, vertex); gl.attachShader(result, pixel); gl.linkProgram(result)
      if (!gl.getProgramParameter(result, gl.LINK_STATUS)) throw new Error('shader-link')
      return { handle: result, locations: Object.fromEntries(['u_in', 'u_inSize', 'u_outSize', 'u_sharpness', 'u_denoise'].map((name) => [name, gl.getUniformLocation(result, name)])) }
    } finally { gl.deleteShader(vertex); if (pixel) gl.deleteShader(pixel) }
  }
  const texture = () => {
    const result = gl.createTexture()
    if (!result) throw new Error('texture-allocation')
    textures.push(result); gl.bindTexture(gl.TEXTURE_2D, result)
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR)
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR)
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE)
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE)
    return result
  }
  const initialize = () => {
    gl = canvas.getContext('webgl2', { alpha: false, antialias: false, depth: false, stencil: false, premultipliedAlpha: false, preserveDrawingBuffer: false, powerPreference: 'low-power' })
    if (!gl) throw new Error('webgl2-unavailable')
    if (width > gl.getParameter(gl.MAX_TEXTURE_SIZE) || height > gl.getParameter(gl.MAX_TEXTURE_SIZE)) throw new Error('texture-limit')
    const info = gl.getExtension('WEBGL_debug_renderer_info')
    if (info && /swiftshader|llvmpipe|software rasterizer|microsoft basic render/i.test(gl.getParameter(info.UNMASKED_RENDERER_WEBGL))) throw new Error('software-rendering')
    timer = gl.getExtension('EXT_disjoint_timer_query_webgl2')
    low = program(`uniform vec2 u_inSize;
void main() {
  vec2 uv = outPos() / u_outSize;
  vec2 d = 1.0 / u_inSize;
  vec3 c = texture(u_in, uv).rgb;
  vec3 n = texture(u_in, uv + vec2(0.0, d.y)).rgb;
  vec3 s = texture(u_in, uv - vec2(0.0, d.y)).rgb;
  vec3 e = texture(u_in, uv + vec2(d.x, 0.0)).rgb;
  vec3 w = texture(u_in, uv - vec2(d.x, 0.0)).rgb;
  vec3 lo = min(c, min(min(n, s), min(e, w)));
  vec3 hi = max(c, max(max(n, s), max(e, w)));
  fragColor = vec4(clamp(c + (c - (n+s+e+w)*0.25)*0.15, lo, hi), 1.0);
}`)
    easu = program(options.shaders.easu); rcas = program(options.shaders.rcas)
    sourceTexture = texture(); intermediate = texture()
    vao = gl.createVertexArray(); framebuffer = gl.createFramebuffer()
    if (!vao || !framebuffer) throw new Error('framebuffer-allocation')
    gl.bindVertexArray(vao); gl.disable(gl.BLEND); gl.disable(gl.DEPTH_TEST)
    // Every pass uses a bottom-left texture origin, including the uploaded video.
    gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true)
  }
  const clearQueries = () => {
    for (const item of queries.splice(0)) gl.deleteQuery(item.query)
    timing = null
  }
  const poll = () => {
    if (!timer) return
    if (gl.getParameter(timer.GPU_DISJOINT_EXT)) { clearQueries(); return }
    while (queries.length && gl.getQueryParameter(queries[0].query, gl.QUERY_RESULT_AVAILABLE)) {
      const item = queries.shift()
      const gpuMs = gl.getQueryParameter(item.query, gl.QUERY_RESULT) / 1e6
      gl.deleteQuery(item.query)
      if (gpuMs > 0 && Number.isFinite(gpuMs) && now() - item.at < 1000) timing = { gpuMs, timingTier: item.tier, at: item.at }
    }
  }
  const geometry = () => {
    const box = video.getBoundingClientRect(), outer = parent.getBoundingClientRect()
    const style = window.getComputedStyle(video)
    if (style.transform && style.transform !== 'none') return false
    if (style.objectFit && !['contain', 'fill', ''].includes(style.objectFit)) return false
    let w = box.width, h = box.height
    if (style.objectFit !== 'fill' && video.videoWidth && video.videoHeight) {
      const scale = Math.min(w / video.videoWidth, h / video.videoHeight)
      w = video.videoWidth * scale; h = video.videoHeight * scale
    }
    if (!(w > 0 && h > 0)) return false
    const ratio = Math.min(window.devicePixelRatio || 1, 2, 3840 / w, 2160 / h)
    const nextWidth = Math.max(1, Math.round(w * ratio)), nextHeight = Math.max(1, Math.round(h * ratio))
    Object.assign(canvas.style, { left: `${box.left - outer.left + (box.width - w) / 2}px`, top: `${box.top - outer.top + (box.height - h) / 2}px`, width: `${w}px`, height: `${h}px` })
    if (width !== nextWidth || height !== nextHeight) {
      width = nextWidth; height = nextHeight; canvas.width = width; canvas.height = height
      if (gl) clearQueries()
      if (gl && (width > gl.getParameter(gl.MAX_TEXTURE_SIZE) || height > gl.getParameter(gl.MAX_TEXTURE_SIZE))) throw new Error('texture-limit')
    }
    return true
  }
  const draw = (pipeline, input, target) => {
    gl.bindFramebuffer(gl.FRAMEBUFFER, target); gl.viewport(0, 0, width, height)
    gl.useProgram(pipeline.handle)
    gl.activeTexture(gl.TEXTURE0); gl.bindTexture(gl.TEXTURE_2D, input)
    gl.uniform1i(pipeline.locations.u_in, 0)
    gl.uniform2f(pipeline.locations.u_outSize, width, height)
    gl.uniform2f(pipeline.locations.u_inSize, video.videoWidth, video.videoHeight)
    gl.uniform1f(pipeline.locations.u_sharpness, 0.65)
    gl.uniform1i(pipeline.locations.u_denoise, 1)
    gl.drawArrays(gl.TRIANGLES, 0, 3)
  }
  const render = (tier) => {
    if (!gl) initialize()
    gl.bindVertexArray(vao)
    let query = null
    if (timer && frameCount % 4 === 0 && queries.length < 3 && !gl.getParameter(timer.GPU_DISJOINT_EXT)) {
      query = gl.createQuery()
      if (query) gl.beginQuery(timer.TIME_ELAPSED_EXT, query)
    }
    try {
      gl.bindTexture(gl.TEXTURE_2D, sourceTexture)
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, video)
      if (tier === 'high') {
        if (intermediate.width !== width || intermediate.height !== height) {
          gl.bindTexture(gl.TEXTURE_2D, intermediate)
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, null)
          gl.bindFramebuffer(gl.FRAMEBUFFER, framebuffer)
          gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, intermediate, 0)
          if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) throw new Error('framebuffer-incomplete')
          intermediate.width = width; intermediate.height = height
        }
        draw(easu, sourceTexture, framebuffer); draw(rcas, intermediate, null)
      } else draw(tier === 'balanced' ? easu : low, sourceTexture, null)
      const error = gl.getError()
      if (error !== gl.NO_ERROR) throw new Error('gpu-render')
    } finally {
      if (query) { gl.endQuery(timer.TIME_ELAPSED_EXT); queries.push({ query, tier, at: now() }) }
    }
    frameCount++; canvas.style.display = 'block'
  }
  const resetCadence = () => {
    mediaBaseline = null; mediaWindowStart = 0; fpsSamples.length = 0
    cadenceStart = 0; cadenceFrames = 0; frameIntervalMs = undefined
  }
  const sampleCadence = (stamp, metadata) => {
    if (metadata && mediaBaseline) {
      const elapsed = metadata.mediaTime - mediaBaseline.mediaTime
      const count = metadata.presentedFrames - mediaBaseline.presentedFrames
      if (elapsed > 0 && elapsed < 0.5 && count > 0 && count < 30) {
        fpsSamples.push(Math.max(1, Math.min(240, count / elapsed)))
        if (fpsSamples.length > 120) fpsSamples.shift()
      }
    }
    if (metadata) {
      mediaBaseline = metadata
      if (!mediaWindowStart) mediaWindowStart = stamp
      if (stamp - mediaWindowStart >= 500) {
        // Isolated PTS gaps must not reset calibration or erase the decoder-drop window.
        if (fpsSamples.length) {
          fpsSamples.sort((a, b) => a - b)
          const middle = Math.floor(fpsSamples.length / 2)
          fps = fpsSamples.length % 2 ? fpsSamples[middle] : (fpsSamples[middle - 1] + fpsSamples[middle]) / 2
        }
        fpsSamples.length = 0; mediaWindowStart = stamp
      }
    }
    cadenceFrames++
    if (!cadenceStart) cadenceStart = stamp
    if (stamp - cadenceStart >= 1000) {
      frameIntervalMs = (stamp - cadenceStart) / cadenceFrames
      cadenceStart = stamp; cadenceFrames = 0
    }
  }
  const tick = (stamp, metadata) => {
    pending = null
    if (!active()) { hide('inactive-session'); return }
    try {
      const hidden = document.hidden || document.pictureInPictureElement === video || document.fullscreenElement === video
      const captions = Array.from(video.textTracks || []).some((track) => track.mode === 'showing')
      if (hidden || art.__capture || captions || failure) { hide(failure || (captions ? 'native-subtitles' : hidden ? 'hidden' : 'capture')); return }
      if (!metadata && lastMediaTime === video.currentTime) { schedule(); return }
      lastMediaTime = video.currentTime
      if (layoutDirty) { if (!geometry()) { hide('video-layout'); return }; layoutDirty = false }
      sampleCadence(stamp, metadata)
      if (sourceWidth !== video.videoWidth || sourceHeight !== video.videoHeight) {
        sourceWidth = video.videoWidth; sourceHeight = video.videoHeight
        if (gl) clearQueries()
        timing = null; resetCadence(); hdrChecked = false; layoutDirty = true; resetPlan()
      }
      if (!hdrChecked && video.readyState >= 2 && typeof VideoFrame === 'function') {
        const frame = new VideoFrame(video)
        const transfer = frame.colorSpace?.transfer
        frame.close(); hdrChecked = true
        if (['smpte2084', 'arib-std-b67'].includes(transfer)) { failure = 'hdr-source'; hide(failure); return }
      }
      if (gl) poll()
      const quality = video.getVideoPlaybackQuality?.()
      const measured = timing && stamp - timing.at < 1000 ? timing : {}
      if (stamp - lastSample >= 250) {
        lastSample = stamp
        options.onSample?.({ now: stamp, sourceWidth, sourceHeight, outputWidth: width, outputHeight: height, fps: fps * (video.playbackRate || 1), frameIntervalMs, totalFrames: quality?.totalVideoFrames ?? video.webkitDecodedFrameCount, droppedFrames: quality?.droppedVideoFrames ?? video.webkitDroppedFrameCount, gpuMs: measured.gpuMs, timingTier: measured.timingTier, paused: video.paused || video.ended, hidden: false, supported: true })
      }
      const state = plan
      if (state.tier !== 'off' && video.readyState >= 2 && !video.seeking) render(state.tier)
      else canvas.style.display = 'none'
      publish(state)
    } catch (error) { failure = error?.message === 'software-rendering' ? error.message : 'gpu-unavailable'; hide(failure) }
    if (!failure) schedule()
  }
  function schedule() {
    if (!active() || pending !== null || failure || document.hidden || video.paused || video.ended || plan.mode === 'off') return
    pendingVideo = typeof video.requestVideoFrameCallback === 'function'
    pending = pendingVideo ? video.requestVideoFrameCallback(tick) : window.requestAnimationFrame(tick)
  }
  const wake = () => {
    cancel()
    if (gl) clearQueries()
    layoutDirty = true; lastMediaTime = -1
    resetCadence(); timing = null
    if (document.hidden || video.paused || video.ended) { resetPlan(); hide(document.hidden ? 'hidden' : 'paused') }
    else schedule()
  }
  for (const event of ['loadeddata', 'playing', 'pause', 'ended', 'seeked', 'resize', 'ratechange', 'enterpictureinpicture', 'leavepictureinpicture']) on(video, event, wake)
  for (const event of ['aspectRatio', 'flip', 'fullscreen', 'fullscreenWeb']) {
    art.on(event, wake)
    removers.push(() => art.off(event, wake))
  }
  on(video, 'seeking', () => { cancel(); hide('seeking') })
  if (video.textTracks?.addEventListener) on(video.textTracks, 'change', wake)
  on(document, 'visibilitychange', wake); on(document, 'fullscreenchange', wake)
  on(canvas, 'webglcontextlost', (event) => { event.preventDefault(); failure = 'gpu-context-lost'; cancel(); hide(failure) })
  let observer
  if (typeof ResizeObserver === 'function') { observer = new ResizeObserver(wake); observer.observe(parent); observer.observe(video) }
  const destroy = () => {
    if (destroyed) return
    destroyed = true; cancel(); observer?.disconnect()
    canvas.style.display = 'none'; status = { ...status, tier: 'off', reason: 'destroyed', visible: false }
    for (const remove of removers) remove()
    if (gl) {
      clearQueries()
      for (const handle of programs) gl.deleteProgram(handle)
      for (const handle of textures) gl.deleteTexture(handle)
      if (framebuffer) gl.deleteFramebuffer(framebuffer)
      if (vao) gl.deleteVertexArray(vao)
      gl.getExtension('WEBGL_lose_context')?.loseContext()
    }
    canvas.remove()
  }
  const setPlan = (next, context) => {
    if (!active()) return false
    if (context && (context[0] !== sourceWidth || context[1] !== sourceHeight || context[2] !== width || context[3] !== height)) return false
    plan = { ...next }
    if (plan.bypass) hide(plan.reason)
    schedule()
    return true
  }
  wake()
  return { setPlan, destroy, snapshot: () => ({ ...status, frameCount }) }
}

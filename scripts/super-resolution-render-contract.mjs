import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { after, test } from 'node:test'
import vm from 'node:vm'

const source = await readFile(new URL('../native-rust/src/ui/super_resolution.js', import.meta.url), 'utf8')
const policy = await readFile(new URL('../native-rust/src/ui/super_resolution_policy.js', import.meta.url), 'utf8')
const shaders = Object.fromEntries(await Promise.all(['easu', 'rcas'].map(async (name) =>
  [name, await readFile(new URL(`../native-rust/src/ui/shaders/${name}.frag.glsl`, import.meta.url), 'utf8')],
)))
let failures = 0
let checks = 0
const check = (name, run) => test(name, async () => {
  checks++
  try { await run() } catch (error) { failures++; throw error }
})
after(() => { if (!failures) console.log(`[PASS] super-resolution renderer: ${checks} contracts`) })

class Events {
  listeners = new Map()
  addEventListener(name, callback) {
    if (!this.listeners.has(name)) this.listeners.set(name, new Set())
    this.listeners.get(name).add(callback)
  }
  removeEventListener(name, callback) { this.listeners.get(name)?.delete(callback) }
  dispatchEvent(event) {
    event.target ||= this
    for (const callback of [...(this.listeners.get(event.type) || [])]) callback(event)
    return true
  }
}

class Element extends Events {
  constructor(tag, document) {
    super()
    this.tagName = tag.toUpperCase()
    this.ownerDocument = document
    this.children = []
    this.style = { opacity: '', visibility: '', display: '', position: '', cssText: '',
      setProperty(name, value) { this[name] = value }, removeProperty(name) { delete this[name] } }
    this.dataset = {}
    this.attributes = new Map()
    this.isConnected = true
    this.clientWidth = 1280
    this.clientHeight = 720
    this.width = 0
    this.height = 0
    this.hidden = false
    const classes = new Set()
    this.classList = { add: (...names) => names.forEach((name) => classes.add(name)),
      remove: (...names) => names.forEach((name) => classes.delete(name)), contains: (name) => classes.has(name),
      toggle: (name, force) => { const value = force ?? !classes.has(name); value ? classes.add(name) : classes.delete(name); return value } }
  }
  append(...children) { children.forEach((child) => this.appendChild(child)) }
  appendChild(child) { child.remove(); child.parentNode = this; child.parentElement = this; this.children.push(child); return child }
  insertBefore(child, next) {
    child.remove(); child.parentNode = this; child.parentElement = this
    const index = this.children.indexOf(next)
    this.children.splice(index < 0 ? this.children.length : index, 0, child)
    return child
  }
  after(child) { this.parentNode?.insertBefore(child, this.nextSibling) }
  get nextSibling() { return this.parentNode?.children[this.parentNode.children.indexOf(this) + 1] || null }
  remove() {
    if (this.parentNode) this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1)
    this.parentNode = this.parentElement = null
  }
  setAttribute(name, value) { this.attributes.set(name, String(value)) }
  getAttribute(name) { return this.attributes.get(name) ?? null }
  removeAttribute(name) { this.attributes.delete(name) }
  getBoundingClientRect() { return { x: 0, y: 0, left: 0, top: 0, right: this.clientWidth, bottom: this.clientHeight, width: this.clientWidth, height: this.clientHeight } }
  querySelector(selector) { return this.children.find((child) => selector === 'canvas' ? child.tagName === 'CANVAS' : selector === 'video' ? child.tagName === 'VIDEO' : false) || null }
}

function fakeGl(options) {
  const resources = new Set()
  const stats = { draws: 0, uploads: 0, lost: 0, queryStarts: 0, queryReads: 0 }
  const timer = { GPU_DISJOINT_EXT: 0x8fbb, TIME_ELAPSED_EXT: 0x88bf }
  const gl = {
    resources, stats, canvas: null,
    gpuMs: options.gpuMs ?? 0.2, queryReady: options.queryReady !== false, disjoint: false,
    VERTEX_SHADER: 0x8b31, FRAGMENT_SHADER: 0x8b30, COMPILE_STATUS: 0x8b81, LINK_STATUS: 0x8b82,
    ARRAY_BUFFER: 0x8892, STATIC_DRAW: 0x88e4, FLOAT: 0x1406, TRIANGLES: 4, TRIANGLE_STRIP: 5,
    TEXTURE_2D: 0x0de1, TEXTURE0: 0x84c0, TEXTURE_MIN_FILTER: 0x2801, TEXTURE_MAG_FILTER: 0x2800,
    TEXTURE_WRAP_S: 0x2802, TEXTURE_WRAP_T: 0x2803, LINEAR: 0x2601, NEAREST: 0x2600, CLAMP_TO_EDGE: 0x812f,
    RGBA: 0x1908, RGBA8: 0x8058, UNSIGNED_BYTE: 0x1401, FRAMEBUFFER: 0x8d40,
    FRAMEBUFFER_COMPLETE: 0x8cd5, COLOR_ATTACHMENT0: 0x8ce0, COLOR_BUFFER_BIT: 0x4000,
    UNPACK_FLIP_Y_WEBGL: 0x9240, UNPACK_PREMULTIPLY_ALPHA_WEBGL: 0x9241,
    MAX_TEXTURE_SIZE: 0x0d33, MAX_RENDERBUFFER_SIZE: 0x84e8, MAX_VIEWPORT_DIMS: 0x0d3a,
    FRAMEBUFFER_BINDING: 0x8ca6, NO_ERROR: 0, QUERY_RESULT_AVAILABLE: 0x8867, QUERY_RESULT: 0x8866,
    getExtension(name) {
      if (name === 'WEBGL_lose_context') return { loseContext() { stats.lost++ } }
      return name === 'EXT_disjoint_timer_query_webgl2' && options.timer ? timer : null
    },
    getParameter(name) {
      if (name === timer.GPU_DISJOINT_EXT) return gl.disjoint
      return name === gl.MAX_VIEWPORT_DIMS ? [8192, 8192] : name === gl.FRAMEBUFFER_BINDING ? null : 8192
    },
    beginQuery(_target, query) { query.gpuMs = gl.gpuMs; stats.queryStarts++ },
    endQuery() {},
    getQueryParameter(query, name) {
      if (name === gl.QUERY_RESULT_AVAILABLE) return gl.queryReady
      stats.queryReads++
      return query.gpuMs * 1e6
    },
    getShaderParameter() { return !options.compileFailure },
    getShaderInfoLog() { return options.compileFailure ? 'fixture compile failure' : '' },
    getProgramParameter() { return !options.linkFailure }, getProgramInfoLog() { return '' },
    getUniformLocation(_program, name) { return { name } }, getAttribLocation() { return 0 },
    checkFramebufferStatus() { return options.incompleteFramebuffer ? 0 : gl.FRAMEBUFFER_COMPLETE },
    getError() { return gl.NO_ERROR }, isContextLost() { return false },
    drawArrays() { stats.draws++ },
    texImage2D() { stats.uploads++; if (options.uploadFailure) throw new Error('fixture frame upload denied') },
    texSubImage2D() { stats.uploads++; if (options.uploadFailure) throw new Error('fixture frame upload denied') },
  }
  for (const kind of ['Shader', 'Program', 'Texture', 'Framebuffer', 'Buffer', 'VertexArray', 'Query']) {
    gl[`create${kind}`] = () => { const resource = { kind }; resources.add(resource); return resource }
    gl[`delete${kind}`] = (resource) => resources.delete(resource)
  }
  for (const name of ['shaderSource', 'compileShader', 'attachShader', 'detachShader', 'linkProgram', 'useProgram',
    'bindBuffer', 'bufferData', 'enableVertexAttribArray', 'vertexAttribPointer', 'bindTexture', 'texParameteri',
    'pixelStorei', 'activeTexture', 'bindFramebuffer', 'framebufferTexture2D', 'viewport', 'clearColor', 'clear',
    'uniform1i', 'uniform1f', 'uniform2f', 'uniform2fv', 'uniform3f', 'uniform4f', 'bindVertexArray', 'disable', 'enable', 'flush', 'finish']) gl[name] = () => {}
  return gl
}

function harness(options = {}) {
  const doc = new Events()
  doc.hidden = false
  doc.visibilityState = 'visible'
  doc.pictureInPictureElement = null
  const canvases = []
  const gl = fakeGl(options)
  doc.createElement = (tag) => {
    const element = new Element(tag, doc)
    if (tag === 'canvas') {
      canvases.push(element)
      element.getContext = (type) => type === 'webgl2' && !options.unsupported ? (gl.canvas = element, gl) : null
    }
    return element
  }
  doc.body = new Element('body', doc)
  const wrapper = new Element('div', doc)
  const video = new Element('video', doc)
  const subtitle = new Element('div', doc)
  doc.body.append(wrapper)
  wrapper.append(video, subtitle)
  Object.assign(video, { videoWidth: 640, videoHeight: 360, readyState: 4, paused: false, ended: false, seeking: false, currentTime: 2, playbackRate: 1 })
  let now = 1000
  let nextId = 0
  let totalFrames = 1
  let droppedFrames = 0
  let presentedFrames = 1
  let mediaTime = 1 / 60
  let current = true
  const frames = new Map()
  const timers = new Map()
  const observers = new Set()
  video.requestVideoFrameCallback = (callback) => { const id = ++nextId; frames.set(id, callback); return id }
  video.cancelVideoFrameCallback = (id) => frames.delete(id)
  video.getVideoPlaybackQuality = () => ({ totalVideoFrames: totalFrames, droppedVideoFrames: droppedFrames })
  const art = new Events()
  art.video = video
  art.template = { $video: video, $player: wrapper, $subtitle: subtitle }
  art.option = { isLive: false }
  art.on = (name, callback) => { art.addEventListener(name, callback); return art }
  art.off = (name, callback) => { art.removeEventListener(name, callback); return art }
  art.emit = (name, value) => { for (const callback of [...(art.listeners.get(name) || [])]) callback(value) }
  const statuses = []
  const layout = { reads: 0 }
  const context = { document: doc, console, performance: { now: () => now }, devicePixelRatio: 1,
    getComputedStyle: () => {
      layout.reads++
      return { objectFit: video.style.objectFit || 'contain', transform: video.style.transform || 'none', objectPosition: '50% 50%', display: 'block', visibility: 'visible' }
    },
    requestAnimationFrame: (callback) => { const id = ++nextId; frames.set(id, callback); return id },
    cancelAnimationFrame: (id) => frames.delete(id),
    setTimeout: (callback) => { const id = ++nextId; timers.set(id, callback); return id }, clearTimeout: (id) => timers.delete(id),
    setInterval: (callback) => { const id = ++nextId; timers.set(id, callback); return id }, clearInterval: (id) => timers.delete(id),
    ResizeObserver: class { constructor(callback) { this.callback = callback; observers.add(this) } observe() {} disconnect() { observers.delete(this) } },
  }
  context.window = context
  context.addEventListener = (...args) => doc.addEventListener(...args)
  context.removeEventListener = (...args) => doc.removeEventListener(...args)
  vm.runInNewContext(policy, context, { filename: 'super_resolution_policy.js' })
  vm.runInNewContext(source, context, { filename: 'super_resolution.js' })
  const controller = context.__crayonAttachSuperResolution(art, { mode: options.mode || 'auto', shaders, onStatus: (status) => statuses.push(status), isCurrent: () => current })
  const tick = ({ fps = 60, mediaFrames = 1, presented = 1, dropped = 0 } = {}) => {
    now += mediaFrames * 1000 / fps; mediaTime += mediaFrames / fps
    totalFrames += presented + dropped; presentedFrames += presented; droppedFrames += dropped
    const pending = [...frames.values()]; frames.clear()
    for (const callback of pending) callback(now, { mediaTime, presentedFrames, expectedDisplayTime: now + 16, width: 640, height: 360 })
  }
  const run = (count = 4) => { for (let i = 0; i < count; i++) tick() }
  return { controller, art, video, wrapper, subtitle, doc, canvases, gl, frames, timers, observers, statuses, layout, tick, run,
    stale() { current = false } }
}

check('renderer preserves the media element and renders an enlarged sibling canvas', () => {
  const h = harness()
  h.run()
  assert.equal(h.art.video, h.video)
  assert.equal(h.video.parentNode, h.wrapper)
  assert.equal(h.subtitle.parentNode, h.wrapper)
  const canvas = h.canvases.find((item) => item.parentNode === h.wrapper)
  assert.ok(canvas, 'the presentation canvas must follow the ArtPlayer surface through fullscreen')
  assert.ok(h.gl.stats.draws > 0)
  assert.ok(canvas.width > h.video.videoWidth && canvas.height > h.video.videoHeight)
  h.controller.destroy()
})

check('off mode leaves decoding intact and can be re-enabled without another media session', () => {
  const h = harness({ mode: 'off' })
  h.run()
  assert.equal(h.gl.stats.draws, 0)
  const time = h.video.currentTime
  h.controller.setMode('auto'); h.run()
  assert.ok(h.gl.stats.draws > 0)
  h.controller.setMode('off')
  const draws = h.gl.stats.draws
  h.run()
  assert.equal(h.gl.stats.draws, draws)
  assert.equal(h.video.currentTime, time)
  assert.equal(h.video.paused, false)
  h.controller.destroy()
})

check('destroy cancels callbacks, removes its canvas and frees every GPU allocation once', () => {
  const h = harness()
  h.run()
  const late = [...h.frames.values()]
  h.controller.destroy(); h.controller.destroy()
  const draws = h.gl.stats.draws
  for (const callback of late) callback(2000, { mediaTime: 2, presentedFrames: 120 })
  assert.equal(h.gl.stats.draws, draws)
  assert.equal(h.frames.size, 0)
  assert.equal(h.timers.size, 0)
  assert.equal(h.observers.size, 0)
  assert.equal(h.gl.resources.size, 0)
  assert.ok(h.canvases.every((canvas) => !canvas.parentNode))
  assert.notEqual(h.video.style.opacity, '0')
})

check('stale sessions cannot upload frames or publish new renderer state', () => {
  const h = harness()
  h.run()
  h.stale()
  const draws = h.gl.stats.draws
  const uploads = h.gl.stats.uploads
  const statuses = h.statuses.length
  h.run()
  assert.equal(h.gl.stats.draws, draws)
  assert.equal(h.gl.stats.uploads, uploads)
  assert.equal(h.statuses.length, statuses)
  h.controller.destroy()
})

check('unsupported WebGL and shader compilation errors restore original-video playback', () => {
  for (const options of [{ unsupported: true }, { compileFailure: true }, { linkFailure: true }]) {
    const h = harness(options)
    h.run()
    assert.equal(h.gl.stats.draws, 0)
    assert.notEqual(h.video.style.opacity, '0')
    assert.ok(h.statuses.length > 0)
    h.controller.destroy()
    assert.equal(h.gl.resources.size, 0)
  }
})

check('frame upload errors fail the effect without pausing or replacing the media element', () => {
  const h = harness({ uploadFailure: true })
  h.run()
  assert.notEqual(h.video.style.opacity, '0')
  assert.equal(h.art.video, h.video)
  assert.equal(h.video.paused, false)
  assert.equal(h.video.currentTime, 2)
  h.controller.destroy()
  assert.equal(h.gl.resources.size, 0)
})

check('AI capture and Picture-in-Picture bypass the canvas while retaining the source video', () => {
  const h = harness()
  h.run()
  h.art.__capture = { time: h.video.currentTime, paused: false }
  h.video.paused = true
  h.video.dispatchEvent({ type: 'pause' })
  const beforeCapture = h.gl.stats.draws
  h.run()
  assert.equal(h.gl.stats.draws, beforeCapture)
  delete h.art.__capture
  h.video.paused = false
  h.video.dispatchEvent({ type: 'playing' }); h.run()
  h.doc.pictureInPictureElement = h.video
  h.video.dispatchEvent({ type: 'enterpictureinpicture' })
  const beforePip = h.gl.stats.draws
  h.run()
  assert.equal(h.gl.stats.draws, beforePip)
  assert.notEqual(h.video.style.opacity, '0')
  h.doc.pictureInPictureElement = null
  h.video.dispatchEvent({ type: 'leavepictureinpicture' }); h.run()
  assert.ok(h.gl.stats.draws > beforePip)
  h.controller.destroy()
})

check('context loss restores the video and prevents subsequent GPU work', () => {
  const h = harness()
  h.run()
  const canvas = h.canvases.find((item) => item.parentNode)
  assert.ok(canvas)
  canvas.dispatchEvent({ type: 'webglcontextlost', preventDefault() {} })
  const draws = h.gl.stats.draws
  h.run()
  assert.equal(h.gl.stats.draws, draws)
  assert.notEqual(h.video.style.opacity, '0')
  h.controller.destroy()
})

check('completed GPU queries promote lightweight sharpening to FSR EASU and EASU plus RCAS', () => {
  const h = harness({ timer: true })
  h.run(1500)
  assert.equal(h.controller.snapshot().tier, 'high')
  assert.equal(h.controller.snapshot().timerAvailable, true)
  assert.ok(h.statuses.some((state) => state.tier === 'balanced'))
  assert.ok(h.statuses.some((state) => state.tier === 'high'))
  assert.ok(h.gl.stats.queryStarts > 0 && h.gl.stats.queryReads > 0)
  h.controller.destroy()
  assert.equal(h.gl.resources.size, 0)
})

check('periodic decoder drops cannot reset FPS calibration and evade the performance limit', () => {
  const h = harness({ timer: true })
  for (let frame = 1; frame <= 360; frame++) {
    const dropped = frame % 10 === 0 ? 1 : 0
    h.tick({ mediaFrames: 1 + dropped, dropped })
  }
  assert.equal(h.controller.snapshot().tier, 'off')
  assert.equal(h.controller.snapshot().reason, 'performance-limit')
  assert.ok(h.statuses.some((state) => state.reason === 'over-budget'))
  assert.ok(Math.abs(h.controller.snapshot().fps - 60) < 0.01)
  h.controller.destroy()
  assert.equal(h.gl.resources.size, 0)
})

check('an isolated PTS gap preserves nominal FPS and accumulated upgrade headroom', () => {
  const h = harness({ timer: true })
  h.run(300)
  const coldStarts = h.statuses.filter((state) => state.reason === 'cold-start').length
  // A PTS gap is independent of a decoder-reported drop, which has its own policy.
  h.tick({ mediaFrames: 2 })
  h.run(200)
  assert.ok(Math.abs(h.controller.snapshot().fps - 60) < 0.01)
  assert.equal(h.statuses.filter((state) => state.reason === 'cold-start').length, coldStarts)
  assert.equal(h.controller.snapshot().tier, 'balanced')
  h.controller.destroy()
  assert.equal(h.gl.resources.size, 0)
})

check('a sustained real frame-rate change starts fresh performance calibration', () => {
  const h = harness({ timer: true })
  h.run(600)
  assert.equal(h.controller.snapshot().tier, 'balanced')
  const coldStarts = h.statuses.filter((state) => state.reason === 'cold-start').length
  for (let frame = 0; frame < 60; frame++) h.tick({ fps: 30 })
  assert.ok(Math.abs(h.controller.snapshot().fps - 30) < 0.01)
  assert.ok(h.statuses.filter((state) => state.reason === 'cold-start').length > coldStarts)
  assert.equal(h.controller.snapshot().tier, 'low')
  h.controller.destroy()
  assert.equal(h.gl.resources.size, 0)
})

check('30fps timestamp jitter preserves continuous headroom through both FSR upgrades', () => {
  const h = harness({ timer: true })
  const intervals = [31, 35, 33, 34, 32]
  for (let frame = 0; frame < 600; frame++) h.tick({ fps: 1000 / intervals[frame % intervals.length] })
  assert.equal(h.controller.snapshot().tier, 'high')
  assert.ok(h.controller.snapshot().fps > 28 && h.controller.snapshot().fps < 33)
  assert.ok(h.statuses.some((state) => state.tier === 'balanced'))
  assert.ok(h.statuses.filter((state) => state.reason === 'cold-start').length <= 2)
  h.controller.destroy()
  assert.equal(h.gl.resources.size, 0)
})

check('completed timer-query results enforce GPU budgets and recover by a low-tier probe', () => {
  const h = harness({ timer: true })
  h.run(1500)
  h.gl.gpuMs = 20
  h.run(12)
  assert.equal(h.controller.snapshot().tier, 'off')
  assert.equal(h.controller.snapshot().reason, 'performance-limit')
  h.gl.gpuMs = 0.2
  const draws = h.gl.stats.draws
  h.run(600)
  assert.equal(h.gl.stats.draws, draws)
  h.run(330)
  assert.equal(h.controller.snapshot().tier, 'low')
  assert.ok(h.gl.stats.draws > draws)
  assert.ok(h.statuses.some((state) => state.probe))
  h.controller.destroy()
  assert.equal(h.gl.resources.size, 0)
})

check('pause, hidden and source changes discard unfinished GPU queries before resuming', () => {
  for (const transition of ['pause', 'hidden', 'source']) {
    const h = harness({ timer: true, gpuMs: 50, queryReady: false })
    h.run(4)
    assert.ok([...h.gl.resources].some((item) => item.kind === 'Query'))
    h.gl.gpuMs = 0.2
    if (transition === 'pause') {
      h.video.paused = true; h.video.dispatchEvent({ type: 'pause' })
      assert.ok(![...h.gl.resources].some((item) => item.kind === 'Query'))
      h.video.paused = false; h.video.dispatchEvent({ type: 'playing' })
    } else if (transition === 'hidden') {
      h.doc.hidden = true; h.doc.dispatchEvent({ type: 'visibilitychange' })
      assert.ok(![...h.gl.resources].some((item) => item.kind === 'Query'))
      h.doc.hidden = false; h.doc.dispatchEvent({ type: 'visibilitychange' })
    } else { h.video.videoWidth = 960; h.video.videoHeight = 540 }
    h.gl.queryReady = true
    h.run(4)
    assert.equal(h.controller.snapshot().tier, 'low', transition)
    h.controller.destroy()
    assert.equal(h.gl.resources.size, 0)
  }
})

check('disjoint timers invalidate queued samples without promoting from unreliable measurements', () => {
  const h = harness({ timer: true, queryReady: false })
  h.run(4)
  assert.ok([...h.gl.resources].some((item) => item.kind === 'Query'))
  h.gl.disjoint = true
  h.gl.queryReady = true
  h.run(1000)
  assert.equal(h.controller.snapshot().tier, 'low')
  assert.equal(h.gl.stats.queryReads, 0)
  assert.ok(![...h.gl.resources].some((item) => item.kind === 'Query'))
  h.controller.destroy()
  assert.equal(h.gl.resources.size, 0)
})

check('query completion after one second cannot refresh an old overload sample', () => {
  const h = harness({ timer: true, gpuMs: 50, queryReady: false })
  h.run(100)
  h.gl.gpuMs = 0.2
  h.gl.queryReady = true
  h.run(4)
  assert.equal(h.controller.snapshot().tier, 'low')
  assert.notEqual(h.controller.snapshot().reason, 'over-budget')
  h.controller.destroy()
  assert.equal(h.gl.resources.size, 0)
})

check('ArtPlayer flip events bypass transformed video and normal restores the effect', () => {
  const h = harness()
  h.run()
  const canvas = h.canvases.find((item) => item.parentNode)
  const draws = h.gl.stats.draws
  h.video.style.transform = 'matrix(-1, 0, 0, 1, 0, 0)'
  h.art.emit('flip', 'horizontal'); h.run()
  assert.equal(h.gl.stats.draws, draws)
  assert.equal(canvas.style.display, 'none')
  assert.equal(h.controller.snapshot().reason, 'video-layout')
  h.video.style.transform = 'none'
  h.art.emit('flip', 'normal'); h.run()
  assert.ok(h.gl.stats.draws > draws)
  assert.equal(canvas.style.display, 'block')
  assert.notEqual(h.controller.snapshot().tier, 'off')
  h.controller.destroy()
  assert.equal(h.gl.resources.size, 0)
})

check('aspect ratio and fullscreen events refresh geometry and teardown removes ArtPlayer listeners', () => {
  for (const event of ['aspectRatio', 'fullscreen', 'fullscreenWeb']) {
    const h = harness()
    h.run()
    const canvas = h.canvases.find((item) => item.parentNode)
    const reads = h.layout.reads
    h.video.clientWidth = h.wrapper.clientWidth = 1920
    h.video.clientHeight = h.wrapper.clientHeight = 1080
    h.art.emit(event, event === 'aspectRatio' ? '16:9' : true); h.run()
    assert.ok(h.layout.reads > reads, event)
    assert.equal(canvas.width, 1920, event)
    assert.equal(canvas.height, 1080, event)
    assert.equal(h.controller.snapshot().width, 1920)
    const lifecycle = ['aspectRatio', 'flip', 'fullscreen', 'fullscreenWeb']
    for (const name of lifecycle) assert.equal(h.art.listeners.get(name)?.size, 1, name)
    h.controller.destroy()
    const finalReads = h.layout.reads
    const finalDraws = h.gl.stats.draws
    for (const name of lifecycle) {
      assert.equal(h.art.listeners.get(name)?.size, 0, name)
      h.art.emit(name, 'normal')
    }
    h.run()
    assert.equal(h.layout.reads, finalReads)
    assert.equal(h.gl.stats.draws, finalDraws)
    assert.equal(h.frames.size, 0)
    assert.equal(h.gl.resources.size, 0)
  }
})

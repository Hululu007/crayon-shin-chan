import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { access, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const electron = path.join(root, 'node_modules/electron/dist', process.platform === 'win32' ? 'electron.exe' : 'electron')
const marker = '__CRAYON_SR_GPU_RESULT__'

// Executes in a real renderer. Fixtures never fetch media or open a network listener.
async function rendererSmoke(shaders) {
  const ensure = (condition, message) => { if (!condition) throw new Error(message) }
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
  const until = async (check, message, timeout = 8000) => {
    const start = performance.now()
    while (!check()) { if (performance.now() - start > timeout) throw new Error(typeof message === 'function' ? message() : message); await sleep(30) }
  }
  const originalFactory = window.__crayonCreateSuperResolutionPolicy
  const originalContext = HTMLCanvasElement.prototype.getContext
  const contexts = []
  let trial
  HTMLCanvasElement.prototype.getContext = function getContext(type, attributes) {
    const gl = originalContext.call(this, type, attributes)
    if (type !== 'webgl2' || !gl || contexts.some((item) => item.gl === gl)) return gl
    const resources = new Set()
    const sources = new WeakMap()
    const attached = new WeakMap()
    const gpuMs = []
    const used = {}
    const samples = []
    const record = { gl, canvas: this, resources, used, gpuMs, samples, trial, draws: 0, compiles: [] }
    contexts.push(record)
    for (const kind of ['Shader', 'Program', 'Texture', 'Framebuffer', 'Buffer', 'VertexArray', 'Query']) {
      const create = gl[`create${kind}`].bind(gl)
      const release = gl[`delete${kind}`].bind(gl)
      gl[`create${kind}`] = (...args) => { const item = create(...args); if (item) resources.add(item); return item }
      gl[`delete${kind}`] = (item) => { resources.delete(item); return release(item) }
    }
    const shaderSource = gl.shaderSource.bind(gl)
    gl.shaderSource = (shader, code) => { sources.set(shader, code); return shaderSource(shader, code) }
    const compile = gl.compileShader.bind(gl)
    gl.compileShader = (shader) => {
      compile(shader)
      record.compiles.push({ ok: gl.getShaderParameter(shader, gl.COMPILE_STATUS), log: gl.getShaderInfoLog(shader) })
    }
    const attach = gl.attachShader.bind(gl)
    gl.attachShader = (program, shader) => { attached.set(program, `${attached.get(program) || ''}\n${sources.get(shader) || ''}`); return attach(program, shader) }
    let selected
    const use = gl.useProgram.bind(gl)
    gl.useProgram = (program) => { selected = program; return use(program) }
    const extension = gl.getExtension('EXT_disjoint_timer_query_webgl2')
    record.timerAvailable = !!extension
    const parameter = gl.getQueryParameter.bind(gl)
    gl.getQueryParameter = (query, name) => {
      const result = parameter(query, name)
      if (extension && name === gl.QUERY_RESULT && !gl.getParameter(extension.GPU_DISJOINT_EXT) && result > 0) gpuMs.push(result / 1e6)
      return result
    }
    const debug = gl.getExtension('WEBGL_debug_renderer_info')
    record.renderer = debug ? gl.getParameter(debug.UNMASKED_RENDERER_WEBGL) : gl.getParameter(gl.RENDERER)
    let finalPass
    const sampleOutput = () => {
      if (gl.getParameter(gl.FRAMEBUFFER_BINDING) !== null || samples.length >= 3) return
      const pixels = []
      for (const [x, y] of [[0.25, 0.75], [0.75, 0.75], [0.25, 0.25], [0.75, 0.25]]) {
        const value = new Uint8Array(4)
        gl.readPixels(Math.floor(gl.drawingBufferWidth * x), Math.floor(gl.drawingBufferHeight * y), 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, value)
        pixels.push([...value])
      }
      samples.push({ pass: finalPass, width: gl.drawingBufferWidth, height: gl.drawingBufferHeight, pixels })
    }
    const end = gl.endQuery.bind(gl)
    gl.endQuery = (...args) => {
      end(...args)
      // Readbacks synchronize GPU work; keep the verification outside the measured query.
      sampleOutput()
    }
    const draw = gl.drawArrays.bind(gl)
    gl.drawArrays = (...args) => {
      draw(...args)
      record.draws++
      const code = attached.get(selected) || ''
      const pass = code.includes('easuSet(') ? 'easu' : code.includes('FSR_RCAS_LIMIT') ? 'rcas' : 'low'
      used[pass] = (used[pass] || 0) + 1
      finalPass = pass
      if (!extension) sampleOutput()
    }
    return gl
  }
  const source = document.createElement('canvas')
  source.width = 320; source.height = 180
  const sourceContext = source.getContext('2d', { alpha: false })
  const paint = () => {
    for (const [color, x, y] of [['#ff0000', 0, 0], ['#00ff00', 160, 0], ['#0000ff', 0, 90], ['#ffff00', 160, 90]]) {
      sourceContext.fillStyle = color; sourceContext.fillRect(x, y, 160, 90)
    }
    sourceContext.strokeStyle = '#ffffff'; sourceContext.lineWidth = 1
    sourceContext.beginPath(); sourceContext.moveTo(140, 80); sourceContext.lineTo(180, 100); sourceContext.stroke()
  }
  paint()
  const stream = source.captureStream(30)
  const interval = setInterval(paint, 1000 / 30)
  const wrapper = document.createElement('div')
  Object.assign(wrapper.style, { position: 'relative', width: '1280px', height: '720px', background: '#000000' })
  document.body.append(wrapper)
  window.Artplayer.LOG_VERSION = false
  const art = new window.Artplayer({ container: wrapper, url: 'offline.fixture', type: 'stream', muted: true,
    autoplay: false, setting: true, aspectRatio: true, fullscreenWeb: true,
    customType: { stream(video) { video.srcObject = stream } } })
  const video = art.video
  const player = art.template.$player
  const subtitle = art.template.$subtitle
  video.playsInline = true
  subtitle.textContent = 'subtitle fixture'
  const playerChildren = player.children.length
  const sameGeometry = (canvas) => {
    const output = canvas.getBoundingClientRect(), media = video.getBoundingClientRect()
    const expected = { left: media.left, top: media.top, width: media.width, height: media.height }
    if (getComputedStyle(video).objectFit === 'contain') {
      const scale = Math.min(media.width / source.width, media.height / source.height)
      expected.width = source.width * scale; expected.height = source.height * scale
      expected.left += (media.width - expected.width) / 2; expected.top += (media.height - expected.height) / 2
    }
    return Object.keys(expected).every((name) => Math.abs(output[name] - expected[name]) <= 1)
  }
  const results = []
  let controller
  try {
    await until(() => video.srcObject === stream, 'ArtPlayer did not attach the offline stream')
    await video.play()
    await until(() => video.readyState >= 2 && video.videoWidth === 320, 'synthetic video never produced a frame')
    for (const tier of ['low', 'balanced', 'high']) {
      trial = tier
      // The real low policy runs normally. Fixed higher tiers isolate both shader output paths.
      window.__crayonCreateSuperResolutionPolicy = tier === 'low' ? originalFactory : ({ mode }) => {
        let selectedMode = mode
        const state = () => ({ mode: selectedMode, tier: selectedMode === 'off' ? 'off' : tier, maxTier: tier, bypass: selectedMode === 'off', reason: '', budgetMs: 4 })
        return { snapshot: state, reset: state, setMode(next) { selectedMode = next; return state() }, update: state }
      }
      const statuses = []
      controller = window.__crayonAttachSuperResolution(art, { mode: tier, shaders, onStatus: (status) => statuses.push(status), isCurrent: () => true })
      await until(() => controller.snapshot().frameCount >= 20, () => `${tier} did not render 20 frames: ${JSON.stringify({ hidden: document.hidden, paused: video.paused, readyState: video.readyState, snapshot: controller.snapshot(), status: statuses.at(-1), contexts: contexts.map((record) => ({ draws: record.draws, compiles: record.compiles, renderer: record.renderer, gpuMs: record.gpuMs })) })}`)
      const record = contexts.find((item) => item.trial === tier)
      ensure(record, `${tier} did not create WebGL2`)
      const layer = Number(getComputedStyle(record.canvas).zIndex)
      ensure(layer > Number(getComputedStyle(video).zIndex) && layer < Number(getComputedStyle(subtitle).zIndex), `${tier} is not layered between the video and subtitles`)
      ensure(record.compiles.length >= 6 && record.compiles.every((item) => item.ok), `${tier} shader compile failed: ${JSON.stringify(record.compiles)}`)
      ensure(record.samples.length > 0, `${tier} produced no default-framebuffer pixels`)
      const image = record.samples.at(-1)
      ensure(image.width > 320 && image.height > 180 && Math.abs(image.width / image.height - 16 / 9) < 0.01, `${tier} did not upscale at the video aspect ratio`)
      const [red, green, blue, yellow] = image.pixels
      ensure(red[0] > 180 && red[1] < 70 && red[2] < 70, `${tier} top-left orientation/color failed: ${red}`)
      ensure(green[1] > 180 && green[0] < 70 && green[2] < 70, `${tier} top-right orientation/color failed: ${green}`)
      ensure(blue[2] > 180 && blue[0] < 70 && blue[1] < 70, `${tier} bottom-left orientation/color failed: ${blue}`)
      ensure(yellow[0] > 180 && yellow[1] > 180 && yellow[2] < 70, `${tier} bottom-right orientation/color failed: ${yellow}`)
      ensure(record.used[tier === 'low' ? 'low' : 'easu'] > 0, `${tier} expected pass never drew`)
      if (tier === 'high') ensure(record.used.rcas > 0 && image.pass === 'rcas', 'high did not present an RCAS output frame')
      if (record.timerAvailable) await until(() => record.gpuMs.length > 0, `${tier} never completed a non-disjoint GPU query`)
      const layouts = []
      if (tier === 'high') {
        const waitLayout = async (name, change) => {
          const before = controller.snapshot().frameCount
          change()
          await until(() => controller.snapshot().frameCount > before + 2 && sameGeometry(record.canvas), () => `${name} did not align the effect with the real ArtPlayer video: ${JSON.stringify({ before, snapshot: controller.snapshot(), hidden: document.hidden, paused: video.paused, video: video.getBoundingClientRect().toJSON(), canvas: record.canvas.getBoundingClientRect().toJSON(), player: player.getBoundingClientRect().toJSON(), style: { transform: getComputedStyle(video).transform, objectFit: getComputedStyle(video).objectFit } })}`)
          ensure(record.canvas.parentElement === player, `${name} detached the effect from ArtPlayer`)
          const box = record.canvas.getBoundingClientRect()
          layouts.push({ name, width: box.width, height: box.height, parent: player.parentElement === document.body ? 'body' : 'container' })
        }
        await waitLayout('4:3', () => { art.aspectRatio = '4:3' })
        ensure(Math.abs(video.getBoundingClientRect().width / video.getBoundingClientRect().height - 4 / 3) < 0.01, 'ArtPlayer aspect-ratio fixture did not apply')
        await waitLayout('default aspect ratio', () => { art.aspectRatio = 'default' })
        await waitLayout('web fullscreen', () => { art.fullscreenWeb = true })
        ensure(player.parentElement === document.body, 'ArtPlayer web fullscreen did not move the player')
        await waitLayout('exit web fullscreen', () => { art.fullscreenWeb = false })
        ensure(player.parentElement === wrapper, 'ArtPlayer web fullscreen did not restore the container')
        for (const flip of ['horizontal', 'vertical']) {
          art.flip = flip
          await until(() => controller.snapshot().reason === 'video-layout' && !controller.snapshot().visible, `${flip} flip did not bypass the untransformed effect`)
          const before = record.draws
          await sleep(100)
          ensure(record.draws === before && !video.paused, `${flip} bypass kept drawing or paused the original video`)
          layouts.push({ name: `${flip} flip`, bypass: controller.snapshot().reason, videoPlaying: !video.paused })
          await waitLayout(`restore ${flip} flip`, () => { art.flip = 'normal' })
        }
      }
      const snapshot = controller.snapshot()
      const beforeOff = record.draws
      controller.setMode('off'); await sleep(100)
      ensure(record.draws === beforeOff, `${tier} kept drawing while off`)
      const effect = record.canvas
      controller.destroy(); controller.destroy(); controller = null
      ensure(!effect.isConnected && player.children.length === playerChildren, `${tier} left its canvas mounted`)
      ensure(record.resources.size === 0, `${tier} leaked ${record.resources.size} GPU allocations`)
      results.push({ tier, policy: tier === 'low' ? 'real' : 'fixed-tier fixture', renderer: record.renderer,
        frames: snapshot.frameCount, width: image.width, height: image.height, executedPasses: record.used,
        pixels: image.pixels, timerAvailable: record.timerAvailable, gpuMs: record.gpuMs.slice(0, 12), layouts, remainingGpuResources: record.resources.size })
    }
    return { ok: true, runtime: navigator.userAgent, source: 'offline canvas MediaStream, 320x180 at 30fps', results }
  } finally {
    controller?.destroy()
    window.__crayonCreateSuperResolutionPolicy = originalFactory
    HTMLCanvasElement.prototype.getContext = originalContext
    clearInterval(interval); video.pause(); video.srcObject = null
    stream.getTracks().forEach((track) => track.stop())
    art.destroy(false)
    wrapper.remove()
  }
}

await access(electron)
const temp = await mkdtemp(path.join(os.tmpdir(), 'crayon-sr-gpu-'))
let child
let exited = false
try {
  const [source, policy, easu, rcas, artplayer] = await Promise.all([
    readFile(path.join(root, 'native-rust/src/ui/super_resolution.js'), 'utf8'),
    readFile(path.join(root, 'native-rust/src/ui/super_resolution_policy.js'), 'utf8'),
    readFile(path.join(root, 'native-rust/src/ui/shaders/easu.frag.glsl'), 'utf8'),
    readFile(path.join(root, 'native-rust/src/ui/shaders/rcas.frag.glsl'), 'utf8'),
    readFile(path.join(root, 'node_modules/artplayer/dist/artplayer.js'), 'utf8'),
  ])
  const payload = `${artplayer}\n${policy}\n${source}\n;(${rendererSmoke.toString()})(${JSON.stringify({ easu, rcas })}).catch(error => ({ok:false,error:{name:error?.name,message:error?.message,stack:error?.stack,value:String(error)}}))`
  const main = `
const { app, BrowserWindow } = require('electron');
const fs = require('node:fs');
const path = require('node:path');
app.setPath('userData', path.join(__dirname, 'profile'));
app.commandLine.appendSwitch('disable-background-timer-throttling');
app.commandLine.appendSwitch('disable-renderer-backgrounding');
const watchdog = setTimeout(() => { console.error('GPU smoke timed out'); app.exit(1); }, 45000);
app.whenReady().then(async () => {
  const window = new BrowserWindow({ show: false, width: 1320, height: 800, webPreferences: { offscreen: true, backgroundThrottling: false, contextIsolation: true, sandbox: true } });
  window.webContents.setFrameRate(60);
  window.webContents.on('paint', () => {});
  window.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
  await window.loadFile(path.join(__dirname, 'index.html'));
  const result = await window.webContents.executeJavaScript(fs.readFileSync(path.join(__dirname, 'payload.js'), 'utf8'), true);
  console.log(${JSON.stringify(marker)} + JSON.stringify(result));
  window.destroy(); clearTimeout(watchdog); app.exit(result.ok ? 0 : 1);
}).catch(error => { console.error(error.stack || error); clearTimeout(watchdog); app.exit(1); });
`
  await Promise.all([writeFile(path.join(temp, 'main.cjs'), main), writeFile(path.join(temp, 'payload.js'), payload),
    writeFile(path.join(temp, 'index.html'), '<!doctype html><html><head><meta charset=utf-8><title>Offline SR GPU smoke</title></head><body style=margin:0></body></html>')])
  const env = { ...process.env }
  delete env.ELECTRON_RUN_AS_NODE
  child = spawn(electron, [path.join(temp, 'main.cjs')], { cwd: temp, env, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] })
  let stdout = '', stderr = ''
  child.stdout.on('data', (chunk) => { stdout = (stdout + chunk).slice(-1024 * 1024) })
  child.stderr.on('data', (chunk) => { stderr = (stderr + chunk).slice(-64 * 1024) })
  const code = await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('Electron GPU smoke exceeded 55 seconds')), 55000)
    child.once('error', (error) => { clearTimeout(timeout); reject(error) })
    child.once('exit', (value) => { exited = true; clearTimeout(timeout); resolve(value) })
  })
  assert.equal(code, 0, `Electron GPU smoke failed (exit ${code}):\n${stderr}\n${stdout}`)
  const line = stdout.split(/\r?\n/).find((item) => item.startsWith(marker))
  assert.ok(line, `GPU result was not returned:\n${stdout}\n${stderr}`)
  const result = JSON.parse(line.slice(marker.length))
  assert.equal(result.ok, true)
  console.log(JSON.stringify(result, null, 2))
  console.log('[PASS] super-resolution GPU smoke: low, EASU and EASU+RCAS rendered enlarged, oriented pixels; GPU resources released')
} finally {
  if (child && !exited && child.pid) {
    if (process.platform === 'win32') await new Promise((resolve) => { const kill = spawn('taskkill.exe', ['/PID', String(child.pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore' }); kill.once('exit', resolve); kill.once('error', resolve) })
    else child.kill('SIGKILL')
    await new Promise((resolve) => { if (exited) resolve(); else { child.once('exit', resolve); setTimeout(resolve, 3000).unref() } })
  }
  await rm(temp, { recursive: true, force: true, maxRetries: 6, retryDelay: 200 })
}

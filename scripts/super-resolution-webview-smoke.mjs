import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { access, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

async function fullscreenSmoke(evaluate, send) {
  const metrics = `(() => { const art = window.__crayonFullscreenSmoke?.art, rect = art?.template.$player.getBoundingClientRect(); return { fullscreen: !!document.fullscreenElement, playerFullscreen: !!art?.fullscreen, viewport: [innerWidth, innerHeight], screen: [screen.width, screen.height], player: rect && [rect.x, rect.y, rect.width, rect.height] } })()`
  const wait = async (predicate, label) => {
    const deadline = Date.now() + 6000
    let value
    do {
      value = await evaluate(metrics)
      if (predicate(value)) return value
      await new Promise((resolve) => setTimeout(resolve, 60))
    } while (Date.now() < deadline)
    throw new Error(`${label}: ${JSON.stringify(value)}`)
  }
  const fullscreen = (value) => value.fullscreen && value.playerFullscreen && value.viewport.every((size, index) => Math.abs(size - value.screen[index]) <= 2) && value.player.every((size, index) => Math.abs(size - [0, 0, ...value.viewport][index]) <= 2)
  const before = await evaluate(metrics)
  assert.equal(before.fullscreen, false, 'Smoke must start in a window')
  const restored = (value) => !value.fullscreen && value.viewport.every((size, index) => Math.abs(size - before.viewport[index]) <= 2)
  const checks = []
  try {
    await evaluate(`(async () => {
      const fixture = document.createElement('div'); fixture.id = 'crayon-fullscreen-smoke';
      Object.assign(fixture.style, { position: 'fixed', left: '0', top: '0', width: '640px', height: '360px', zIndex: '2147483000' }); document.body.append(fixture);
      const art = window.__crayonCreatePlayer({ id: fixture.id, session: fixture.id, kind: 'mp4', url: '', superResolution: 'off' });
      const source = document.createElement('canvas'); source.width = 640; source.height = 360;
      const painter = source.getContext('2d'); painter.fillStyle = '#2563eb'; painter.fillRect(0, 0, source.width, source.height);
      const stream = source.captureStream(10);
      window.__crayonFullscreenSmoke = { fixture, art, stream };
      await Promise.resolve();
      art.video.muted = true; art.video.srcObject = stream; await art.video.play();
      if (!art.video.videoWidth || !Object.getOwnPropertyDescriptor(art, 'fullscreen')?.get) throw new Error('ArtPlayer fullscreen requires real loaded media');
    })()`)
    await evaluate(`window.__crayonFullscreenSmoke.art.template.$player.querySelector('.art-control-fullscreen').click()`)
    checks.push({ name: 'fullscreen button covers the entire monitor', state: await wait(fullscreen, 'DOM fullscreen did not expand the native window') })
    await send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 })
    await send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 })
    checks.push({ name: 'Escape exits fullscreen and restores window size', state: await wait(restored, 'Escape did not restore the window') })
    await evaluate('window.__crayonFullscreenSmoke.art.fullscreen = true')
    await wait(fullscreen, 'Repeated fullscreen entry failed')
    await evaluate(`window.__crayonFullscreenSmoke.art.template.$player.querySelector('.art-control-fullscreen').click()`)
    checks.push({ name: 'fullscreen button restores window size', state: await wait(restored, 'Fullscreen button did not restore the window') })
    await evaluate('window.__crayonFullscreenSmoke.art.video.click(); window.__crayonFullscreenSmoke.art.video.click()')
    checks.push({ name: 'double-click playback handler enters monitor fullscreen', state: await wait(fullscreen, 'Double-click did not enter fullscreen') })
    await evaluate('window.__crayonFullscreenSmoke.art.fullscreen = false')
    await wait(restored, 'Double-click fullscreen did not exit')
    await evaluate('window.__crayonFullscreenSmoke.art.fullscreenWeb = true')
    checks.push({ name: 'web fullscreen retains the normal native window', state: await wait((value) => restored(value) && value.player.every((size, index) => Math.abs(size - [0, 0, ...value.viewport][index]) <= 2), 'Web fullscreen changed native fullscreen') })
    await evaluate('window.__crayonFullscreenSmoke.art.fullscreenWeb = false')
    await evaluate('window.__crayonFullscreenSmoke.art.fullscreen = true')
    await wait(fullscreen, 'Fullscreen entry before disposal failed')
    await evaluate('window.__crayonFullscreenSmoke.art.destroy(false)')
    checks.push({ name: 'player disposal exits native fullscreen', state: await wait(restored, 'Player disposal left the native window fullscreen') })
    return { ok: true, before, checks }
  } finally {
    await evaluate(`(async () => {
      if (document.fullscreenElement) await document.exitFullscreen();
      const state = window.__crayonFullscreenSmoke; state?.art.destroy(false); state?.stream.getTracks().forEach((track) => track.stop()); state?.fixture.remove();
      delete window.__crayonFullscreenSmoke;
    })()`)
  }
}

// No source injection: all application globals come from the executable under test.
async function rendererSmoke() {
  const result = { ok: false, checks: [], runtime: navigator.userAgent, events: [] }
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
  const ensure = (value, message) => { if (!value) throw new Error(message) }
  const until = async (test, message, timeout = 8000) => {
    const end = performance.now() + timeout
    while (!test()) { if (performance.now() > end) throw new Error(typeof message === 'function' ? message() : message); await sleep(30) }
  }
  const id = `crayon-sr-smoke-${Date.now()}`
  const originalContext = HTMLCanvasElement.prototype.getContext
  const originalSend = window.__crayonSend, originalSession = window.__crayonActiveSession
  const originalFrame = HTMLVideoElement.prototype.requestVideoFrameCallback, originalCancel = HTMLVideoElement.prototype.cancelVideoFrameCallback
  const contexts = [], callbacks = new Map(), players = new Set(), autoTransitions = []
  let autoStartedAt = 0, autoTransitionKey = ''
  const fixture = document.createElement('div'), ratio = Math.min(devicePixelRatio || 1, 2)
  fixture.id = id
  Object.assign(fixture.style, { position: 'fixed', left: '0', top: '0', width: `${1920 / ratio}px`, height: `${1080 / ratio}px`, zIndex: '2147483000', background: '#000' })
  document.body.append(fixture)
  window.__crayonSend = (event) => result.events.push(event)
  let stream, interval, recorder, blobUrl, phase = 'lifecycle', pixelReadback = true
  const quality = (video) => { const q = video.getVideoPlaybackQuality?.(); return q ? { totalVideoFrames: q.totalVideoFrames, droppedVideoFrames: q.droppedVideoFrames, corruptedVideoFrames: q.corruptedVideoFrames } : null }
  const state = (art) => ({ ...art.__superResolution.snapshot(), media: { width: art.video.videoWidth, height: art.video.videoHeight, currentTime: art.video.currentTime, paused: art.video.paused, seeking: art.video.seeking, readyState: art.video.readyState, error: art.video.error?.message || null, quality: quality(art.video) } })
  if (originalFrame) {
    HTMLVideoElement.prototype.requestVideoFrameCallback = function (callback) {
      if (!fixture.contains(this)) return originalFrame.call(this, callback)
      const pending = callbacks.get(this) || new Set(); callbacks.set(this, pending)
      const token = originalFrame.call(this, (stamp, metadata) => {
        pending.delete(token); callback(stamp, metadata)
        if (phase === 'auto') {
          const art = [...players].find((item) => item.video === this)
          if (art) {
            const snapshot = state(art), key = [snapshot.tier, snapshot.reason, snapshot.probe, snapshot.visible].join(':')
            if (key !== autoTransitionKey) { autoTransitionKey = key; autoTransitions.push({ elapsedMs: Math.round(performance.now() - autoStartedAt), callbackTime: stamp, mediaTime: metadata.mediaTime, presentedFrames: metadata.presentedFrames, ...snapshot }) }
          }
        }
      })
      pending.add(token); return token
    }
    HTMLVideoElement.prototype.cancelVideoFrameCallback = function (token) { callbacks.get(this)?.delete(token); return originalCancel.call(this, token) }
  }
  HTMLCanvasElement.prototype.getContext = function (type, attributes) {
    const gl = originalContext.call(this, type, attributes)
    if (type !== 'webgl2' || !this.classList.contains('crayon-super-resolution') || !gl || contexts.some((item) => item.gl === gl)) return gl
    const record = { gl, canvas: this, video: this.parentElement.querySelector('video'), phase, resources: new Set(), used: {}, gpuMs: [], samples: [], draws: 0, compiles: [] }
    contexts.push(record)
    const sources = new WeakMap(), attached = new WeakMap()
    for (const kind of ['Shader', 'Program', 'Texture', 'Framebuffer', 'Buffer', 'VertexArray', 'Query']) {
      const create = gl[`create${kind}`].bind(gl), release = gl[`delete${kind}`].bind(gl)
      gl[`create${kind}`] = (...args) => { const item = create(...args); if (item) record.resources.add(item); return item }
      gl[`delete${kind}`] = (item) => { record.resources.delete(item); return release(item) }
    }
    const shaderSource = gl.shaderSource.bind(gl), compile = gl.compileShader.bind(gl), attach = gl.attachShader.bind(gl)
    gl.shaderSource = (shader, code) => { sources.set(shader, code); return shaderSource(shader, code) }
    gl.compileShader = (shader) => { compile(shader); record.compiles.push({ ok: gl.getShaderParameter(shader, gl.COMPILE_STATUS), log: gl.getShaderInfoLog(shader) }) }
    gl.attachShader = (program, shader) => { attached.set(program, `${attached.get(program) || ''}\n${sources.get(shader) || ''}`); return attach(program, shader) }
    const info = gl.getExtension('WEBGL_debug_renderer_info'), timer = gl.getExtension('EXT_disjoint_timer_query_webgl2')
    record.renderer = info ? gl.getParameter(info.UNMASKED_RENDERER_WEBGL) : gl.getParameter(gl.RENDERER); record.timerAvailable = !!timer
    const parameter = gl.getQueryParameter.bind(gl)
    gl.getQueryParameter = (query, name) => { const value = parameter(query, name); if (timer && name === gl.QUERY_RESULT && value > 0 && !gl.getParameter(timer.GPU_DISJOINT_EXT)) record.gpuMs.push(value / 1e6); return value }
    let selected, pass
    const use = gl.useProgram.bind(gl), draw = gl.drawArrays.bind(gl), end = gl.endQuery.bind(gl)
    gl.useProgram = (program) => { selected = program; return use(program) }
    const sample = () => {
      if (!pixelReadback || record.samples.length >= 3 || gl.getParameter(gl.FRAMEBUFFER_BINDING) !== null) return
      const pixels = []
      for (const [x, y] of [[0.25, 0.75], [0.75, 0.75], [0.25, 0.25], [0.75, 0.25]]) {
        const color = new Uint8Array(4)
        gl.readPixels(Math.floor(gl.drawingBufferWidth * x), Math.floor(gl.drawingBufferHeight * y), 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, color); pixels.push([...color])
      }
      record.samples.push({ pass, width: gl.drawingBufferWidth, height: gl.drawingBufferHeight, pixels })
    }
    gl.drawArrays = (...args) => { draw(...args); record.draws++; const code = attached.get(selected) || ''; pass = code.includes('easuSet(') ? 'easu' : code.includes('FSR_RCAS_LIMIT') ? 'rcas' : 'low'; record.used[pass] = (record.used[pass] || 0) + 1; if (!timer) sample() }
    // Keep synchronous pixel readback outside the automatic-policy observation.
    gl.endQuery = (...args) => { end(...args); sample() }
    return gl
  }
  const create = async (session, mode) => {
    const art = window.__crayonCreatePlayer({ id, session, url: blobUrl, kind: 'mp4', live: false, superResolution: mode }); players.add(art)
    ensure(art.__superResolution, `Embedded controller absent: ${JSON.stringify(art.__superResolutionStatus)}`)
    art.video.muted = true; art.video.loop = false; art.video.playsInline = true
    await until(() => art.video.readyState >= 2, () => `Decode unavailable: ${JSON.stringify(state(art))}`); await art.video.play(); return art
  }
  const rendered = async (art, count = 12) => until(() => art.__superResolution.snapshot().frameCount >= count, () => `No real frame work: ${JSON.stringify(state(art))}`)
  const release = async (art, record) => {
    art.destroy(false); art.destroy(false); await sleep(100)
    ensure(!record.canvas.isConnected && record.resources.size === 0 && !(callbacks.get(art.video)?.size), 'Destroy left canvas, GPU resources or frame callbacks')
    ensure(!art.__cleanupError, art.__cleanupError)
  }
  try {
    ensure(!document.hidden, 'WebView is hidden; rendering observations would be throttled')
    ensure(originalFrame && originalCancel && typeof MediaRecorder === 'function', 'WebView lacks video callbacks or MediaRecorder')
    const source = document.createElement('canvas'); source.width = 1280; source.height = 720
    const painter = source.getContext('2d', { alpha: false }); let frame = 0
    const paint = () => {
      for (const [color, x, y] of [['#ff0000', 0, 0], ['#00ff00', 640, 0], ['#0000ff', 0, 360], ['#ffff00', 640, 360]]) { painter.fillStyle = color; painter.fillRect(x, y, 640, 360) }
      painter.fillStyle = '#fff'; painter.fillRect(620 + frame++ % 32, 340, 2, 40)
    }
    paint(); stream = source.captureStream(30); interval = setInterval(paint, 1000 / 30)
    const mimeType = ['video/webm;codecs=vp8', 'video/webm;codecs=vp9', 'video/webm'].find((type) => MediaRecorder.isTypeSupported(type))
    ensure(mimeType, 'No supported offline WebM recorder')
    const chunks = []; recorder = new MediaRecorder(stream, { mimeType, videoBitsPerSecond: 3000000 })
    const recorded = new Promise((resolve, reject) => { recorder.ondataavailable = (event) => { if (event.data.size) chunks.push(event.data) }; recorder.onstop = resolve; recorder.onerror = (event) => reject(event.error || new Error('MediaRecorder failed')) })
    recorder.start(); await sleep(48000); recorder.stop(); await recorded; clearInterval(interval); interval = null; stream.getTracks().forEach((track) => track.stop())
    const blob = new Blob(chunks, { type: mimeType }); ensure(blob.size > 1000, 'Offline encoded fixture is empty'); blobUrl = URL.createObjectURL(blob)
    result.source = { type: 'continuous offline MediaRecorder WebM through real video decoder, without looping', mimeType, bytes: blob.size, width: 1280, height: 720, recordedMs: 48000 }
    const session = `${id}-lifecycle`; let art = await create(session, 'low'); await rendered(art)
    const record = contexts.find((item) => item.video === art.video); ensure(record, 'No real WebGL2 context')
    const video = art.video, canvas = record.canvas
    const layers = Object.fromEntries(Object.entries({ video, canvas, subtitle: art.template.$subtitle, controls: art.template.$controls, controlsParent: art.template.$bottom }).map(([name, element]) => [name, Number(getComputedStyle(element).zIndex)]))
    ensure(art.template.$bottom.contains(art.template.$controls) && layers.canvas > layers.video && layers.canvas < layers.subtitle && layers.canvas < layers.controlsParent, `Incorrect visual layers: ${JSON.stringify(layers)}`)
    ensure(getComputedStyle(canvas).pointerEvents === 'none' && canvas.width === 1920 && canvas.height === 1080, `Incorrect canvas input/output: ${canvas.width}x${canvas.height}`)
    ensure(record.compiles.length === 6 && record.compiles.every((item) => item.ok), `Shader compilation failed: ${JSON.stringify(record.compiles)}`)
    ensure(record.samples.length, 'No real framebuffer pixels'); const pixels = record.samples.at(-1).pixels, [red, green, blue, yellow] = pixels
    ensure(red[0] > 180 && red[1] < 70 && red[2] < 70 && green[1] > 180 && green[0] < 70 && green[2] < 70 && blue[2] > 180 && blue[0] < 70 && blue[1] < 70 && yellow[0] > 180 && yellow[1] > 180 && yellow[2] < 70, `Color/orientation failed: ${JSON.stringify(pixels)}`)
    let colorSpace = null
    if (typeof VideoFrame === 'function') { const vf = new VideoFrame(video); colorSpace = vf.colorSpace.toJSON?.() || { transfer: vf.colorSpace.transfer }; vf.close() }
    result.checks.push({ name: 'decoded 720p to 1080p pixels, visual layers and embedded shaders', pixels, layers, colorSpace, state: state(art) })
    const expected = ['auto', 'off', 'low', 'balanced', 'high'], modes = []
    ensure(JSON.stringify(art.setting.find('crayon-super-resolution')?.selector?.map((item) => item.value)) === JSON.stringify(expected), 'Five menu modes absent')
    for (const mode of expected) {
      const menu = art.setting.find('crayon-super-resolution'), option = menu.selector.find((item) => item.value === mode)
      ensure(typeof menu.onSelect === 'function', 'Menu callback absent'); menu.onSelect.call(art, option, option.$item, new Event('click'))
      await until(() => art.__superResolution.snapshot().mode === mode, `Menu did not apply ${mode}`); modes.push({ mode, label: option.html, state: state(art) })
    }
    result.checks.push({ name: 'real ArtPlayer menu applies all five modes', modes })
    art.__superResolution.setMode('off'); await sleep(80); const off = art.__superResolution.snapshot().frameCount, offDraws = record.draws; await sleep(250)
    ensure(canvas.style.display === 'none' && art.__superResolution.snapshot().frameCount === off && record.draws === offDraws, 'Off mode kept drawing')
    art.__superResolution.setMode('low'); await rendered(art, off + 5); video.pause(); await sleep(80); const paused = art.__superResolution.snapshot().frameCount; await sleep(250)
    ensure(canvas.style.display === 'none' && art.__superResolution.snapshot().frameCount === paused, 'Pause kept drawing'); await video.play(); await rendered(art, paused + 5)
    result.checks.push({ name: 'off, pause and resume stop/restart frame work' })
    const old = art, oldCount = old.__superResolution.snapshot().frameCount; phase = 'replacement'; art = await create(session, 'off')
    ensure(art !== old && window.__crayonPlayers.get(session) === art && !record.canvas.isConnected && record.resources.size === 0, 'Replacement leaked old player')
    const eventStart = result.events.length, replacementStatus = JSON.stringify(art.__superResolutionStatus)
    old.video.dispatchEvent(new Event('playing')); old.video.dispatchEvent(new Event('timeupdate')); old.video.dispatchEvent(new Event('resize')); old.__emit('smoke-late'); old.__superResolution.setMode('high'); old.destroy(false); old.destroy(false); await sleep(150)
    ensure(!result.events.slice(eventStart).some((event) => event.event === 'smoke-late') && old.__superResolution.snapshot().frameCount === oldCount && JSON.stringify(art.__superResolutionStatus) === replacementStatus && window.__crayonPlayers.get(session) === art, 'Stale player altered replacement or emitted late event')
    art.__superResolution.setMode('low'); await rendered(art); const replacement = contexts.find((item) => item.video === art.video)
    const fallbackVideo = art.video, lossTime = fallbackVideo.currentTime, mediaErrors = result.events.filter((event) => event.event === 'error').length
    const contextLoss = replacement.gl.getExtension('WEBGL_lose_context'); ensure(contextLoss, 'Real context-loss test unavailable')
    contextLoss.loseContext(); await until(() => art.__superResolution.snapshot().reason === 'gpu-context-lost', 'Context loss did not bypass the effect')
    await sleep(450)
    ensure(replacement.canvas.style.display === 'none' && !fallbackVideo.paused && fallbackVideo.currentTime > lossTime && result.events.filter((event) => event.event === 'error').length === mediaErrors, 'GPU failure paused the original video or emitted a media error')
    result.checks.push({ name: 'real WebGL context loss falls back while original video continues', contextLossState: state(art), videoTimeBefore: lossTime, videoTimeAfter: fallbackVideo.currentTime })
    await release(art, replacement)
    ensure(!window.__crayonPlayers.has(session), 'Destroyed player remains in map'); result.checks.push({ name: 'replacement, stale events and repeated destroy isolated' })
    phase = 'auto'; pixelReadback = false; autoStartedAt = performance.now()
    const automatic = await create(`${id}-auto`, 'auto'); await rendered(automatic); const autoRecord = contexts.find((item) => item.video === automatic.video)
    const timeline = [], start = autoStartedAt
    for (let i = 0; i <= 40; i++) { timeline.push({ elapsedMs: Math.round(performance.now() - start), ...state(automatic) }); if (i < 40) await sleep(1000) }
    const tiers = [...new Set([...autoTransitions, ...timeline].map((item) => item.tier))]
    result.auto = { policy: 'unmodified embedded policy; no forced tier/timing/frame counters', timeline, transitions: autoTransitions, tiers, timerAvailable: autoRecord.timerAvailable, completedGpuQueries: autoRecord.gpuMs.length, actualPasses: { ...autoRecord.used }, reachedHigh: tiers.includes('high') }
    ensure(timeline.at(-1).frameCount > timeline[0].frameCount + 30, `Auto stopped drawing: ${JSON.stringify(timeline.at(-1))}`)
    if (result.auto.reachedHigh) ensure(autoRecord.used.easu > 0 && autoRecord.used.rcas > 0, 'Auto high status did not execute EASU and RCAS')
    result.checks.push({ name: 'unmodified automatic policy observed for forty seconds', tiers, reachedHigh: result.auto.reachedHigh }); await release(automatic, autoRecord)
    ensure(!window.__crayonPlayers.has(`${id}-auto`), 'Auto player remains in map'); result.ok = true
  } catch (error) { result.error = { message: error?.message, stack: error?.stack } } finally {
    for (const art of players) { try { art.destroy(false) } catch (error) { result.cleanupError = String(error) } }
    if (recorder?.state === 'recording') { try { recorder.stop() } catch {} }
    clearInterval(interval); stream?.getTracks().forEach((track) => track.stop()); if (blobUrl) URL.revokeObjectURL(blobUrl); fixture.remove()
    HTMLCanvasElement.prototype.getContext = originalContext; if (originalFrame) { HTMLVideoElement.prototype.requestVideoFrameCallback = originalFrame; HTMLVideoElement.prototype.cancelVideoFrameCallback = originalCancel }
    window.__crayonSend = originalSend; window.__crayonActiveSession = originalSession
    result.contexts = contexts.map((item) => ({ phase: item.phase, renderer: item.renderer, timerAvailable: item.timerAvailable, draws: item.draws, passes: item.used, compiles: item.compiles, gpuMs: item.gpuMs, samples: item.samples, remainingGpuResources: item.resources.size, pendingVideoFrameCallbacks: callbacks.get(item.video)?.size || 0, canvasConnected: item.canvas.isConnected }))
    result.rendererCleanup = { fixtureRemoved: !fixture.isConnected, bridgePlayersRemaining: [...window.__crayonPlayers.keys()].filter((session) => session.startsWith(id)) }
    if (result.cleanupError || result.rendererCleanup.bridgePlayersRemaining.length || contexts.some((item) => item.resources.size || item.canvas.isConnected) || [...callbacks.values()].some((pending) => pending.size)) result.ok = false
  }
  return result
}

async function run() {
  const executable = process.argv[2] && path.resolve(process.argv[2])
  const fullscreenOnly = process.argv[3] === '--fullscreen-only'
  if (!executable || process.argv.length !== (fullscreenOnly ? 4 : 3)) { console.error('Usage: node scripts/super-resolution-webview-smoke.mjs <new crayon-rust.exe> [--fullscreen-only]'); process.exitCode = 1; return }
  await access(executable)
  let adjacentLoader = false
  try { await access(path.join(path.dirname(executable), 'WebView2Loader.dll')); adjacentLoader = true } catch (error) { if (error.code !== 'ENOENT') throw error }
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'crayon-sr-webview-')), resultPath = `${temporary}-result.json`
  const reservation = net.createServer(); await new Promise((resolve, reject) => { reservation.once('error', reject); reservation.listen(0, '127.0.0.1', resolve) }); const port = reservation.address().port; await new Promise((resolve) => reservation.close(resolve))
  const report = { ok: false, startedAt: new Date().toISOString(), executable, executableSha256: createHash('sha256').update(await readFile(executable)).digest('hex'), executableModifiedAt: (await stat(executable)).mtime.toISOString(), adjacentLoader, port, resultPath, isolatedDataDirectory: temporary, protocolErrors: [], pageErrors: [] }
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
  let child, socket, exited = false, stdout = '', stderr = '', nextId = 0
  const pending = new Map()
  const rejectPending = (error) => { for (const entry of pending.values()) { clearTimeout(entry.timer); entry.reject(error) }; pending.clear() }
  let totalError
  const watchdog = setTimeout(() => { totalError = new Error('WebView smoke exceeded total 155-second timeout'); rejectPending(totalError); socket?.close() }, 155000)
  const send = (method, params = {}, timeout = 8000) => new Promise((resolve, reject) => {
    if (totalError) { reject(totalError); return }
    if (!socket || socket.readyState !== WebSocket.OPEN) { reject(new Error('CDP socket not open')); return }
    const id = ++nextId, timer = setTimeout(() => { pending.delete(id); reject(new Error(`CDP ${method} exceeded ${timeout}ms`)) }, timeout)
    pending.set(id, { resolve, reject, timer, method }); socket.send(JSON.stringify({ id, method, params }))
  })
  const evaluate = async (expression, timeout = 8000) => { const value = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true, userGesture: true }, timeout); if (value.exceptionDetails) throw new Error(value.exceptionDetails.exception?.description || value.exceptionDetails.text); return value.result?.value }
  const processSnapshot = async () => {
    if (process.platform !== 'win32') return []
    const command = 'Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,CreationDate | ConvertTo-Json -Compress'
    const proc = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', command], { windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] }); let output = '', errors = ''
    const timeout = setTimeout(() => proc.kill(), 10000)
    proc.stdout.on('data', (chunk) => { output += chunk }); proc.stderr.on('data', (chunk) => { errors += chunk })
    const code = await new Promise((resolve, reject) => { proc.once('error', reject); proc.once('exit', resolve) }).finally(() => clearTimeout(timeout)); if (code !== 0) throw new Error(`Process snapshot exited ${code}: ${errors}`)
    const parsed = JSON.parse(output || '[]'); return Array.isArray(parsed) ? parsed : [parsed]
  }
  const portOpen = () => new Promise((resolve) => { const connection = net.connect({ host: '127.0.0.1', port }); const finish = (value) => { connection.destroy(); resolve(value) }; connection.setTimeout(500, () => finish(false)); connection.once('connect', () => finish(true)); connection.once('error', () => finish(false)) })
  try {
    child = spawn(executable, ['--data-dir', path.join(temporary, 'data')], { cwd: path.dirname(executable), windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, CRAYON_DISABLE_BUNDLED_SOURCES: '1', WEBVIEW2_USER_DATA_FOLDER: path.join(temporary, 'webview'), WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}` } }); report.pid = child.pid
    let spawnError; child.once('error', (error) => { spawnError = error }); child.once('exit', (code, signal) => { exited = true; report.exit = { code, signal } }); child.stdout.on('data', (chunk) => { stdout = (stdout + chunk).slice(-65536) }); child.stderr.on('data', (chunk) => { stderr = (stderr + chunk).slice(-65536) })
    let page; const targetDeadline = Date.now() + 25000
    while (!page) {
      if (totalError) throw totalError; if (spawnError) throw spawnError; if (exited) throw new Error(`Isolated executable exited: ${stderr}`); if (Date.now() > targetDeadline) throw new Error(`Private CDP port ${port} unavailable: ${stderr}`)
      try { const response = await fetch(`http://127.0.0.1:${port}/json`, { signal: AbortSignal.timeout(1000) }); if (response.ok) page = (await response.json()).find((item) => item.type === 'page' && item.webSocketDebuggerUrl) } catch {}
      if (!page) await sleep(150)
    }
    report.target = { id: page.id, type: page.type, url: page.url }; const url = new URL(page.webSocketDebuggerUrl)
    assert.ok(['127.0.0.1', 'localhost'].includes(url.hostname) && Number(url.port) === port, 'CDP escaped private port')
    socket = new WebSocket(url)
    socket.addEventListener('message', (event) => {
      let message; try { message = JSON.parse(event.data) } catch (error) { rejectPending(error); return }
      if (message.id && pending.has(message.id)) { const entry = pending.get(message.id); pending.delete(message.id); clearTimeout(entry.timer); if (message.error) { report.protocolErrors.push({ method: entry.method, ...message.error }); entry.reject(new Error(`${entry.method}: ${message.error.message}`)) } else entry.resolve(message.result) }
      if (message.method === 'Runtime.exceptionThrown') report.pageErrors.push(message.params.exceptionDetails.exception?.description || message.params.exceptionDetails.text)
      if (message.method === 'Runtime.consoleAPICalled' && message.params.type === 'error') report.pageErrors.push(message.params.args.map((item) => item.value ?? item.description ?? '').join(' '))
    })
    socket.addEventListener('close', () => rejectPending(new Error('CDP closed'))); socket.addEventListener('error', () => rejectPending(new Error('CDP failed')))
    await new Promise((resolve, reject) => { const timeout = setTimeout(() => reject(new Error('CDP open timed out')), 8000); socket.addEventListener('open', () => { clearTimeout(timeout); resolve() }, { once: true }); socket.addEventListener('error', () => { clearTimeout(timeout); reject(new Error('CDP open failed')) }, { once: true }) })
    await send('Runtime.enable'); await send('Page.enable'); await send('Page.bringToFront'); await send('Page.setWebLifecycleState', { state: 'active' })
    const globalsDeadline = Date.now() + 10000
    while (!await evaluate('Boolean(window.Artplayer && window.__crayonSRShaders && window.__crayonCreateSuperResolutionPolicy && window.__crayonAttachSuperResolution && window.__crayonCreatePlayer && window.__crayonPlayers && window.__crayonSend)')) { if (Date.now() > globalsDeadline) throw new Error('Embedded production globals absent in new exe'); await sleep(100) }
    report.fullscreen = await fullscreenSmoke(evaluate, send)
    if (!fullscreenOnly) report.renderer = await evaluate(`(${rendererSmoke.toString()})()`, 125000)
    report.unexpectedPageErrors = report.pageErrors.filter((message) => !/The play\(\) request was interrupted/i.test(message))
    report.ok = report.fullscreen.ok && (fullscreenOnly || report.renderer?.ok === true) && report.unexpectedPageErrors.length === 0
  } catch (error) { report.error = { message: error?.message, stack: error?.stack } } finally {
    clearTimeout(watchdog); socket?.close(); rejectPending(new Error('Smoke finished'))
    try {
      let before = []
      try { before = await processSnapshot() } catch (error) { report.ok = false; report.processVerificationError = String(error) }
      const ids = new Set(child?.pid ? [child.pid] : []); let expanded
      do { expanded = false; for (const item of before) { if (ids.has(item.ParentProcessId) && !ids.has(item.ProcessId)) { ids.add(item.ProcessId); expanded = true } } } while (expanded)
      const owned = before.filter((item) => ids.has(item.ProcessId)); report.ownedProcessesBeforeCleanup = owned
      if (child?.pid && !exited) { if (process.platform === 'win32') { const killer = spawn('taskkill.exe', ['/PID', String(child.pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore' }); report.taskkillExitCode = await new Promise((resolve, reject) => { killer.once('error', reject); killer.once('exit', resolve) }) } else child.kill('SIGKILL'); for (let i = 0; i < 30 && !exited; i++) await sleep(100) }
      let open = await portOpen(); for (let i = 0; i < 15 && open; i++) { await sleep(100); open = await portOpen() }
      const after = await processSnapshot(), remaining = after.filter((item) => owned.some((old) => old.ProcessId === item.ProcessId && old.CreationDate === item.CreationDate))
      assert.ok(path.dirname(temporary) === os.tmpdir() && path.basename(temporary).startsWith('crayon-sr-webview-'), 'Refusing cleanup outside own temporary directory'); await rm(temporary, { recursive: true, force: true, maxRetries: 8, retryDelay: 250 })
      let removed = false; try { await access(temporary) } catch (error) { if (error.code === 'ENOENT') removed = true; else throw error }
      report.cleanup = { processExited: !child || exited, remainingProcesses: remaining, debuggingPortClosed: !open, temporaryDataRemoved: removed, retainedFiles: [resultPath] }; if (!report.cleanup.processExited || remaining.length || open || !removed) report.ok = false
    } catch (error) { report.ok = false; report.cleanupError = { message: error?.message, stack: error?.stack } }
    report.stdout = stdout; report.stderr = stderr; report.finishedAt = new Date().toISOString(); await writeFile(resultPath, JSON.stringify(report, null, 2), 'utf8')
  }
  console.log(JSON.stringify({ ok: report.ok, resultPath, error: report.error || report.renderer?.error || report.cleanupError, fullscreen: report.fullscreen, checks: report.renderer?.checks.map((item) => item.name), auto: report.renderer?.auto && { tiers: report.renderer.auto.tiers, reachedHigh: report.renderer.auto.reachedHigh, timerAvailable: report.renderer.auto.timerAvailable, completedGpuQueries: report.renderer.auto.completedGpuQueries, actualPasses: report.renderer.auto.actualPasses, first: report.renderer.auto.timeline[0], last: report.renderer.auto.timeline.at(-1) }, cleanup: report.cleanup }, null, 2))
  console.log(report.ok ? `[PASS] isolated Rust/Dioxus/WebView2 fullscreen${fullscreenOnly ? '' : ' and super-resolution lifecycle'} smoke and cleanup` : '[FAIL] isolated Rust/Dioxus/WebView2 smoke; retained JSON has evidence'); process.exitCode = report.ok ? 0 : 1
}

await run()

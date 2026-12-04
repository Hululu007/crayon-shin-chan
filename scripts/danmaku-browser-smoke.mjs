import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { access, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const electron = path.join(root, 'node_modules/electron/dist', process.platform === 'win32' ? 'electron.exe' : 'electron')
const marker = '__CRAYON_DANMAKU_RESULT__'

async function rendererSmoke() {
  const ensure = (condition, message) => { if (!condition) throw new Error(message) }
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
  const until = async (check, message) => {
    const start = performance.now()
    while (!check()) { if (performance.now() - start > 6000) throw new Error(message); await sleep(20) }
  }
  const errors = []
  window.addEventListener('error', (event) => errors.push(event.message))
  window.addEventListener('unhandledrejection', (event) => errors.push(String(event.reason)))
  window.Artplayer.LOG_VERSION = false
  const canvas = document.createElement('canvas')
  canvas.width = 640; canvas.height = 360
  const context = canvas.getContext('2d')
  let frame = 0
  const paint = setInterval(() => {
    context.fillStyle = '#132338'; context.fillRect(0, 0, 640, 360)
    context.fillStyle = '#48b4e0'; context.fillRect(frame++ % 600, 30, 40, 300)
  }, 30)
  const stream = canvas.captureStream(30)
  const chunks = []
  const recorder = new MediaRecorder(stream, { mimeType: 'video/webm;codecs=vp8' })
  recorder.ondataavailable = (event) => { if (event.data.size) chunks.push(event.data) }
  const recorded = new Promise((resolve) => { recorder.onstop = resolve })
  recorder.start(100)
  await sleep(2400)
  recorder.stop(); await recorded
  const url = URL.createObjectURL(new Blob(chunks, { type: 'video/webm' }))
  const wrappers = [], events = []
  window.__crayonSend = (event) => events.push(event)
  const create = (session) => {
    const wrapper = document.createElement('div')
    wrapper.id = session; wrapper.style.cssText = 'width:960px;height:540px;position:relative'
    document.body.append(wrapper); wrappers.push(wrapper)
    const art = window.__crayonCreatePlayer({ id: session, session, url, kind: 'mp4', superResolution: 'off' })
    art.muted = true
    return art
  }
  const visible = (art) => [...art.template.$player.querySelectorAll('.art-danmuku [data-mode]')]
    .filter((element) => element.textContent && element.getAttribute('data-mode') !== '')
  let art, next
  try {
    art = create('danmaku-first')
    await until(() => art.video.readyState >= 2 && art.video.videoWidth === 640, 'offline canvas recording did not decode')
    await art.video.play()
    await until(() => art.currentTime > 0.8, 'offline video did not advance')
    art.pause()
    const plugin = art.plugins.artplayerPluginDanmuku
    ensure(plugin, 'real plugin was not attached by player_bridge')
    ensure(art.template.$player.querySelectorAll('.art-danmuku').length === 1, 'expected exactly one danmaku layer')
    const items = [
      { text: 'zero-scroll', time: 0, mode: 0, color: '#ffffff' },
      { text: 'top-mode', time: 0.15, mode: 1, color: '#ffffff' },
      { text: 'bottom-mode', time: 0.3, mode: 2, color: '#ffffff' },
    ]
    ensure(await window.__crayonSetDanmaku('danmaku-first', items), 'initial import rejected')
    ensure(items[0].time === 0, 'bridge mutated the caller input')
    ensure(plugin.option.danmuku[0].time === Number.EPSILON, 'time zero was retimed to current playback')
    let seeked = false
    art.video.addEventListener('seeked', () => { seeked = true }, { once: true })
    art.currentTime = 0
    await until(() => seeked && art.currentTime < 0.1, 'real video seek did not finish')
    await art.video.play()
    await until(() => { const texts = visible(art).map((element) => element.textContent); return items.every((item) => texts.includes(item.text)) }, 'rolling, top, bottom or zero-second comments did not render')
    const rendered = visible(art).map((element) => ({ text: element.textContent, mode: Number(element.dataset.mode), top: element.getBoundingClientRect().top }))
    for (const item of items) ensure(rendered.some((row) => row.text === item.text && row.mode === item.mode), item.text + ' has incorrect rendered mode')
    ensure(rendered.find((row) => row.text === 'top-mode').top < rendered.find((row) => row.text === 'bottom-mode').top, 'top and bottom placement inverted')
    art.pause(); await until(() => plugin.isStop, 'danmaku did not pause with video')
    const paused = art.currentTime; await sleep(120)
    ensure(Math.abs(art.currentTime - paused) < 0.03, 'video progressed while paused')
    ensure(await window.__crayonSetDanmaku('danmaku-first', [{ text: 'replacement', time: 0.1, mode: 0 }]), 'replacement rejected')
    ensure(plugin.option.danmuku.length === 1 && plugin.option.danmuku[0].text === 'replacement', 'replacement mixed old comments')
    ensure(!visible(art).some((element) => items.some((item) => item.text === element.textContent)), 'replacement left old visible comments')
    ensure(await window.__crayonSetDanmaku('danmaku-first', []), 'clear rejected')
    ensure(plugin.option.danmuku.length === 0 && visible(art).length === 0, 'clear retained comments')
    const pending = window.__crayonSetDanmaku('danmaku-first', items)
    next = create('danmaku-second')
    ensure(await pending === false, 'queued old-session import survived session switch')
    ensure(await window.__crayonSetDanmaku('danmaku-first', items) === false, 'stale session accepted import')
    ensure(await window.__crayonSetDanmaku('danmaku-second', [{ text: 'new-session', time: 0.5, mode: 1 }]), 'new-session import rejected')
    ensure(next.plugins.artplayerPluginDanmuku.option.danmuku.length === 1, 'new session queue incorrect')
    art.destroy(); art.destroy()
    ensure(!window.__crayonPlayers.has('danmaku-first') && art.isDestroy, 'first session was not destroyed')
    next.destroy(); next.destroy()
    ensure(!window.__crayonPlayers.size && next.isDestroy, 'destroy left a registered player')
    ensure(await window.__crayonSetDanmaku('danmaku-second', items) === false, 'destroyed session accepted import')
    ensure(document.querySelectorAll('.art-danmuku').length === 0, 'destroy left danmaku DOM')
    ensure(errors.length === 0, 'renderer errors: ' + errors.join('; '))
    return { ok: true, runtime: navigator.userAgent, source: 'offline canvas MediaStream recorded to seekable WebM', rendered, checks: ['one layer', 'time zero at nonzero playback', 'scroll/top/bottom DOM and placement', 'real seek', 'pause', 'replace', 'clear', 'queued/stale session isolation', 'idempotent destroy'], events: events.length }
  } finally {
    art?.destroy(false); next?.destroy(false)
    clearInterval(paint); stream.getTracks().forEach((track) => track.stop())
    URL.revokeObjectURL(url); wrappers.forEach((wrapper) => wrapper.remove())
  }
}

await access(electron)
const temp = await mkdtemp(path.join(os.tmpdir(), 'crayon-danmaku-browser-'))
let child, exited = false
try {
  const sources = await Promise.all([
    'node_modules/artplayer/dist/artplayer.js',
    'node_modules/artplayer-plugin-danmuku/dist/artplayer-plugin-danmuku.legacy.js',
    'native-rust/src/ui/player_bridge.js',
  ].map((file) => readFile(path.join(root, file), 'utf8')))
  const payload = sources.join('\n') + '\n;(' + rendererSmoke.toString() + ')().catch(error => ({ok:false,error:error.stack || String(error)}))'
  const main = [
    "const { app, BrowserWindow } = require('electron');",
    "const fs = require('node:fs'); const path = require('node:path');",
    "app.setPath('userData', path.join(__dirname, 'profile'));",
    "app.commandLine.appendSwitch('autoplay-policy', 'no-user-gesture-required');",
    "app.commandLine.appendSwitch('disable-background-timer-throttling');",
    "app.commandLine.appendSwitch('disable-renderer-backgrounding');",
    'const watchdog = setTimeout(() => app.exit(1), 30000);',
    'app.whenReady().then(async () => {',
    'const window = new BrowserWindow({ show:false, width:1000, height:640, webPreferences:{ offscreen:true, backgroundThrottling:false, contextIsolation:true, sandbox:true } });',
    "window.webContents.setFrameRate(30); window.webContents.on('paint', () => {});",
    "window.webContents.setWindowOpenHandler(() => ({ action:'deny' }));",
    "await window.loadFile(path.join(__dirname, 'index.html'));",
    "const result = await window.webContents.executeJavaScript(fs.readFileSync(path.join(__dirname, 'payload.js'), 'utf8'), true);",
    'console.log(' + JSON.stringify(marker) + ' + JSON.stringify(result));',
    'window.destroy(); clearTimeout(watchdog); app.exit(result.ok ? 0 : 1);',
    '}).catch(error => { console.error(error.stack || error); clearTimeout(watchdog); app.exit(1); });',
  ].join('\n')
  await Promise.all([writeFile(path.join(temp, 'main.cjs'), main), writeFile(path.join(temp, 'payload.js'), payload),
    writeFile(path.join(temp, 'index.html'), '<!doctype html><meta charset=utf-8><title>Offline danmaku smoke</title><body style=margin:0>')])
  const env = { ...process.env }; delete env.ELECTRON_RUN_AS_NODE
  child = spawn(electron, [path.join(temp, 'main.cjs')], { cwd: temp, env, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] })
  let stdout = '', stderr = ''
  child.stdout.on('data', (chunk) => { stdout = (stdout + chunk).slice(-1024 * 1024) })
  child.stderr.on('data', (chunk) => { stderr = (stderr + chunk).slice(-65536) })
  const code = await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('Electron danmaku smoke exceeded 35 seconds')), 35000)
    child.once('error', (error) => { clearTimeout(timeout); reject(error) })
    child.once('exit', (value) => { exited = true; clearTimeout(timeout); resolve(value) })
  })
  assert.equal(code, 0, 'Electron danmaku smoke failed (exit ' + code + '):\n' + stdout + '\n' + stderr)
  const line = stdout.split(/\r?\n/).find((item) => item.startsWith(marker))
  assert.ok(line, 'Missing renderer result:\n' + stdout + '\n' + stderr)
  const result = JSON.parse(line.slice(marker.length)); assert.equal(result.ok, true)
  console.log(JSON.stringify(result, null, 2))
  console.log('[PASS] danmaku Chromium smoke: real ArtPlayer/plugin/bridge, offline playback, modes, seek, replacement, clear and session teardown')
} finally {
  if (child && !exited && child.pid) {
    if (process.platform === 'win32') await new Promise((resolve) => { const kill = spawn('taskkill.exe', ['/PID', String(child.pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore' }); kill.once('exit', resolve); kill.once('error', resolve) })
    else child.kill('SIGKILL')
    await new Promise((resolve) => { if (exited) resolve(); else { child.once('exit', resolve); setTimeout(resolve, 3000).unref() } })
  }
  await rm(temp, { recursive: true, force: true })
}

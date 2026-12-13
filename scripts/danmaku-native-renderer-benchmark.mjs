import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const electron = path.join(root, 'node_modules/electron/dist', process.platform === 'win32' ? 'electron.exe' : 'electron')
const marker = '__CRAYON_NATIVE_DANMAKU_BENCHMARK__'

async function measureRenderer() {
  const ensure = (condition, message) => { if (!condition) throw new Error(message) }
  const session = 'native-renderer-benchmark'
  window.__crayonActiveSession = session
  const player = document.createElement('div')
  player.style.cssText = 'position:relative;width:960px;height:540px;overflow:hidden'
  document.body.append(player)
  const art = { template: { $player: player } }
  const plan = (frame, revision, { paused = false, epoch = 1, sprites = 128, width = 960 } = {}) => ({
    version: 1, session, revision, epoch, paused, enabled: true, opacity: 1, dropped: 0,
    sprites: Array.from({ length: sprites }, (_, index) => ({
      id: index, text: `原生弹幕性能-${index}`, color: '#FFFFFF', mode: 0,
      x: width - frame * 48, y: 10 + index * 24, toX: -360,
      remainingMs: Math.max(50, 5000 - frame * 250), fontSize: 25,
    })),
  })
  ensure(window.__crayonDrawDanmaku(art, plan(0, 1)), 'native renderer rejected the initial plan')
  const layer = art.__danmakuLayer
  const firstAnimation = art.__danmakuSprites.get(0).__crayonDanmakuAnimation
  ensure(firstAnimation?.playState === 'running', 'initial playback did not start a Web Animation')
  const initialAnimations = Array.from(art.__danmakuSprites.values())
    .reduce((count, node) => count + node.getAnimations().length, 0)
  const stats = { animations: 0, cancellations: 0 }
  const elementAnimate = Element.prototype.animate
  const animationCancel = Animation.prototype.cancel
  Element.prototype.animate = function (...args) {
    if (this.parentElement === layer) stats.animations++
    return elementAnimate.apply(this, args)
  }
  Animation.prototype.cancel = function (...args) {
    if (this.effect?.target?.parentElement === layer) stats.cancellations++
    return animationCancel.apply(this, args)
  }

  const rounds = []
  let revision = 1
  try {
    for (let round = 0; round < 3; round++) {
      const samples = []
      for (let frame = 1; frame <= 12; frame++) {
        const started = performance.now()
        ensure(window.__crayonDrawDanmaku(art, plan(frame, ++revision)), 'native renderer rejected an active plan')
        samples.push(performance.now() - started)
        await new Promise((resolve) => setTimeout(resolve, 250))
      }
      samples.sort((left, right) => left - right)
      rounds.push({ medianMs: samples[6], p95Ms: samples[11] })
    }
  } finally {
    Element.prototype.animate = elementAnimate
    Animation.prototype.cancel = animationCancel
  }
  ensure(
    art.__danmakuSprites.get(0).__crayonDanmakuAnimation === firstAnimation,
    'active timeline updates replaced the sprite animation',
  )
  ensure(stats.animations === 0, `active timeline updates created ${stats.animations} animations`)
  ensure(
    stats.cancellations === 0,
    `active timeline updates cancelled ${stats.cancellations} animations`,
  )
  ensure(firstAnimation.effect.getTiming().duration === 2000, 'playback-rate timing was not refreshed from the latest plan')

  const active = plan(0, ++revision, { paused: true })
  active.sprites.forEach((sprite) => { sprite.x = 120 })
  ensure(window.__crayonDrawDanmaku(art, active), 'native renderer rejected a pause plan')
  ensure(art.__danmakuSprites.size === 128, 'pause removed visible sprites')
  ensure(firstAnimation.playState === 'idle', 'pause left a sprite animation running')
  ensure(
    art.__danmakuSprites.get(0).style.transform.replaceAll(' ', '') === 'translate(120px,10px)',
    `pause failed to place the sprite at the supplied media position: ${art.__danmakuSprites.get(0).style.transform}`,
  )
  const pausedAgain = plan(0, ++revision, { paused: true })
  pausedAgain.sprites.forEach((sprite) => { sprite.x = 120 })
  ensure(window.__crayonDrawDanmaku(art, pausedAgain), 'native renderer rejected a repeated pause frame')
  ensure(firstAnimation.playState === 'idle', 'a repeated paused frame restarted the animation')

  const resized = plan(1, ++revision, { epoch: 2, width: 1280 })
  ensure(window.__crayonDrawDanmaku(art, resized), 'native renderer rejected the seek and resize plan')
  ensure(art.__danmakuSprites.get(0).__crayonDanmakuAnimation === firstAnimation, 'seek or resize replaced a sprite animation')
  ensure(firstAnimation.playState === 'running', 'resume after seek did not restart the sprite animation')
  ensure(
    art.__danmakuSprites.get(0).style.transform.replaceAll(' ', '') === 'translate(1232px,10px)',
    `seek and resize failed to update sprite placement: ${art.__danmakuSprites.get(0).style.transform}`,
  )
  window.__crayonActiveSession = 'replacement'
  ensure(!window.__crayonDrawDanmaku(art, plan(2, ++revision)), 'a stale playback session changed the renderer')
  window.__crayonActiveSession = session
  ensure(window.__crayonDrawDanmaku(art, plan(0, ++revision, { epoch: 2, sprites: 0 })), 'native renderer rejected a clear plan')
  ensure(art.__danmakuSprites.size === 0 && layer.childElementCount === 0, 'clear left native danmaku nodes attached')
  ensure(firstAnimation.playState === 'idle', 'clear left a sprite animation running')
  player.remove()
  const medians = rounds.map((row) => row.medianMs).sort((left, right) => left - right)
  return {
    runtime: navigator.userAgent,
    rounds,
    medianOfRoundMediansMs: medians[1],
    maxRoundP95Ms: Math.max(...rounds.map((row) => row.p95Ms)),
    measuredFrames: 36,
    activeSprites: 128,
    initialAnimations,
    animationsDuringMeasuredFrames: stats.animations,
    cancellationsDuringMeasuredFrames: stats.cancellations,
    checks: ['playback animation reuse', 'playback-rate timing refresh', 'pause and repeated-pause behavior', 'seek plus resize and resume', 'stale session rejection', 'clear and animation cleanup'],
  }
}

const payload = await readFile(path.join(root, 'native-rust/src/ui/player_bridge.js'), 'utf8')
const temporary = await mkdtemp(path.join(os.tmpdir(), 'crayon-native-danmaku-perf-'))
let child
let exited = false
try {
  const main = [
    "const { app, BrowserWindow } = require('electron');",
    "const fs = require('node:fs'); const path = require('node:path');",
    "app.setPath('userData', path.join(__dirname, 'profile'));",
    "const watchdog = setTimeout(() => app.exit(1), 25000);",
    "app.whenReady().then(async () => {",
    "const window = new BrowserWindow({ show:false, width:1000, height:640, webPreferences:{ offscreen:true, backgroundThrottling:false, contextIsolation:true, sandbox:true } });",
    "window.webContents.setFrameRate(30);",
    "window.webContents.setWindowOpenHandler(() => ({ action:'deny' }));",
    "await window.loadFile(path.join(__dirname, 'index.html'));",
    "const result = await window.webContents.executeJavaScript(fs.readFileSync(path.join(__dirname, 'payload.js'), 'utf8'), true);",
    'console.log(' + JSON.stringify(marker) + ' + JSON.stringify(result));',
    "window.destroy(); clearTimeout(watchdog); app.exit(0);",
    "}).catch(error => { console.error(error.stack || error); clearTimeout(watchdog); app.exit(1); });",
  ].join('\n')
  const renderer = payload + '\n;(' + measureRenderer.toString() + ')().catch(error => ({ error:error.stack || String(error) }))'
  await Promise.all([
    writeFile(path.join(temporary, 'main.cjs'), main),
    writeFile(path.join(temporary, 'payload.js'), renderer),
    writeFile(path.join(temporary, 'index.html'), '<!doctype html><meta charset="utf-8"><title>Native danmaku renderer benchmark</title><body style="margin:0;font-family:Arial,sans-serif">'),
  ])
  const env = { ...process.env }
  delete env.ELECTRON_RUN_AS_NODE
  child = spawn(electron, [path.join(temporary, 'main.cjs')], {
    cwd: temporary, env, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
  })
  let stdout = '', stderr = ''
  child.stdout.on('data', (chunk) => { stdout = (stdout + chunk).slice(-1024 * 1024) })
  child.stderr.on('data', (chunk) => { stderr = (stderr + chunk).slice(-65536) })
  const code = await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('native renderer benchmark exceeded 30 seconds')), 30000)
    child.once('error', (error) => { clearTimeout(timeout); reject(error) })
    child.once('exit', (value) => { exited = true; clearTimeout(timeout); resolve(value) })
  })
  assert.equal(code, 0, 'native renderer benchmark failed (exit ' + code + '):\n' + stdout + '\n' + stderr)
  const line = stdout.split(/\r?\n/).find((item) => item.startsWith(marker))
  assert.ok(line, 'Missing renderer measurements:\n' + stdout + '\n' + stderr)
  const result = JSON.parse(line.slice(marker.length))
  assert.equal(result.error, undefined, result.error)
  console.log(JSON.stringify(result, null, 2))
  console.log('[PASS] native danmaku renderer benchmark: actual Chromium DOM and Web Animations path')
} finally {
  if (child && !exited && child.pid) {
    if (process.platform === 'win32') {
      await new Promise((resolve) => {
        const kill = spawn('taskkill.exe', ['/PID', String(child.pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore' })
        kill.once('exit', resolve); kill.once('error', resolve)
      })
    } else child.kill('SIGKILL')
    await new Promise((resolve) => {
      if (exited) resolve()
      else { child.once('exit', resolve); setTimeout(resolve, 3000).unref() }
    })
  }
  await rm(temporary, { recursive: true, force: true })
}

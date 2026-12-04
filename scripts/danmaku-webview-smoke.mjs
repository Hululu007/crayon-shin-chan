import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { access, mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

async function run() {
  const executable = process.argv[2] && path.resolve(process.argv[2])
  if (!executable || process.argv.length !== 3) { console.error('Usage: node scripts/danmaku-webview-smoke.mjs <new crayon-rust.exe>'); process.exitCode = 1; return }
  await access(executable)
  const loader = path.join(path.dirname(executable), 'WebView2Loader.dll')
  let adjacentLoader = false
  try { await access(loader); adjacentLoader = true } catch (error) { if (error.code !== 'ENOENT') throw error }
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'crayon-danmaku-webview-')), resultPath = `${temporary}-result.json`
  const reservation = net.createServer(); await new Promise((resolve, reject) => { reservation.once('error', reject); reservation.listen(0, '127.0.0.1', resolve) }); const port = reservation.address().port; await new Promise((resolve) => reservation.close(resolve))
  const report = { ok: false, startedAt: new Date().toISOString(), executable, executableSha256: createHash('sha256').update(await readFile(executable)).digest('hex'), executableModifiedAt: (await stat(executable)).mtime.toISOString(), adjacentLoader, port, resultPath, isolatedDataDirectory: temporary, protocolErrors: [], pageErrors: [] }
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
  let fixture, child, socket, exited = false, stdout = '', stderr = '', nextId = 0
  const pending = new Map()
  const rejectPending = (error) => { for (const entry of pending.values()) { clearTimeout(entry.timer); entry.reject(error) }; pending.clear() }
  let totalError
  const watchdog = setTimeout(() => { totalError = new Error('Danmaku WebView smoke exceeded total 100-second timeout'); rejectPending(totalError); socket?.close() }, 100000)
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
    fixture = await localFixture(temporary); report.fixturePort = fixture.port
    child = spawn(executable, ['--data-dir', path.join(temporary, 'data')], { cwd: path.dirname(executable), windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, CRAYON_DISABLE_BUNDLED_SOURCES: '1', WEBVIEW2_USER_DATA_FOLDER: path.join(temporary, 'webview'), WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --autoplay-policy=no-user-gesture-required --disable-background-timer-throttling --disable-renderer-backgrounding` } }); report.pid = child.pid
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
    while (!await evaluate('Boolean(window.Artplayer && window.artplayerPluginDanmuku && window.__crayonSetDanmaku && window.__crayonCreatePlayer && window.__crayonPlayers && window.__crayonSend)')) { if (Date.now() > globalsDeadline) throw new Error('Embedded production danmaku globals absent in new exe'); await sleep(100) }
    const encoded = await evaluate(`(${recordOfflineMedia.toString()})()`, 10000)
    fixture.setMedia(Buffer.from(encoded, 'base64')); report.mediaBytes = Buffer.from(encoded, 'base64').length
    report.renderer = await evaluate(`(${danmakuUiSmoke.toString()})()`, 65000)

    report.unexpectedPageErrors = report.pageErrors.filter((message) => !/The play\(\) request was interrupted/i.test(message))
    report.ok = report.renderer?.ok === true && fixture.faults.length === 0 && report.unexpectedPageErrors.length === 0
  } catch (error) {
    report.error = { message: error?.message, stack: error?.stack }
    try { report.renderer = await evaluate('(() => { const art = window.__crayonPlayers?.get(window.__crayonActiveSession), video = art?.video; return { ...window.__crayonDanmakuSmokeEvidence, media: video && { currentTime: video.currentTime, duration: String(video.duration), paused: video.paused, ended: video.ended, readyState: video.readyState, networkState: video.networkState, width: video.videoWidth, error: video.error?.message }, body: document.body.innerText.slice(-6000) } })()', 2000) } catch (evidenceError) { report.evidenceError = String(evidenceError) }
  } finally {
    clearTimeout(watchdog); socket?.close(); rejectPending(new Error('Smoke finished'))
    report.fixtureRequests = fixture?.requests; report.fixtureFaults = fixture?.faults
    try { if (fixture) await fixture.close() } catch (error) { report.ok = false; report.fixtureCleanupError = String(error) }
    try {
      let before = []
      try { before = await processSnapshot() } catch (error) { report.ok = false; report.processVerificationError = String(error) }
      const ids = new Set(child?.pid ? [child.pid] : []); let expanded
      do { expanded = false; for (const item of before) { if (ids.has(item.ParentProcessId) && !ids.has(item.ProcessId)) { ids.add(item.ProcessId); expanded = true } } } while (expanded)
      const owned = before.filter((item) => ids.has(item.ProcessId)); report.ownedProcessesBeforeCleanup = owned
      if (child?.pid && !exited) { if (process.platform === 'win32') { const killer = spawn('taskkill.exe', ['/PID', String(child.pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore' }); report.taskkillExitCode = await new Promise((resolve, reject) => { killer.once('error', reject); killer.once('exit', resolve) }) } else child.kill('SIGKILL'); for (let i = 0; i < 30 && !exited; i++) await sleep(100) }
      let fixtureOpen = false
      if (fixture) fixtureOpen = await new Promise((resolve) => { const connection = net.connect({ host: '127.0.0.1', port: fixture.port }); const finish = (value) => { connection.destroy(); resolve(value) }; connection.setTimeout(500, () => finish(true)); connection.once('connect', () => finish(true)); connection.once('error', () => finish(false)) })
      let open = await portOpen(); for (let i = 0; i < 15 && open; i++) { await sleep(100); open = await portOpen() }
      const after = await processSnapshot(), remaining = after.filter((item) => owned.some((old) => old.ProcessId === item.ProcessId && old.CreationDate === item.CreationDate))
      assert.ok(path.dirname(temporary) === os.tmpdir() && path.basename(temporary).startsWith('crayon-danmaku-webview-'), 'Refusing cleanup outside own temporary directory'); await rm(temporary, { recursive: true, force: true, maxRetries: 8, retryDelay: 250 })
      let removed = false; try { await access(temporary) } catch (error) { if (error.code === 'ENOENT') removed = true; else throw error }
      report.cleanup = { processExited: !child || exited, remainingProcesses: remaining, debuggingPortClosed: !open, fixturePortClosed: !fixtureOpen, temporaryDataRemoved: removed, retainedFiles: [resultPath] }; if (!report.cleanup.processExited || remaining.length || open || fixtureOpen || !removed) report.ok = false
    } catch (error) { report.ok = false; report.cleanupError = { message: error?.message, stack: error?.stack } }
    report.stdout = stdout; report.stderr = stderr; report.finishedAt = new Date().toISOString(); await writeFile(resultPath, JSON.stringify(report, null, 2), 'utf8')
  }
  console.log(JSON.stringify({ ok: report.ok, resultPath, error: report.error || report.renderer?.error || report.cleanupError, runtime: report.renderer?.runtime, checks: report.renderer?.checks, limitations: report.renderer?.limitations, fixtureRequests: report.fixtureRequests, cleanup: report.cleanup }, null, 2))
  console.log(report.ok ? '[PASS] isolated Rust/Dioxus/WebView2 danmaku real UI, three modes, clear, episode isolation and cleanup' : '[FAIL] isolated Rust/Dioxus/WebView2 danmaku smoke; retained JSON has evidence'); process.exitCode = report.ok ? 0 : 1
}

async function localFixture(temporary) {
  const requests = [], faults = []
  let media
  const server = createServer((request, response) => {
    try {
      const url = new URL(request.url, 'http://127.0.0.1')
      requests.push({ method: request.method, path: url.pathname, query: [...url.searchParams] })
      response.setHeader('Access-Control-Allow-Origin', '*')
      if (url.pathname === '/media.mp4') {
        assert.ok(media?.length, 'Offline WebM was not recorded')
        response.setHeader('Content-Type', 'video/webm'); response.setHeader('Accept-Ranges', 'bytes')
        const range = request.headers.range?.match(/^bytes=(\d+)-(\d*)$/)
        const start = range ? Number(range[1]) : 0, end = range?.[2] ? Math.min(Number(range[2]), media.length - 1) : media.length - 1
        if (start > end || start >= media.length) { response.writeHead(416, { 'Content-Range': `bytes */${media.length}` }); response.end(); return }
        response.setHeader('Content-Length', end - start + 1)
        if (range) { response.statusCode = 206; response.setHeader('Content-Range', `bytes ${start}-${end}/${media.length}`) }
        response.end(request.method === 'HEAD' ? undefined : media.subarray(start, end + 1)); return
      }
      let payload
      const base = `http://127.0.0.1:${server.address().port}`
      if (url.pathname === '/cms') payload = { code: 1, page: 1, pagecount: 1, total: 1, list: [{ vod_id: 'fixture', vod_name: '离线弹幕验收', type_name: '测试', vod_pic: '', vod_play_from: '离线线路', vod_play_url: `第1集$${base}/media.mp4?episode=1#第2集$${base}/media.mp4?episode=2` }] }
      else if (url.pathname === '/api/v2/search/anime') payload = { success: true, animes: [{ animeId: 42, animeTitle: '本机弹幕作品', episodeCount: 2 }] }
      else if (url.pathname === '/api/v2/bangumi/42') payload = { success: true, bangumi: { episodes: [{ episodeId: 101, episodeTitle: '弹幕第1集' }, { episodeId: 102, episodeTitle: '弹幕第2集' }] } }
      else if (['/api/v2/comment/101', '/api/v2/comment/102'].includes(url.pathname)) {
        const prefix = url.pathname.endsWith('101') ? 'first' : 'second'
        payload = { success: true, comments: [{ p: '0,1,16777215,[local]', m: `${prefix}-zero-scroll` }, { p: '0.15,5,65280,[local]', m: `${prefix}-top` }, { p: '0.3,4,255,[local]', m: `${prefix}-bottom` }] }
      } else { response.writeHead(404); response.end('Unexpected fixture path'); return }
      response.setHeader('Content-Type', 'application/json; charset=utf-8'); response.end(JSON.stringify(payload))
    } catch (error) { faults.push(String(error)); response.writeHead(500); response.end('Fixture failed') }
  })
  await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve) })
  const port = server.address().port, base = `http://127.0.0.1:${port}`, data = path.join(temporary, 'data')
  try {
    await mkdir(data)
    await Promise.all([
      writeFile(path.join(data, 'sources.json'), JSON.stringify([{ id: 'offline-smoke', name: '离线验收配置', url: `${base}/config`, enabled: false, raw: { sites: [] } }])),
      writeFile(path.join(data, 'bundled-sources.json'), 'true'),
      writeFile(path.join(data, 'bundled-remote-sources.json'), 'true'),
      writeFile(path.join(data, 'settings.json'), JSON.stringify({ superResolution: 'off', danmaku: { enabled: true, baseUrl: base }, timeout: 5 })),
      writeFile(path.join(data, 'local-sites.json'), JSON.stringify([{ key: 'manual_danmaku_smoke', name: '本机离线源', api: `${base}/cms`, type: 4, enabled: true, searchable: true, quickSearch: true }])),
      writeFile(path.join(data, 'history.json'), JSON.stringify([{ siteKey: 'manual_danmaku_smoke', siteName: '本机离线源', vodId: 'fixture', name: '离线弹幕验收', pic: '', lineIndex: 0, epIndex: 0, epName: '第1集', position: 0, duration: 3, updatedAt: Date.now() }])),
    ])
  } catch (error) { server.closeAllConnections(); await new Promise((resolve) => server.close(resolve)); throw error }
  return { port, requests, faults, setMedia: (bytes) => { media = bytes }, close: async () => { server.closeAllConnections(); await new Promise((resolve) => server.close(resolve)) } }
}

async function recordOfflineMedia() {
  const canvas = document.createElement('canvas'); canvas.width = 640; canvas.height = 360
  const context = canvas.getContext('2d'), stream = canvas.captureStream(30), chunks = []
  let frame = 0
  const paint = setInterval(() => { context.fillStyle = '#16273b'; context.fillRect(0, 0, 640, 360); context.fillStyle = '#48b4e0'; context.fillRect(frame++ % 590, 30, 40, 300) }, 30)
  let recorder
  try {
    recorder = new MediaRecorder(stream, { mimeType: 'video/webm;codecs=vp8' })
    recorder.ondataavailable = (event) => { if (event.data.size) chunks.push(event.data) }
    const recorded = new Promise((resolve, reject) => { recorder.onstop = resolve; recorder.onerror = (event) => reject(event.error || new Error('MediaRecorder failed')) })
    recorder.start(100); await new Promise((resolve) => setTimeout(resolve, 3000)); recorder.stop(); await recorded
    return await new Promise((resolve, reject) => { const reader = new FileReader(); reader.onload = () => resolve(String(reader.result).split(',')[1]); reader.onerror = reject; reader.readAsDataURL(new Blob(chunks, { type: 'video/webm' })) })
  } finally { if (recorder?.state === 'recording') recorder.stop(); clearInterval(paint); stream.getTracks().forEach((track) => track.stop()) }
}

async function danmakuUiSmoke() {
  const ensure = (condition, message) => { if (!condition) throw new Error(message) }
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
  const checks = []
  window.__crayonDanmakuSmokeEvidence = { ok: false, checks }
  const until = async (check, message) => { const deadline = Date.now() + 10000; while (!check()) { if (Date.now() > deadline) throw new Error(`${message}; UI: ${document.body.innerText.slice(-4500)}`); await sleep(30) } }
  const click = (selector, label) => { const element = [...document.querySelectorAll(selector)].find((item) => item.textContent.trim() === label && !item.disabled); ensure(element, `Missing enabled UI ${selector}: ${label}`); element.scrollIntoView({ block: 'center' }); element.click() }
  const status = () => document.querySelector('.danmaku-panel [role=status]')?.textContent || ''
  const active = () => window.__crayonPlayers.get(window.__crayonActiveSession)
  const visible = (art) => [...art.template.$player.querySelectorAll('.art-danmuku [data-mode]')].filter((element) => element.textContent && element.getAttribute('data-mode') !== '')
  const load = async (label, prefix) => {
    click('.danmaku-panel button', '在线搜索')
    await until(() => status().includes('在线搜索到 1 个作品') && document.querySelector('.danmaku-candidates button:not(:disabled)'), 'Rust online search did not return a work')
    click('.danmaku-candidates button', '本机弹幕作品')
    await until(() => status().includes('已选择作品：本机弹幕作品') && document.querySelector('.danmaku-episodes button:not(:disabled)'), 'Rust bangumi lookup did not return episodes')
    click('.danmaku-episodes button', label)
    await until(() => status().includes('已加载') && status().includes('3 条'), 'Rust UI did not acknowledge actual bridge load')
    const art = active(), plugin = art?.plugins.artplayerPluginDanmuku
    art.template.$player.scrollIntoView({ block: 'center' })
    ensure(plugin?.option.danmuku.length === 3, 'Real UI did not load three normalized comments')
    ensure(plugin.option.danmuku[0].time === Number.EPSILON, 'Zero-second comment was retimed to playback position')
    ensure(plugin.option.danmuku[1].color === '#00FF00' && plugin.option.danmuku[2].color === '#0000FF', 'Rust remote colors were not preserved')
    art.pause(); let seeked = false; art.video.addEventListener('seeked', () => { seeked = true }, { once: true }); art.currentTime = 0
    await until(() => seeked && art.currentTime < 0.1, 'Real video did not seek to zero')
    art.muted = true; await art.video.play()
    await until(() => [`${prefix}-zero-scroll`, `${prefix}-top`, `${prefix}-bottom`].every((text) => visible(art).some((element) => element.textContent === text)), 'Three actual danmaku DOM modes did not render')
    const rendered = visible(art).map((element) => ({ text: element.textContent, mode: Number(element.dataset.mode), top: element.getBoundingClientRect().top }))
    for (const [text, mode] of [[`${prefix}-zero-scroll`, 0], [`${prefix}-top`, 1], [`${prefix}-bottom`, 2]]) ensure(rendered.some((item) => item.text === text && item.mode === mode), `${text} rendered in wrong mode`)
    ensure(rendered.find((item) => item.mode === 1).top < rendered.find((item) => item.mode === 2).top, 'Top/bottom placement inverted')
    art.pause(); checks.push({ name: `real UI online search, work, ${label}, Rust normalization and three rendered modes`, status: status(), rendered, session: window.__crayonActiveSession, video: { currentTime: art.currentTime, width: art.video.videoWidth, readyState: art.video.readyState } })
    return art
  }
  await until(() => document.querySelector('.continue-card'), 'Seeded continue-watching card absent')
  const card = [...document.querySelectorAll('.continue-card')].find((item) => item.querySelector('.continue-title')?.textContent === '离线弹幕验收')
  ensure(card, 'Offline fixture continue-watching card absent'); card.click()
  await until(() => document.querySelector('.danmaku-panel') && active()?.video.readyState >= 2, 'Real point-on-demand player did not decode offline media')
  const first = active(); first.muted = true; await first.video.play(); await until(() => first.currentTime > 0.8, 'Decoded offline video did not progress'); first.pause()
  ensure(first.video.videoWidth === 640, 'Unexpected video instead of offline synthetic fixture')
  await load('弹幕第1集', 'first')
  click('.danmaku-panel button', '清空')
  await until(() => status() === '已清空弹幕', 'Clear was not acknowledged by Rust UI')
  ensure(first.plugins.artplayerPluginDanmuku.option.danmuku.length === 0 && visible(first).length === 0, 'UI clear retained queued or visible comments')
  checks.push({ name: 'real UI clear waits for bridge and removes queue/DOM', status: status() })
  await load('弹幕第1集', 'first')
  const oldSession = window.__crayonActiveSession
  click('.player-bar button', '下一集')
  await until(() => active() && window.__crayonActiveSession !== oldSession && active().video.readyState >= 2, 'UI episode switch did not create a ready new player')
  const second = active(), newSession = window.__crayonActiveSession
  ensure(first.isDestroy && !window.__crayonPlayers.has(oldSession), 'UI episode switch retained old player')
  ensure(second.plugins.artplayerPluginDanmuku.option.danmuku.length === 0 && visible(second).length === 0, 'Old comments leaked into new episode')
  ensure(await window.__crayonSetDanmaku(oldSession, [{ text: 'stale', time: 0, mode: 0 }]) === false, 'Old session accepted a late load')
  first.video.dispatchEvent(new Event('playing')); first.video.dispatchEvent(new Event('timeupdate')); first.__emit('timeupdate'); await sleep(100)
  ensure(active() === second && window.__crayonActiveSession === newSession && second.plugins.artplayerPluginDanmuku.option.danmuku.length === 0, 'Old player event altered replacement')
  checks.push({ name: 'real UI next episode destroys old player and isolates stale loads/events', oldSession, newSession })
  second.muted = true; await second.video.play(); await until(() => second.currentTime > 0.8, 'Second real episode did not advance'); second.pause()
  await load('弹幕第2集', 'second')
  ensure(!visible(second).some((element) => element.textContent.startsWith('first-')), 'First episode comments survived replacement')
  return { ok: true, runtime: navigator.userAgent, checks, limitations: ['Local XML native file picker is not automated here; Rust XML parser requires its separate cargo test evidence.', 'The compatible danmaku and point-on-demand services are loopback fixtures; no public service availability is claimed.'] }
}

await run()

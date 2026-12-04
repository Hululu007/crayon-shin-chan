import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { after, test as nodeTest } from 'node:test'
import vm from 'node:vm'

const source = await readFile(new URL('../native-rust/src/ui/player_bridge.js', import.meta.url), 'utf8')
const runtime = await readFile(new URL('../native-rust/src/ui/runtime.rs', import.meta.url), 'utf8')
const runtimeBridge = runtime.match(/const PLAYER_BRIDGE: &str = r#"([\s\S]*?)"#;/)?.[1]
assert.ok(runtimeBridge, 'the runtime player bridge is available for behavioral checks')
let failures = 0
let checks = 0
const test = (name, run) => nodeTest(name, async () => {
  checks++
  try { await run() } catch (error) { failures++; throw error }
})
after(() => { if (!failures) console.log(`[PASS] player bridge: ${checks} contracts`) })

const flush = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve()
}

function harness({ pendingAttach = false, supportedHls = false, superResolution = false, attachFailure = false, settingFailure = false, danmaku = false } = {}) {
  const events = []
  const engines = []
  const players = []
  const effects = []
  const container = { isConnected: true, innerHTML: '' }
  let finishAttach
  const attach = pendingAttach ? new Promise((resolve) => { finishAttach = resolve }) : Promise.resolve()
  class Artplayer {
    constructor(options) {
      this.options = options
      this.template = { $player: { contains: (element) => element === this.template.$player || element === this.video } }
      this.listeners = new Map()
      this.video = { src: '', error: null, canPlayType: () => '', currentTime: 0, duration: 120 }
      this.currentTime = 0
      this.duration = 120
      this.notice = {}
      this.plugins = {}
      for (const install of options.plugins || []) {
        const plugin = install(this)
        this.plugins[plugin.name] = plugin
      }
      this.settings = new Map()
      this.setting = {
        find: (name) => this.settings.get(name),
        add: (value) => {
          if (settingFailure && value.name === 'crayon-super-resolution') throw new Error('fixture menu registration failed')
          return this.settings.set(value.name, value)
        },
        update: (value) => this.settings.set(value.name, value),
        remove: (name) => this.settings.delete(name),
      }
      players.push(this)
      queueMicrotask(() => options.customType[options.type](this.video, options.url, this))
    }
    on(name, callback) {
      if (!this.listeners.has(name)) this.listeners.set(name, new Set())
      this.listeners.get(name).add(callback)
      return this
    }
    off(name, callback) { this.listeners.get(name)?.delete(callback) }
    emit(name, ...args) { for (const callback of [...(this.listeners.get(name) || [])]) callback(...args) }
    destroy() { this.currentTime = 0; this.duration = 0; this.emit('destroy'); this.isDestroy = true }
  }
  class Mpegts {
    constructor(data, options) {
      this.data = data
      this.options = options
      this.listeners = new Map()
      this.calls = []
      engines.push(this)
    }
    on(name, callback) { this.listeners.set(name, callback) }
    off(name) { this.listeners.delete(name) }
    attachMediaElement(video) { this.video = video; this.calls.push('attach') }
    load() { this.calls.push('load') }
    unload() { this.calls.push('unload') }
    detachMediaElement() { this.calls.push('detach') }
    destroy() { this.calls.push('destroy') }
  }
  class Dash {
    static isBrowserSupported() { return true }
    constructor() {
      this.listeners = new Map()
      this.calls = []
      this.network = {
        registerRequestFilter: (filter) => { this.requestFilter = filter },
        registerResponseFilter: (filter) => { this.responseFilter = filter },
        unregisterRequestFilter: () => { this.requestFilter = null },
        unregisterResponseFilter: () => { this.responseFilter = null },
      }
      engines.push(this)
    }
    addEventListener(name, callback) { this.listeners.set(name, callback) }
    removeEventListener(name) { this.listeners.delete(name) }
    getNetworkingEngine() { return this.network }
    configure(value) { this.config = value }
    attach(video) { this.video = video; this.calls.push('attach'); return attach }
    load(...args) { this.loadArguments = args; this.calls.push('load'); return Promise.resolve() }
    getAudioTracks() { return [{ language: 'zh', label: '中文', active: true }, { language: 'en', label: 'English' }] }
    getTextTracks() { return [{ id: 1, language: 'zh', active: true }] }
    selectAudioTrack(track) { this.selectedAudio = track }
    selectTextTrack(track) { this.selectedText = track }
    destroy() { this.calls.push('destroy'); return Promise.resolve() }
  }
  class Hls {
    static isSupported() { return supportedHls }
    static Events = { MANIFEST_PARSED: 'manifest', ERROR: 'error' }
    constructor() { this.listeners = new Map(); this.calls = []; engines.push(this) }
    on(name, callback) { this.listeners.set(name, callback) }
    off(name) { this.listeners.delete(name) }
    loadSource(url) { this.url = url }
    attachMedia(video) { this.video = video }
    startLoad() { this.calls.push('startLoad') }
    recoverMediaError() { this.calls.push('recoverMediaError') }
    destroy() { this.calls.push('destroy') }
  }
  const context = {
    URL, Promise, queueMicrotask, encodeURIComponent, decodeURIComponent,
    document: { getElementById: () => container, createElement: () => ({ textContent: '', innerHTML: '' }) },
    Artplayer, Hls,
    mpegts: {
      isSupported: () => true,
      getFeatureList: () => ({ mseLivePlayback: true, msePlayback: true }),
      createPlayer: (data, options) => new Mpegts(data, options),
      Events: { ERROR: 'error' },
      ErrorTypes: { NETWORK_ERROR: 'NetworkError' },
      ErrorDetails: { MEDIA_CODEC_UNSUPPORTED: 'MediaCodecUnsupported', MEDIA_FORMAT_UNSUPPORTED: 'MediaFormatUnsupported', MEDIA_FORMAT_ERROR: 'MediaFormatError' },
      LoggingControl: { applyConfig() {} },
    },
    shaka: {
      Player: Dash, polyfill: { installAll() {} },
      util: { Error: { Severity: { CRITICAL: 2 }, Category: { NETWORK: 1, MEDIA: 3, MANIFEST: 4, DRM: 6 }, Code: { OPERATION_ABORTED: 7001 } } },
    },
    __crayonPlayers: new Map(),
    __crayonSend: (event) => events.push(event),
  }
  if (superResolution) {
    context.__crayonSRShaders = { easu: 'fixture-easu', rcas: 'fixture-rcas' }
    context.__crayonAttachSuperResolution = (art, options) => {
      const effect = { art, options, modes: [], destroyCalls: 0 }
      effects.push(effect)
      if (attachFailure) throw new Error('fixture renderer initialization failed')
      effect.controller = {
        setMode: (mode) => { effect.modes.push(mode) },
        destroy: () => { effect.destroyCalls++ },
      }
      return effect.controller
    }
  }
  if (danmaku) {
    context.artplayerPluginDanmuku = (option) => () => ({
      name: 'artplayerPluginDanmuku', option, loads: [],
      config(value) { this.option = { ...this.option, ...value }; return this },
      async load() { this.loads.push(this.option.danmuku); return this },
    })
  }
  context.window = context
  vm.runInNewContext(source, context, { filename: 'player_bridge.js' })
  const create = (kind, session = 'session', config = {}) => context.__crayonCreatePlayer({
    session, id: `player-${session}`, kind, live: false,
    url: 'http://127.0.0.1:12345/token/media?url=https%3A%2F%2Ffixture.invalid%2Fwatch',
    sourceUrl: 'https://fixture.invalid/watch',
    ...config,
  })
  return { create, context, events, engines, players, effects, container, finishAttach }
}

test('danmaku updates await loading and replace or clear the current list', async () => {
  const h = harness({ danmaku: true })
  const art = h.create('mp4')
  const plugin = art.plugins.artplayerPluginDanmuku
  const items = [{ text: 'fixture', time: 1, mode: 0, color: '#FFFFFF' }]
  assert.equal(await h.context.__crayonSetDanmaku('session', items), true)
  assert.equal(JSON.stringify(plugin.loads.at(-1)), JSON.stringify(items))
  assert.equal(await h.context.__crayonSetDanmaku('session', []), true)
  assert.equal(plugin.loads.at(-1).length, 0)
  art.destroy(false)
})

test('zero-second danmaku stays at the start when imported during playback', async () => {
  const h = harness({ danmaku: true })
  const art = h.create('mp4')
  art.currentTime = 120
  const plugin = art.plugins.artplayerPluginDanmuku
  const items = [{ text: 'start', time: 0 }, { text: 'later', time: 12 }]
  plugin.load = async () => {
    // Plugin 5.3.0 treats a falsy timestamp as a newly emitted comment.
    for (const item of plugin.option.danmuku) if (!item.time) item.time = art.currentTime + 0.5
  }
  assert.equal(await h.context.__crayonSetDanmaku('session', items), true)
  assert.ok(plugin.option.danmuku[0].time > 0 && plugin.option.danmuku[0].time < 0.001)
  assert.equal(plugin.option.danmuku[1].time, 12)
  assert.equal(items[0].time, 0, 'plugin mutations must not alter the imported source')
  art.destroy(false)
})

test('suspended sessions reject danmaku before invoking the plugin', async () => {
  const h = harness({ danmaku: true })
  const art = h.create('mp4')
  h.context.__crayonSuspendedSessions = new Set(['session'])
  assert.equal(await h.context.__crayonSetDanmaku('session', [{ text: 'suspended' }]), false)
  assert.equal(art.plugins.artplayerPluginDanmuku.loads.length, 0)
  art.destroy(false)
})

test('destroy during a load prevents a queued replacement and late success', async () => {
  const h = harness({ danmaku: true })
  const art = h.create('mp4')
  const plugin = art.plugins.artplayerPluginDanmuku
  let finish
  let calls = 0
  plugin.load = async () => { calls++; await new Promise((resolve) => { finish = resolve }) }
  const first = h.context.__crayonSetDanmaku('session', [{ text: 'first' }])
  await flush()
  const second = h.context.__crayonSetDanmaku('session', [{ text: 'second' }])
  art.destroy(false)
  finish()
  assert.equal(await first, false)
  assert.equal(await second, false)
  assert.equal(calls, 1)
})

test('runtime bridge reports ready only for a registered active player', async () => {
  for (const mode of ['ready', 'missing', 'suspended', 'unregistered', 'destroyed', 'throws']) {
    const cfg = { id: 'fixture', session: 'session' }
    const replies = []
    let calls = 0
    const context = {
      document: { getElementById: () => mode === 'missing' ? null : {} },
      dioxus: { recv: async () => cfg, send: (value) => replies.push(value) },
      window: {
        __crayonPlayers: new Map(),
        __crayonSuspendedSessions: new Set(mode === 'suspended' ? ['session'] : []),
        __crayonCreatePlayer() {
          calls++
          if (mode === 'throws') throw new Error('fixture init failed')
          const art = { isDestroy: mode === 'destroyed' }
          if (mode !== 'unregistered') this.__crayonPlayers.set(cfg.session, art)
          return art
        },
      },
    }
    await vm.runInNewContext('(async () => {' + runtimeBridge + '})()', context)
    assert.equal(replies.length, 1, mode)
    assert.equal(replies[0].ok, mode === 'ready', mode)
    assert.equal(calls, ['missing', 'suspended'].includes(mode) ? 0 : 1, mode)
  }
})

test('danmaku ignores stale and destroyed playback sessions', async () => {
  const h = harness({ danmaku: true })
  const old = h.create('mp4', 'old')
  const current = h.create('mp4', 'current')
  assert.equal(await h.context.__crayonSetDanmaku('old', [{ text: 'stale' }]), false)
  assert.equal(old.plugins.artplayerPluginDanmuku.loads.length, 0)
  current.destroy(false)
  assert.equal(await h.context.__crayonSetDanmaku('current', []), false)
  old.destroy(false)
})

test('danmaku serializes replacement loads and reports failures', async () => {
  const h = harness({ danmaku: true })
  const art = h.create('mp4')
  const plugin = art.plugins.artplayerPluginDanmuku
  const loaded = []
  let finish
  plugin.load = async () => {
    const text = plugin.option.danmuku[0].text
    loaded.push(text)
    if (text === 'first') await new Promise((resolve) => { finish = resolve })
    if (text === 'failure') throw new Error('fixture load failure')
  }
  const first = h.context.__crayonSetDanmaku('session', [{ text: 'first' }])
  await flush()
  assert.deepEqual(loaded, ['first'])
  const second = h.context.__crayonSetDanmaku('session', [{ text: 'second' }])
  await flush()
  assert.deepEqual(loaded, ['first'])
  finish()
  assert.equal(await first, false)
  assert.equal(await second, true)
  assert.deepEqual(loaded, ['first', 'second'])
  assert.equal(await h.context.__crayonSetDanmaku('session', [{ text: 'failure' }]), false)
  assert.match(art.notice.show, /弹幕加载失败/)
  assert.equal(await h.context.__crayonSetDanmaku('session', [{ text: 'recovered' }]), true)
  assert.deepEqual(loaded, ['first', 'second', 'failure', 'recovered'])
  art.destroy(false)
})

test('superseded danmaku failures cannot show a notice over a newer replacement', async () => {
  const h = harness({ danmaku: true })
  const art = h.create('mp4')
  const plugin = art.plugins.artplayerPluginDanmuku
  let reject
  plugin.load = async () => {
    if (plugin.option.danmuku[0].text === 'old') await new Promise((_, fail) => { reject = fail })
  }
  const first = h.context.__crayonSetDanmaku('session', [{ text: 'old' }])
  await flush()
  const second = h.context.__crayonSetDanmaku('session', [{ text: 'new' }])
  reject(new Error('superseded failure'))
  assert.equal(await first, false)
  assert.equal(await second, true)
  assert.equal(art.notice.show, undefined)
  art.destroy(false)
})

test('live playback omits the on-demand danmaku plugin', () => {
  const h = harness({ danmaku: true })
  const art = h.create('flv', 'live', { live: true })
  assert.equal(art.plugins.artplayerPluginDanmuku, undefined)
  art.destroy(false)
})

test('detected FLV without an extension reaches mpegts and keeps playback events', async () => {
  const h = harness()
  const art = await h.create('flv')
  await flush()
  assert.equal(h.engines[0].data.type, 'flv')
  assert.equal(h.engines[0].video, art.video)
  assert.ok(h.engines[0].calls.includes('load'))
  art.currentTime = 31
  art.emit('video:timeupdate')
  assert.equal(h.events.at(-1).position, 31)
  assert.equal(h.events.at(-1).session, 'session')
  assert.equal(art.options.volume, 0.8)
  art.destroy(false)
})

test('destroy exits its own fullscreen once without changing another player fullscreen', async () => {
  const h = harness()
  let exits = 0
  h.context.document.exitFullscreen = () => { exits++; h.context.document.fullscreenElement = null; return Promise.resolve() }
  const old = h.create('mp4', 'old')
  const current = h.create('mp4', 'current')
  h.context.document.fullscreenElement = current.template.$player
  old.destroy(false)
  assert.equal(exits, 0)
  assert.equal(h.context.document.fullscreenElement, current.template.$player)
  current.destroy(false); current.destroy(false)
  await flush()
  assert.equal(exits, 1)
  assert.equal(h.context.document.fullscreenElement, null)
  assert.equal(current.__cleanupError, undefined)
})

test('fullscreen cleanup rejection is observable and does not block remaining teardown', async () => {
  const h = harness({ superResolution: true })
  const art = h.create('mp4')
  h.context.document.fullscreenElement = art.video
  h.context.document.exitFullscreen = () => Promise.reject(new Error('fixture exit denied'))
  art.destroy(false)
  await flush()
  assert.ok(art.__cleanupError)
  assert.equal(h.effects[0].destroyCalls, 1)
  assert.equal(h.context.__crayonPlayers.has('session'), false)
})

test('raw MPEG-TS uses transmuxing, while MP4 and unknown use the native element', async () => {
  const ts = harness()
  const art = await ts.create('ts')
  await flush()
  assert.equal(ts.engines[0].data.type, 'mpegts')
  art.destroy(false)
  for (const kind of ['mp4', 'webm', 'mkv', 'audio', 'unknown']) {
    const h = harness()
    const native = await h.create(kind)
    await flush()
    assert.equal(h.engines.length, 0)
    assert.equal(native.video.src, native.options.url)
    native.destroy(false)
  }
})

test('HLS keeps level and recovery events and prevents callbacks after replacement', async () => {
  const h = harness({ supportedHls: true })
  const art = await h.create('hls')
  await flush()
  const engine = h.engines[0]
  engine.listeners.get('manifest')(null, { levels: [{ height: 720, bitrate: 2000000 }] })
  assert.equal(h.events.at(-1).event, 'levels')
  assert.equal(h.events.at(-1).levels[0].height, 720)
  const stale = engine.listeners.get('error')
  stale(null, { fatal: true, type: 'networkError', details: 'manifestLoadError' })
  assert.equal(h.events.at(-1).event, 'hlsError')
  assert.equal(h.events.at(-1).errorType, 'networkError')
  art.hls.startLoad()
  art.hls.recoverMediaError()
  const next = await h.create('flv')
  await flush()
  const count = h.events.length
  stale(null, { fatal: true, type: 'mediaError', details: 'old' })
  assert.equal(h.events.length, count)
  assert.ok(engine.calls.includes('destroy'))
  assert.equal(h.context.__crayonPlayers.get('session'), next)
  next.destroy(false)
})

test('destroy unloads the FLV adapter once and blocks its stale callback', async () => {
  const h = harness()
  const art = await h.create('flv')
  await flush()
  const engine = h.engines[0]
  const stale = engine.listeners.get('error')
  art.currentTime = 37
  art.destroy(false)
  const afterDestroy = h.events.length
  stale('NetworkError', 'private-url-must-not-be-exposed')
  art.emit('video:timeupdate')
  art.destroy(false)
  assert.equal(h.events.length, afterDestroy)
  assert.deepEqual(engine.calls.slice(-3), ['unload', 'detach', 'destroy'])
  assert.equal(engine.calls.filter((call) => call === 'destroy').length, 1)
  assert.equal(h.context.__crayonPlayers.size, 0)
  assert.equal(h.events.at(-1).event, 'destroy')
  assert.equal(h.events.at(-1).position, 37)
  assert.equal(h.events.at(-1).duration, 120)
})

test('a new session suppresses old session events before its surface unmounts', async () => {
  const h = harness()
  const old = await h.create('flv', 'old')
  await flush()
  const stale = h.engines[0].listeners.get('error')
  const next = await h.create('dash', 'next')
  await flush()
  const count = h.events.length
  stale('NetworkError', 'old')
  old.emit('video:playing')
  assert.equal(h.events.length, count)
  next.emit('video:playing')
  assert.equal(h.events.at(-1).session, 'next')
  old.destroy(false)
  next.destroy(false)
})

test('DASH keeps proxy requests and the final redirected manifest base including Range', async () => {
  const h = harness()
  const art = await h.create('dash')
  await flush()
  const dash = h.engines[0]
  const response = {
    uri: art.options.url, originalUri: art.options.url,
    headers: { 'x-crayon-media-url': encodeURIComponent('https://fixture.invalid/redirected/dash/main.mpd?token=fixture') },
  }
  dash.responseFilter(0, response)
  assert.equal(response.uri, 'https://fixture.invalid/redirected/dash/main.mpd?token=fixture')
  const request = { uris: [new URL('video/segment-1.m4s', response.uri).href], headers: { Range: 'bytes=4-19' } }
  dash.requestFilter(1, request)
  const proxied = new URL(request.uris[0])
  assert.equal(proxied.pathname, '/token/media')
  assert.equal(proxied.searchParams.get('url'), 'https://fixture.invalid/redirected/dash/video/segment-1.m4s')
  assert.equal(request.headers.Range, 'bytes=4-19')
  dash.requestFilter(1, request)
  assert.equal(new URL(request.uris[0]).searchParams.get('url'), 'https://fixture.invalid/redirected/dash/video/segment-1.m4s')
  assert.equal(dash.loadArguments[2], 'application/dash+xml')
  art.destroy(false)
})

test('a DASH attach resolving after disposal cannot start another load', async () => {
  const h = harness({ pendingAttach: true })
  const art = await h.create('dash')
  await flush()
  const dash = h.engines[0]
  art.destroy(false)
  const count = h.events.length
  h.finishAttach()
  await flush()
  assert.equal(dash.calls.includes('load'), false)
  assert.equal(dash.calls.filter((call) => call === 'destroy').length, 1)
  assert.equal(h.events.length, count)
})

test('DASH track selection stays available in the ArtPlayer settings', async () => {
  const h = harness()
  const art = await h.create('dash')
  await flush()
  const dash = h.engines[0]
  const audio = art.settings.get('crayon-audio')
  const subtitle = art.settings.get('crayon-subtitle')
  assert.ok(audio?.selector.length >= 2)
  assert.ok(subtitle?.selector.length >= 2)
  audio.onSelect(audio.selector[1])
  subtitle.onSelect(subtitle.selector[0])
  assert.equal(dash.selectedAudio.language, 'en')
  assert.equal(dash.selectedText, null)
  art.destroy(false)
})

test('adapter failures distinguish network, format and decode without exposing source URLs', async () => {
  for (const [type, detail, expected] of [
    ['NetworkError', 'https://secret.invalid/token', 'network'],
    ['MediaError', 'MediaCodecUnsupported', 'decode'],
    ['MediaError', 'MediaFormatError', 'format'],
  ]) {
    const h = harness()
    const art = await h.create('flv')
    await flush()
    h.engines[0].listeners.get('error')(type, detail)
    const error = h.events.at(-1)
    assert.equal(error.event, 'error')
    assert.equal(error.errorCategory, expected)
    assert.equal(JSON.stringify(error).includes('secret.invalid'), false)
    art.destroy(false)
  }
})

test('HTML and unsupported MSE fail clearly instead of pretending to play', async () => {
  const html = harness()
  const art = await html.create('html')
  await flush()
  assert.equal(html.events.at(-1).errorCategory, 'format')
  assert.equal(art.video.src, '')
  art.destroy(false)
  const flv = harness()
  flv.context.mpegts.getFeatureList = () => ({ mseLivePlayback: false, msePlayback: false })
  const unsupported = await flv.create('flv')
  await flush()
  assert.equal(flv.events.at(-1).errorCategory, 'capability')
  assert.equal(flv.engines.length, 0)
  unsupported.destroy(false)
})

test('super-resolution attachment receives the active player, configured mode and shared shaders', async () => {
  const h = harness({ superResolution: true })
  const art = await h.create('mp4', 'sr', { superResolution: 'balanced' })
  await flush()
  assert.equal(h.effects.length, 1)
  const effect = h.effects[0]
  assert.equal(effect.art, art)
  assert.equal(effect.options.mode, 'balanced')
  assert.equal(effect.options.shaders, h.context.__crayonSRShaders)
  assert.equal(typeof effect.options.onStatus, 'function')
  assert.equal(effect.options.isCurrent(), true)
  assert.equal(art.__superResolution, effect.controller)
  assert.equal(art.video.src, art.options.url)
  art.destroy(false)
})

test('super-resolution menu exposes five distinct modes and forwards each selection', async () => {
  const h = harness({ superResolution: true })
  const art = await h.create('mp4')
  await flush()
  const effect = h.effects[0]
  assert.equal(effect.options.mode, 'auto')
  let menu = art.settings.get('crayon-super-resolution')
  assert.deepEqual(Array.from(menu.selector, (item) => item.value), ['auto', 'off', 'low', 'balanced', 'high'])
  assert.equal(menu.selector.find((item) => item.default).value, 'auto')
  for (const mode of ['off', 'low', 'balanced', 'high', 'auto']) {
    const selected = menu.selector.find((item) => item.value === mode)
    assert.equal(typeof menu.onSelect(selected), 'string')
    assert.equal(effect.modes.at(-1), mode)
    effect.options.onStatus({ mode, tier: mode === 'auto' ? 'balanced' : mode, reason: 'fixture' })
    menu = art.settings.get('crayon-super-resolution')
    assert.equal(menu.selector.filter((item) => item.default).length, 1)
    assert.equal(menu.selector.find((item) => item.default).value, mode)
  }
  assert.ok(menu.tooltip.includes('自动'))
  assert.ok(menu.tooltip.includes('FSR 均衡'))
  art.destroy(false)
})

test('super-resolution teardown executes once during same-session replacement and repeated destruction', async () => {
  const h = harness({ superResolution: true })
  const old = await h.create('mp4')
  const next = await h.create('mp4')
  await flush()
  assert.equal(h.effects[0].destroyCalls, 1)
  assert.equal(h.effects[0].options.isCurrent(), false)
  old.destroy(false)
  next.destroy(false); next.destroy(false)
  assert.equal(h.effects[0].destroyCalls, 1)
  assert.equal(h.effects[1].destroyCalls, 1)
  assert.equal(h.effects[1].options.isCurrent(), false)
})

test('late super-resolution status from an old session cannot mutate state or publish after replacement', async () => {
  const h = harness({ superResolution: true })
  const old = await h.create('mp4', 'old')
  const oldEffect = h.effects[0]
  const initialStatus = { mode: 'auto', tier: 'low', reason: 'initial' }
  oldEffect.options.onStatus(initialStatus)
  const oldMenu = old.settings.get('crayon-super-resolution')
  const next = await h.create('mp4', 'next')
  await flush()
  const beforeEvents = h.events.length
  assert.equal(oldEffect.options.isCurrent(), false)
  assert.equal(h.effects[1].options.isCurrent(), true)
  oldEffect.options.onStatus({ mode: 'auto', tier: 'high', reason: 'late' })
  assert.equal(old.__superResolutionStatus, initialStatus)
  assert.equal(old.settings.get('crayon-super-resolution'), oldMenu)
  assert.equal(next.__superResolutionStatus, undefined)
  assert.equal(h.events.length, beforeEvents)
  old.destroy(false); next.destroy(false)
  oldEffect.options.onStatus({ tier: 'balanced', reason: 'after-destroy' })
  assert.equal(old.__superResolutionStatus, initialStatus)
})

test('renderer initialization failure retains native playback and never becomes a media error', async () => {
  const h = harness({ superResolution: true, attachFailure: true })
  const art = await h.create('mp4')
  await flush()
  assert.equal(art.__superResolutionStatus.tier, 'off')
  assert.equal(art.__superResolutionStatus.reason, 'initialization-failed')
  assert.equal(art.settings.has('crayon-super-resolution'), false)
  assert.equal(art.video.src, art.options.url)
  assert.equal(art.isDestroy, undefined)
  art.currentTime = 7; art.emit('video:playing')
  assert.equal(h.events.at(-1).event, 'playing')
  assert.equal(h.events.at(-1).position, 7)
  assert.equal(h.events.filter((event) => event.event === 'error' || event.event === 'hlsError').length, 0)
  art.destroy(false)
  assert.equal(h.effects[0].destroyCalls, 0)
})

test('menu registration failure tears down the effect once while native playback stays healthy', async () => {
  const h = harness({ superResolution: true, settingFailure: true })
  const art = await h.create('mp4')
  await flush()
  assert.equal(art.__superResolutionStatus.tier, 'off')
  assert.equal(h.effects[0].destroyCalls, 1)
  assert.equal(art.video.src, art.options.url)
  assert.equal(h.events.some((event) => event.event === 'error' || event.event === 'hlsError'), false)
  art.destroy(false); art.destroy(false)
  assert.equal(h.effects[0].destroyCalls, 1)
})

test('an unavailable super-resolution factory preserves ordinary media playback without extra settings', async () => {
  const h = harness()
  const art = await h.create('mp4', 'native', { superResolution: 'high' })
  await flush()
  assert.equal(art.video.src, art.options.url)
  assert.equal(art.settings.has('crayon-super-resolution'), false)
  assert.equal(art.__superResolution, undefined)
  assert.equal(h.events.some((event) => event.event === 'error'), false)
  art.destroy(false)
})

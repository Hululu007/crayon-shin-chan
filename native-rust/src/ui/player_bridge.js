// Rust owns resume/retry/history decisions; adapters only translate media APIs.
window.__crayonCreatePlayer = function createPlayer(cfg) {
  // Rust initiates retries; ArtPlayer reconnects would leave a second transmuxer attached.
  window.Artplayer.RECONNECT_TIME_MAX = 0
  window.mpegts?.LoggingControl.applyConfig({ enableAll: false, enableDebug: false, enableVerbose: false, enableInfo: false, enableWarn: false, enableError: false })
  const container = document.getElementById(cfg.id)
  if (!container || !container.isConnected) throw new Error('找不到播放器容器')
  container.innerHTML = ''
  const players = window.__crayonPlayers ||= new Map()
  players.get(cfg.session)?.destroy(false)
  window.__crayonActiveSession = cfg.session
  let art
  let disposed = false
  let sequence = 0
  const cleanups = []
  const current = () => !disposed && container.isConnected && window.__crayonActiveSession === cfg.session && (!art || players.get(cfg.session) === art)
  const emit = (event, extra = {}, instance = art) => {
    if (!current() && !(event === 'destroy' && !disposed && players.get(cfg.session) === art)) return
    window.__crayonSend?.({ version: cfg.bridgeVersion, session: cfg.session, sequence: ++sequence, event,
      position: Number.isFinite(instance?.currentTime) ? Math.max(0, instance.currentTime) : 0, duration: Number.isFinite(instance?.duration) ? instance.duration : 0,
      capturing: !!instance?.__capture, ...extra })
  }
  const fail = (category, message, engine = cfg.kind) => emit('error', { error: message, errorCategory: category, engine })
  const dispose = () => {
    if (disposed) return
    emit('destroy')
    disposed = true
    if (players.get(cfg.session) === art) players.delete(cfg.session)
    for (const cleanup of cleanups.reverse()) {
      try {
        Promise.resolve(cleanup()).catch(() => { if (art) art.__cleanupError = '播放器资源释放失败' })
      } catch { if (art) art.__cleanupError = '播放器资源释放失败' }
    }
  }
  const listen = (instance, name, callback) => {
    instance.on(name, callback)
    cleanups.push(() => instance.off(name, callback))
  }
  const dashError = (error, engine) => {
    if (!current() || error?.code === window.shaka.util.Error.Code.OPERATION_ABORTED) return
    const category = error?.category
    if (category === 1) fail('network', 'DASH 网络请求失败，请重试或换线', engine)
    else if (category === 3 || category === 5) fail('decode', '当前环境无法解码这条 DASH 的音视频编码，请尝试其他线路', engine)
    else if (category === 6) fail('drm', '这条 DASH 需要受保护内容授权，当前播放器无法播放', engine)
    else fail('format', 'DASH 清单或分片格式无效，请换线', engine)
  }
  const loadDash = async (video, url, instance) => {
    const shaka = window.shaka
    shaka?.polyfill.installAll()
    if (!shaka?.Player.isBrowserSupported()) return fail('capability', '当前环境不支持 DASH 播放，请尝试其他线路')
    const dash = new shaka.Player()
    instance.dash = dash
    const network = dash.getNetworkingEngine()
    const endpoint = new URL(url)
    endpoint.search = ''
    endpoint.hash = ''
    const unwrap = (uri) => {
      const parsed = new URL(uri)
      return parsed.origin === endpoint.origin && parsed.pathname === endpoint.pathname
        ? parsed.searchParams.get('url') || uri : uri
    }
    const requestFilter = (_, request) => {
      request.uris = request.uris.map((uri) => {
        const target = new URL(unwrap(uri), cfg.sourceUrl)
        if (!['http:', 'https:'].includes(target.protocol)) throw new Error('DASH 媒体协议不受支持')
        const proxy = new URL(endpoint)
        proxy.searchParams.set('url', target.href)
        return proxy.href
      })
    }
    const responseFilter = (_, response) => {
      // DASH resolves SegmentTemplate/BaseURL against response.uri, including redirects.
      const finalUrl = response.headers?.['x-crayon-media-url']
      response.uri = finalUrl ? decodeURIComponent(finalUrl) : unwrap(response.uri)
      response.originalUri = unwrap(response.originalUri || response.uri)
    }
    network.registerRequestFilter(requestFilter)
    network.registerResponseFilter(responseFilter)
    const error = (event) => {
      const detail = event.detail
      if (detail?.severity === shaka.util.Error.Severity.CRITICAL) dashError(detail, 'shaka')
    }
    dash.addEventListener('error', error)
    let revision = 0
    const limited = (value, length) => Array.from(String(value || '')).slice(0, length).join('')
    const tracks = () => {
      if (!current()) return
      if (!Number.isSafeInteger(revision + 1)) throw new Error('轨道快照序号已耗尽')
      const audio = dash.getAudioTracks().slice(0, 64)
      const subtitles = dash.getTextTracks().slice(0, 64)
      instance.__tracks = { revision: ++revision, audio, subtitles }
      const metadata = (list) => list.map((track, index) => ({ id: index + 1, label: limited(track.label, 64), language: limited(track.language, 16), active: !!track.active }))
      const snapshot = { revision, audio: metadata(audio), subtitles: metadata(subtitles) }
      emit('tracks', { tracks: snapshot }, instance)
      return snapshot
    }
    instance.__trackSnapshot = tracks
    for (const event of ['trackschanged', 'variantchanged', 'textchanged']) dash.addEventListener(event, tracks)
    cleanups.push(() => {
      dash.removeEventListener('error', error)
      for (const event of ['trackschanged', 'variantchanged', 'textchanged']) dash.removeEventListener(event, tracks)
      instance.__tracks = null
      instance.__trackSnapshot = null
      network.unregisterRequestFilter(requestFilter)
      network.unregisterResponseFilter(responseFilter)
      return dash.destroy()
    })
    const retry = { maxAttempts: 3, baseDelay: 700, timeout: 20000, connectionTimeout: 10000, stallTimeout: 10000 }
    dash.configure({ manifest: { retryParameters: retry }, streaming: { retryParameters: retry, failureCallback: (failure) => dashError(failure, 'shaka') } })
    try {
      await dash.attach(video)
      if (!current()) return
      await dash.load(url, undefined, 'application/dash+xml')
      if (current()) tracks()
    } catch (failure) { dashError(failure, 'shaka') }
  }
  const custom = (video, url, instance) => {
    const start = async () => {
      if (!current()) return
      if (cfg.kind === 'html') return fail('format', '地址返回的是网页，请重新解析或换线')
      if (cfg.kind === 'hls') {
        const Hls = window.Hls
        if (Hls?.isSupported()) {
          const hls = new Hls({ maxBufferLength: 30, manifestLoadingTimeOut: 15000, abrEwmaDefaultEstimate: 4000000, manifestLoadingMaxRetry: 3, levelLoadingMaxRetry: 4, fragLoadingMaxRetry: 4 })
          instance.hls = hls
          const levels = (_, data) => emit('levels', { levels: data.levels.map(({ height, bitrate }) => ({ height, bitrate })) }, instance)
          const error = (_, data) => emit('hlsError', { fatal: data.fatal, errorType: data.type, error: data.details }, instance)
          hls.on(Hls.Events.MANIFEST_PARSED, levels)
          hls.on(Hls.Events.ERROR, error)
          cleanups.push(() => { hls.off(Hls.Events.MANIFEST_PARSED, levels); hls.off(Hls.Events.ERROR, error); hls.destroy() })
          hls.loadSource(url)
          hls.attachMedia(video)
        } else if (video.canPlayType('application/vnd.apple.mpegurl')) video.src = url
        else fail('capability', '当前环境不支持 HLS 播放')
      } else if (cfg.kind === 'flv' || cfg.kind === 'ts') {
        const mpegts = window.mpegts
        const features = mpegts?.getFeatureList()
        if (!features?.[cfg.live ? 'mseLivePlayback' : 'msePlayback']) return fail('capability', '当前环境无法转封装 FLV／MPEG-TS，请尝试其他线路')
        const source = cfg.mediaDataSource || { type: cfg.kind === 'flv' ? 'flv' : 'mpegts', url, isLive: !!cfg.live, cors: true }
        const player = mpegts.createPlayer(source, { enableWorker: false, enableStashBuffer: !cfg.live, autoCleanupSourceBuffer: true, autoCleanupMaxBackwardDuration: 60, autoCleanupMinBackwardDuration: 30 })
        instance.mpegts = player
        const error = (type, detail) => {
          if (type === mpegts.ErrorTypes.NETWORK_ERROR) fail('network', 'FLV／MPEG-TS 网络请求失败，请重试或换线')
          else if (detail === mpegts.ErrorDetails.MEDIA_CODEC_UNSUPPORTED || detail === mpegts.ErrorDetails.MEDIA_MSE_ERROR) fail('decode', '当前环境无法解码这条 FLV／MPEG-TS 的音视频编码，请尝试其他线路')
          else fail('format', 'FLV／MPEG-TS 数据格式无效或不受支持，请换线')
        }
        player.on(mpegts.Events.ERROR, error)
        cleanups.push(() => player.destroy())
        cleanups.push(() => player.detachMediaElement())
        cleanups.push(() => player.unload())
        cleanups.push(() => player.off(mpegts.Events.ERROR, error))
        player.attachMediaElement(video)
        player.load()
      } else if (cfg.kind === 'dash') await loadDash(video, url, instance)
      else video.src = url
    }
    Promise.resolve().then(start).catch(() => { if (current()) fail('format', '播放器无法加载这条媒体，请重试或换线') })
  }
  art = new window.Artplayer({ container, url: cfg.url, type: 'crayon', customType: { crayon: custom }, isLive: !!cfg.live, autoplay: cfg.autoplay !== false, volume: 0.8, pip: true, fullscreen: true, fullscreenWeb: true, setting: true, hotkey: true, playbackRate: !cfg.live, aspectRatio: true, miniProgressBar: true, airplay: true, theme: cfg.accent || '#2563EB', lang: 'zh-CN', moreVideoAttr: { crossOrigin: 'anonymous' } })
  art.__emit = emit
  players.set(cfg.session, art)
  cleanups.push(() => {
    if (document.fullscreenElement && art.template.$player.contains(document.fullscreenElement)) return document.exitFullscreen()
  })
  // ArtPlayer resets the element before its destroy event, so snapshot progress first.
  const destroy = art.destroy.bind(art)
  art.destroy = (...args) => { if (!disposed) { dispose(); destroy(...args) } }
  if (cfg.subtitle) {
    let source = '', started = false, reported = false
    const subtitleFailure = () => {
      if (current() && !reported) {
        reported = true
        emit('subtitleError', { error: '字幕加载失败，视频播放不受影响' })
      }
    }
    const releaseSource = () => {
      if (source) { URL.revokeObjectURL(source); source = '' }
    }
    const releaseSubtitle = () => {
      releaseSource()
      const url = art.subtitle.url
      if (url.startsWith('blob:')) URL.revokeObjectURL(url)
    }
    cleanups.push(releaseSubtitle)
    const loadSubtitle = async () => {
      if (!current() || started) return
      started = true
      try {
        // ArtPlayer silently skips init before its template text track is available.
        if (!art.subtitle.textTrack) throw new Error('字幕轨道尚未就绪')
        const prefix = 'data:text/vtt;base64,'
        if (!cfg.subtitle.url.startsWith(prefix)) throw new Error('字幕播放计划无效')
        // Rust validates the VTT; ArtPlayer fetches its URL, and CSP allows local blobs.
        const bytes = Uint8Array.from(atob(cfg.subtitle.url.slice(prefix.length)), (byte) => byte.charCodeAt(0))
        source = URL.createObjectURL(new Blob([bytes], { type: 'text/vtt' }))
        await art.subtitle.switch(source, { type: 'vtt', encoding: 'utf-8', escape: true, name: cfg.subtitle.label })
        if (!current()) { releaseSubtitle(); return }
        const track = art.template.$track
        track.addEventListener('error', subtitleFailure)
        cleanups.push(() => track.removeEventListener('error', subtitleFailure))
        if (track.readyState === 3) subtitleFailure()
        else if (track.readyState === 2) art.subtitle.update()
      } catch { subtitleFailure() }
      finally { releaseSource() }
    }
    listen(art, 'subtitleLoad', () => { if (current()) art.subtitle.update() })
    if (art.isReady) void loadSubtitle()
    else listen(art, 'ready', loadSubtitle)
  }
  if (window.__crayonAttachSuperResolution) {
    let sr
    try {
      sr = window.__crayonAttachSuperResolution(art, {
        shaders: window.__crayonSRShaders, isCurrent: current,
        onSample: (sample) => emit('srSample', { sample }),
        onReset: () => emit('srReset'),
        onStatus: (status) => {
          if (!current()) return
          art.__superResolutionStatus = status
        },
      })
      art.__superResolution = sr
      cleanups.push(() => sr.destroy())
    } catch {
      sr?.destroy()
      art.__superResolutionStatus = { tier: 'off', reason: 'initialization-failed' }
    }
  }
  for (const event of ['loadedmetadata', 'durationchange', 'canplay', 'playing', 'timeupdate', 'pause', 'ended']) listen(art, `video:${event}`, () => emit(event))
  const surface = (seek = false) => emit('surface', { width: art.video.clientWidth, height: art.video.clientHeight, rate: art.video.playbackRate || 1, playing: !art.video.paused && !art.video.ended, seek })
  for (const event of ['playing', 'pause', 'ratechange', 'resize']) listen(art, 'video:' + event, () => surface())
  for (const event of ['seeking', 'seeked']) listen(art, 'video:' + event, () => surface(true))
  const telemetry = window.setInterval(() => surface(), 250)
  cleanups.push(() => window.clearInterval(telemetry))
  listen(art, 'video:error', () => {
    const code = art.video.error?.code
    fail(code === 2 ? 'network' : code === 3 ? 'decode' : 'format', code === 2 ? '媒体网络请求失败，请重试或换线' : code === 3 ? '当前环境无法解码此音视频，请尝试其他线路' : '媒体格式无法播放，请尝试其他线路')
  })
  art.on('destroy', dispose)
  return art
}

window.__crayonCommand = async function executePlayerCommand(cmd) {
  const reply = (ok, result, error) => ({ version: 1, session: cmd.session, requestId: cmd.requestId, sequence: cmd.sequence, ok, result, error })
  try {
    if (cmd.version !== 1 || typeof cmd.session !== 'string' || typeof cmd.requestId !== 'string' || !Number.isSafeInteger(cmd.sequence) || cmd.sequence < 1) throw new Error('播放命令协议无效')
    const art = window.__crayonPlayers?.get(cmd.session)
    if (cmd.command === 'destroy' && (!art || art.isDestroy)) return reply(true, null)
    if (!art || art.isDestroy) throw new Error('播放会话已结束')
    if (cmd.command !== 'destroy' && window.__crayonActiveSession !== cmd.session) throw new Error('播放会话已替换')
    if (cmd.sequence <= (art.__commandSequence || 0)) throw new Error('播放命令已过期')
    art.__commandSequence = cmd.sequence
    const snapshot = () => {
      const video = art.video
      const quality = video.getVideoPlaybackQuality?.()
      return { position: Number.isFinite(art.currentTime) ? art.currentTime : 0, duration: Number.isFinite(art.duration) ? art.duration : 0, paused: !!video.paused, capturing: !!art.__capture,
        videoWidth: video.videoWidth, videoHeight: video.videoHeight, readyState: video.readyState,
        totalVideoFrames: quality?.totalVideoFrames ?? null, droppedVideoFrames: quality?.droppedVideoFrames ?? null }
    }
    let result = null
    switch (cmd.command) {
      case 'pause': art.pause(); result = snapshot(); break
      case 'suspend':
        (window.__crayonSuspendedSessions ||= new Set()).add(cmd.session)
        art.pause(); result = snapshot(); break
      case 'snapshot': result = snapshot(); break
      case 'seek':
        if (!Number.isFinite(cmd.position) || cmd.position < 0) throw new Error('跳转位置无效')
        art.currentTime = cmd.position; art.__emit?.('resumed'); break
      case 'recover':
        if (cmd.action === 'startLoad') art.hls?.startLoad()
        else if (cmd.action === 'recoverMediaError') art.hls?.recoverMediaError()
        else throw new Error('未知恢复命令')
        break
      case 'selectQuality':
        if (!Number.isSafeInteger(cmd.index) || cmd.index < 0 || cmd.index >= (art.hls?.levels?.length || 0)) throw new Error('清晰度不存在')
        art.hls.nextLevel = cmd.index; break
      case 'selectTrack': {
        const tracks = art.__tracks
        if (!tracks || !Number.isSafeInteger(cmd.revision) || cmd.revision !== tracks.revision || !['audio', 'subtitle'].includes(cmd.kind)) throw new Error('轨道快照已过期')
        if (cmd.id === null && cmd.kind === 'subtitle') art.dash.selectTextTrack(null)
        else {
          const list = cmd.kind === 'audio' ? tracks.audio : tracks.subtitles
          if (!Number.isSafeInteger(cmd.id) || cmd.id < 1 || cmd.id > list.length) throw new Error('轨道不存在')
          if (cmd.kind === 'audio') art.dash.selectAudioTrack(list[cmd.id - 1])
          else art.dash.selectTextTrack(list[cmd.id - 1])
        }
        result = art.__trackSnapshot()
        break
      }
      case 'srPlan': result = art.__superResolution?.setPlan(cmd.plan, cmd.context) ?? false; break
      case 'danmakuPlan': result = window.__crayonDrawDanmaku(art, cmd.plan); break
      case 'destroy': result = snapshot(); art.destroy(false); window.__crayonSuspendedSessions?.delete(cmd.session); break
      default: throw new Error('未知播放命令')
    }
    return reply(true, result)
  } catch (error) { return reply(false, null, String(error?.message || error)) }
}

// Rust supplies the complete visible sprite set; this function only applies display operations.
window.__crayonDrawDanmaku = function drawDanmaku(art, plan) {
  if (plan.version !== 1 || plan.session !== window.__crayonActiveSession) return false
  const old = art.__danmakuPlan
  if (old && (plan.revision < old.revision || (plan.revision === old.revision && plan.epoch < old.epoch))) return false
  if (!art.__danmakuLayer) {
    const layer = document.createElement('div')
    Object.assign(layer.style, { position: 'absolute', inset: '0', pointerEvents: 'none', overflow: 'hidden', zIndex: '19' })
    art.template.$player.appendChild(layer)
    art.__danmakuLayer = layer; art.__danmakuSprites = new Map()
  }
  const nodes = art.__danmakuSprites
  art.__danmakuLayer.style.visibility = plan.enabled ? 'visible' : 'hidden'
  art.__danmakuLayer.style.opacity = String(plan.opacity)
  const keep = new Set()
  for (const sprite of plan.sprites) {
    keep.add(sprite.id)
    let node = nodes.get(sprite.id)
    if (!node) {
      node = document.createElement('span')
      Object.assign(node.style, { position: 'absolute', left: '0', top: '0', whiteSpace: 'pre', fontWeight: '600', lineHeight: '1.2', textShadow: '1px 1px 2px #000', willChange: 'transform' })
      nodes.set(sprite.id, node); art.__danmakuLayer.appendChild(node)
    }
    node.textContent = sprite.text; node.style.color = sprite.color; node.style.fontSize = sprite.fontSize + 'px'
    const start = 'translate(' + sprite.x + 'px,' + sprite.y + 'px)'
    const end = 'translate(' + sprite.toX + 'px,' + sprite.y + 'px)'
    node.style.transform = start
    let animation = node.__crayonDanmakuAnimation
    if (plan.paused || sprite.remainingMs <= 0) {
      if (animation && animation.playState !== 'idle') animation.cancel()
    } else {
      const keyframes = [{ transform: start }, { transform: end }]
      if (animation?.effect) {
        animation.effect.setKeyframes(keyframes)
        animation.effect.updateTiming({ duration: sprite.remainingMs, easing: 'linear', fill: 'forwards' })
        animation.currentTime = 0
        animation.play()
      } else {
        animation = node.animate(keyframes, { duration: sprite.remainingMs, easing: 'linear', fill: 'forwards' })
        node.__crayonDanmakuAnimation = animation
      }
    }
  }
  for (const [id, node] of nodes) if (!keep.has(id)) {
    const animation = node.__crayonDanmakuAnimation
    if (animation && animation.playState !== 'idle') animation.cancel()
    node.remove(); nodes.delete(id)
  }
  art.__danmakuPlan = plan
  return true
}

// Rust selects frames and owns budgets, cancellation, and the AI request.
window.__crayonCaptureCommand ||= async function captureCommand(cmd) {
  const reply = (result, fields = {}) => ({ version: 1, session: cmd?.session, requestId: cmd?.requestId, sequence: cmd?.sequence, result, ...fields })
  try {
    if (cmd?.version !== 1 || typeof cmd.session !== 'string' || !cmd.session || cmd.session.length > 64 ||
      typeof cmd.requestId !== 'string' || !cmd.requestId || cmd.requestId.length > 64 ||
      !Number.isSafeInteger(cmd.sequence) || cmd.sequence <= 0) throw new Error('抽帧命令标识无效')
    const art = window.__crayonPlayers?.get(cmd.session)
    if (!art?.video || art.isDestroy) throw new Error('抽帧播放会话已经结束')
    const video = art.video
    const current = () => window.__crayonActiveSession === cmd.session && window.__crayonPlayers?.get(cmd.session) === art && !art.isDestroy && video.isConnected
    if (cmd.command !== 'restoreCapture' && !current()) throw new Error('抽帧播放会话已经替换')

    const seek = (position, signal, timeout, requireFrame) => new Promise((resolve, reject) => {
      let timer
      const cleanup = () => { clearTimeout(timer); video.removeEventListener('seeked', done); video.removeEventListener('error', failed); signal?.removeEventListener('abort', aborted) }
      const finish = (error) => { cleanup(); error ? reject(error) : resolve() }
      const done = () => { if (Math.abs(video.currentTime - position) <= 0.5 && (!requireFrame || video.readyState >= 2)) finish() }
      const failed = () => finish(new Error('视频跳转失败'))
      const aborted = () => finish(new Error('抽帧已取消'))
      if (signal?.aborted) { aborted(); return }
      if (Math.abs(video.currentTime - position) <= 0.06 && (!requireFrame || video.readyState >= 2)) { resolve(); return }
      video.addEventListener('seeked', done)
      video.addEventListener('error', failed)
      signal?.addEventListener('abort', aborted, { once: true })
      timer = setTimeout(() => {
        if (!requireFrame && Math.abs(video.currentTime - position) <= 0.5) finish()
        else finish(new Error('视频跳转超时'))
      }, timeout)
      try { video.currentTime = position } catch (error) { finish(error) }
    })

    const presented = (signal) => new Promise((resolve, reject) => {
      let frameId, firstRaf, secondRaf, timer
      const cleanup = () => {
        clearTimeout(timer)
        if (frameId !== undefined) video.cancelVideoFrameCallback?.(frameId)
        if (firstRaf !== undefined) cancelAnimationFrame(firstRaf)
        if (secondRaf !== undefined) cancelAnimationFrame(secondRaf)
        signal.removeEventListener('abort', aborted)
      }
      const done = () => { cleanup(); video.readyState >= 2 ? resolve() : reject(new Error('还没有可抽取的视频画面')) }
      const aborted = () => { cleanup(); reject(new Error('抽帧已取消')) }
      if (signal.aborted) { aborted(); return }
      signal.addEventListener('abort', aborted, { once: true })
      timer = setTimeout(done, 1000)
      if (video.requestVideoFrameCallback) frameId = video.requestVideoFrameCallback(done)
      else firstRaf = requestAnimationFrame(() => { secondRaf = requestAnimationFrame(done) })
    })

    const restore = (state) => {
      if (state.restoreTask) return state.restoreTask
      state.restoring = true
      state.controller?.abort()
      state.restoreTask = (async () => {
        if (art.isDestroy || !video.isConnected) throw new Error('播放器已销毁，无法恢复抽帧前的位置')
        await seek(state.time, undefined, 3500, false)
        if (Math.abs(video.currentTime - state.time) > 0.5) throw new Error('未能恢复抽帧前的位置')
        if (state.paused) video.pause()
        else {
          let timer
          try {
            await Promise.race([video.play(), new Promise((_, reject) => { timer = setTimeout(() => reject(new Error('恢复播放超时，请手动继续')), 1500) })])
          } finally { clearTimeout(timer) }
        }
        const result = { position: video.currentTime, paused: video.paused }
        if (art.__capture === state) {
          delete art.__capture
          delete art.__restoreCapture
          art.__lastCaptureRestore = { requestId: state.requestId, sequence: state.sequence, result }
          art.__emit?.('captureEnd')
        }
        return result
      })().catch((error) => {
        // Keep capture protection active if restoration fails; a retry must not save a sampled position.
        state.restoring = false
        state.restoreTask = null
        throw error
      })
      return state.restoreTask
    }

    if (cmd.command === 'beginCapture') {
      if (art.option?.isLive || !Number.isFinite(video.duration) || video.duration <= 1) throw new Error('当前视频没有可用于抽帧的时长')
      if (art.__capture) throw new Error('当前播放器正在抽帧或恢复，请稍后重试')
      const limits = cmd.limits
      if (!limits || !Number.isInteger(limits.maxFrames) || limits.maxFrames <= 0 || limits.maxFrames > 120 ||
        !Number.isInteger(limits.maxWidth) || limits.maxWidth <= 0 || limits.maxWidth > 512 ||
        !Number.isInteger(limits.maxHeight) || limits.maxHeight <= 0 || limits.maxHeight > 512 ||
        !Number.isInteger(limits.maxFrameBytes) || limits.maxFrameBytes <= 0 || limits.maxFrameBytes > 2000000 ||
        !Number.isInteger(limits.maxTotalBytes) || limits.maxTotalBytes <= 0 || limits.maxTotalBytes > 24000000) throw new Error('抽帧边界参数无效')
      const position = video.currentTime
      if (!Number.isFinite(position) || position < 0 || position > video.duration) throw new Error('当前播放位置无效')
      const state = { requestId: cmd.requestId, sequence: cmd.sequence, time: position, paused: video.paused, limits, count: 0, bytes: 0, controller: null, restoring: false, restoreTask: null }
      art.__capture = state
      art.__restoreCapture = () => restore(state)
      art.__emit?.('captureStart')
      video.pause()
      return reply('begun', { duration: video.duration, position, paused: state.paused })
    }

    const state = art.__capture
    if (!state) {
      const last = art.__lastCaptureRestore
      if (cmd.command === 'restoreCapture' && last?.requestId === cmd.requestId) {
        if (cmd.sequence <= last.sequence) throw new Error('抽帧恢复序号已经失效')
        last.sequence = cmd.sequence
        return reply('restored', last.result)
      }
      if (cmd.command === 'restoreCapture') return reply('restored', { position: video.currentTime, paused: video.paused })
      throw new Error('抽帧请求已经失效')
    }
    if (state.requestId !== cmd.requestId || cmd.sequence <= state.sequence) throw new Error('抽帧请求或序号已经失效')
    state.sequence = cmd.sequence
    if (cmd.command === 'restoreCapture') return reply('restored', await restore(state))
    if (cmd.command !== 'captureFrame') throw new Error('不支持的抽帧命令')
    if (state.restoring || state.controller) throw new Error('上一条抽帧命令尚未完成')
    if (!Number.isFinite(cmd.position) || cmd.position < 0 || cmd.position > video.duration) throw new Error('抽帧目标时间无效')
    if (++state.count > state.limits.maxFrames) throw new Error('抽帧数量超过上限')
    const controller = new AbortController()
    state.controller = controller
    try {
      await seek(cmd.position, controller.signal, 15000, true)
      await presented(controller.signal)
      if (!current() || art.__capture !== state || state.restoring || controller.signal.aborted) throw new Error('抽帧播放会话已经失效')
      if (!Number.isFinite(video.videoWidth) || !Number.isFinite(video.videoHeight) || video.videoWidth <= 0 || video.videoHeight <= 0) throw new Error('还没有拿到画面尺寸')
      const scale = Math.min(1, state.limits.maxWidth / video.videoWidth, state.limits.maxHeight / video.videoHeight)
      const canvas = document.createElement('canvas')
      canvas.width = Math.max(1, Math.floor(video.videoWidth * scale))
      canvas.height = Math.max(1, Math.floor(video.videoHeight * scale))
      const context = canvas.getContext('2d')
      if (!context) throw new Error('拿不到 canvas 上下文')
      context.drawImage(video, 0, 0, canvas.width, canvas.height)
      const image = canvas.toDataURL('image/jpeg', 0.7)
      if (!image.startsWith(['data:', 'image/jpeg;base64,'].join(''))) throw new Error('当前画面不能编码为 JPEG')
      const b64 = image.slice(image.indexOf(',') + 1)
      if (b64.length > state.limits.maxFrameBytes || state.bytes + b64.length > state.limits.maxTotalBytes) throw new Error('抽帧图像数据超过大小上限')
      state.bytes += b64.length
      return reply('frame', { position: video.currentTime, width: canvas.width, height: canvas.height, b64 })
    } finally { if (state.controller === controller) state.controller = null }
  } catch (error) {
    return reply('failed', { error: String(error?.message || error).slice(0, 8192) })
  }
}
const command = await dioxus.recv()
dioxus.send(await window.__crayonCaptureCommand(command))

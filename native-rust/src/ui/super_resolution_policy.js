// Original project code, licensed under the repository's MIT license.
window.__crayonCreateSuperResolutionPolicy = function createSuperResolutionPolicy(options = {}) {
  const tiers = ['off', 'low', 'balanced', 'high']
  const normalize = (value) => ['auto', ...tiers].includes(value) ? value : 'auto'
  const finite = (value, min = 0, max = Infinity) => typeof value === 'number' && Number.isFinite(value) && value >= min && value <= max
  let mode = normalize(options?.mode)
  let rank, lastNow, key, baseline, warmUntil, coolUntil, goodSince, badSince, offUntil, suspended, probe, measuredMs, decision
  let dropWindow, cadenceSum, cadenceSamples, cadenceElapsed, cadence, calibrated
  const clearWindows = () => { dropWindow = null; cadenceSum = 0; cadenceSamples = 0; cadenceElapsed = 0; cadence = 1 }
  const snapshot = () => ({ ...decision })
  const reset = () => {
    rank = 1; lastNow = null; key = ''; baseline = null
    warmUntil = 0; coolUntil = 0; offUntil = 0
    goodSince = null; badSince = null; suspended = false; probe = false; measuredMs = null
    calibrated = false
    clearWindows()
    decision = { mode, tier: 'off', reason: 'awaiting-context', budgetMs: 0, measuredMs: null, droppedRatio: null, maxTier: 'low', bypass: true, probe: false }
    return snapshot()
  }
  const setMode = (value) => {
    const next = normalize(value)
    if (next === mode) return snapshot()
    mode = next
    const previous = decision
    reset()
    const limit = Math.min(1, mode === 'auto' ? 3 : tiers.indexOf(mode))
    decision = { ...previous, mode, tier: tiers[Math.min(tiers.indexOf(previous.tier), limit)], maxTier: tiers[Math.min(tiers.indexOf(previous.maxTier), limit)], reason: 'mode-change', probe: false }
    decision.bypass = decision.tier === 'off'
    return snapshot()
  }
  const update = (sample = {}) => {
    if (!sample || typeof sample !== 'object') return snapshot()
    const now = sample.now
    if (!finite(now) || (lastNow !== null && now <= lastNow)) return snapshot()
    const elapsed = lastNow === null ? 0 : now - lastNow
    const gap = elapsed > 3000
    lastNow = now
    const fps = finite(sample.fps, 1, 240) ? sample.fps : 60
    const budgetMs = Math.min(6, 300 / fps)
    const dimensions = [sample.sourceWidth, sample.sourceHeight, sample.outputWidth, sample.outputHeight]
    const validSize = dimensions.every((value) => finite(value, 1, 16384))
    const scale = validSize ? Math.max(sample.outputWidth / sample.sourceWidth, sample.outputHeight / sample.sourceHeight) : 0
    const work = validSize ? sample.outputWidth * sample.outputHeight * fps : 0
    const ceiling = Math.min(work > 500e6 ? 0 : 3, mode === 'auto' ? 3 : tiers.indexOf(mode))
    const maxRank = () => Math.min(ceiling, calibrated ? 3 : 1)
    const result = (reason, bypass = false) => {
      bypass ||= rank === 0
      decision = { mode, tier: bypass ? 'off' : tiers[rank], reason, budgetMs, measuredMs, droppedRatio, maxTier: tiers[maxRank()], bypass, probe: !bypass && probe }
      return snapshot()
    }
    let droppedRatio = dropWindow
    const counter = finite(sample.totalFrames) && finite(sample.droppedFrames) && sample.droppedFrames <= sample.totalFrames
      ? { total: sample.totalFrames, dropped: sample.droppedFrames } : null
    if (sample.hidden || sample.paused) {
      suspended = true; baseline = null; measuredMs = null; goodSince = null; badSince = null
      calibrated = false
      clearWindows(); droppedRatio = null
      return result(sample.hidden ? 'hidden' : 'paused', true)
    }
    if (mode === 'off' || sample.supported === false || !validSize || scale <= 1.03 || !ceiling) {
      key = ''; baseline = null; measuredMs = null; goodSince = null; badSince = null
      calibrated = false
      clearWindows(); droppedRatio = null
      return result(mode === 'off' ? 'disabled' : sample.supported === false ? 'unsupported' : !validSize ? 'missing-size' : scale <= 1.03 ? 'native-resolution' : 'workload-limit', true)
    }
    // Quantize cadence so tiny frame-rate estimates do not restart calibration.
    const contextKey = [...dimensions, Math.round(fps / 5) * 5].join(':')
    if (key !== contextKey || gap || suspended) {
      key = contextKey; rank = 1; baseline = counter; measuredMs = null
      warmUntil = now + 2000; coolUntil = warmUntil; goodSince = null; badSince = null
      offUntil = 0; suspended = false; probe = false
      calibrated = false
      clearWindows(); droppedRatio = null
      return result('cold-start')
    }
    rank = Math.min(rank, maxRank())
    // A single missed frame is noise; use a full cadence-sized decode window.
    if (!counter || !baseline || counter.total < baseline.total || counter.dropped < baseline.dropped) {
      baseline = counter; dropWindow = null
    } else if (counter.total - baseline.total >= Math.max(30, fps)) {
      const ratio = (counter.dropped - baseline.dropped) / (counter.total - baseline.total)
      dropWindow = ratio <= 1 ? ratio : null
      baseline = counter
    }
    droppedRatio = dropWindow
    // A CPU command-submission duration cannot establish GPU headroom.
    const timing = finite(sample.gpuMs, 0.001, 1000) ? sample.gpuMs
      : sample.reliableTiming === true && finite(sample.processingMs, 0.001, 1000) ? sample.processingMs : null
    const validTiming = sample.timingTier === tiers[rank]
    measuredMs = validTiming ? timing : null
    // Completed measurements unlock this context; asynchronous gaps do not revoke it.
    if (rank && measuredMs !== null) calibrated = true
    if (finite(sample.frameIntervalMs, 1, 1000)) {
      cadenceSum += sample.frameIntervalMs * fps / 1000; cadenceSamples++; cadenceElapsed += elapsed
      if (cadenceElapsed >= 500) { cadence = cadenceSum / cadenceSamples; cadenceSum = 0; cadenceSamples = 0; cadenceElapsed = 0 }
    } else { cadence = 1; cadenceSum = 0; cadenceSamples = 0; cadenceElapsed = 0 }
    const load = measuredMs === null || !rank ? 0 : measuredMs / budgetMs
    const severe = load >= 1.8 || droppedRatio >= 0.1 || cadence >= 1.8
    const bad = load >= 1.1 || droppedRatio >= 0.035 || cadence >= 1.25
    const good = measuredMs !== null && load < 0.55 && (droppedRatio === null || droppedRatio < 0.01) && cadence < 1.1
    if (!rank) {
      goodSince = null; badSince = null; measuredMs = null
      if (now < offUntil || bad) return result('performance-limit')
      rank = 1; probe = true; warmUntil = now + 2000; coolUntil = now + 8000
      return result('probe')
    }
    if (severe || bad) {
      goodSince = null
      if (badSince === null) badSince = now
      if (severe || now - badSince >= 500) {
        rank = severe ? 0 : Math.max(0, rank - 1)
        offUntil = now + 15000; coolUntil = now + 10000
        badSince = null; probe = false
        return result('over-budget')
      }
      return result('pressure')
    }
    badSince = null
    if (!good || now < warmUntil) goodSince = null
    else if (goodSince === null) goodSince = now
    if (goodSince !== null && now >= coolUntil && now - goodSince >= 6000 && rank < maxRank()) {
      rank++; goodSince = null; probe = false; coolUntil = now + 6000
      return result('headroom')
    }
    if (probe && measuredMs !== null) probe = false
    return result(now < warmUntil ? 'warming' : measuredMs === null ? 'awaiting-timing' : 'stable')
  }
  reset()
  return { update, setMode, reset, snapshot }
}

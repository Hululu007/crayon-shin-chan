import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { after, test } from 'node:test'
import vm from 'node:vm'

const source = await readFile(new URL('../native-rust/src/ui/super_resolution_policy.js', import.meta.url), 'utf8')
let failures = 0
let checks = 0
const check = (name, run) => test(name, () => {
  checks++
  try { run() } catch (error) { failures++; throw error }
})
after(() => { if (!failures) console.log(`[PASS] super-resolution policy: ${checks} contracts`) })

function harness(mode = 'auto') {
  const context = {}
  context.window = context
  vm.runInNewContext(source, context, { filename: 'super_resolution_policy.js' })
  const policy = context.__crayonCreateSuperResolutionPolicy({ mode })
  let now = -500
  let totalFrames = 0
  let droppedFrames = 0
  const sample = (extra = {}) => {
    now = extra.now ?? now + 500
    totalFrames += 30
    droppedFrames += extra.drop || 0
    return policy.update({ now, sourceWidth: 1280, sourceHeight: 720, outputWidth: 1920, outputHeight: 1080,
      fps: 60, totalFrames, droppedFrames, gpuMs: 0.5, timingTier: policy.snapshot().tier, ...extra })
  }
  const run = (count, extra = {}) => { let state; for (let i = 0; i < count; i++) state = sample(extra); return state }
  return { policy, sample, run }
}

check('cold start stays low and requires sustained headroom before upgrading', () => {
  const h = harness()
  assert.equal(h.sample().tier, 'low')
  assert.equal(h.run(12).tier, 'low')
  assert.equal(h.run(8).tier, 'balanced')
  assert.equal(h.run(16).tier, 'high')
})

check('sustained overload descends quickly and severe low-tier overload turns off', () => {
  const h = harness()
  assert.equal(h.run(40).tier, 'high')
  assert.equal(h.sample({ gpuMs: 6 }).tier, 'high')
  assert.equal(h.sample({ gpuMs: 6 }).tier, 'balanced')
  assert.equal(h.run(2, { gpuMs: 6 }).tier, 'low')
  assert.equal(h.sample({ gpuMs: 20 }).tier, 'off')
})

check('downgrade cooldown prevents immediate recovery and off periodically probes low', () => {
  const h = harness()
  h.run(40)
  h.sample({ gpuMs: 20 })
  assert.equal(h.run(20, { gpuMs: undefined }).tier, 'off')
  const probe = h.run(11, { gpuMs: undefined })
  assert.equal(probe.tier, 'low')
  assert.equal(probe.probe, true)
  assert.equal(h.run(12).tier, 'low')
  assert.equal(h.run(12).tier, 'balanced')
})

check('alternating budget pressure cannot cause repeated tier oscillation', () => {
  const h = harness()
  h.run(40)
  h.run(2, { gpuMs: 6 })
  let previous = h.policy.snapshot().tier
  let changes = 0
  for (let i = 0; i < 80; i++) {
    const current = h.sample({ gpuMs: i % 2 ? 4.9 : 5.6 }).tier
    if (current !== previous) changes++
    previous = current
  }
  assert.ok(changes <= 2)
  assert.notEqual(previous, 'high')
})

check('native resolution, absent output geometry and unsupported renderers bypass', () => {
  const h = harness('high')
  for (const extra of [
    { outputWidth: 1280, outputHeight: 720 },
    { outputWidth: 640, outputHeight: 360 },
    { sourceWidth: 3840, sourceHeight: 2160 },
    { outputWidth: 0 }, { outputHeight: undefined }, { supported: false },
  ]) {
    const state = h.sample(extra)
    assert.equal(state.tier, 'off')
    assert.equal(state.bypass, true)
  }
})

check('high frame rates shrink GPU budgets and output work retains an absolute limit', () => {
  const normal = harness().sample({ fps: 30 })
  const fast = harness().sample({ fps: 120 })
  assert.ok(fast.budgetMs < normal.budgetMs / 2)
  const h = harness('high')
  assert.equal(h.sample({ outputWidth: 7680, outputHeight: 4320, fps: 120 }).tier, 'off')
  assert.equal(h.policy.snapshot().reason, 'workload-limit')
  assert.equal(h.policy.snapshot().maxTier, 'off')
  assert.equal(h.run(40, { outputWidth: 2500, outputHeight: 2000, fps: 100 }).tier, 'high')
})

const heavyContexts = [
  { outputWidth: 3840, outputHeight: 2160 },
  { sourceWidth: 320, sourceHeight: 180, outputWidth: 1280, outputHeight: 720 },
]

check('4K60 and four-times scaling can slowly reach high after reliable calibration', () => {
  for (const context of heavyContexts) {
    const h = harness()
    const initial = h.sample(context)
    assert.equal(initial.tier, 'low')
    assert.equal(initial.maxTier, 'low')
    assert.equal(h.run(12, context).tier, 'low')
    assert.equal(h.run(8, context).tier, 'balanced')
    const high = h.run(16, context)
    assert.equal(high.tier, 'high')
    assert.equal(high.maxTier, 'high')
  }
})

check('heavy output remains low without reliable timing matched to the current tier', () => {
  for (const context of heavyContexts) {
    for (const timing of [
      { gpuMs: undefined },
      { gpuMs: undefined, processingMs: 0.01 },
      { gpuMs: 0.01, timingTier: undefined },
      { gpuMs: 0.01, timingTier: 'high' },
    ]) {
      const state = harness().run(60, { ...context, ...timing })
      assert.equal(state.tier, 'low')
      assert.equal(state.maxTier, 'low')
    }
  }
})

check('calibration survives missing asynchronous measurements without retaining their values', () => {
  const h = harness()
  const context = heavyContexts[0]
  assert.equal(h.run(40, context).tier, 'high')
  for (const timing of [{ gpuMs: undefined }, { gpuMs: 20, timingTier: 'low' }]) {
    const state = h.run(8, { ...context, ...timing })
    assert.equal(state.tier, 'high')
    assert.equal(state.maxTier, 'high')
    assert.equal(state.measuredMs, null)
  }
})

check('geometry, cadence, suspension and explicit resets discard context calibration', () => {
  for (const resetContext of [
    (h) => h.sample({ sourceWidth: 960, sourceHeight: 540 }),
    (h) => h.sample({ outputWidth: 2560, outputHeight: 1440 }),
    (h) => h.sample({ fps: 30 }),
    (h) => h.sample({ paused: true }),
    (h) => h.sample({ hidden: true }),
    (h) => h.sample({ now: 100000 }),
    (h) => h.sample({ supported: false }),
    (h) => h.policy.reset(),
  ]) {
    const h = harness()
    assert.equal(h.run(40).tier, 'high')
    assert.equal(resetContext(h).maxTier, 'low')
    const cold = h.run(40, { gpuMs: undefined })
    assert.equal(cold.tier, 'low')
    assert.equal(cold.maxTier, 'low')
    assert.equal(h.run(40).tier, 'high')
  }
})

check('calibrated heavy output still respects manual ceilings and performance pressure', () => {
  for (const context of heavyContexts) {
    for (const mode of ['low', 'balanced', 'high']) {
      const h = harness(mode)
      const state = h.run(40, context)
      assert.equal(state.tier, mode)
      assert.equal(state.maxTier, mode)
      const overloaded = h.sample({ ...context, gpuMs: 20 })
      assert.equal(overloaded.tier, 'off')
      assert.equal(overloaded.reason, 'over-budget')
    }
  }
})

check('quality changes discard calibration before permitting a higher ceiling', () => {
  const h = harness('balanced')
  assert.equal(h.run(40).tier, 'balanced')
  const changed = h.policy.setMode('high')
  assert.equal(changed.tier, 'low')
  assert.equal(changed.maxTier, 'low')
  assert.equal(h.run(40, { gpuMs: undefined }).tier, 'low')
  assert.equal(h.run(40).tier, 'high')
})

check('manual quality is a ceiling and cannot override overload or hard limits', () => {
  for (const [mode, expected] of [['off', 'off'], ['low', 'low'], ['balanced', 'balanced'], ['high', 'high']]) {
    const h = harness(mode)
    assert.equal(h.run(40).tier, expected)
    if (mode !== 'off') assert.equal(h.sample({ gpuMs: 20 }).tier, 'off')
  }
  const h = harness()
  h.run(40)
  assert.equal(h.policy.setMode('low').tier, 'low')
  assert.equal(h.policy.setMode('off').tier, 'off')
  assert.equal(h.policy.setMode('invalid').mode, 'auto')
})

check('decode drops and callback cadence can downgrade without GPU query support', () => {
  const drops = harness()
  drops.sample({ gpuMs: undefined })
  assert.equal(drops.run(3, { gpuMs: undefined, drop: 2 }).tier, 'off')
  const cadence = harness()
  cadence.sample({ gpuMs: undefined })
  assert.equal(cadence.run(2, { gpuMs: undefined, frameIntervalMs: 24 }).tier, 'off')
  assert.equal(harness().run(60, { gpuMs: undefined, processingMs: 0.01 }).tier, 'low')
})

check('reliable completed processing time may upgrade while stale tier timing is ignored', () => {
  assert.equal(harness().run(40, { gpuMs: undefined, processingMs: 0.5, reliableTiming: true }).tier, 'high')
  const h = harness()
  assert.equal(h.run(50, { gpuMs: 0.01, timingTier: 'high' }).tier, 'low')
})

check('paused and hidden periods reset sampling without introducing false decode drops', () => {
  const h = harness()
  h.run(40)
  assert.equal(h.run(100, { hidden: true, drop: 30 }).tier, 'off')
  assert.equal(h.sample().tier, 'low')
  assert.equal(h.run(4).tier, 'low')
  assert.equal(h.sample({ paused: true }).tier, 'off')
  assert.equal(h.sample({ drop: 30 }).tier, 'low')
  assert.equal(h.run(4).tier, 'low')
})

check('large active sampling gaps and geometry changes restart conservative calibration', () => {
  const h = harness()
  h.run(40)
  assert.equal(h.sample({ now: 100000, drop: 30, gpuMs: 20 }).tier, 'low')
  const next = harness()
  next.run(40)
  assert.equal(next.sample({ outputWidth: 2560, outputHeight: 1440, gpuMs: 0.5 }).tier, 'low')
})

check('invalid timestamps, malformed counters and non-finite timing cannot trigger upgrades', () => {
  const h = harness()
  h.sample()
  for (const value of [null, false, 'invalid']) assert.equal(h.policy.update(value).tier, 'low')
  for (const now of [NaN, Infinity, -1]) assert.equal(h.policy.update({ now }).tier, 'low')
  assert.equal(h.run(40, { gpuMs: NaN, totalFrames: -20, droppedFrames: Infinity }).tier, 'low')
  assert.equal(h.run(40, { gpuMs: -1, processingMs: Infinity, reliableTiming: true }).tier, 'low')
  assert.equal(h.run(2, { totalFrames: 1, droppedFrames: 100 }).tier, 'low')
})

check('stale GPU results cannot keep an off controller from probing after cooldown', () => {
  const h = harness()
  h.sample()
  assert.equal(h.sample({ gpuMs: 30 }).tier, 'off')
  assert.equal(h.policy.snapshot().bypass, true)
  assert.equal(h.run(30, { gpuMs: 30 }).tier, 'low')
  assert.equal(h.policy.snapshot().probe, true)
})

check('per-video-frame sampling tolerates one dropped frame and a single slow callback', () => {
  const { policy } = harness()
  let now = 0
  for (let frame = 0; frame <= 180; frame++) {
    const interval = frame === 30 ? 80 : 1000 / 60
    now += interval
    const state = policy.update({ now, sourceWidth: 1280, sourceHeight: 720, outputWidth: 1920, outputHeight: 1080,
      fps: 60, totalFrames: frame, droppedFrames: frame >= 30 ? 1 : 0, frameIntervalMs: interval })
    assert.equal(state.tier, 'low')
  }
})

check('sustained ten-percent decoder drops still disable enhancement at video-frame cadence', () => {
  const { policy } = harness()
  let state
  for (let frame = 0; frame <= 65; frame++) {
    state = policy.update({ now: frame * 1000 / 60, sourceWidth: 1280, sourceHeight: 720, outputWidth: 1920, outputHeight: 1080,
      fps: 60, totalFrames: frame, droppedFrames: Math.floor(frame / 10), frameIntervalMs: 1000 / 60 })
  }
  assert.equal(state.tier, 'off')
  assert.ok(state.droppedRatio >= 0.1)
})

check('untrusted sample objects are not retained and reset drops learned performance', () => {
  const h = harness('balanced')
  h.run(40)
  const before = h.policy.snapshot()
  before.tier = 'high'
  assert.equal(h.policy.snapshot().tier, 'balanced')
  const reset = h.policy.reset()
  assert.equal(reset.mode, 'balanced')
  assert.equal(reset.tier, 'off')
  assert.equal(h.sample().tier, 'low')
})

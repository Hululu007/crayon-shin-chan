import assert from 'node:assert/strict'
import test from 'node:test'
import { liveChannelIdentity } from './liveChannelIdentity.ts'
import { RequestGeneration } from './requestGeneration.ts'

test('a newer request makes an older response stale', () => {
  const requests = new RequestGeneration()
  const older = requests.next()
  const current = requests.next()

  assert.equal(requests.isCurrent(older), false)
  assert.equal(requests.isCurrent(current), true)
})

test('invalidating requests rejects responses from before a catalog refresh', () => {
  const requests = new RequestGeneration()
  const beforeRefresh = requests.next()

  requests.invalidate()

  assert.equal(requests.isCurrent(beforeRefresh), false)
})

test('a live health recheck prevents an in-flight playback probe from applying stale results', async () => {
  const requests = new RequestGeneration()
  const playbackRequest = requests.next()
  let finishProbe
  const probe = new Promise((resolve) => {
    finishProbe = resolve
  })
  const applied = []
  const playback = probe.then((result) => {
    if (requests.isCurrent(playbackRequest)) applied.push(result)
  })

  requests.invalidate()
  finishProbe({ 'https://example.invalid/live.m3u8': { ok: false } })
  await playback

  assert.deepEqual(applied, [])
})

test('invalidating a category browse rejects both its first page and current pagination', () => {
  const requests = new RequestGeneration()
  const categoryRun = requests.next()
  const paginationRun = requests.current()

  requests.invalidate()

  assert.equal(requests.isCurrent(categoryRun), false)
  assert.equal(requests.isCurrent(paginationRun), false)
})

test('same-named live channels in different groups have different identities', () => {
  assert.notEqual(liveChannelIdentity('CCTV', '新闻'), liveChannelIdentity('卫视', '新闻'))
  assert.equal(liveChannelIdentity('CCTV', '新闻'), liveChannelIdentity('CCTV', '新闻'))
})

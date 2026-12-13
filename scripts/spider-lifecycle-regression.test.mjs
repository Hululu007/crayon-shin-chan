import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { EventEmitter } from 'node:events'
import { PassThrough } from 'node:stream'
import { createRequire } from 'node:module'
import { createHash } from 'node:crypto'
import Module from 'node:module'
import { mkdtemp, readdir, rm, writeFile } from 'node:fs/promises'
import fs from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import test from 'node:test'
import { esbuildExe, projectRoot } from './lib/spider-bundle.mjs'

function makeZip(entries) {
  const localEntries = []
  const centralEntries = []
  let localOffset = 0

  for (const entry of entries) {
    const name = Buffer.from(entry)
    const localHeader = Buffer.alloc(30)
    localHeader.writeUInt32LE(0x04034b50, 0)
    localHeader.writeUInt16LE(name.length, 26)
    const local = Buffer.concat([localHeader, name])
    localEntries.push(local)

    const centralHeader = Buffer.alloc(46)
    centralHeader.writeUInt32LE(0x02014b50, 0)
    centralHeader.writeUInt16LE(name.length, 28)
    centralHeader.writeUInt32LE(localOffset, 42)
    const central = Buffer.concat([centralHeader, name])
    centralEntries.push(central)
    localOffset += local.length
  }

  const localData = Buffer.concat(localEntries)
  const centralData = Buffer.concat(centralEntries)
  const endRecord = Buffer.alloc(22)
  endRecord.writeUInt32LE(0x06054b50, 0)
  endRecord.writeUInt16LE(entries.length, 8)
  endRecord.writeUInt16LE(entries.length, 10)
  endRecord.writeUInt32LE(centralData.length, 12)
  endRecord.writeUInt32LE(localData.length, 16)
  return Buffer.concat([localData, centralData, endRecord])
}

function archiveResponse(entries) {
  const archive = makeZip(entries)
  return {
    ok: true,
    status: 200,
    arrayBuffer: async () => archive.buffer.slice(
      archive.byteOffset,
      archive.byteOffset + archive.byteLength
    )
  }
}

test('SpiderHost stop cancels pending startup and close drains requests without restart', async () => {
  const root = projectRoot()
  const temp = await mkdtemp(join(tmpdir(), 'crayon-spider-lifecycle-'))
  const stub = join(temp, 'electron.cjs')
  const bundle = join(temp, 'spider.cjs')
  const originalMkdir = fs.promises.mkdir
  const originalReaddir = fs.promises.readdir
  const originalLoad = Module._load
  const oldJava = process.env.SPIDER_JAVA
  const oldRoot = process.env.SPIDER_HOST_ROOT
  const oldDexTools = process.env.SPIDER_DEX_TOOLS
  const oldFetch = globalThis.fetch
  let childrenStarted = 0
  let blockStartup = false
  let blockPing = false
  let blockJvmShutdown = false
  let nextDexMode = 'success'
  let hostKillDelayMs = 0
  let hostKillMode = 'exit'
  let fishGuardKillMode = 'exit'
  let nextFishGuardMode = 'success'
  const dexChildren = []
  const fishGuardChildren = []
  const hostChildren = []
  const pendingFetches = new Map()
  const fetchCounts = new Map()
  const fetchStartResolvers = new Map()
  const openedExts = []
  let signalFishGuardStarted
  let signalFishGuardKillError
  let signalPingStarted
  let signalStartupStarted
  let shutdownWaiter
  let signalCacheReadStarted
  let releaseStartup
  let releaseCacheRead
  const startupStarted = new Promise((resolve) => { signalStartupStarted = resolve })
  const startupGate = new Promise((resolve) => { releaseStartup = resolve })
  let fishGuardStarted = new Promise((resolve) => { signalFishGuardStarted = resolve })
  let fishGuardKillError = new Promise((resolve) => { signalFishGuardKillError = resolve })
  const armShutdownWait = () => new Promise((resolve) => { shutdownWaiter = resolve })
  const cacheReadStarted = new Promise((resolve) => { signalCacheReadStarted = resolve })
  const cacheReadGate = new Promise((resolve) => { releaseCacheRead = resolve })
  let holdCacheRead = false
  let heldFetchUrls = new Set()

  const waitForFetchStart = (url, expected = 1) => {
    if ((fetchCounts.get(url) ?? 0) >= expected) return Promise.resolve()
    return new Promise((resolve) => {
      const waiters = fetchStartResolvers.get(url) ?? []
      waiters.push({ expected, resolve })
      fetchStartResolvers.set(url, waiters)
    })
  }
  const markFetchStarted = (url) => {
    const count = (fetchCounts.get(url) ?? 0) + 1
    fetchCounts.set(url, count)
    const waiters = fetchStartResolvers.get(url) ?? []
    for (const waiter of waiters.filter((item) => count >= item.expected)) waiter.resolve()
    fetchStartResolvers.set(url, waiters.filter((item) => count < item.expected))
  }
  const respondToFetch = (url, entries = ['classes.dex']) => {
    const pending = pendingFetches.get(url)
    assert.ok(pending, `expected a pending fetch for ${url}`)
    pending.resolve(archiveResponse(entries))
  }
  const exitChild = (child, code = 0, delayMs = 0, closeDelayMs = 0) => {
    setTimeout(() => {
      child.exitCode = code
      child.stdin.writable = false
      child.stdout.end()
      child.stderr.end()
      child.emit('exit', code, null)
      setTimeout(() => {
        child.closed = true
        child.emit('close', code, null)
      }, closeDelayMs)
    }, delayMs)
  }
  const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
  const waitForFileState = async (filename, expected) => {
    const deadline = Date.now() + 1_000
    while (fs.existsSync(filename) !== expected) {
      assert.ok(Date.now() < deadline, `timed out waiting for file state: ${filename}`)
      await delay(5)
    }
  }

  try {
    const dexTools = join(temp, 'dex-tools')
    const fishGuardJar = join(temp, 'fishguard.jar')
    await originalMkdir(join(dexTools, 'lib'), { recursive: true })
    await writeFile(fishGuardJar, makeZip(['FishGuard-v8.so', 'Example.class']))
    await writeFile(
      stub,
      `module.exports = { app: {
        isPackaged: false,
        getAppPath: () => ${JSON.stringify(root)},
        getPath: () => ${JSON.stringify(temp)}
      } }`,
      'utf8'
    )
    const build = spawnSync(esbuildExe(), [
      resolve(root, 'src/main/services/spider.ts'),
      '--bundle',
      '--platform=node',
      '--format=cjs',
      '--outfile=' + bundle,
      '--alias:electron=' + stub,
      '--tsconfig=' + resolve(root, 'tsconfig.node.json'),
      '--log-level=error'
    ], { cwd: root, encoding: 'utf8' })
    assert.equal(build.status, 0, build.stdout + build.stderr)

    process.env.SPIDER_JAVA = 'java-fixture'
    process.env.SPIDER_HOST_ROOT = root
    process.env.SPIDER_DEX_TOOLS = dexTools
    globalThis.fetch = async (url, options) => {
      const target = String(url)
      markFetchStarted(target)
      if (heldFetchUrls.has(target)) {
        return new Promise((resolve, reject) => {
          const pending = { resolve, reject, signal: options.signal, aborted: false }
          pendingFetches.set(target, pending)
          const abort = () => {
            pending.aborted = true
            reject(options.signal.reason)
          }
          if (options.signal.aborted) abort()
          else options.signal.addEventListener('abort', abort, { once: true })
        })
      }
      return archiveResponse(target.endsWith('/fishguard.jar')
        ? ['classes.dex', 'FishGuard-v8.so']
        : ['classes.dex'])
    }

    fs.promises.mkdir = async function (path, options) {
      if (blockStartup) {
        blockStartup = false
        signalStartupStarted()
        await startupGate
      }
      return originalMkdir.call(this, path, options)
    }

    Module._load = function (request, parent, isMain) {
      if (request === 'node:child_process') {
        return {
          ...originalLoad.call(this, request, parent, isMain),
          spawn: (_command, args) => {
            const isDex2Jar = args.includes('com.googlecode.dex2jar.tools.Dex2jarCmd')
            const isFishGuard = args.includes('host.FishGuardBridge')
            const isHost = !isDex2Jar && !isFishGuard
            const dexMode = isDex2Jar ? nextDexMode : undefined
            if (isDex2Jar) {
              nextDexMode = 'success'
            } else if (isFishGuard) {
              signalFishGuardStarted()
            } else {
              childrenStarted++
            }

            const child = new EventEmitter()
            child.exitCode = null
            child.signalCode = null
            child.stdout = new PassThrough()
            child.stderr = new PassThrough()
            child.stdin = new EventEmitter()
            child.stdin.writable = true
            if (isDex2Jar) {
              child.fixtureMode = dexMode
              dexChildren.push(child)
            } else if (isFishGuard) {
              child.inputFile = args[args.indexOf('--input-file') + 1]
              fishGuardChildren.push(child)
            } else {
              hostChildren.push(child)
            }
            child.stdin.write = (line) => {
              const message = JSON.parse(line)
              if (message.id === 0 && message.method === 'shutdown') {
                if (blockJvmShutdown) {
                  shutdownWaiter?.()
                } else {
                  exitChild(child)
                }
              } else if (message.method === 'ping' && blockPing && isHost) {
                signalPingStarted()
              } else if (isHost && message.method === 'open') {
                openedExts.push(message.params.ext)
                setImmediate(() => child.stdout.write(JSON.stringify({
                  id: message.id,
                  ok: true,
                  data: {}
                }) + '\n'))
              } else if (isHost && message.method !== 'cancel') {
                setImmediate(() => child.stdout.write(JSON.stringify({
                  id: message.id,
                  ok: true,
                  data: { usedMb: 1, maxMb: 16, sites: 0 }
                }) + '\n'))
              }
              return true
            }
            child.kill = () => {
              child.killed = true
              if (isFishGuard && fishGuardKillMode === 'error-stuck') {
                setImmediate(() => {
                  child.emit('error', new Error('fixture FishGuard kill failed'))
                  signalFishGuardKillError()
                })
              } else if (isHost && hostKillMode === 'error-stuck') {
                setImmediate(() => child.emit('error', new Error('fixture kill failed')))
              } else if (child.exitCode === null) {
                exitChild(child, 0, isHost ? hostKillDelayMs : 0, isHost ? 30 : 0)
              }
              return true
            }
            if (isDex2Jar) {
              const output = args[args.indexOf('-o') + 1]
              setImmediate(() => {
                if (dexMode === 'success') {
                  fs.writeFileSync(output, makeZip(['Example.class']))
                  exitChild(child)
                } else {
                  exitChild(child, 1)
                }
              })
            } else if (isFishGuard) {
              setImmediate(() => {
                if (nextFishGuardMode === 'success') {
                  child.stdout.write('{"ok":true,"text":"decrypted-fixture"}\n')
                  exitChild(child)
                }
              })
            } else {
              setImmediate(() => child.stdout.write('{"event":"ready"}\n'))
            }
            return child
          }
        }
      }
      return originalLoad.call(this, request, parent, isMain)
    }

    const spider = createRequire(import.meta.url)(bundle)
    blockStartup = true
    const pendingStartupProbe = spider.probeSpiderHost()
    await startupStarted
    await spider.stopSpiderHost()
    assert.equal(childrenStarted, 0, 'stop finishes without spawning a late JVM')
    releaseStartup()
    assert.equal((await pendingStartupProbe).ok, false, 'the invalidated startup rejects its caller')
    assert.equal(childrenStarted, 0, 'a startup invalidated by stop never spawns')

    assert.equal((await spider.probeSpiderHost()).ok, true, 'an ordinary stop permits a later restart')
    assert.equal(childrenStarted, 1)
    await spider.stopSpiderHost()
    assert.equal((await spider.probeSpiderHost()).ok, true, 'the host remains restartable before app close')
    assert.equal(childrenStarted, 2)

    blockPing = true
    const pingStarted = new Promise((resolve) => { signalPingStarted = resolve })
    const pendingPingProbe = spider.probeSpiderHost()
    await pingStarted

    const sharedUrl = 'https://fixture.test/shared.jar'
    heldFetchUrls.add(sharedUrl)
    const sharedSite = {
      key: 'shared-preparation',
      name: 'Shared preparation',
      sourceId: 'shared-preparation',
      jar: sharedUrl,
      spiderClass: 'host.Test'
    }
    const firstWaiter = new AbortController()
    const secondWaiter = new AbortController()
    const firstSharedCall = spider.spiderCall(sharedSite, 'detail', {}, undefined, firstWaiter.signal)
    const secondSharedCall = spider.spiderCall(sharedSite, 'detail', {}, undefined, secondWaiter.signal)
    const firstSharedRejected = assert.rejects(firstSharedCall, { name: 'AbortError' })
    await waitForFetchStart(sharedUrl)
    const sharedFetch = pendingFetches.get(sharedUrl)
    firstWaiter.abort()
    await firstSharedRejected
    assert.equal(sharedFetch.signal.aborted, false, 'one departing waiter does not cancel shared preparation')
    respondToFetch(sharedUrl)
    await secondSharedCall

    const cancelledUrl = 'https://fixture.test/last-waiter.jar'
    heldFetchUrls.add(cancelledUrl)
    const cancelledSite = {
      key: 'last-waiter',
      name: 'Last waiter',
      sourceId: 'last-waiter',
      jar: cancelledUrl,
      spiderClass: 'host.Test'
    }
    const lastWaiterA = new AbortController()
    const lastWaiterB = new AbortController()
    const cancelledA = spider.spiderCall(cancelledSite, 'detail', {}, undefined, lastWaiterA.signal)
    const cancelledB = spider.spiderCall(cancelledSite, 'detail', {}, undefined, lastWaiterB.signal)
    const cancelledARejected = assert.rejects(cancelledA, { name: 'AbortError' })
    const cancelledBRejected = assert.rejects(cancelledB, { name: 'AbortError' })
    await waitForFetchStart(cancelledUrl)
    const cancelledFetch = pendingFetches.get(cancelledUrl)
    lastWaiterA.abort()
    lastWaiterB.abort()
    await Promise.all([cancelledARejected, cancelledBRejected])
    assert.equal(cancelledFetch.signal.aborted, true, 'the last waiter cancels shared preparation')
    heldFetchUrls.delete(cancelledUrl)
    await spider.spiderCall(cancelledSite, 'detail')
    assert.equal(fetchCounts.get(cancelledUrl), 2, 'a cancelled preparation is removed so the same key can retry')

    const retrySite = {
      key: 'conversion-retry',
      name: 'Conversion retry',
      sourceId: 'conversion-retry',
      jar: 'https://fixture.test/retry.jar',
      spiderClass: 'host.Test'
    }
    const conversionsBeforeRetry = dexChildren.length
    nextDexMode = 'fail'
    await assert.rejects(spider.spiderCall(retrySite, 'detail'), /dex2jar 转换失败/)
    assert.equal(dexChildren.at(-1).fixtureMode, 'fail')
    assert.equal((await readdir(join(temp, 'spider-cache'))).some((name) => name.includes('.tmp')), false,
      'failed conversion leaves no partial temporary jar')
    await spider.spiderCall(retrySite, 'detail')
    assert.equal(dexChildren.length, conversionsBeforeRetry + 2)
    assert.equal(dexChildren.at(-1).fixtureMode, 'success',
      'the same source retries conversion after a failed attempt')

    const fishGuardSite = {
      key: 'fishguard-digest',
      name: 'FishGuard digest',
      sourceId: 'fishguard-digest',
      jar: 'https://fixture.test/fishguard.jar',
      ext: 'encrypted-fixture',
      spiderClass: 'host.Test'
    }
    await spider.spiderCall(fishGuardSite, 'detail')
    assert.equal(openedExts.at(-1), 'decrypted-fixture', 'FishGuard output is used for the first jar digest')

    const parallelSites = ['fishguard-parallel-a', 'fishguard-parallel-b'].map((key) => ({
      ...fishGuardSite,
      key,
      sourceId: key
    }))
    nextFishGuardMode = 'pending'
    fishGuardStarted = new Promise((resolve) => { signalFishGuardStarted = resolve })
    const parallelFirst = spider.spiderCall(parallelSites[0], 'detail')
    await fishGuardStarted
    const firstFishGuardChild = fishGuardChildren.at(-1)
    fishGuardStarted = new Promise((resolve) => { signalFishGuardStarted = resolve })
    const parallelSecond = spider.spiderCall(parallelSites[1], 'detail')
    await fishGuardStarted
    const secondFishGuardChild = fishGuardChildren.at(-1)
    assert.notEqual(
      firstFishGuardChild.inputFile,
      secondFishGuardChild.inputFile,
      'concurrent sites using the same jar and ext receive separate input files'
    )
    assert.equal(fs.existsSync(firstFishGuardChild.inputFile), true)
    assert.equal(fs.existsSync(secondFishGuardChild.inputFile), true)
    firstFishGuardChild.stdout.write('{"ok":true,"text":"decrypted-fixture"}\n')
    const firstFishGuardClosed = new Promise((resolve) => firstFishGuardChild.once('close', resolve))
    exitChild(firstFishGuardChild, 0, 0, 30)
    await parallelFirst
    assert.equal(fs.existsSync(firstFishGuardChild.inputFile), true,
      'the input stays available until its child closes')
    await firstFishGuardClosed
    await waitForFileState(firstFishGuardChild.inputFile, false)
    assert.equal(fs.existsSync(secondFishGuardChild.inputFile), true,
      'finishing one FishGuard process does not remove another site’s input')
    secondFishGuardChild.stdout.write('{"ok":true,"text":"decrypted-fixture"}\n')
    const secondFishGuardClosed = new Promise((resolve) => secondFishGuardChild.once('close', resolve))
    exitChild(secondFishGuardChild)
    await Promise.all([parallelSecond, secondFishGuardClosed])
    await waitForFileState(secondFishGuardChild.inputFile, false)
    nextFishGuardMode = 'success'

    const abortingFishGuard = new AbortController()
    fishGuardKillMode = 'error-stuck'
    nextFishGuardMode = 'pending'
    fishGuardKillError = new Promise((resolve) => { signalFishGuardKillError = resolve })
    fishGuardStarted = new Promise((resolve) => { signalFishGuardStarted = resolve })
    const fishGuardErrorSite = {
      ...fishGuardSite,
      key: 'fishguard-kill-error',
      sourceId: 'fishguard-kill-error',
      jar: fishGuardJar
    }
    const abortingFishGuardCall = spider.spiderCall(
      fishGuardErrorSite,
      'detail',
      {},
      undefined,
      abortingFishGuard.signal
    )
    const abortingFishGuardRejected = assert.rejects(abortingFishGuardCall, { name: 'AbortError' })
    await fishGuardStarted
    const stuckFishGuardChild = fishGuardChildren.at(-1)
    const stuckFishGuardClosed = new Promise((resolve) => stuckFishGuardChild.once('close', resolve))
    abortingFishGuard.abort()
    await abortingFishGuardRejected
    await fishGuardKillError
    await delay(10)
    assert.equal(fs.existsSync(stuckFishGuardChild.inputFile), true,
      'a kill error does not clean the input while the FishGuard process remains alive')
    exitChild(stuckFishGuardChild)
    await stuckFishGuardClosed
    await waitForFileState(stuckFishGuardChild.inputFile, false)
    assert.equal(fs.existsSync(stuckFishGuardChild.inputFile), false,
      'the FishGuard input is removed after the child closes')
    fishGuardKillMode = 'exit'
    nextFishGuardMode = 'success'

    const fishGuardRuns = fishGuardChildren.length
    await spider.stopSpiderHost()
    const cacheKey = spider.spiderCacheKey(fishGuardSite)
    await writeFile(join(temp, 'spider-cache', `${cacheKey}.raw.zip`), makeZip(['classes.dex']))
    await spider.spiderCall(fishGuardSite, 'detail')
    assert.equal(fishGuardChildren.length, fishGuardRuns, 'changed jar contents invalidate the FishGuard probe cache')
    assert.equal(openedExts.at(-1), fishGuardSite.ext, 'the new jar digest skips stale FishGuard decryption')

    const clearUrl = 'https://fixture.test/clear.jar'
    heldFetchUrls.add(clearUrl)
    const clearSite = {
      key: 'clear-during-prepare',
      name: 'Clear during prepare',
      sourceId: 'clear-during-prepare',
      jar: clearUrl,
      spiderClass: 'host.Test'
    }
    const pendingClearCall = spider.spiderCall(clearSite, 'detail')
    const pendingClearRejected = assert.rejects(pendingClearCall, { name: 'AbortError' })
    await waitForFetchStart(clearUrl)
    const clearShutdownStarted = armShutdownWait()
    blockJvmShutdown = true
    const clearOperation = spider.clearSpiderCache([clearSite], clearSite.key)
    await clearShutdownStarted
    const rejectedFetch = pendingFetches.get(clearUrl)
    assert.equal(rejectedFetch.signal.aborted, true, 'cache clearing cancels in-flight preparation')
    await pendingClearRejected
    holdCacheRead = true
    const originalReaddir = fs.promises.readdir
    fs.promises.readdir = async function (path, ...args) {
      if (holdCacheRead && String(path) === join(temp, 'spider-cache')) {
        holdCacheRead = false
        signalCacheReadStarted()
        await cacheReadGate
      }
      return originalReaddir.call(this, path, ...args)
    }
    blockJvmShutdown = false
    exitChild(hostChildren.at(-1))
    await cacheReadStarted
    heldFetchUrls.delete(clearUrl)
    const replacementCall = spider.spiderCall(clearSite, 'detail')
    await delay(20)
    assert.equal(fetchCounts.get(clearUrl), 1, 'new preparation waits until cache maintenance finishes')
    releaseCacheRead()
    const clearedInfo = await clearOperation
    fs.promises.readdir = originalReaddir
    assert.equal(clearedInfo.sites.find((site) => site.siteKey === clearSite.key).cached, false)
    await replacementCall

    const normalHost = hostChildren.at(-1)
    blockJvmShutdown = true
    const delayedShutdownStarted = armShutdownWait()
    const patchedSetTimeout = globalThis.setTimeout
    globalThis.setTimeout = (callback, ms, ...args) =>
      patchedSetTimeout(callback, ms === 2_000 ? 1 : ms === 5_000 ? 100 : ms, ...args)
    try {
      const startedAt = Date.now()
      const stopping = spider.stopSpiderHost()
      await delayedShutdownStarted
      hostKillDelayMs = 30
      const stopResult = await stopping
      assert.equal(normalHost.closed, true, 'stop waits for delayed process exit and stdio close')
      assert.ok(Date.now() - startedAt >= 50, 'stop waits for stdio close after the process exit event')
      assert.equal(stopResult, undefined)

      const stuckPingStarted = new Promise((resolve) => { signalPingStarted = resolve })
      const stuckProbe = spider.probeSpiderHost()
      await stuckPingStarted
      const stuckHost = hostChildren.at(-1)
      const stuckShutdownStarted = armShutdownWait()
      hostKillMode = 'error-stuck'
      const stuckStop = spider.stopSpiderHost()
      await stuckShutdownStarted
      await assert.rejects(stuckStop, /未确认退出/)
      assert.equal(stuckHost.closed, undefined, 'kill error without exit or close is not treated as termination')
      hostKillMode = 'exit'
      exitChild(stuckHost)
      assert.equal((await stuckProbe).ok, false, 'late process exit rejects the pending host request')
    } finally {
      globalThis.setTimeout = patchedSetTimeout
      blockJvmShutdown = false
    }

    await spider.closeSpiderHost()
    assert.equal((await pendingPingProbe).ok, false, 'closing rejects the in-flight host request')
    assert.equal((await spider.probeSpiderHost()).ok, false, 'app close rejects new startup')
    assert.equal(childrenStarted >= 2, true, 'no extra JVM starts after app close')
  } finally {
    releaseStartup()
    fs.promises.mkdir = originalMkdir
    fs.promises.readdir = originalReaddir
    Module._load = originalLoad
    globalThis.fetch = oldFetch
    if (oldJava === undefined) delete process.env.SPIDER_JAVA
    else process.env.SPIDER_JAVA = oldJava
    if (oldRoot === undefined) delete process.env.SPIDER_HOST_ROOT
    else process.env.SPIDER_HOST_ROOT = oldRoot
    if (oldDexTools === undefined) delete process.env.SPIDER_DEX_TOOLS
    else process.env.SPIDER_DEX_TOOLS = oldDexTools
    await rm(temp, { recursive: true, force: true })
  }
})

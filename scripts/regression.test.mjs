import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { createRequire } from 'node:module'
import { EventEmitter } from 'node:events'
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import test from 'node:test'
import vm from 'node:vm'
import { RequestGeneration } from '../src/renderer/src/utils/requestGeneration.ts'

const root = resolve(import.meta.dirname, '..')
const tsc = join(root, 'node_modules/typescript/lib/tsc.js')

function loadTs(relativePath, { mocks = {}, globals = {}, expose = [] } = {}) {
  const filename = join(root, relativePath)
  const outputDir = mkdtempSync(join(tmpdir(), 'crayon-ts-regression-'))
  try {
    const compile = spawnSync(
      process.execPath,
      [
        tsc,
        '--ignoreConfig',
        '--noCheck',
        '--target',
        'ES2022',
        '--module',
        'commonjs',
        '--rootDir',
        root,
        '--outDir',
        outputDir,
        filename
      ],
      { cwd: root, encoding: 'utf8' }
    )
    assert.equal(compile.status, 0, compile.stdout + compile.stderr)
    const compiledFile = join(outputDir, relativePath.replace(/\.ts$/, '.js'))
    const compiled = readFileSync(compiledFile, 'utf8')
    const module = { exports: {} }
    const localRequire = createRequire(filename)
    const context = {
      AbortController,
      Buffer,
      __dirname: dirname(filename),
      __filename: filename,
      clearTimeout,
      console,
      exports: module.exports,
      module,
      process,
      queueMicrotask,
      require: (specifier) =>
        Object.hasOwn(mocks, specifier) ? mocks[specifier] : localRequire(specifier),
      setImmediate,
      setTimeout,
      ...globals
    }
    const exposure = expose.length
      ? `\nObject.assign(module.exports, { ${expose.join(', ')} });\n`
      : ''
    vm.runInNewContext(compiled + exposure, context, { filename })
    return module.exports
  } finally {
    rmSync(outputDir, { recursive: true, force: true })
  }
}

function temporaryDirectory(t) {
  const directory = mkdtempSync(join(tmpdir(), 'crayon-regression-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  return directory
}

const summaryInput = {
  vodName: '测试剧',
  epName: '第 1 集',
  epIndex: 0,
  epTotal: 1
}

function loadRendererStore(window) {
  const create = (initializer) => {
    let state
    const set = (update) => {
      const partial = typeof update === 'function' ? update(state) : update
      state = { ...state, ...partial }
    }
    const get = () => state
    state = initializer(set, get)
    return Object.assign((selector = (value) => value) => selector(state), { getState: get })
  }
  return loadTs('src/renderer/src/store/useApp.ts', {
    mocks: {
      zustand: { create },
      '@/utils/requestGeneration': { RequestGeneration },
      '@/utils/normalize': {
        isCommentary: () => false,
        normalizeName: (value) => value,
        scoreCandidate: () => 0
      },
      '@core/dedupe/merge': { mergeResults: () => [] }
    },
    globals: { window }
  }).useApp
}

function deferred() {
  let resolve
  const promise = new Promise((done) => {
    resolve = done
  })
  return { promise, resolve }
}

test('clearing live health prevents an in-flight probe from restoring its stale snapshot', async () => {
  const fetchStarted = deferred()
  const fetchResponse = deferred()
  let storedHealth = { 'https://old.example/live.m3u8': { ok: false, ms: 300, at: 1 } }
  const service = loadTs('src/main/services/liveHealth.ts', {
    mocks: {
      '@shared/liveUrl': { isHttpUrl: (url) => /^https?:\/\//i.test(url) },
      './http': { DEFAULT_UA: 'test-agent', matchHeaderRules: () => ({}) },
      './settings': {
        getSettings: async () => ({ timeout: 1, userAgent: 'test-agent' })
      },
      './sources': { getParsed: () => undefined, listSources: async () => [] },
      './store': {
        readStore: async (_name, fallback) => structuredClone(storedHealth ?? fallback),
        writeStore: (_name, value) => {
          storedHealth = structuredClone(value)
        }
      }
    },
    globals: {
      TextDecoder,
      fetch: async () => {
        fetchStarted.resolve()
        return fetchResponse.promise
      }
    }
  })

  const probing = service.probeLines(['https://new.example/live.m3u8'], { force: true })
  await fetchStarted.promise
  await service.clearHealth()
  fetchResponse.resolve(
    new Response('#EXTM3U\n#EXTINF:-1,Channel\nhttps://stream.example/live.ts\n', {
      status: 200,
      headers: { 'content-type': 'application/vnd.apple.mpegurl' }
    })
  )
  await probing

  assert.deepEqual(storedHealth, {})
})
test('clearing live health during the post-probe cache read returns the cleared snapshot', async () => {
  const fetchStarted = deferred()
  const fetchResponse = deferred()
  const latestReadStarted = deferred()
  const releaseLatestRead = deferred()
  let readCount = 0
  let storedHealth = { 'https://old.example/live.m3u8': { ok: false, ms: 300, at: 1 } }
  const service = loadTs('src/main/services/liveHealth.ts', {
    mocks: {
      '@shared/liveUrl': { isHttpUrl: (url) => /^https?:\/\//i.test(url) },
      './http': { DEFAULT_UA: 'test-agent', matchHeaderRules: () => ({}) },
      './settings': {
        getSettings: async () => ({ timeout: 1, userAgent: 'test-agent' })
      },
      './sources': { getParsed: () => undefined, listSources: async () => [] },
      './store': {
        readStore: async (_name, fallback) => {
          readCount++
          const snapshot = structuredClone(storedHealth ?? fallback)
          if (readCount === 2) {
            latestReadStarted.resolve()
            await releaseLatestRead.promise
          }
          return snapshot
        },
        writeStore: (_name, value) => {
          storedHealth = structuredClone(value)
        }
      }
    },
    globals: {
      TextDecoder,
      fetch: async () => {
        fetchStarted.resolve()
        return fetchResponse.promise
      }
    }
  })

  const probing = service.probeLines(['https://new.example/live.m3u8'], { force: true })
  await fetchStarted.promise
  fetchResponse.resolve(
    new Response('#EXTM3U\n#EXTINF:-1,Channel\nhttps://stream.example/live.ts\n', {
      status: 200,
      headers: { 'content-type': 'application/vnd.apple.mpegurl' }
    })
  )
  await latestReadStarted.promise
  await service.clearHealth()
  releaseLatestRead.resolve()

  assert.deepEqual(await probing, {})
  assert.deepEqual(storedHealth, {})
})

test('catalog refresh prevents an old category response from starting its next-page prefetch', async () => {
  const firstPage = deferred()
  const browseCalls = []
  const store = loadRendererStore({
    api: {
      sites: { list: async () => [] },
      category: {
        browse: (...args) => {
          browseCalls.push(args)
          return firstPage.promise
        }
      }
    }
  })

  const oldBrowse = store.getState().browseCategory('旧分类')
  await store.getState().refreshSites()
  firstPage.resolve({ page: 1, pageCount: 2, results: [] })
  await oldBrowse

  assert.equal(store.getState().browse.bucket, '')
  assert.deepEqual(browseCalls.map(([, , page]) => page), [1])
})

test('catalog refresh prevents an in-flight old pagination response from writing or prefetching', async () => {
  const nextPage = deferred()
  const browseCalls = []
  const store = loadRendererStore({
    api: {
      sites: { list: async () => [] },
      category: {
        browse: (...args) => {
          browseCalls.push(args)
          return args[2] === 1
            ? Promise.resolve({ page: 1, pageCount: 3, results: [] })
            : nextPage.promise
        }
      }
    }
  })

  await store.getState().browseCategory('旧分类')
  const oldPagination = store.getState().browseMore()
  await store.getState().refreshSites()
  nextPage.resolve({ page: 2, pageCount: 3, results: [] })
  await oldPagination

  assert.equal(store.getState().browse.bucket, '')
  assert.equal(store.getState().browse.loadingMore, false)
  assert.deepEqual(browseCalls.map(([, , page]) => page), [1, 2])
})

test('failed page prefetch is retried when the user requests that page', async () => {
  const browseCalls = []
  let prefetchAttempts = 0
  const store = loadRendererStore({
    api: {
      sites: { list: async () => [] },
      category: {
        browse: (_bucket, _sub, page) => {
          browseCalls.push(page)
          if (page === 1) return Promise.resolve({ page: 1, pageCount: 2, results: [] })
          prefetchAttempts++
          if (prefetchAttempts === 1) return Promise.reject(new Error('temporary prefetch failure'))
          return Promise.resolve({ page: 2, pageCount: 2, results: [] })
        }
      }
    }
  })

  await store.getState().browseCategory('电影')
  await store.getState().browseMore()

  assert.deepEqual(browseCalls, [1, 2, 2])
  assert.equal(store.getState().browse.page, 2)
  assert.equal(store.getState().browse.loadingMore, false)
  assert.equal(store.getState().browse.error, undefined)
})

test('视觉摘要把裸 Base64 帧编码成 JPEG data URI', async () => {
  let requestBody
  const service = loadTs('src/main/services/ai.ts', {
    mocks: { './settings': { getSettings: async () => ({ ai: { apiKey: 'test-key' } }) } },
    globals: {
      fetch: async (_url, init) => {
        requestBody = JSON.parse(init.body)
        return {
          ok: true,
          status: 200,
          text: async () => JSON.stringify({ choices: [{ message: { content: '摘要' } }] })
        }
      }
    }
  })
  const b64 = Buffer.alloc(96, 0x42).toString('base64')

  await service.summarizeEpisodeVisual(summaryInput, [{ t: 20, b64 }])

  const image = requestBody.messages[1].content.find((block) => block.type === 'image_url')
  assert.match(image.image_url.url, /^data:image\/jpeg;base64,/)
  assert.equal(image.image_url.url.split(',')[1], b64)
})

test('AI 摘要请求会把调用方取消传播到网络请求', async () => {
  let requestSignal
  let markStarted
  const started = new Promise((resolve) => {
    markStarted = resolve
  })
  const service = loadTs('src/main/services/ai.ts', {
    mocks: { './settings': { getSettings: async () => ({ ai: { apiKey: 'test-key' } }) } },
    globals: {
      fetch: async (_url, init) => {
        requestSignal = init.signal
        markStarted()
        return new Promise((_resolve, reject) => {
          init.signal.addEventListener(
            'abort',
            () => reject(Object.assign(new Error('aborted'), { name: 'AbortError' })),
            { once: true }
          )
        })
      }
    }
  })
  const controller = new AbortController()
  const request = service.summarizeEpisode(summaryInput, controller.signal)
  await started
  controller.abort()
  await assert.rejects(request, /AI 总结已取消/)
  assert.equal(requestSignal.aborted, true)
})

test('AI 请求取消按发送方与请求 ID 隔离', async () => {
  const requests = loadTs('src/main/services/aiRequests.ts')
  const sender = Object.assign(new EventEmitter(), { id: 12 })
  let requestSignal
  const request = requests.runAiRequest(sender, 'request-1', (signal) => {
    requestSignal = signal
    return new Promise((resolve, reject) => {
      signal.addEventListener('abort', () => reject(new Error('cancelled')), { once: true })
    })
  })

  requests.cancelAiRequest(13, 'request-1')
  assert.equal(requestSignal.aborted, false)
  requests.cancelAiRequest(12, 'request-1')
  await assert.rejects(request, /cancelled/)
  assert.equal(requestSignal.aborted, true)
})

test('AI 请求随 renderer 销毁或渲染进程崩溃而取消', async () => {
  const requests = loadTs('src/main/services/aiRequests.ts')

  for (const event of ['destroyed', 'render-process-gone']) {
    const sender = Object.assign(new EventEmitter(), { id: event === 'destroyed' ? 21 : 22 })
    let requestSignal
    const request = requests.runAiRequest(sender, 'request-1', (signal) => {
      requestSignal = signal
      return new Promise((resolve, reject) => {
        signal.addEventListener('abort', () => reject(new Error('cancelled')), { once: true })
      })
    })

    sender.emit(event)
    await assert.rejects(request, /cancelled/)
    assert.equal(requestSignal.aborted, true)
    assert.equal(sender.listenerCount('destroyed'), 0)
    assert.equal(sender.listenerCount('render-process-gone'), 0)
  }
})

test('应用关停时取消所有发送方的 AI 请求', async () => {
  const requests = loadTs('src/main/services/aiRequests.ts')
  const senders = [
    Object.assign(new EventEmitter(), { id: 31 }),
    Object.assign(new EventEmitter(), { id: 32 })
  ]
  const signals = []
  const pending = senders.map((sender) =>
    requests.runAiRequest(sender, 'request-1', (signal) => {
      signals.push(signal)
      return new Promise((resolve, reject) => {
        signal.addEventListener('abort', () => reject(new Error('cancelled')), { once: true })
      })
    })
  )

  requests.cancelAllAiRequests()
  assert.deepEqual(signals.map((signal) => signal.aborted), [true, true])
  assert.deepEqual(
    (await Promise.allSettled(pending)).map((result) => result.status),
    ['rejected', 'rejected']
  )
})

test('DeepSeek 响应体读取也受同一超时控制', async () => {
  const service = loadTs('src/main/services/ai.ts', {
    mocks: { './settings': { getSettings: async () => ({ ai: { apiKey: 'test-key' } }) } },
    globals: {
      setTimeout: (callback) => setTimeout(callback, 5),
      fetch: async (_url, init) => ({
        ok: true,
        status: 200,
        text: () =>
          new Promise((_resolve, reject) => {
            const abort = () => reject(Object.assign(new Error('aborted'), { name: 'AbortError' }))
            if (init.signal.aborted) abort()
            else init.signal.addEventListener('abort', abort, { once: true })
          })
      })
    }
  })
  const result = service.summarizeEpisodeVisual(summaryInput, [
    { t: 20, b64: Buffer.alloc(96, 0x42).toString('base64') }
  ])

  await assert.rejects(
    Promise.race([
      result,
      new Promise((_resolve, reject) =>
        setTimeout(() => reject(new Error('test timed out waiting for body cancellation')), 200)
      )
    ]),
    /超过/
  )
})

test('旧版 userData 中所有 store 与自定义预设都会迁移，且目标文件优先', (t) => {
  const service = loadTs('src/main/services/dataMigration.ts')
  const rootDir = temporaryDirectory(t)
  const legacy = join(rootDir, 'legacy')
  const data = join(rootDir, 'data')
  const names = [
    'settings',
    'sources',
    'sites',
    'favorites',
    'history',
    'local-sites',
    'health',
    'live-health',
    'parses',
    'parse-stats',
    'tombstones',
    'bundled-sources',
    'bundled-remote-sources'
  ]
  mkdirSync(legacy, { recursive: true })
  mkdirSync(join(data, 'presets'), { recursive: true })
  for (const name of names) writeFileSync(join(legacy, `${name}.json`), `{"source":"${name}"}`)
  writeFileSync(join(legacy, 'settings.json'), '{"source":"legacy"}')
  writeFileSync(join(data, 'settings.json'), '{"source":"current"}')
  mkdirSync(join(legacy, 'presets'))
  writeFileSync(join(legacy, 'presets', 'custom.json'), '{"name":"custom"}')
  writeFileSync(join(data, 'presets', 'current.json'), '{"name":"current"}')

  service.migrateLegacyData(legacy, data)

  for (const name of names) {
    const expected = name === 'settings' ? 'current' : name
    assert.equal(JSON.parse(readFileSync(join(data, `${name}.json`), 'utf8')).source, expected, name)
  }
  assert.equal(existsSync(join(data, 'presets', 'custom.json')), true)
  assert.equal(existsSync(join(data, 'presets', 'current.json')), true)
})

test('userData 部分切换失败会回滚，回滚失败时仍保留迁移来源', (t) => {
  const service = loadTs('src/main/services/dataMigration.ts')
  const rootDir = temporaryDirectory(t)
  const legacy = join(rootDir, 'legacy')
  const legacySession = join(rootDir, 'legacy-session')
  const data = join(rootDir, 'data')
  const session = join(data, 'session')
  mkdirSync(legacy)
  mkdirSync(data)
  writeFileSync(join(legacy, 'settings.json'), '{"source":"legacy"}')

  const createPaths = (failRollback) => {
    const paths = { userData: legacy, sessionData: legacySession }
    const result = service.redirectUserDataPaths(
      (name) => paths[name],
      (name, value) => {
        if (name === 'sessionData' && value === session) throw new Error('sessionData rejected')
        if (name === 'userData' && value === legacy && failRollback) {
          throw new Error('userData rollback rejected')
        }
        paths[name] = value
      },
      data,
      session
    )
    return { paths, result }
  }

  const rolledBack = createPaths(false)
  assert.equal(rolledBack.result.legacyUserDataPath, null)
  assert.equal(rolledBack.paths.userData, legacy)
  assert.equal(rolledBack.paths.sessionData, legacySession)
  assert.match(rolledBack.result.error.message, /sessionData rejected/)
  assert.equal(rolledBack.result.rollbackError, undefined)

  const retainedTarget = createPaths(true)
  assert.equal(retainedTarget.result.legacyUserDataPath, legacy)
  assert.match(retainedTarget.result.error.message, /sessionData rejected/)
  assert.match(retainedTarget.result.rollbackError.errors[0].message, /userData rollback rejected/)
  service.migrateLegacyData(retainedTarget.result.legacyUserDataPath, data)
  assert.equal(JSON.parse(readFileSync(join(data, 'settings.json'), 'utf8')).source, 'legacy')
})

test('旧 store 迁移失败会阻止默认数据落盘并保留可重试来源', (t) => {
  const rootDir = temporaryDirectory(t)
  const legacy = join(rootDir, 'legacy')
  const data = join(rootDir, 'data')
  const legacySettings = join(legacy, 'settings.json')
  mkdirSync(legacy)
  mkdirSync(data)
  writeFileSync(legacySettings, '{"source":"legacy"}')

  const service = loadTs('src/main/services/dataMigration.ts', {
    mocks: {
      'node:fs': {
        cpSync: (_from, temporary) => {
          writeFileSync(temporary, '{"partial":')
          throw new Error('disk full')
        },
        existsSync,
        mkdirSync,
        readdirSync,
        renameSync: () => { throw new Error('unexpected rename') },
        rmSync
      }
    }
  })
  const migratedSettings = join(data, 'settings.json')

  assert.throws(() => service.migrateLegacyData(legacy, data), /旧数据迁移失败/)
  assert.equal(existsSync(legacySettings), true)
  assert.equal(existsSync(migratedSettings), false)
  assert.deepEqual(readdirSync(data), [])

  assert.throws(() => service.migrateLegacyData(legacy, data), /旧数据迁移失败/)
  assert.equal(existsSync(migratedSettings), false)
})

test('启动迁移失败后可重试，用户拒绝重试时不继续启动', async () => {
  const service = loadTs('src/main/services/dataMigration.ts')
  let attempts = 0
  const observedErrors = []

  const completed = await service.runMigrationWithRetry(
    () => {
      attempts++
      if (attempts === 1) throw new Error('目标目录暂不可写')
    },
    async (error) => {
      observedErrors.push(error.message)
      return true
    }
  )

  assert.equal(completed, true)
  assert.equal(attempts, 2)
  assert.deepEqual(observedErrors, ['目标目录暂不可写'])

  const declined = await service.runMigrationWithRetry(
    () => {
      throw new Error('迁移失败')
    },
    async () => false
  )
  assert.equal(declined, false)
})

test('播放器异步 spawn 错误会让调用方收到拒绝', async () => {
  let child
  const service = loadTs('src/main/services/player.ts', {
    mocks: {
      'node:child_process': {
        execFile: () => {},
        spawn: () => {
          child = new EventEmitter()
          child.unref = () => {}
          // 让尚未处理 error 的旧实现也能以断言失败收尾，而不是使测试进程崩溃。
          child.on('error', () => {})
          return child
        }
      },
      'node:fs': { existsSync: () => true },
      './settings': {
        getSettings: async () => ({
          externalPlayer: { command: 'player.exe', args: ['{url}'] }
        })
      }
    }
  })
  const opening = service.openInPlayer('https://example.test/video')
  await new Promise((resolve) => setImmediate(resolve))
  child.emit('error', Object.assign(new Error('spawn failed'), { code: 'ENOENT' }))

  await assert.rejects(opening, /spawn failed/)
})

test('PNG IEND chunk 的 CRC 不会混入附加配置 Base64', () => {
  const service = loadTs('src/main/services/configPayload.ts', {
    mocks: { './http': { decodeResponse: () => '', request: async () => ({}) } },
    expose: ['extractImageTail']
  })
  const json = JSON.stringify({
    sites: [{ key: 'test', name: '测试源', api: 'https://example.test/api.php/provide/vod' }]
  })
  const iend = Buffer.concat([Buffer.alloc(4), Buffer.from('IEND'), Buffer.alloc(4)])
  const png = Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    iend,
    Buffer.from(Buffer.from(json).toString('base64'), 'ascii')
  ])

  assert.equal(service.extractImageTail(png), json)
})

test('损坏的 HTTP 200 Spider 下载缓存会删除，用户本地 jar 会保留', async (t) => {
  const directory = temporaryDirectory(t)
  const cacheDirectory = join(directory, 'userData')
  const invalid = Buffer.from('not a zip')
  const service = loadTs('src/main/services/spider.ts', {
    mocks: { electron: { app: { getPath: () => cacheDirectory } } },
    globals: {
      fetch: async () => ({
        ok: true,
        status: 200,
        arrayBuffer: async () => invalid.buffer.slice(
          invalid.byteOffset,
          invalid.byteOffset + invalid.byteLength
        )
      })
    },
    expose: ['prepareSpiderJar']
  })
  const remote = { sourceId: 'remote-test', jar: 'https://example.test/spider.jar' }
  const download = join(cacheDirectory, 'spider-cache', `${service.spiderCacheKey(remote)}.download`)

  await assert.rejects(service.prepareSpiderJar(remote), /不是有效的 zip\/dex/)
  assert.equal(existsSync(download), false)

  const local = join(directory, 'local.jar')
  writeFileSync(local, invalid)
  await assert.rejects(
    service.prepareSpiderJar({ sourceId: 'local-test', jar: local }),
    /不是有效的 zip\/dex/
  )
  assert.equal(existsSync(local), true)
})

test('带 ZIP 文件头但截断的 Spider 下载会拒绝并清理缓存，且保留本地 jar', async (t) => {
  const directory = temporaryDirectory(t)
  const cacheDirectory = join(directory, 'userData')
  const truncated = Buffer.from([0x50, 0x4b, 0x03, 0x04])
  const service = loadTs('src/main/services/spider.ts', {
    mocks: {
      electron: {
        app: { getAppPath: () => directory, getPath: () => cacheDirectory, isPackaged: false }
      }
    },
    globals: {
      fetch: async () => ({
        ok: true,
        status: 200,
        arrayBuffer: async () => truncated.buffer.slice(
          truncated.byteOffset,
          truncated.byteOffset + truncated.byteLength
        )
      })
    },
    expose: ['prepareSpiderJar']
  })
  const remote = { sourceId: 'truncated-remote', jar: 'https://example.test/truncated.jar' }
  const key = service.spiderCacheKey(remote)
  const cache = join(cacheDirectory, 'spider-cache')

  await assert.rejects(service.prepareSpiderJar(remote), /不是有效的 zip\/dex/)
  assert.equal(existsSync(join(cache, `${key}.download`)), false)
  assert.equal(existsSync(join(cache, `${key}.raw.zip`)), false)

  const local = join(directory, 'truncated-local.jar')
  writeFileSync(local, truncated)
  await assert.rejects(
    service.prepareSpiderJar({ sourceId: 'truncated-local', jar: local }),
    /不是有效的 zip\/dex/
  )
  assert.equal(existsSync(local), true)
})

test('Spider ZIP 校验保留前导数据兼容，并拒绝越界中央目录', async (t) => {
  const directory = temporaryDirectory(t)
  const cacheDirectory = join(directory, 'userData')
  const filename = Buffer.from('Example.class')
  const localHeader = Buffer.alloc(30)
  localHeader.writeUInt32LE(0x04034b50, 0)
  localHeader.writeUInt16LE(20, 4)
  localHeader.writeUInt16LE(filename.length, 26)
  const localFile = Buffer.concat([localHeader, filename])

  const centralHeader = Buffer.alloc(46)
  centralHeader.writeUInt32LE(0x02014b50, 0)
  centralHeader.writeUInt16LE(20, 4)
  centralHeader.writeUInt16LE(20, 6)
  centralHeader.writeUInt16LE(filename.length, 28)
  const centralDirectory = Buffer.concat([centralHeader, filename])

  const endRecord = Buffer.alloc(22)
  endRecord.writeUInt32LE(0x06054b50, 0)
  endRecord.writeUInt16LE(1, 8)
  endRecord.writeUInt16LE(1, 10)
  endRecord.writeUInt32LE(centralDirectory.length, 12)
  endRecord.writeUInt32LE(localFile.length, 16)
  const validZip = Buffer.concat([localFile, centralDirectory, endRecord])
  const invalidZip = Buffer.from(validZip)
  invalidZip.writeUInt32LE(centralDirectory.length + 1, validZip.length - 10)
  const zip64CentralHeader = Buffer.from(centralHeader)
  zip64CentralHeader.writeUInt32LE(0xffffffff, 20)
  zip64CentralHeader.writeUInt32LE(0xffffffff, 24)
  const zip64Directory = Buffer.concat([zip64CentralHeader, filename])
  const zip64EndRecord = Buffer.from(endRecord)
  zip64EndRecord.writeUInt32LE(zip64Directory.length, 12)
  zip64EndRecord.writeUInt32LE(localFile.length, 16)
  const zip64SentinelZip = Buffer.concat([localFile, zip64Directory, zip64EndRecord])
  const prefixedZip = Buffer.concat([Buffer.from('legacy spider banner'), validZip])

  const service = loadTs('src/main/services/spider.ts', {
    mocks: {
      electron: {
        app: { getAppPath: () => directory, getPath: () => cacheDirectory, isPackaged: false }
      }
    },
    globals: {
      fetch: async (url) => {
        const body = url.includes('/zip64.jar')
          ? zip64SentinelZip
          : url.includes('/bad.jar')
            ? invalidZip
            : prefixedZip
        return {
          ok: true,
          status: 200,
          arrayBuffer: async () => body.buffer.slice(body.byteOffset, body.byteOffset + body.byteLength)
        }
      }
    },
    expose: ['prepareSpiderJar']
  })
  const validSite = { sourceId: 'prefixed-zip', jar: 'https://example.test/good.jar' }
  const prepared = await service.prepareSpiderJar(validSite)
  assert.deepEqual(readFileSync(prepared.raw), validZip)

  const invalidSite = { sourceId: 'bad-directory', jar: 'https://example.test/bad.jar' }
  const invalidKey = service.spiderCacheKey(invalidSite)
  const cache = join(cacheDirectory, 'spider-cache')
  await assert.rejects(service.prepareSpiderJar(invalidSite), /不是有效的 zip\/dex/)
  assert.equal(existsSync(join(cache, `${invalidKey}.download`)), false)
  assert.equal(existsSync(join(cache, `${invalidKey}.raw.zip`)), false)

  const zip64Site = { sourceId: 'unsupported-zip64', jar: 'https://example.test/zip64.jar' }
  const zip64Key = service.spiderCacheKey(zip64Site)
  await assert.rejects(service.prepareSpiderJar(zip64Site), /不是有效的 zip\/dex/)
  assert.equal(existsSync(join(cache, `${zip64Key}.download`)), false)
  assert.equal(existsSync(join(cache, `${zip64Key}.raw.zip`)), false)
})

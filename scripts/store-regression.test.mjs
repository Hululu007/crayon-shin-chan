import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { createRequire } from 'node:module'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import test from 'node:test'
import vm from 'node:vm'

test('store protects concurrent reads and writes while serializing flushes and retrying failures', async () => {
  const root = resolve(import.meta.dirname, '..')
  const filename = join(root, 'src/main/services/store.ts')
  const localRequire = createRequire(filename)
  const outputDir = mkdtempSync(join(tmpdir(), 'crayon-store-test-'))
  try {
    const compile = spawnSync(
      process.execPath,
      [
        join(root, 'node_modules/typescript/lib/tsc.js'),
        '--ignoreConfig',
        '--noCheck',
        '--target',
        'ES2022',
        '--module',
        'commonjs',
        '--rootDir',
        join(root, 'src/main/services'),
        '--outDir',
        outputDir,
        filename
      ],
      { cwd: root, encoding: 'utf8' }
    )
    assert.equal(compile.status, 0, compile.stdout + compile.stderr)
    const compiledFile = join(outputDir, 'store.js')
  const module = { exports: {} }
  const files = new Map()
  let activeWrites = 0
  let maxActiveWrites = 0
  let writeCount = 0
  let firstWriteStarted
  const firstStarted = new Promise((resolve) => {
    firstWriteStarted = resolve
  })
  let releaseFirstWrite
  const firstWriteGate = new Promise((resolve, reject) => {
    releaseFirstWrite = { resolve, reject }
  })
    let activeWriteStarted
    const activeStarted = new Promise((resolve) => {
      activeWriteStarted = resolve
    })
    let releaseActiveWrite
    const activeWriteGate = new Promise((resolve) => {
      releaseActiveWrite = resolve
    })
    let failNextRename = false
  let markReadStarted
  const readStarted = new Promise((resolve) => {
    markReadStarted = resolve
  })
  let releaseRead
  const readGate = new Promise((resolve) => {
    releaseRead = resolve
  })
  const fs = {
    mkdir: async () => {},
    unlink: async (path) => {
      files.delete(path)
    },
    readFile: async (path) => {
      markReadStarted()
      await readGate
      if (!files.has(path)) throw new Error('file not found')
      return files.get(path)
    },
    writeFile: async (_path, contents) => {
      writeCount += 1
      activeWrites += 1
      maxActiveWrites = Math.max(maxActiveWrites, activeWrites)
      try {
        if (writeCount === 1) {
          firstWriteStarted()
          await firstWriteGate
          } else if (writeCount === 3) {
            activeWriteStarted()
            await activeWriteGate
        }
        files.set(_path, contents)
      } finally {
        activeWrites -= 1
      }
    },
    rename: async (from, to) => {
      if (failNextRename) {
        failNextRename = false
        throw new Error('controlled final rename failure')
      }
      files.set(to, files.get(from))
      files.delete(from)
    }
  }
  const context = {
    clearTimeout: () => {},
    console: { error: () => {} },
    exports: module.exports,
    module,
    require: (specifier) =>
      specifier === 'electron'
        ? { app: { getPath: () => 'test-user-data' } }
        : specifier === 'node:fs'
          ? { promises: fs }
          : specifier === 'node:path'
            ? localRequire(specifier)
            : localRequire(specifier),
    setTimeout: () => 1
  }
  const source = readFileSync(compiledFile, 'utf8')
  vm.runInNewContext(source, context, { filename })

  module.exports.writeStore('settings', { value: 1 })
  const firstFlush = module.exports.flushStore('settings')
  await firstStarted
  module.exports.writeStore('settings', { value: 2 })
  const overlappingFlush = module.exports.flushStore('settings')
  await Promise.resolve()
  assert.equal(maxActiveWrites, 1)

  releaseFirstWrite.reject(new Error('controlled disk failure'))
  await Promise.all([firstFlush, overlappingFlush])

  assert.equal(maxActiveWrites, 1)
  assert.equal(writeCount, 2)
  assert.deepEqual(JSON.parse(files.get(join('test-user-data', 'settings.json'))), { value: 2 })

    module.exports.writeStore('active', { value: 3 })
    const activeFlush = module.exports.flushStore('active')
    await activeStarted
    let shutdownCompleted = false
    const shutdownFlush = module.exports.flushStore().then(() => {
      shutdownCompleted = true
    })
    await Promise.resolve()
    assert.equal(shutdownCompleted, false)
    module.exports.writeStore('favorites', { value: 4 })
    await Promise.resolve()
    assert.equal(shutdownCompleted, false)
    releaseActiveWrite()
    await Promise.all([activeFlush, shutdownFlush])
    assert.deepEqual(JSON.parse(files.get(join('test-user-data', 'active.json'))), { value: 3 })
    assert.deepEqual(JSON.parse(files.get(join('test-user-data', 'favorites.json'))), { value: 4 })

    module.exports.writeStore('durable', { value: 5 })
    failNextRename = true
    await assert.rejects(
      module.exports.flushStore('durable'),
      /无法持久化 JSON 文件：durable\.json/
    )
    assert.equal(files.has(join('test-user-data', 'durable.json')), false)
    assert.equal(files.has(join('test-user-data', 'durable.json.tmp')), false)
    await module.exports.flushStore('durable')
    assert.deepEqual(JSON.parse(files.get(join('test-user-data', 'durable.json'))), { value: 5 })

    const healthPath = join('test-user-data', 'live-health.json')
    files.set(healthPath, JSON.stringify({ 'https://old.example/live.m3u8': { ok: false } }))
    const healthRead = module.exports.readStore('live-health', {})
    await readStarted
    module.exports.writeStore('live-health', {})
    releaseRead()
    assert.deepEqual(await healthRead, {})
    await module.exports.flushStore('live-health')
    assert.deepEqual(JSON.parse(files.get(healthPath)), {})
  } finally {
    rmSync(outputDir, { recursive: true, force: true })
  }
})

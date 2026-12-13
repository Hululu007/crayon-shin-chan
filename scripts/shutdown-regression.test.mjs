import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { createRequire } from 'node:module'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import test from 'node:test'
import vm from 'node:vm'

test('application quit waits for shutdown work and only recurses after it completes', async () => {
  const root = resolve(import.meta.dirname, '..')
  const filename = join(root, 'src/main/services/shutdown.ts')
  const outputDir = mkdtempSync(join(tmpdir(), 'crayon-shutdown-test-'))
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

    const module = { exports: {} }
    const listeners = new Map()
    let quitCount = 0
    let preventCount = 0
    let releaseShutdown
    const shutdownGate = new Promise((resolve) => {
      releaseShutdown = resolve
    })
    const context = {
      console: { error: () => {} },
      exports: module.exports,
      module,
      require: createRequire(filename)
    }
    vm.runInNewContext(
      readFileSync(join(outputDir, 'shutdown.js'), 'utf8'),
      context,
      { filename }
    )

    module.exports.registerShutdownOnQuit(
      {
        on: (event, listener) => listeners.set(event, listener),
        quit: () => {
          quitCount += 1
          listeners.get('before-quit')?.({ preventDefault: () => { preventCount += 1 } })
        }
      },
      () => shutdownGate,
      async () => 'retry'
    )

    listeners.get('before-quit')({ preventDefault: () => { preventCount += 1 } })
    await Promise.resolve()
    assert.equal(preventCount, 1)
    assert.equal(quitCount, 0)

    listeners.get('before-quit')({ preventDefault: () => { preventCount += 1 } })
    assert.equal(preventCount, 2)
    assert.equal(quitCount, 0)

    releaseShutdown()
    await new Promise((resolve) => setImmediate(resolve))
    assert.equal(quitCount, 1)
    assert.equal(preventCount, 2)
  } finally {
    rmSync(outputDir, { recursive: true, force: true })
  }
})

test('failed shutdown stays gated until a retry completes successfully', async () => {
  const root = resolve(import.meta.dirname, '..')
  const filename = join(root, 'src/main/services/shutdown.ts')
  const outputDir = mkdtempSync(join(tmpdir(), 'crayon-shutdown-retry-test-'))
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

    const module = { exports: {} }
    const listeners = new Map()
    let quitCount = 0
    let preventCount = 0
    let shutdownCount = 0
    let failureCount = 0
    const shutdownOrder = []
    const context = {
      console: { error: () => {} },
      exports: module.exports,
      module,
      require: createRequire(filename)
    }
    vm.runInNewContext(
      readFileSync(join(outputDir, 'shutdown.js'), 'utf8'),
      context,
      { filename }
    )

    const gate = module.exports.createShutdownMutationGate()
    module.exports.registerShutdownOnQuit(
      {
        on: (event, listener) => listeners.set(event, listener),
        quit: () => {
          quitCount += 1
          listeners.get('before-quit')?.({ preventDefault: () => { preventCount += 1 } })
        }
      },
      () => {
        shutdownCount += 1
        return module.exports.runGracefulShutdown({
          cancelActiveRequests: () => { shutdownOrder.push('cancel-active') },
          flushPendingWindowState: async () => {
            shutdownOrder.push('flush-window')
            await gate.run(async () => undefined)
          },
          stopAcceptingMutations: () => {
            shutdownOrder.push('stop-accepting')
            gate.stopAccepting()
          },
          stopSpiderHost: async () => {
            shutdownOrder.push('stop-spider')
            if (shutdownCount === 1) throw new Error('Spider stop failed')
          },
          drainMutations: async () => {
            shutdownOrder.push('drain')
            await gate.drain()
          },
          flushStore: async () => { shutdownOrder.push('flush-store') },
          closeSpiderHost: async () => { shutdownOrder.push('close-spider') }
        })
      },
      async (error) => {
        failureCount += 1
        assert.match(error.message, /Spider stop failed/)
        gate.reopen()
        return 'retry'
      }
    )

    listeners.get('before-quit')({ preventDefault: () => { preventCount += 1 } })
    await new Promise((resolve) => setImmediate(resolve))

    assert.equal(shutdownCount, 2)
    assert.equal(failureCount, 1)
    assert.equal(quitCount, 2)
    assert.equal(preventCount, 2)
    assert.deepEqual(shutdownOrder, [
      'cancel-active',
      'flush-window',
      'stop-accepting',
      'stop-spider',
      'cancel-active',
      'flush-window',
      'stop-accepting',
      'stop-spider',
      'drain',
      'flush-store',
      'close-spider'
    ])
  } finally {
    rmSync(outputDir, { recursive: true, force: true })
  }
})

test('failed shutdown can return to the app without quitting', async () => {
  const root = resolve(import.meta.dirname, '..')
  const filename = join(root, 'src/main/services/shutdown.ts')
  const outputDir = mkdtempSync(join(tmpdir(), 'crayon-shutdown-resume-test-'))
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

    const module = { exports: {} }
    const listeners = new Map()
    let quitCount = 0
    let preventCount = 0
    const context = {
      console: { error: () => {} },
      exports: module.exports,
      module,
      require: createRequire(filename)
    }
    vm.runInNewContext(
      readFileSync(join(outputDir, 'shutdown.js'), 'utf8'),
      context,
      { filename }
    )

    const gate = module.exports.createShutdownMutationGate()
    module.exports.registerShutdownOnQuit(
      {
        on: (event, listener) => listeners.set(event, listener),
        quit: () => {
          quitCount += 1
          listeners.get('before-quit')?.({ preventDefault: () => { preventCount += 1 } })
        }
      },
      async () => {
        await gate.closeAndDrain()
        throw new Error('store flush failed')
      },
      async () => {
        gate.reopen()
        return 'resume'
      }
    )

    listeners.get('before-quit')({ preventDefault: () => { preventCount += 1 } })
    await new Promise((resolve) => setImmediate(resolve))

    assert.equal(quitCount, 0)
    assert.equal(preventCount, 1)
    assert.equal(await gate.run(() => 'resumed write'), 'resumed write')
  } finally {
    rmSync(outputDir, { recursive: true, force: true })
  }
})

test('quitting after a shutdown failure requires the explicit abandon action', async () => {
  const root = resolve(import.meta.dirname, '..')
  const filename = join(root, 'src/main/services/shutdown.ts')
  const outputDir = mkdtempSync(join(tmpdir(), 'crayon-shutdown-abandon-test-'))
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

    const module = { exports: {} }
    const listeners = new Map()
    let quitCount = 0
    let preventCount = 0
    let shutdownCount = 0
    const context = {
      console: { error: () => {} },
      exports: module.exports,
      module,
      require: createRequire(filename)
    }
    vm.runInNewContext(
      readFileSync(join(outputDir, 'shutdown.js'), 'utf8'),
      context,
      { filename }
    )

    module.exports.registerShutdownOnQuit(
      {
        on: (event, listener) => listeners.set(event, listener),
        quit: () => {
          quitCount += 1
          listeners.get('before-quit')?.({ preventDefault: () => { preventCount += 1 } })
        }
      },
      async () => {
        shutdownCount += 1
        throw new Error('store flush failed')
      },
      async () => 'quit-anyway'
    )

    listeners.get('before-quit')({ preventDefault: () => { preventCount += 1 } })
    await new Promise((resolve) => setImmediate(resolve))

    assert.equal(shutdownCount, 1)
    assert.equal(quitCount, 1)
    assert.equal(preventCount, 1)
  } finally {
    rmSync(outputDir, { recursive: true, force: true })
  }
})

test('shutdown mutation gate rejects new work and drains accepted operations', async () => {
  const root = resolve(import.meta.dirname, '..')
  const filename = join(root, 'src/main/services/shutdown.ts')
  const outputDir = mkdtempSync(join(tmpdir(), 'crayon-shutdown-gate-test-'))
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

    const module = { exports: {} }
    const context = {
      exports: module.exports,
      module,
      require: createRequire(filename)
    }
    vm.runInNewContext(
      readFileSync(join(outputDir, 'shutdown.js'), 'utf8'),
      context,
      { filename }
    )

    const gate = module.exports.createShutdownMutationGate()
    let releaseOperation
    const operationGate = new Promise((resolve) => {
      releaseOperation = resolve
    })
    const activeOperation = gate.run(() => operationGate)
    let drained = false
    const drain = gate.closeAndDrain().then(() => {
      drained = true
    })

    await assert.rejects(gate.run(() => 'late mutation'), /暂不接受新的写入操作/)
    await Promise.resolve()
    assert.equal(drained, false)

    releaseOperation()
    await Promise.all([activeOperation, drain])
    assert.equal(drained, true)
    gate.reopen()
    assert.equal(await gate.run(() => 'resumed write'), 'resumed write')
  } finally {
    rmSync(outputDir, { recursive: true, force: true })
  }
})

test('pending debounced window size is committed before shutdown', async () => {
  const root = resolve(import.meta.dirname, '..')
  const filename = join(root, 'src/main/services/shutdown.ts')
  const outputDir = mkdtempSync(join(tmpdir(), 'crayon-shutdown-size-test-'))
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

    const module = { exports: {} }
    const context = {
      clearTimeout,
      console,
      exports: module.exports,
      module,
      require: createRequire(filename),
      setTimeout
    }
    vm.runInNewContext(
      readFileSync(join(outputDir, 'shutdown.js'), 'utf8'),
      context,
      { filename }
    )

    const writes = []
    const commit = module.exports.createDebouncedCommit(400, async (size) => writes.push(size))
    commit.schedule({ width: 1280, height: 720 })
    await commit.flush()

    assert.deepEqual(writes, [{ width: 1280, height: 720 }])
  } finally {
    rmSync(outputDir, { recursive: true, force: true })
  }
})

test('resuming after shutdown failure reuses an existing window', async () => {
  const root = resolve(import.meta.dirname, '..')
  const filename = join(root, 'src/main/services/shutdown.ts')
  const outputDir = mkdtempSync(join(tmpdir(), 'crayon-shutdown-window-test-'))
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

    const module = { exports: {} }
    const context = {
      exports: module.exports,
      module,
      require: createRequire(filename)
    }
    vm.runInNewContext(
      readFileSync(join(outputDir, 'shutdown.js'), 'utf8'),
      context,
      { filename }
    )

    let created = 0
    await module.exports.ensureWindowExists(() => true, async () => { created++ })
    assert.equal(created, 0)
    await module.exports.ensureWindowExists(() => false, async () => { created++ })
    assert.equal(created, 1)
  } finally {
    rmSync(outputDir, { recursive: true, force: true })
  }
})

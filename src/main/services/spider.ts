import { app } from 'electron'
import { spawn, type ChildProcess, type ChildProcessWithoutNullStreams } from 'node:child_process'
import { createHash } from 'node:crypto'
import { createReadStream, existsSync } from 'node:fs'
import { promises as fs } from 'node:fs'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import type {
  ParseResult,
  Site,
  SpiderCacheInfo,
  SpiderCacheSite,
  SpiderFailureKind,
  SpiderProbeResult,
  SpiderRuntimeStatus,
  Vod
} from '@shared/types'

/**
 * TVBox Spider 宿主。
 *
 * 这里不把 Dalvik 塞进 Electron：主进程只负责按需拉起一个常驻 JVM，
 * 所有 jar 站点共用一个进程；空闲 5 分钟自动退出，控制内存占用。
 */

const IDLE_MS = 5 * 60_000
const HOST_TIMEOUT = 15_000
const CHILD_EXIT_TIMEOUT = 5_000
const JVM_ARGS = [
  '-Xms16m',
  '-Xmx192m',
  '-XX:+UseSerialGC',
  '-XX:TieredStopAtLevel=1',
  '-XX:MaxMetaspaceSize=96m',
  '-XX:ReservedCodeCacheSize=48m',
  // dex2jar 对部分大型 switch 生成的 stackmap 不完整，Java 17 下用
  // -noverify 跳过字节码校验；spider 本身就是用户导入的第三方代码。
  '-noverify',
  '-Dfile.encoding=UTF-8'
]

/** 不把宿主的 token / API Key / 代理凭据传给第三方 jar */
const SECRET_ENV = /(TOKEN|SECRET|PASSWORD|PASSWD|API[_-]?KEY|ACCESS[_-]?KEY|PRIVATE[_-]?KEY|CREDENTIAL|COOKIE|SESSION|AUTH|DEEPSEEK|OPENAI|ANTHROPIC|GITHUB|GH_|AWS_|AZURE_|ALIYUN|TENCENT)/i

function sanitizedEnv(): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = {}
  for (const [key, value] of Object.entries(process.env)) {
    if (value === undefined || SECRET_ENV.test(key)) continue
    env[key] = value
  }
  return env
}

interface PendingCall {
  resolve: (value: unknown) => void
  reject: (error: Error) => void
  timer: NodeJS.Timeout
  cleanup: () => void
}

interface SharedTask<T> {
  controller: AbortController
  promise: Promise<T>
  waiters: number
  settled: boolean
}

interface TrackedChild {
  child: ChildProcess
  done: Promise<void>
  finish: () => void
}

function abortReason(signals: AbortSignal[]): Error {
  const reason = signals.find((signal) => signal.aborted)?.reason
  return reason instanceof Error ? reason : new DOMException('Spider 调用已取消', 'AbortError')
}

function waitForSharedTask<T>(
  tasks: Map<string, SharedTask<T>>,
  key: string,
  work: (signal: AbortSignal) => Promise<T>,
  ...signals: Array<AbortSignal | undefined>
): Promise<T> {
  const activeSignals = signals.filter((signal): signal is AbortSignal => signal !== undefined)
  if (activeSignals.some((signal) => signal.aborted)) return Promise.reject(abortReason(activeSignals))

  const existing = tasks.get(key)
  if (existing?.controller.signal.aborted && !existing.settled) {
    return waitWithSignal(
      existing.promise.then(() => undefined, () => undefined),
      ...activeSignals
    ).then(() => waitForSharedTask(tasks, key, work, ...activeSignals))
  }

  let shared = existing
  if (!shared) {
    shared = {
      controller: new AbortController(),
      promise: Promise.resolve(undefined as T),
      waiters: 0,
      settled: false
    }
    const task = shared
    task.promise = Promise.resolve()
      .then(() => {
        task.controller.signal.throwIfAborted()
        return work(task.controller.signal)
      })
      .finally(() => {
        task.settled = true
        if (tasks.get(key) === task) tasks.delete(key)
      })
    tasks.set(key, task)
  }

  shared.waiters++
  const task = shared
  return new Promise<T>((resolve, reject) => {
    let completed = false
    const cleanup = (): void => {
      for (const signal of activeSignals) signal.removeEventListener('abort', onAbort)
      task.waiters--
      if (task.waiters === 0 && !task.settled) {
        task.controller.abort(abortReason(activeSignals))
      }
    }
    const onAbort = (): void => {
      if (completed) return
      completed = true
      cleanup()
      reject(abortReason(activeSignals))
    }

    for (const signal of activeSignals) signal.addEventListener('abort', onAbort, { once: true })
    task.promise.then(
      (value) => {
        if (completed) return
        completed = true
        cleanup()
        resolve(value)
      },
      (error: unknown) => {
        if (completed) return
        completed = true
        cleanup()
        reject(error)
      }
    )
    if (activeSignals.some((signal) => signal.aborted)) onAbort()
  })
}

function waitWithSignal<T>(task: Promise<T>, ...signals: Array<AbortSignal | undefined>): Promise<T> {
  const activeSignals = signals.filter((signal): signal is AbortSignal => signal !== undefined)
  if (activeSignals.length === 0) return task
  return new Promise((resolve, reject) => {
    const cleanup = (): void => {
      for (const signal of activeSignals) signal.removeEventListener('abort', abort)
    }
    const abort = (): void => {
      cleanup()
      const source = activeSignals.find((signal) => signal.aborted)
      reject(source?.reason instanceof Error ? source.reason : new DOMException('搜索已取消', 'AbortError'))
    }
    for (const signal of activeSignals) signal.addEventListener('abort', abort, { once: true })
    task.then(
      (value) => {
        cleanup()
        resolve(value)
      },
      (error) => {
        cleanup()
        reject(error)
      }
    )
    if (activeSignals.some((signal) => signal.aborted)) abort()
  })
}

function waitForChildExit(
  child: ChildProcess,
  timeoutMs: number
): Promise<boolean> {
  if (closedChildren.has(child)) return Promise.resolve(true)
  return new Promise((resolve) => {
    let settled = false
    const finish = (exited: boolean): void => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      child.removeListener('close', onClose)
      resolve(exited)
    }
    // `error` only reports a failed spawn/kill request; it does not prove the process died.
    // `close` follows process exit and stdio closure, so cleanup can safely proceed after it.
    const onClose = (): void => {
      closedChildren.add(child)
      finish(true)
    }
    const timer = setTimeout(() => finish(false), timeoutMs)
    child.once('close', onClose)
    if (closedChildren.has(child)) finish(true)
  })
}

const closedChildren = new WeakSet<ChildProcess>()

function trackChild(child: ChildProcess): TrackedChild {
  let finish!: () => void
  const done = new Promise<void>((resolve) => {
    finish = () => {
      workerChildren.delete(child)
      resolve()
    }
  })
  const tracked = { child, done, finish }
  child.once('close', () => closedChildren.add(child))
  workerChildren.set(child, tracked)
  return tracked
}

async function stopWorkerChildren(): Promise<void> {
  for (const tracked of [...workerChildren.values()]) {
    const { child } = tracked
    if (child.exitCode === null && child.signalCode === null) {
      try {
        child.kill()
      } catch {
        // Wait for an exit event below before deciding whether shutdown failed.
      }
    }
    if (!(await waitForChildExit(child, CHILD_EXIT_TIMEOUT))) {
      throw new Error('Spider 准备子进程收到终止信号后未确认退出')
    }
    const cleaned = await new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => resolve(false), CHILD_EXIT_TIMEOUT)
      tracked.done.then(() => {
        clearTimeout(timer)
        resolve(true)
      })
    })
    if (!cleaned) throw new Error('Spider 准备子进程退出后未完成缓存清理')
  }
}

const workerChildren = new Map<ChildProcess, TrackedChild>()

function hostRoot(): string {
  if (process.env.SPIDER_HOST_ROOT) return process.env.SPIDER_HOST_ROOT
  return app.isPackaged
    ? join(process.resourcesPath, 'spider-host')
    : join(app.getAppPath(), 'spider-host')
}

function javaExe(): string {
  if (process.env.SPIDER_JAVA) return process.env.SPIDER_JAVA
  const bundled = join(hostRoot(), 'runtime', 'bin', 'java.exe')
  if (existsSync(bundled)) return bundled
  if (process.env.JAVA_HOME) {
    const fromHome = join(process.env.JAVA_HOME, 'bin', 'java.exe')
    if (existsSync(fromHome)) return fromHome
  }
  return 'java'
}

function classPath(): string {
  const base = hostRoot()
  const lib = join(base, 'lib')
  // android.jar 提供 Android 类；json-20090211 是仍会把数字 id 转字符串的
  // 老版 org.json（新版 getString 会直接抛类型错误）。
  return `${join(base, 'out')};${join(lib, 'android-4.1.1.4.jar')};${join(lib, 'json-20090211.jar')};${join(lib, '*')}`
}

class SpiderHostClient {
  private child: ChildProcessWithoutNullStreams | null = null
  private ready: Promise<void> | null = null
  private pending = new Map<number, PendingCall>()
  private nextId = 1
  private opened = new Set<string>()
  private opening = new Map<string, SharedTask<void>>()
  private idleTimer: NodeJS.Timeout | null = null
  private timedOut = 0
  private generation = 0
  private stopping: Promise<void> | null = null
  private unconfirmedChild: ChildProcessWithoutNullStreams | null = null
  private stopFailure: Error | null = null
  private closed = false
  private closing = new AbortController()
  private stoppingController = new AbortController()

  private touch(): void {
    if (this.closed || this.stopping) return
    if (this.idleTimer) clearTimeout(this.idleTimer)
    this.idleTimer = setTimeout(() => void this.stop(), IDLE_MS)
  }

  private async start(): Promise<void> {
    if (this.child) return
    const generation = this.generation
    const workDir = join(app.getPath('userData'), 'spider-work')
    await fs.mkdir(join(workDir, 'tmp'), { recursive: true }).catch(() => undefined)
    if (this.closed || generation !== this.generation) {
      throw new Error('Spider 宿主启动已取消')
    }
    const child = spawn(
      javaExe(),
      [
        ...JVM_ARGS,
        `-Duser.home=${workDir}`,
        `-Djava.io.tmpdir=${join(workDir, 'tmp')}`,
        '-cp',
        classPath(),
        'host.SpiderHost'
      ],
      {
        cwd: workDir,
        env: sanitizedEnv(),
        windowsHide: true,
        stdio: ['pipe', 'pipe', 'pipe']
      }
    )
    child.once('close', () => closedChildren.add(child))
    this.child = child
    this.opened.clear()

    const ready = new Promise<void>((resolve, reject) => {
      let settled = false
      const finish = (error?: Error): void => {
        if (settled) return
        settled = true
        clearTimeout(timer)
        if (error) reject(error)
        else resolve()
      }
      const timer = setTimeout(() => {
        finish(new Error('Spider 宿主启动超时'))
        try {
          child.kill()
        } catch {
          // 宿主可能已在计时器触发前退出
        }
      }, HOST_TIMEOUT)

      createInterface({ input: child.stdout }).on('line', (line) => {
        let message: {
          event?: string
          id?: number
          ok?: boolean
          data?: unknown
          error?: string
        }
        try {
          message = JSON.parse(line)
        } catch {
          console.warn('[spider] 宿主输出无法解析：', line.slice(0, 200))
          return
        }
        if (message.event === 'ready') {
          finish()
          return
        }
        if (typeof message.id !== 'number') return
        const waiter = this.pending.get(message.id)
        if (!waiter) return
        this.pending.delete(message.id)
        clearTimeout(waiter.timer)
        waiter.cleanup()
        this.timedOut = 0
        if (message.ok) waiter.resolve(message.data)
        else waiter.reject(new Error(message.error || 'Spider 调用失败'))
      })

      child.once('error', (error) => {
        if (this.child === child) {
          this.child = null
          this.ready = null
          this.timedOut = 0
        }
        finish(error)
      })
      child.stdin.on('error', (error) => {
        finish(error)
        if (this.child === child) void this.stop()
      })
      child.once('exit', () => {
        if (!settled) finish(new Error('Spider 宿主提前退出'))
        if (this.child !== child) {
          if (this.unconfirmedChild === child) {
            this.unconfirmedChild = null
            this.stopFailure = null
          }
          return
        }
        this.child = null
        this.ready = null
        this.opened.clear()
        for (const task of this.opening.values()) {
          task.controller.abort(new Error('Spider 宿主已退出'))
        }
        this.timedOut = 0
        for (const waiter of this.pending.values()) {
          clearTimeout(waiter.timer)
          waiter.cleanup()
          waiter.reject(new Error('Spider 宿主已退出'))
        }
        this.pending.clear()
      })
    })

    child.stderr.on('data', (chunk: Buffer) => {
      if (process.env.SPIDER_DEBUG) process.stderr.write(`[spider] ${chunk.toString()}`)
    })
    this.ready = ready
    try {
      await ready
      this.touch()
    } catch (error) {
      if (!this.child || this.child === child) this.ready = null
      throw error
    }
  }

  private async ensureReady(): Promise<void> {
    if (this.closed) throw new Error('Spider 宿主已关闭')
    if (this.stopping) await this.stopping
    if (this.closed) throw new Error('Spider 宿主已关闭')
    if (this.stopFailure) throw this.stopFailure
    if (!this.ready) {
      const startup = this.start()
      this.ready = startup
      void startup.catch(() => {
        if (this.ready === startup) this.ready = null
      })
    }
    await this.ready
  }

  private send<T>(method: string, params: Record<string, unknown>, timeoutMs: number, signal?: AbortSignal): Promise<T> {
    signal?.throwIfAborted()
    const child = this.child
    if (!child) throw new Error('Spider 宿主未启动')
    const id = this.nextId++
    return new Promise<T>((resolve, reject) => {
      const cancelRemote = (): void => {
        if (child.stdin.writable) child.stdin.write(JSON.stringify({ id: 0, method: 'cancel', params: { id } }) + '\n')
      }
      const abort = (): void => {
        if (!this.pending.delete(id)) return
        clearTimeout(timer)
        signal?.removeEventListener('abort', abort)
        cancelRemote()
        reject(new DOMException('搜索已取消', 'AbortError'))
      }
      const timer = setTimeout(() => {
        this.pending.delete(id)
        signal?.removeEventListener('abort', abort)
        cancelRemote()
        reject(new Error(`Spider ${method} 超时（${Math.round(timeoutMs / 1000)}s）`))
        this.timedOut++
        if (this.timedOut >= 3) {
          this.timedOut = 0
          // 连续超时通常意味着第三方代码卡死；杀掉宿主，下次调用会重新拉起。
          void this.stop()
        }
      }, timeoutMs)
      this.pending.set(id, {
        resolve: resolve as (value: unknown) => void,
        reject,
        timer,
        cleanup: () => signal?.removeEventListener('abort', abort)
      })
      signal?.addEventListener('abort', abort, { once: true })
      if (signal?.aborted) { abort(); return }
      try {
        child.stdin.write(`${JSON.stringify({ id, method, params })}\n`)
      } catch (error) {
        clearTimeout(timer)
        signal?.removeEventListener('abort', abort)
        this.pending.delete(id)
        reject(error as Error)
      }
    })
  }

  async call<T>(
    site: Site,
    method: string,
    params: Record<string, unknown> = {},
    timeoutMs = 35_000,
    signal?: AbortSignal
  ): Promise<T> {
    if (!site.spiderClass) throw new Error('该站点没有 Spider 实现类')
    signal?.throwIfAborted()
    await waitWithSignal(this.ensureReady(), signal, this.closing.signal)
    const child = this.child
    const closingSignal = this.closing.signal
    const stoppingSignal = this.stoppingController.signal
    const runtimeKey = site.key + ':' + createHash('md5').update(JSON.stringify([site.sourceId, site.jar, site.spiderClass, site.ext])).digest('hex')
    if (!this.opened.has(runtimeKey)) {
      await waitForSharedTask(
        this.opening,
        runtimeKey,
        async (signal) => {
          const artifacts = await prepareSpiderJar(site, signal)
          const ext = await prepareSiteExt(site, artifacts.raw, signal)
          signal.throwIfAborted()
          if (this.child !== child) throw new Error('Spider 宿主已更换，请重试')
          await this.send('open', { site: runtimeKey, jar: artifacts.jar, raw: artifacts.raw, class: site.spiderClass, ext }, 90_000, signal)
          if (this.child === child) this.opened.add(runtimeKey)
        },
        signal,
        closingSignal,
        stoppingSignal
      )
    }
    signal?.throwIfAborted()
    stoppingSignal.throwIfAborted()
    if (this.child !== child) throw new Error('Spider 宿主已更换，请重试')
    this.touch()
    return this.send<T>(method, { ...params, site: runtimeKey }, timeoutMs, signal)
  }

  stop(): Promise<void> {
    if (this.stopping) return this.stopping
    this.generation++
    this.stoppingController.abort(new DOMException('Spider 宿主正在停止', 'AbortError'))
    const stopping = Promise.resolve()
      .then(() => this.stopCurrent())
      .finally(() => {
        if (this.stopping === stopping) {
          this.stopping = null
          if (!this.closed) this.stoppingController = new AbortController()
        }
      })
    this.stopping = stopping
    return stopping
  }

  private async stopCurrent(): Promise<void> {
    if (this.idleTimer) {
      clearTimeout(this.idleTimer)
      this.idleTimer = null
    }
    const child = this.child ?? this.unconfirmedChild
    this.child = null
    this.ready = null
    this.opened.clear()
    const opening = [...this.opening.values()]
    const stopReason = new DOMException('Spider 宿主正在停止', 'AbortError')
    for (const task of opening) task.controller.abort(stopReason)
    await Promise.allSettled(opening.map((task) => task.promise))
    this.opening.clear()
    const workerStopError = await stopWorkerChildren().then(
      () => undefined,
      (error: unknown) => error instanceof Error ? error : new Error(String(error))
    )
    for (const waiter of this.pending.values()) {
      clearTimeout(waiter.timer)
      waiter.cleanup()
      waiter.reject(new Error('Spider 宿主已退出'))
    }
    this.pending.clear()
    if (!child) {
      if (workerStopError) throw workerStopError
      return
    }
    try {
      child.stdin.write(`${JSON.stringify({ id: 0, method: 'shutdown', params: {} })}\n`)
    } catch {
      // 管道已关闭
    }
    let exited = await waitForChildExit(child, 2_000)
    if (!exited) {
      try {
        child.kill()
      } catch (error) {
        if (child.exitCode === null && child.signalCode === null) {
          this.stopFailure = new Error('Spider 宿主强制终止失败', { cause: error })
        }
      }
      exited = await waitForChildExit(child, CHILD_EXIT_TIMEOUT)
    }
    if (!exited) {
      const error = new Error('Spider 宿主强制终止后未确认退出')
      this.unconfirmedChild = child
      this.stopFailure = error
      throw error
    }
    this.unconfirmedChild = null
    this.stopFailure = null
    if (workerStopError) throw workerStopError
  }

  async close(): Promise<void> {
    this.closed = true
    this.closing.abort(new DOMException('Spider 宿主已关闭', 'AbortError'))
    try {
      await this.stop()
    } catch (error) {
      this.closed = false
      this.closing = new AbortController()
      this.stoppingController = new AbortController()
      throw error
    }
  }

  /** 只验证 JVM 与宿主协议能跑通，不加载任何站点 */
  async ping(): Promise<unknown> {
    await this.ensureReady()
    this.touch()
    return this.send('ping', {}, 10_000)
  }
}

const host = new SpiderHostClient()
interface SpiderArtifacts {
  jar: string
  raw: string
}

/** 缓存键必须和 prepareSpiderJar 的计算方式一致 */
export function spiderCacheKey(site: Pick<Site, 'sourceId' | 'jar'>): string {
  return createHash('md5').update(`${site.sourceId}|${(site.jar ?? '').trim()}`).digest('hex')
}

function findDexToolsLib(): string {
  const configured = process.env.SPIDER_DEX_TOOLS
  const candidates = configured
    ? [configured]
    : [join(hostRoot(), 'dex-tools'), join(hostRoot(), 'dex-tools', 'dex-tools-v2.4')]
  for (const candidate of candidates) {
    const lib = join(candidate, 'lib')
    if (existsSync(lib)) return lib
  }
  throw new Error(
    '缺少 dex2jar。请先运行 spider-host/fetch-tools.ps1，或设置 SPIDER_DEX_TOOLS 指向 dex-tools 目录'
  )
}

function zipStart(buffer: Buffer): number {
  for (let i = 0; i <= buffer.length - 4; i++) {
    if (buffer[i] === 0x50 && buffer[i + 1] === 0x4b && buffer[i + 2] === 0x03 && buffer[i + 3] === 0x04) {
      return i
    }
  }
  return -1
}

function hasValidZipStructure(buffer: Buffer): boolean {
  const minEndRecordSize = 22
  if (buffer.length < minEndRecordSize) return false

  const firstEndRecord = Math.max(0, buffer.length - minEndRecordSize - 0xffff)
  let endRecord = -1
  for (let offset = buffer.length - minEndRecordSize; offset >= firstEndRecord; offset--) {
    if (buffer.readUInt32LE(offset) !== 0x06054b50) continue
    const commentLength = buffer.readUInt16LE(offset + 20)
    if (offset + minEndRecordSize + commentLength === buffer.length) {
      endRecord = offset
      break
    }
  }
  if (endRecord < 0) return false

  const disk = buffer.readUInt16LE(endRecord + 4)
  const directoryDisk = buffer.readUInt16LE(endRecord + 6)
  const entriesOnDisk = buffer.readUInt16LE(endRecord + 8)
  const entryCount = buffer.readUInt16LE(endRecord + 10)
  const directorySize = buffer.readUInt32LE(endRecord + 12)
  const directoryStart = buffer.readUInt32LE(endRecord + 16)
  if (
    disk !== 0 ||
    directoryDisk !== 0 ||
    entriesOnDisk === 0 ||
    entriesOnDisk !== entryCount ||
    entryCount === 0xffff ||
    directorySize === 0xffffffff ||
    directoryStart === 0xffffffff
  ) {
    return false
  }

  const directoryEnd = directoryStart + directorySize
  if (directoryEnd !== endRecord) return false

  let cursor = directoryStart
  for (let index = 0; index < entryCount; index++) {
    if (cursor + 46 > directoryEnd || buffer.readUInt32LE(cursor) !== 0x02014b50) return false

    const compressedSize = buffer.readUInt32LE(cursor + 20)
    const uncompressedSize = buffer.readUInt32LE(cursor + 24)
    const nameLength = buffer.readUInt16LE(cursor + 28)
    const extraLength = buffer.readUInt16LE(cursor + 30)
    const commentLength = buffer.readUInt16LE(cursor + 32)
    const diskStart = buffer.readUInt16LE(cursor + 34)
    const localHeader = buffer.readUInt32LE(cursor + 42)
    const next = cursor + 46 + nameLength + extraLength + commentLength
    // ZIP64 sizes need their extra-field values checked; this validator only handles 32-bit entries.
    if (
      next > directoryEnd ||
      diskStart !== 0 ||
      compressedSize === 0xffffffff ||
      uncompressedSize === 0xffffffff ||
      localHeader === 0xffffffff ||
      localHeader + 30 > directoryStart ||
      buffer.readUInt32LE(localHeader) !== 0x04034b50
    ) {
      return false
    }

    const localNameLength = buffer.readUInt16LE(localHeader + 26)
    const localExtraLength = buffer.readUInt16LE(localHeader + 28)
    const localData = localHeader + 30 + localNameLength + localExtraLength
    if (
      localData > directoryStart ||
      localData + compressedSize > directoryStart
    ) {
      return false
    }
    cursor = next
  }

  if (cursor === directoryEnd) return true
  return (
    cursor + 6 <= directoryEnd &&
    buffer.readUInt32LE(cursor) === 0x05054b50 &&
    cursor + 6 + buffer.readUInt16LE(cursor + 4) === directoryEnd
  )
}

function looksConverted(buffer: Buffer): boolean {
  const text = buffer.toString('latin1')
  return !text.includes('classes.dex') && text.includes('.class')
}

let conversionSequence = 0
let fishGuardInputSequence = 0

async function runDex2Jar(input: string, output: string, signal?: AbortSignal): Promise<void> {
  signal?.throwIfAborted()
  const lib = findDexToolsLib()
  const tempOutput = `${output}.${process.pid}.${Date.now()}.${++conversionSequence}.tmp`
  await fs.unlink(tempOutput).catch(() => undefined)
  await new Promise<void>((resolve, reject) => {
    const child = spawn(
      javaExe(),
      ['-cp', join(lib, '*'), 'com.googlecode.dex2jar.tools.Dex2jarCmd', '-f', input, '-o', tempOutput],
      { windowsHide: true, stdio: ['ignore', 'ignore', 'pipe'] }
    )
    const tracked = trackChild(child)
    let stderr = ''
    let terminationError: Error | undefined
    let settled = false
    let terminationTimer: NodeJS.Timeout | undefined
    const timer = setTimeout(() => terminate(new Error('dex2jar 转换超时')), 90_000)
    const cleanup = (): void => {
      clearTimeout(timer)
      if (terminationTimer) clearTimeout(terminationTimer)
      signal?.removeEventListener('abort', abort)
    }
    const removeTempOutput = async (): Promise<void> => {
      await fs.unlink(tempOutput).catch((error: unknown) => {
        if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error
      })
    }
    const finish = (error?: Error, processStillRunning = false): void => {
      if (settled) return
      settled = true
      cleanup()
      void (async () => {
        try {
          if (error) {
            if (!processStillRunning) await removeTempOutput()
            reject(error)
            return
          }
          const converted = await fs.readFile(tempOutput)
          if (!hasValidZipStructure(converted) || !looksConverted(converted)) {
            throw new Error('dex2jar 输出不是有效的转换 jar')
          }
          await fs.rename(tempOutput, output)
          resolve()
        } catch (failure) {
          if (!processStillRunning) await removeTempOutput().catch(() => undefined)
          reject(failure)
        } finally {
          if (!processStillRunning) tracked.finish()
        }
      })()
    }
    const terminate = (error: Error): void => {
      if (terminationError) return
      terminationError = error
      if (child.exitCode !== null || child.signalCode !== null) {
        finish(error)
        return
      }
      try {
        child.kill()
      } catch (killError) {
        terminationError = new Error(`${error.message}；终止子进程失败`, { cause: killError })
      }
      const terminationFailure = terminationError ?? error
      terminationTimer = setTimeout(() => {
        finish(new Error(`${terminationFailure.message}；未确认 dex2jar 子进程退出`), true)
      }, CHILD_EXIT_TIMEOUT)
    }
    const abort = (): void => terminate(signal?.reason instanceof Error
      ? signal.reason
      : new DOMException('Spider 宿主已关闭', 'AbortError'))
    child.stderr.on('data', (chunk: Buffer) => {
      stderr += chunk.toString()
    })
    child.once('error', (error) => {
      if (terminationError) return
      finish(error)
    })
    child.once('exit', (code) => {
      if (settled) {
        void removeTempOutput().then(
          () => tracked.finish(),
          (error: unknown) => {
            tracked.finish()
            if (process.env.SPIDER_DEBUG) console.warn('[spider] dex2jar 临时文件清理失败：', error)
          }
        )
      } else if (terminationError) {
        finish(terminationError)
      } else if (code === 0 && existsSync(tempOutput)) {
        finish()
      } else {
        finish(new Error(`dex2jar 转换失败（${code}）：${stderr.slice(-400)}`))
      }
    })
    signal?.addEventListener('abort', abort, { once: true })
    if (signal?.aborted) abort()
  })
}

let cacheMaintenanceCount = 0
let cacheMaintenanceTail: Promise<void> = Promise.resolve()

function withCacheMaintenance<T>(work: () => Promise<T>): Promise<T> {
  cacheMaintenanceCount++
  let release!: () => void
  const gate = new Promise<void>((resolve) => { release = resolve })
  const previous = cacheMaintenanceTail
  cacheMaintenanceTail = previous.then(() => gate)
  return previous.then(async () => {
    try {
      return await work()
    } finally {
      cacheMaintenanceCount--
      release()
    }
  })
}

async function prepareSpiderJar(site: Site, signal?: AbortSignal): Promise<SpiderArtifacts> {
  while (cacheMaintenanceCount > 0) {
    await waitWithSignal(cacheMaintenanceTail, signal)
  }
  signal?.throwIfAborted()
  const key = spiderCacheKey(site)
  return waitForSharedTask(preparing, key, (taskSignal) => prepareSpiderJarWork(site, taskSignal), signal)
}

const preparing = new Map<string, SharedTask<SpiderArtifacts>>()

async function prepareSpiderJarWork(site: Site, signal: AbortSignal): Promise<SpiderArtifacts> {
  const raw = (site.jar ?? '').trim()
  if (!raw) throw new Error('配置没有提供 spider 文件')
  const key = spiderCacheKey(site)
  const dir = join(app.getPath('userData'), 'spider-cache')
  await fs.mkdir(dir, { recursive: true })
  signal.throwIfAborted()
  const output = join(dir, `${key}.jar`)
  const rawCache = join(dir, `${key}.raw.zip`)
  if (existsSync(output) && existsSync(rawCache)) {
    const [cachedJar, cachedRaw] = await Promise.all([
      fs.readFile(output),
      fs.readFile(rawCache)
    ])
    signal.throwIfAborted()
    if (
      hasValidZipStructure(cachedRaw) &&
      hasValidZipStructure(cachedJar) &&
      looksConverted(cachedJar)
    ) {
      return { jar: output, raw: rawCache }
    }
    await fs.unlink(output).catch(() => undefined)
  }

  let input = raw
  const downloaded = !/^[a-zA-Z]:[\\/]|^\//.test(raw)
  if (downloaded) {
    const download = join(dir, `${key}.download`)
    if (!existsSync(download)) {
      let ownsDownload = true
      const controller = new AbortController()
      const abortFromClose = (): void => controller.abort(signal.reason)
      signal.addEventListener('abort', abortFromClose, { once: true })
      const timer = setTimeout(() => controller.abort(), 60_000)
      try {
        signal.throwIfAborted()
        const response = await fetch(raw.replace(/;md5;.*$/i, ''), {
          signal: controller.signal,
          headers: { 'User-Agent': 'Mozilla/5.0' }
        })
        if (!response.ok) throw new Error(`下载 spider 失败：HTTP ${response.status}`)
        const body = await response.arrayBuffer()
        signal.throwIfAborted()
        await fs.writeFile(download, Buffer.from(body))
        signal.throwIfAborted()
        ownsDownload = false
      } catch (error) {
        if (ownsDownload) await fs.unlink(download).catch(() => undefined)
        throw error
      } finally {
        clearTimeout(timer)
        signal.removeEventListener('abort', abortFromClose)
      }
    }
    input = download
  }

  signal.throwIfAborted()
  const buffer = await fs.readFile(input)
  signal.throwIfAborted()
  const start = zipStart(buffer)
  const normalized = start < 0 ? Buffer.alloc(0) : buffer.subarray(start)
  if (start < 0 || !hasValidZipStructure(normalized)) {
    if (downloaded) {
      await Promise.all([
        fs.unlink(input).catch(() => undefined),
        fs.unlink(rawCache).catch(() => undefined)
      ])
    }
    throw new Error('spider 文件不是有效的 zip/dex')
  }
  await fs.writeFile(rawCache, normalized)
  signal.throwIfAborted()
  if (looksConverted(normalized)) return { jar: rawCache, raw: rawCache }

  await runDex2Jar(rawCache, output, signal)
  return { jar: output, raw: rawCache }
}

const guardJars = new Map<string, { digest: string; promise: Promise<boolean> }>()

async function isFishGuardJar(path: string): Promise<{ digest: string; encrypted: boolean }> {
  const buffer = await fs.readFile(path)
  const digest = createHash('sha256').update(buffer).digest('hex')
  const existing = guardJars.get(path)
  if (existing?.digest === digest) return { digest, encrypted: await existing.promise }
  const promise = Promise.resolve(
    buffer.includes(Buffer.from('FishGuard-v8.so')) ||
    buffer.includes(Buffer.from('FishGuard-v7.so'))
  )
  guardJars.set(path, { digest, promise })
  return { digest, encrypted: await promise }
}

function looksEncryptedExt(ext: string): boolean {
  const text = ext.trim()
  if (!text) return false
  return !/^[{[]/.test(text) && !/^https?:\/\//i.test(text)
}

async function runFishGuardBridge(rawPath: string, ext: string, dir: string, key: string, signal?: AbortSignal): Promise<string> {
  signal?.throwIfAborted()
  const inputFile = join(dir, `${key}.${process.pid}.${++fishGuardInputSequence}.ext.input`)
  let tracked: TrackedChild | undefined
  let childClosed = false
  let cleanupComplete = false
  let cleanupStarted = false
  await fs.writeFile(inputFile, ext, 'utf8')
  const removeInputFile = async (): Promise<void> => {
    try {
      await fs.unlink(inputFile)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
        console.warn('[spider] FishGuard 输入文件清理失败：', error)
      }
    }
  }
  const cleanupAfterChildClose = (): void => {
    if (!cleanupComplete || !childClosed || cleanupStarted) return
    cleanupStarted = true
    void removeInputFile().finally(() => tracked?.finish())
  }
  try {
    const classpath = `${join(hostRoot(), 'unidbg-out')};${join(hostRoot(), 'unidbg-libs', '*')}`
    return await new Promise<string>((resolve, reject) => {
      const child = spawn(javaExe(), [
        '-Xmx256m',
        '-cp',
        classpath,
        'host.FishGuardBridge',
        '--jar',
        rawPath,
        '--method',
        'extDe',
        '--input-file',
        inputFile
      ], { windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] })
      tracked = trackChild(child)
      child.once('close', () => {
        childClosed = true
        cleanupAfterChildClose()
      })
      let stdout = ''
      let stderr = ''
      let terminationError: Error | undefined
      let settled = false
      let terminationTimer: NodeJS.Timeout | undefined
      const timer = setTimeout(() => terminate(new Error('FishGuard 解密超时')), 90_000)
      const cleanup = (): void => {
        clearTimeout(timer)
        if (terminationTimer) clearTimeout(terminationTimer)
        signal?.removeEventListener('abort', abort)
      }
      const finish = (error?: Error, result?: string): void => {
        if (settled) return
        settled = true
        cleanup()
        if (error) reject(error)
        else resolve(result ?? '')
      }
      const terminate = (error: Error): void => {
        if (terminationError) return
        terminationError = error
        if (child.exitCode !== null || child.signalCode !== null) {
          finish(error)
          return
        }
        try {
          child.kill()
        } catch (killError) {
          terminationError = new Error(`${error.message}；终止 FishGuard 子进程失败`, { cause: killError })
        }
        const terminationFailure = terminationError ?? error
        terminationTimer = setTimeout(() => {
          finish(new Error(`${terminationFailure.message}；未确认 FishGuard 子进程退出`))
        }, CHILD_EXIT_TIMEOUT)
      }
      const abort = (): void => terminate(signal?.reason instanceof Error
        ? signal.reason
        : new DOMException('Spider 宿主已关闭', 'AbortError'))
      child.stdout.on('data', (chunk: Buffer) => { stdout += chunk.toString('utf8') })
      child.stderr.on('data', (chunk: Buffer) => { stderr += chunk.toString('utf8') })
      child.once('error', (error) => {
        if (terminationError) return
        finish(error)
      })
      child.once('exit', (code) => {
        if (terminationError) {
          finish(terminationError)
          return
        }
        const line = stdout.split(/\r?\n/).reverse().find((item) => item.trim().startsWith('{"ok"'))
        if (!line) {
          finish(new Error(`FishGuard 解密失败（${code}）：${stderr.slice(-300)}`))
          return
        }
        try {
          const payload = JSON.parse(line) as { ok: boolean; text?: string; error?: string }
          if (!payload.ok || typeof payload.text !== 'string') {
            finish(new Error(payload.error || 'FishGuard 解密返回失败'))
            return
          }
          finish(undefined, payload.text)
        } catch (error) {
          finish(error as Error)
        }
      })
      signal?.addEventListener('abort', abort, { once: true })
      if (signal?.aborted) abort()
    })
  } finally {
    cleanupComplete = true
    if (!tracked || childClosed) {
      cleanupStarted = true
      await removeInputFile()
      tracked?.finish()
    }
  }
}

async function prepareSiteExt(site: Site, rawPath: string, signal?: AbortSignal): Promise<string> {
  signal?.throwIfAborted()
  const ext = (site.ext ?? '').trim()
  if (!looksEncryptedExt(ext)) return ext
  try {
    const guard = await isFishGuardJar(rawPath)
    if (!guard.encrypted) return ext
    const dir = join(app.getPath('userData'), 'spider-cache')
    const key = `${spiderCacheKey(site)}.${createHash('md5').update(`${guard.digest}|${ext}`).digest('hex')}`
    const cache = join(dir, `${key}.ext.txt`)
    if (existsSync(cache)) return (await fs.readFile(cache, 'utf8')).trim()
    const result = await runFishGuardBridge(rawPath, ext, dir, key, signal)
    signal?.throwIfAborted()
    await fs.writeFile(cache, result, 'utf8')
    return result
  } catch (error) {
    if (signal?.aborted) throw signal.reason
    if (process.env.SPIDER_DEBUG) console.warn('[spider] ext 解密失败，继续用原 ext：', error)
    return ext
  }
}

export function spiderItemToVod(raw: Record<string, unknown>, site: Site): Vod {
  const s = (value: unknown): string => (value === undefined || value === null ? '' : String(value).trim())
  return {
    vod_id: s(raw.vod_id ?? raw.id),
    vod_name: s(raw.vod_name ?? raw.name),
    vod_pic: s(raw.vod_pic ?? raw.pic),
    vod_remarks: s(raw.vod_remarks ?? raw.remarks),
    vod_year: s(raw.vod_year ?? raw.year),
    vod_area: s(raw.vod_area ?? raw.area),
    vod_actor: s(raw.vod_actor ?? raw.actor),
    vod_director: s(raw.vod_director ?? raw.director),
    type_name: s(raw.type_name ?? raw.class),
    vod_score: s(raw.vod_score ?? raw.score),
    siteKey: site.key,
    siteName: site.name,
    sourceId: site.sourceId
  }
}

export async function spiderSearch(site: Site, wd: string, limit: number, signal?: AbortSignal): Promise<Vod[]> {
  const payload = await host.call<{ list?: Array<Record<string, unknown>> }>(
    site,
    'search',
    { key: wd, quick: false },
    (site.timeout ?? 35) * 1000,
    signal
  )
  const list = Array.isArray(payload?.list) ? payload.list : []
  return list
    .slice(0, limit)
    .map((item) => spiderItemToVod(item, site))
    .filter((item) => item.vod_id && item.vod_name)
}

export async function spiderCall<T = unknown>(
  site: Site,
  method: string,
  params: Record<string, unknown> = {},
  timeoutMs?: number,
  signal?: AbortSignal
): Promise<T> {
  return host.call<T>(site, method, params, timeoutMs ?? (site.timeout ?? 35) * 1000, signal)
}

/** 用户打开某个 Spider 站点时预热：提前完成 jar 转换/解密，首次搜索少等几秒 */
export async function prewarmSpider(site: Site): Promise<void> {
  if (!site.spiderClass) return
  await host.call(site, 'home', { filter: true }, 120_000)
}

export function makeSpiderUrl(siteKey: string, flag: string, id: string): string {
  return `spider://${encodeURIComponent(siteKey)}/${encodeURIComponent(flag)}/${encodeURIComponent(id)}`
}

export function isSpiderUrl(raw: string): boolean {
  return /^spider:\/\//i.test((raw ?? '').trim())
}

export function parseSpiderUrl(raw: string): { siteKey: string; flag: string; id: string } | null {
  const match = /^spider:\/\/([^/]+)\/([^/]+)\/([\s\S]+)$/i.exec((raw ?? '').trim())
  if (!match) return null
  try {
    return {
      siteKey: decodeURIComponent(match[1]),
      flag: decodeURIComponent(match[2]),
      id: decodeURIComponent(match[3])
    }
  } catch {
    return null
  }
}

export async function spiderPlayerUrl(site: Site, flag: string, id: string): Promise<ParseResult> {
  const started = Date.now()
  const payload = await spiderCall<{ parse?: number; url?: string; header?: Record<string, string> }>(
    site,
    'player',
    { flag, id, vipFlags: [] },
    60_000
  )
  const url = typeof payload?.url === 'string' ? payload.url.trim() : ''
  if (!url) {
    return {
      ok: false,
      url: '',
      direct: false,
      ms: Date.now() - started,
      attempts: [],
      error: 'Spider 没有返回播放地址'
    }
  }
  if (Number(payload?.parse) === 1) {
    return {
      ok: false,
      url,
      direct: false,
      parseName: 'Spider',
      ms: Date.now() - started,
      attempts: [],
      error: 'Spider 返回的是解析页，需要继续走解析接口'
    }
  }
  return {
    ok: true,
    url,
    direct: false,
    parseName: 'Spider',
    ms: Date.now() - started,
    attempts: [],
    header: payload.header && typeof payload.header === 'object' ? payload.header : undefined
  }
}

export async function stopSpiderHost(): Promise<void> {
  await host.stop()
}

/** 应用关停时永久关闭宿主，并拒绝等待中的调用重新拉起 JVM。 */
export async function closeSpiderHost(): Promise<void> {
  await host.close()
}

/** 读取 spider-cache 目录与每个 Spider 站点的 jar 哈希；不启动 JVM。 */
export async function getSpiderCacheInfo(sites: Site[]): Promise<SpiderCacheInfo> {
  const dir = join(app.getPath('userData'), 'spider-cache')
  let entries: Array<{ name: string; isFile: () => boolean }> = []
  try {
    entries = await fs.readdir(dir, { withFileTypes: true })
  } catch {
    // 目录还没建
  }

  let files = 0
  let bytes = 0
  for (const entry of entries) {
    if (!entry.isFile()) continue
    files++
    try {
      bytes += (await fs.stat(join(dir, entry.name))).size
    } catch {
      // 文件刚好被清理
    }
  }

  const cacheSites: SpiderCacheSite[] = []
  const hashByKey = new Map<string, { sha256: string; bytes: number; preparedAt: number }>()
  for (const site of sites) {
    if (!site.spiderClass || !site.jar) continue
    const key = spiderCacheKey(site)
    const rawPath = join(dir, `${key}.raw.zip`)
    const jarPath = join(dir, `${key}.jar`)
    const file = existsSync(rawPath) ? rawPath : existsSync(jarPath) ? jarPath : ''
    if (!file) {
      cacheSites.push({ siteKey: site.key, siteName: site.name, cached: false, bytes: 0 })
      continue
    }
    let digest = hashByKey.get(key)
    if (!digest) {
      let siteBytes = 0
      for (const path of [rawPath, jarPath]) {
        if (existsSync(path)) siteBytes += (await fs.stat(path)).size
      }
      const hash = createHash('sha256')
      for await (const chunk of createReadStream(file)) hash.update(chunk)
      digest = {
        sha256: hash.digest('hex'),
        bytes: siteBytes,
        preparedAt: (await fs.stat(file)).mtimeMs
      }
      hashByKey.set(key, digest)
    }
    cacheSites.push({
      siteKey: site.key,
      siteName: site.name,
      cached: true,
      bytes: digest.bytes,
      sha256: digest.sha256,
      preparedAt: digest.preparedAt
    })
  }
  return { dir, files, bytes, sites: cacheSites }
}

/**
 * 清理 Spider 缓存。传 siteKey 只删这个站点的 jar/raw；不传则清空整个
 * spider-cache（含 FishGuard 解出的 ext 缓存）。清理前先停 JVM，避免 Windows
 * 上文件仍被 classloader 占用。
 */
export async function clearSpiderCache(sites: Site[], siteKey?: string): Promise<SpiderCacheInfo> {
  return withCacheMaintenance(async () => {
    await host.stop()
    const dir = join(app.getPath('userData'), 'spider-cache')
    const selected = siteKey ? sites.filter((site) => site.key === siteKey) : sites
    if (siteKey && !selected.length) return getSpiderCacheInfo(sites)
    const keys = new Set(
      selected.filter((site) => site.spiderClass && site.jar).map((site) => spiderCacheKey(site))
    )
    if (siteKey) {
      for (const key of keys) guardJars.delete(join(dir, `${key}.raw.zip`))
    } else {
      guardJars.clear()
    }
    let entries: string[] = []
    try {
      entries = await fs.readdir(dir)
    } catch {
      return getSpiderCacheInfo(sites)
    }
    for (const name of entries) {
      const matches = !siteKey || [...keys].some((key) => name.startsWith(key))
      if (!matches) continue
      const path = join(dir, name)
      for (let attempt = 0; attempt < 8; attempt++) {
        try {
          await fs.unlink(path)
          break
        } catch {
          await new Promise((resolve) => setTimeout(resolve, 250))
        }
      }
    }
    return getSpiderCacheInfo(sites)
  })
}

/** 失败分类。只按错误文本归类，不把未知错误硬塞成某个已知类型。 */
export function classifySpiderFailure(message: string): SpiderFailureKind {
  const text = message || ''
  if (/ClassNotFoundException|NoClassDefFoundError|Class not found|Could not find class/i.test(text)) {
    return 'missing_class'
  }
  if (/not a Spider subclass/i.test(text)) return 'wrong_type'
  if (/UnsatisfiedLinkError|loadLibrary|native-lib|\.so\b/i.test(text)) return 'native'
  if (/NoSuchMethodError|Stub!|AbstractMethodError|NoSuchFieldError/i.test(text)) return 'android_api'
  if (/SSLHandshakeException|SSLException|PKIX|certificate|TLS/i.test(text)) return 'tls'
  if (/timeout|timed out|超时/i.test(text)) return 'timeout'
  if (/解析页|需要继续走解析/i.test(text)) return 'parse_required'
  if (/HTTP \d|请求失败|网络|fetch failed/i.test(text)) return 'http'
  if (/没有返回|为空|empty/i.test(text)) return 'empty_search'
  return 'unknown'
}

/**
 * 打包后最容易出问题的是 extraResources 没带上 runtime/lib/dex-tools。
 * 这里把结果显式暴露给界面，避免用户只看到「全部不支持」却不知道缺什么。
 */
export function getSpiderRuntimeStatus(): SpiderRuntimeStatus {
  const root = hostRoot()
  const bundledJava = join(root, 'runtime', 'bin', 'java.exe')
  const homeJava = process.env.JAVA_HOME ? join(process.env.JAVA_HOME, 'bin', 'java.exe') : ''
  const runtime = existsSync(bundledJava)
  const javaSource: SpiderRuntimeStatus['javaSource'] = runtime
    ? 'bundled'
    : homeJava && existsSync(homeJava)
      ? 'java_home'
      : 'system'
  const javaPath = javaExe()
  const hostClasses = existsSync(join(root, 'out', 'host', 'SpiderHost.class'))
  const libraries =
    existsSync(join(root, 'lib', 'android-4.1.1.4.jar')) &&
    existsSync(join(root, 'lib', 'json-20090211.jar'))
  let dexTools = false
  try {
    dexTools = Boolean(findDexToolsLib())
  } catch {
    dexTools = false
  }

  const missing: string[] = []
  if (!runtime) missing.push('内置 JRE')
  if (!hostClasses) missing.push('宿主 class')
  if (!libraries) missing.push('Android/JSON 依赖')
  if (!dexTools) missing.push('dex2jar')
  const available = missing.length === 0
  return {
    available,
    hostRoot: root,
    javaPath,
    javaSource,
    runtime,
    hostClasses,
    libraries,
    dexTools,
    reason: available ? undefined : `缺少 ${missing.join('、')}`
  }
}

export async function probeSpiderHost(): Promise<SpiderProbeResult> {
  const started = Date.now()
  try {
    const data = await host.ping()
    const info = data as { usedMb?: number; maxMb?: number; sites?: number }
    const detail =
      typeof info?.usedMb === 'number'
        ? `，JVM ${info.usedMb}/${info.maxMb ?? '?'}MB，已加载 ${info.sites ?? 0} 个站点`
        : ''
    return { ok: true, ms: Date.now() - started, message: `Spider 宿主正常${detail}` }
  } catch (error) {
    return { ok: false, ms: Date.now() - started, message: (error as Error).message }
  }
}

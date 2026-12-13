import { app } from 'electron'
import { promises as fs } from 'node:fs'
import { join } from 'node:path'

/**
 * 极简 JSON 文件存储：内存缓存 + 防抖落盘。
 * 不引入原生数据库模块，保证 clone 下来就能跑。
 */

const memory = new Map<string, unknown>()
const dirty = new Set<string>()
const timers = new Map<string, NodeJS.Timeout>()
type FlushResult =
  | { ok: true }
  | { ok: false; error: unknown }

const flushing = new Map<string, { version: number; promise: Promise<FlushResult> }>()
const writeVersions = new Map<string, number>()
const DEBOUNCE_MS = 200

function fileOf(name: string): string {
  return join(app.getPath('userData'), `${name}.json`)
}

export async function readStore<T>(name: string, fallback: T): Promise<T> {
  if (memory.has(name)) return memory.get(name) as T
  const version = writeVersions.get(name) ?? 0
  try {
    const text = await fs.readFile(fileOf(name), 'utf-8')
    const data = JSON.parse(text) as T
    if ((writeVersions.get(name) ?? 0) !== version) return memory.get(name) as T
    memory.set(name, data)
    return data
  } catch {
    if ((writeVersions.get(name) ?? 0) !== version) return memory.get(name) as T
    memory.set(name, fallback)
    return fallback
  }
}

export function writeStore<T>(name: string, data: T): void {
  memory.set(name, data)
  dirty.add(name)
  writeVersions.set(name, (writeVersions.get(name) ?? 0) + 1)
  const old = timers.get(name)
  if (old) clearTimeout(old)
  timers.set(
    name,
    setTimeout(() => {
      void flushStore(name).catch((error: unknown) => {
        console.error(`[store] 防抖刷盘失败：${name}.json`, error)
      })
    }, DEBOUNCE_MS)
  )
}

export async function flushStore(name?: string): Promise<void> {
  const attemptedVersions = new Map<string, number>()
  while (true) {
    const names = name
      ? [name]
      : [...new Set([...dirty, ...flushing.keys()])]
    const pending = names.filter((key) => {
      if (!dirty.has(key) && !flushing.has(key)) return false
      const version = writeVersions.get(key) ?? 0
      return attemptedVersions.get(key) !== version
    })
    if (pending.length === 0) return

    for (const key of pending) {
      attemptedVersions.set(
        key,
        flushing.get(key)?.version ?? writeVersions.get(key) ?? 0
      )
    }
    const results = await Promise.all(pending.map(async (key) => ({
      key,
      result: await flushOne(key)
    })))
    const failures = results.flatMap(({ key, result }) => {
      if (
        result.ok ||
        !dirty.has(key) ||
        (writeVersions.get(key) ?? 0) !== attemptedVersions.get(key)
      ) {
        return []
      }
      return [{ key, error: result.error }]
    })
    if (failures.length > 0) {
      throw new AggregateError(
        failures.map(({ error }) => error),
        `无法持久化 JSON 文件：${failures.map(({ key }) => `${key}.json`).join(', ')}`
      )
    }
  }
}

async function flushOne(name: string): Promise<FlushResult> {
  const active = flushing.get(name)
  if (active) {
    return active.promise
  }
  if (!dirty.has(name)) return { ok: true }

  const version = writeVersions.get(name) ?? 0
  const destination = fileOf(name)
  const tmp = `${destination}.tmp`
  dirty.delete(name)
  const timer = timers.get(name)
  if (timer) {
    clearTimeout(timer)
    timers.delete(name)
  }

  const task = (async (): Promise<FlushResult> => {
    try {
      const serialized = JSON.stringify(memory.get(name), null, 2)
      await fs.mkdir(app.getPath('userData'), { recursive: true })
      await fs.writeFile(tmp, serialized, 'utf-8')
      await fs.rename(tmp, destination)
      return { ok: true }
    } catch (err) {
      dirty.add(name)
      await fs.unlink(tmp).catch(() => undefined)
      return { ok: false, error: err }
    }
  })()
  flushing.set(name, { version, promise: task })
  const result = await task
  if (flushing.get(name)?.promise === task) flushing.delete(name)
  return result
}

/** 供调试与「打开数据目录」使用 */
export function storePath(name: string): string {
  return fileOf(name)
}

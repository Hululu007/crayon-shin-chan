import { randomUUID } from 'node:crypto'
import { cpSync, existsSync, mkdirSync, readdirSync, renameSync, rmSync } from 'node:fs'
import { join, resolve } from 'node:path'

const STORE_FILES = [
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

type DataPathName = 'userData' | 'sessionData'

interface DataPathRedirectResult {
  legacyUserDataPath: string | null
  error?: unknown
  rollbackError?: AggregateError
}

/** 让 Electron 数据目录切换保持成对；部分失败时回滚，回滚失败则保留旧数据迁移来源。 */
export function redirectUserDataPaths(
  getPath: (name: DataPathName) => string,
  setPath: (name: DataPathName, path: string) => void,
  dataDirectory: string,
  sessionDirectory: string
): DataPathRedirectResult {
  const legacyUserDataPath = getPath('userData')
  const legacySessionDataPath = getPath('sessionData')

  try {
    setPath('userData', dataDirectory)
    setPath('sessionData', sessionDirectory)
    return { legacyUserDataPath }
  } catch (error) {
    const rollbackErrors: unknown[] = []
    for (const [name, path] of [
      ['sessionData', legacySessionDataPath],
      ['userData', legacyUserDataPath]
    ] as const) {
      try {
        setPath(name, path)
      } catch (rollbackError) {
        rollbackErrors.push(rollbackError)
      }
    }

    let legacyUserDataRestored = false
    try {
      legacyUserDataRestored = getPath('userData') === legacyUserDataPath
    } catch (rollbackError) {
      rollbackErrors.push(rollbackError)
    }

    return {
      legacyUserDataPath: legacyUserDataRestored ? null : legacyUserDataPath,
      error,
      ...(rollbackErrors.length
        ? { rollbackError: new AggregateError(rollbackErrors, '无法完整回滚 Electron 数据目录') }
        : {})
    }
  }
}

function copyAtomically(from: string, to: string): void {
  const temporary = `${to}.${process.pid}.${randomUUID()}.migration`
  try {
    cpSync(from, temporary, { recursive: true, force: false, errorOnExist: true })
    renameSync(temporary, to)
  } catch (error) {
    try {
      rmSync(temporary, { recursive: true, force: true })
    } catch (cleanupError) {
      throw new AggregateError(
        [error, cleanupError],
        `旧数据迁移失败，且无法清理临时副本：${from} -> ${to}（${temporary}）`
      )
    }
    throw new Error(`旧数据迁移失败：${from} -> ${to}`, { cause: error })
  }
}

/** 把旧 userData 中的持久数据搬到便携数据目录，不覆盖目标目录已有内容。 */
export function migrateLegacyData(legacy: string, dataDir: string): void {
  if (resolve(legacy) === resolve(dataDir)) return

  for (const name of STORE_FILES) {
    const from = join(legacy, `${name}.json`)
    const to = join(dataDir, `${name}.json`)
    if (existsSync(to) || !existsSync(from)) continue
    copyAtomically(from, to)
  }

  const legacyPresets = join(legacy, 'presets')
  const dataPresets = join(dataDir, 'presets')
  if (!existsSync(legacyPresets)) return
  mkdirSync(dataPresets, { recursive: true })
  for (const name of readdirSync(legacyPresets)) {
    const from = join(legacyPresets, name)
    const to = join(dataPresets, name)
    if (existsSync(to)) continue
    copyAtomically(from, to)
  }
}

export async function runMigrationWithRetry(
  migrate: () => void,
  confirmRetry: (error: unknown) => Promise<boolean>
): Promise<boolean> {
  for (;;) {
    try {
      migrate()
      return true
    } catch (error) {
      if (!(await confirmRetry(error))) return false
    }
  }
}

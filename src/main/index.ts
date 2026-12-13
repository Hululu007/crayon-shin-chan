import { app, BrowserWindow, dialog, ipcMain, session, shell } from 'electron'
import { mkdirSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { IPC } from '@shared/ipc'
import { detectSourceBuffer } from '@core/source/detect'
import type { AiFrame, AiSummaryInput, AppInfo, FavoriteItem, HistoryItem, SearchOptions, SearchResponse } from '@shared/types'
import { auditSite } from './services/audit'
import { getVodDetail } from './services/detail'
import { request } from './services/http'
import { summarizeEpisode, summarizeEpisodeVisual } from './services/ai'
import { cancelAiRequest, cancelAllAiRequests, runAiRequest } from './services/aiRequests'
import { browseCategory, clearCategoryCache, listCategories } from './services/category'
import { clearHomeCache, listHomeSections } from './services/home'
import { getHealthSummary, clearHealth as clearSiteHealth } from './services/health'
import { clearLiveCache, loadLive } from './services/live'
import { clearHealth, getHealth, probeLines } from './services/liveHealth'
import { headersFor, resolveRoomUrl } from './services/streamResolve'
import { mediaHeadersFor, registerMediaHeaders } from './services/mediaHeaders'
import {
  clearFavorites,
  clearHistory,
  getLibrary,
  recordHistory,
  removeFavorite,
  removeHistoryGroup,
  toggleFavorite
} from './services/library'
import { ensureReachableProxy } from './services/proxy'
import { detectPlayers, openInPlayer } from './services/player'
import {
  addLocalSite,
  listLocalSites,
  removeLocalSite,
  updateLocalSite
} from './services/localSites'
import {
  addParse,
  listParses,
  removeParse,
  resetParseStats,
  resolvePlayUrl,
  testParse
} from './services/parse'
import type { ResolveOptions } from './services/parse'
import { cancelSearch, searchAll } from './services/search'
import { DEFAULT_SETTINGS, getSettings, saveSettings } from './services/settings'
import { getSite, getSites, setSiteEnabled, setSitesEnabled, testSite } from './services/sites'
import { resolveHeader } from './services/headers'
import { addSiteTombstone, clearTombstones, listTombstones } from './services/tombstones'
import {
  clearSpiderCache,
  getSpiderCacheInfo,
  getSpiderRuntimeStatus,
  probeSpiderHost,
  closeSpiderHost,
  stopSpiderHost
} from './services/spider'
import {
  addPreset,
  ensureBundledSources,
  ensureRemotePresetRecords,
  listPresets,
  syncRemotePresets
} from './services/presets'
import {
  addSource,
  hydrate,
  listSources,
  removeSource,
  syncAll,
  syncSource,
  updateSource
} from './services/sources'
import { flushStore } from './services/store'
import {
  migrateLegacyData,
  redirectUserDataPaths,
  runMigrationWithRetry
} from './services/dataMigration'
import {
  createDebouncedCommit,
  runGracefulShutdown,
  ensureWindowExists,
  shutdownMutationGate,
  registerShutdownOnQuit
} from './services/shutdown'

// ── 数据目录：跟着程序走，不写 C 盘用户目录 ────────────────────────────────
// 开发时是项目根下的 data/；打包后是 exe 同级的 data/（免安装便携形态）。
// 必须在 app ready 之前调用，否则 Chromium 已经把缓存写进默认的 userData 了。
const DATA_DIR = process.env['CRAYON_DATA_DIR']
  ? resolve(process.env['CRAYON_DATA_DIR'])
  : join(app.isPackaged ? dirname(app.getPath('exe')) : app.getAppPath(), 'data')

let legacyUserDataPath: string | null = null

function redirectUserData(): void {
  try {
    mkdirSync(DATA_DIR, { recursive: true })
  } catch (err) {
    // 建不出来（比如装到了只读位置）就退回默认目录，至少保证程序能启动
    console.error('[data] 无法切到便携数据目录，继续用默认目录：', err)
    return
  }

  // 缓存单独放一层，让 data/ 根目录只剩我们自己的几个 json
  const result = redirectUserDataPaths(
    (name) => app.getPath(name),
    (name, path) => app.setPath(name, path),
    DATA_DIR,
    join(DATA_DIR, 'session')
  )
  legacyUserDataPath = result.legacyUserDataPath
  if (result.error) {
    console.error('[data] 无法完整切到便携数据目录：', result.error)
  }
  if (result.rollbackError) {
    console.error('[data] 回滚数据目录失败：', result.rollbackError)
  }
}

redirectUserData()

async function migrateBeforeStartup(): Promise<boolean> {
  if (!legacyUserDataPath) return true
  const legacy = legacyUserDataPath
  return runMigrationWithRetry(
    () => migrateLegacyData(legacy, DATA_DIR),
    async (error) => {
      const detail = error instanceof Error ? error.message : String(error)
      const { response } = await dialog.showMessageBox({
        type: 'error',
        title: '数据迁移失败',
        message: '无法迁移旧数据，应用尚未启动。旧数据仍保留在原目录。',
        detail: `${detail}\n\n旧数据：${legacy}\n目标数据：${DATA_DIR}\n修复目录权限或空间后可重试。`,
        buttons: ['重试迁移', '退出应用'],
        defaultId: 0,
        cancelId: 1
      })
      return response === 0
    }
  )
}

let mainWindow: BrowserWindow | null = null
const windowSizeCommit = createDebouncedCommit(
  400,
  ({ width, height }: { width: number; height: number }) =>
    shutdownMutationGate.run(() => saveSettings({ window: { width, height } }))
)

type IpcHandler = Parameters<typeof ipcMain.handle>[1]

function handleMutation(channel: string, listener: IpcHandler): void {
  ipcMain.handle(channel, (event, ...args) =>
    shutdownMutationGate.run(() => listener(event, ...args))
  )
}

async function createWindow(): Promise<void> {
  const saved = (await getSettings()).window
  mainWindow = new BrowserWindow({
    width: saved.width || DEFAULT_SETTINGS.window.width,
    height: saved.height || DEFAULT_SETTINGS.window.height,
    minWidth: 1100,
    minHeight: 700,
    show: false,
    icon: app.isPackaged
      ? join(__dirname, '../renderer/icon.png')
      : join(app.getAppPath(), 'src/renderer/public/icon.png'),
    // 纯白风格：先把底色刷白，避免启动瞬间的黑屏闪烁
    backgroundColor: '#ffffff',
    autoHideMenuBar: true,
    webPreferences: {
      preload: join(__dirname, '../preload/index.js'),
      sandbox: false,
      contextIsolation: true,
      nodeIntegration: false,
      // 必须关掉：渲染进程的页面源是 file://，而海报图与 m3u8 分片大多来自
      // 第三方 http(s) 站点，hls.js 用 XHR 拉分片时会被同源策略拦下。
      webSecurity: false
    }
  })

  mainWindow.on('ready-to-show', () => mainWindow?.show())

  // 窗口尺寸记忆：拖动时防抖 400ms 再落盘，避免频繁写文件。
  // 关窗会取消定时器，但保留最新尺寸供关停流程同步提交。
  mainWindow.on('resize', () => {
    if (!mainWindow || mainWindow.isMaximized() || mainWindow.isMinimized()) return
    const [width, height] = mainWindow.getSize()
    windowSizeCommit.schedule({ width, height })
  })
  mainWindow.on('closed', () => {
    void windowSizeCommit.flush().catch((error: unknown) => {
      console.error('[settings] 保存窗口尺寸失败', error)
    })
    mainWindow = null
  })

  // 外部链接一律交给系统浏览器，不在应用内开新窗口
  mainWindow.webContents.setWindowOpenHandler(({ url }) => {
    void shell.openExternal(url)
    return { action: 'deny' }
  })

  const devUrl = process.env['ELECTRON_RENDERER_URL']
  if (devUrl) {
    void mainWindow.loadURL(devUrl)
  } else {
    void mainWindow.loadFile(join(__dirname, '../renderer/index.html'))
  }
}

function registerIpc(): void {
  ipcMain.handle(IPC.appInfo, (): AppInfo => {
    return {
      version: app.getVersion(),
      electron: process.versions.electron,
      chrome: process.versions.chrome,
      node: process.versions.node,
      platform: `${process.platform} ${process.arch}`,
      userData: app.getPath('userData')
    }
  })

  ipcMain.handle(IPC.openExternal, async (_e, url: string) => {
    if (!/^https?:\/\//i.test(url)) throw new Error('仅支持打开 http/https 链接')
    await shell.openExternal(url)
  })

  ipcMain.handle(IPC.settingsGet, () => getSettings())
  handleMutation(IPC.settingsSet, async (_e, patch) => {
    const settings = await saveSettings(patch)
    if (patch.userAgent !== undefined || patch.timeout !== undefined) {
      clearCategoryCache()
      clearHomeCache()
    }
    return settings
  })

  // 配置源一变，直播频道缓存和分类树缓存就作废：否则换完订阅再进「电视直播」
  // 或「分类浏览」还会看到上一个源的分组 / 分类。
  // 放在这里而不是 sources.ts 里，是因为 live.ts / category.ts 都依赖 sources.ts，反向 import 会成环。
  ipcMain.handle(IPC.sourcesList, () => listSources())
  handleMutation(IPC.sourcesAdd, async (_e, input) => {
    const result = await addSource(input)
    clearLiveCache()
    clearCategoryCache()
    clearHomeCache()
    return result
  })
  handleMutation(IPC.sourcesUpdate, async (_e, id: string, patch) => {
    const result = await updateSource(id, patch)
    clearLiveCache()
    clearCategoryCache()
    clearHomeCache()
    return result
  })
  handleMutation(IPC.sourcesRemove, async (_e, id: string) => {
    await removeSource(id)
    clearLiveCache()
    clearCategoryCache()
    clearHomeCache()
  })
  handleMutation(IPC.sourcesSync, async (_e, id: string) => {
    const result = await syncSource(id)
    clearLiveCache()
    clearCategoryCache()
    clearHomeCache()
    return result
  })
  handleMutation(IPC.sourcesSyncAll, async () => {
    const result = await syncAll()
    clearLiveCache()
    clearCategoryCache()
    clearHomeCache()
    return result
  })
  handleMutation(IPC.sourcesSyncRemotePresets, async () => {
    const results = await syncRemotePresets()
    if (results.some((source) => !source.error)) {
      clearLiveCache()
      clearCategoryCache()
      clearHomeCache()
    }
    return results
  })
  ipcMain.handle(IPC.sourcesPickFile, async (): Promise<string | null> => {
    if (!mainWindow) return null
    const result = await dialog.showOpenDialog(mainWindow, {
      title: '选择配置文件',
      filters: [{ name: 'JSON 配置', extensions: ['json'] }],
      properties: ['openFile']
    })
    return result.canceled ? null : (result.filePaths[0] ?? null)
  })
  ipcMain.handle(IPC.sourcesPresets, () => listPresets())
  handleMutation(IPC.sourcesAddPreset, (_e, id: string) => addPreset(id))

  ipcMain.handle(IPC.sitesList, () => getSites())
  handleMutation(IPC.sitesSetEnabled, async (_e, key: string, enabled: boolean) => {
    await setSiteEnabled(key, enabled)
    clearCategoryCache()
    clearHomeCache()
  })
  handleMutation(IPC.sitesSetAllEnabled, async (_e, keys: string[], enabled: boolean) => {
    await setSitesEnabled(keys, enabled)
    clearCategoryCache()
    clearHomeCache()
  })
  handleMutation(IPC.sitesTest, (_e, key: string) => testSite(key))
  handleMutation(IPC.sitesAudit, (_e, key: string) => auditSite(key))
  handleMutation(IPC.sitesIgnore, async (_e, key: string) => {
    await addSiteTombstone(key)
    clearCategoryCache()
    clearHomeCache()
  })
  ipcMain.handle(IPC.spiderStatus, () => getSpiderRuntimeStatus())
  handleMutation(IPC.spiderProbe, () => probeSpiderHost())
  ipcMain.handle(IPC.spiderCache, async () => getSpiderCacheInfo(await getSites()))
  handleMutation(IPC.spiderClearCache, async (_e, siteKey?: string) => {
    const info = await clearSpiderCache(await getSites(), siteKey)
    clearHomeCache()
    clearCategoryCache()
    return info
  })
  handleMutation(IPC.spiderRestart, async () => {
    await stopSpiderHost()
    return probeSpiderHost()
  })

  ipcMain.handle(IPC.localSitesList, () => listLocalSites())
  handleMutation(IPC.localSitesAdd, async (_e, input) => {
    const result = await addLocalSite(input)
    clearCategoryCache()
    clearHomeCache()
    return result
  })
  handleMutation(IPC.localSitesUpdate, async (_e, key: string, patch) => {
    const result = await updateLocalSite(key, patch)
    clearCategoryCache()
    clearHomeCache()
    return result
  })
  handleMutation(IPC.localSitesRemove, async (_e, key: string) => {
    await removeLocalSite(key)
    clearCategoryCache()
    clearHomeCache()
  })
  ipcMain.handle(IPC.localSitesDetect, async (_e, rawUrl: string) => {
    const url = (rawUrl ?? '').trim()
    if (!/^https?:\/\//i.test(url)) throw new Error('请输入 http(s) 地址')
    const settings = await getSettings()
    const res = await request(url, {
      timeout: Math.min(settings.timeout, 15),
      header: { 'User-Agent': 'okhttp/3.12.0' }
    })
    return detectSourceBuffer(res.buffer, res.headers['content-type'] ?? '')
  })

  ipcMain.handle(IPC.healthList, () => getHealthSummary())
  handleMutation(IPC.healthClear, () => clearSiteHealth())
  ipcMain.handle(IPC.tombstonesList, () => listTombstones())
  handleMutation(IPC.tombstonesClear, () => clearTombstones())

  handleMutation(
    IPC.searchRun,
    async (_e, wd: string, options?: SearchOptions): Promise<SearchResponse> => {
      return searchAll(wd, options ?? {}, (result, done, total) => {
        // 边搜边推：界面可以先把已完成的站点铺出来，不必等最慢的那个
        if (mainWindow && !mainWindow.isDestroyed()) {
          mainWindow.webContents.send(IPC.searchProgress, { wd, done, total, result })
        }
      })
    }
  )
  ipcMain.handle(IPC.searchCancel, () => {
    cancelSearch()
  })

  handleMutation(IPC.detailGet, (_e, siteKey: string, vodId: string) =>
    getVodDetail(siteKey, vodId)
  )

  handleMutation(IPC.categoryList, () => listCategories())
  handleMutation(IPC.categoryBrowse, (_e, bucket: string, sub: string, page: number) =>
    browseCategory(bucket, sub, page)
  )

  handleMutation(IPC.liveLoad, (_e, force?: boolean) => loadLive(Boolean(force)))
  handleMutation(IPC.liveResolve, (_e, url: string) => resolveRoomUrl(url))
  ipcMain.handle(IPC.liveHealth, () => getHealth())
  handleMutation(IPC.liveProbe, (_e, urls: string[], options?: { timeout?: number; force?: boolean }) =>
    probeLines(Array.isArray(urls) ? urls : [], options ?? {})
  )
  handleMutation(IPC.liveClearHealth, () => clearHealth())

  ipcMain.handle(IPC.libraryGet, () => getLibrary())
  handleMutation(IPC.libraryToggleFavorite, (_e, input: Omit<FavoriteItem, 'addedAt'>) =>
    toggleFavorite(input)
  )
  handleMutation(IPC.libraryRemoveFavorite, (_e, key: string) => removeFavorite(key))
  handleMutation(IPC.libraryClearFavorites, () => clearFavorites())
  handleMutation(IPC.libraryRecord, (_e, input: Omit<HistoryItem, 'updatedAt'>) =>
    recordHistory(input)
  )
  handleMutation(IPC.libraryRemoveHistory, (_e, key: string) => removeHistoryGroup(key))
  handleMutation(IPC.libraryClearHistory, () => clearHistory())

  ipcMain.handle(IPC.playerDetect, () => detectPlayers())
  ipcMain.handle(IPC.playerOpen, (_e, url: string, title: string) => openInPlayer(url, title))

  ipcMain.handle(IPC.parseList, () => listParses())
  handleMutation(
    IPC.parseResolve,
    async (_e, url: string, options: ResolveOptions) => {
      const result = await resolvePlayUrl(url, options)
      if (result.ok) {
        const site = options?.siteKey ? await getSite(options.siteKey) : undefined
        const header = site ? { ...await resolveHeader(site, result.url), ...result.header } : result.header
        registerMediaHeaders(result.url, header)
      }
      return result
    }
  )
  handleMutation(IPC.parseTest, (_e, url: string, target?: string) => testParse(url, target))
  handleMutation(
    IPC.parseAdd,
    (_e, input: { name?: string; type?: number; url: string; flags?: string[] }) => addParse(input)
  )
  handleMutation(IPC.parseRemove, (_e, url: string) => removeParse(url))
  handleMutation(IPC.parseResetStats, () => resetParseStats())

  handleMutation(IPC.homeSections, (_e, force?: boolean) => listHomeSections(force === true))

  ipcMain.on(IPC.aiSummaryCancel, (event, requestId: unknown) => {
    cancelAiRequest(event.sender.id, requestId)
  })
  ipcMain.handle(IPC.aiSummary, (event, requestId: string, input: AiSummaryInput) =>
    runAiRequest(event.sender, requestId, (signal) => summarizeEpisode(input, signal))
  )
  ipcMain.handle(
    IPC.aiSummaryVisual,
    (event, requestId: string, input: AiSummaryInput, frames: AiFrame[]) =>
      runAiRequest(event.sender, requestId, (signal) =>
        summarizeEpisodeVisual(input, frames, signal)
      )
  )
}

async function initializeApp(): Promise<void> {
  app.setAppUserModelId('com.crayonshinchan.desktop')

  // 必须在建窗口之前跑完：系统代理指向一个没在监听的端口时（代理软件退出了、
  // Windows 的代理开关还留着），Chromium 的每个请求都会 ERR_PROXY_CONNECTION_FAILED，
  // 海报和视频全黑，而主进程的 Node fetch 不读系统代理所以看起来一切正常。
  await ensureReachableProxy()

  // 房间号频道（huya:// / douyin://）换出来的 m3u8 带防盗链，
  // 而 hls.js 没法自己设 Referer（forbidden header，会被静默忽略），只能在会话层补。
  session.defaultSession.webRequest.onBeforeSendHeaders(
    { urls: ['*://*/*'] },
    (details, callback) => {
      const extra = { ...headersFor(details.url), ...mediaHeadersFor(details.url) }
      for (const [key, value] of Object.entries(extra)) {
        for (const existing of Object.keys(details.requestHeaders)) {
          if (existing.toLowerCase() === key.toLowerCase()) delete details.requestHeaders[existing]
        }
        details.requestHeaders[key] = value
      }
      callback({ requestHeaders: details.requestHeaders })
    }
  )

  registerIpc()
  await hydrate()
  const withBundledSources = process.env['CRAYON_DISABLE_BUNDLED_SOURCES'] !== '1'
  // 装完即用：一个配置源都没有时（全新安装）自动装好内置订阅并同步一次，
  // 用户打开就能搜、能看直播，不必先自己去找订阅地址。
  if (withBundledSources) {
    await ensureBundledSources()
    // 内置 TVBox 源先登记、不拉网络；窗口起来后再后台同步，避免首启被长超时拖住。
    await ensureRemotePresetRecords()
  }
  await createWindow()

  app.on('activate', () => {
    void ensureWindowExists(() => BrowserWindow.getAllWindows().length > 0, createWindow)
  })
}

void app.whenReady().then(async () => {
  if (!(await migrateBeforeStartup())) {
    app.quit()
    return
  }
  await shutdownMutationGate.run(initializeApp)
})

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') app.quit()
})

registerShutdownOnQuit(app, async () => {
  await runGracefulShutdown({
    cancelActiveRequests: () => {
      cancelSearch()
      cancelAllAiRequests()
    },
    flushPendingWindowState: () => windowSizeCommit.flush(),
    stopAcceptingMutations: () => shutdownMutationGate.stopAccepting(),
    stopSpiderHost,
    drainMutations: () => shutdownMutationGate.drain(),
    flushStore,
    closeSpiderHost
  })
}, async (error) => {
  const detail = error instanceof Error ? error.message : String(error)
  const { response } = await dialog.showMessageBox({
    type: 'error',
    title: '退出未完成',
    message: '应用未能完成安全关停，部分设置或数据可能尚未保存。',
    detail: `${detail}\n\n“重试”会再次保存并退出；“返回应用”会恢复窗口并重新开放写入；“仍要退出”会放弃尚未写盘的数据。`,
    buttons: ['重试', '返回应用', '仍要退出'],
    defaultId: 0,
    cancelId: 1,
    noLink: true
  })
  if (response === 0) {
    shutdownMutationGate.reopen()
    return 'retry'
  }
  if (response === 1) {
    shutdownMutationGate.reopen()
    await ensureWindowExists(() => BrowserWindow.getAllWindows().length > 0, createWindow)
    return 'resume'
  }
  return 'quit-anyway'
})

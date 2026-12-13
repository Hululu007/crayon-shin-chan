import { contextBridge, ipcRenderer } from 'electron'
import { IPC } from '@shared/ipc'
import type { HealthSummary } from '@core/health/score'
import type { DetectResult } from '@core/source/detect'
import type {
  AiFrame,
  AiSummaryInput,
  AiSummaryResult,
  AppInfo,
  AppSettings,
  AuditResult,
  CategoryBucket,
  CategoryPage,
  ConfigSource,
  SourcePresetInfo,
  FavoriteItem,
  HistoryItem,
  HomeSection,
  LibrarySnapshot,
  LiveResult,
  LiveResolved,
  LiveHealth,
  LocalSite,
  LocalSiteInput,
  PlayerInfo,
  ParseInfo,
  ParseResult,
  ParseTestResult,
  SearchOptions,
  SearchProgress,
  SearchResponse,
  Site,
  SpiderCacheInfo,
  SpiderProbeResult,
  SpiderRuntimeStatus,
  TestResult,
  Tombstones,
  VodDetail
} from '@shared/types'

const api = {
  info: (): Promise<AppInfo> => ipcRenderer.invoke(IPC.appInfo),
  openExternal: (url: string): Promise<void> => ipcRenderer.invoke(IPC.openExternal, url),

  settings: {
    get: (): Promise<AppSettings> => ipcRenderer.invoke(IPC.settingsGet),
    set: (patch: Partial<AppSettings>): Promise<AppSettings> =>
      ipcRenderer.invoke(IPC.settingsSet, patch)
  },

  sources: {
    list: (): Promise<ConfigSource[]> => ipcRenderer.invoke(IPC.sourcesList),
    add: (input: { name?: string; url: string; kind?: 'url' | 'file' }): Promise<ConfigSource> =>
      ipcRenderer.invoke(IPC.sourcesAdd, input),
    update: (
      id: string,
      patch: Partial<Pick<ConfigSource, 'name' | 'url' | 'enabled'>>
    ): Promise<ConfigSource> => ipcRenderer.invoke(IPC.sourcesUpdate, id, patch),
    remove: (id: string): Promise<void> => ipcRenderer.invoke(IPC.sourcesRemove, id),
    sync: (id: string): Promise<ConfigSource> => ipcRenderer.invoke(IPC.sourcesSync, id),
    syncAll: (): Promise<ConfigSource[]> => ipcRenderer.invoke(IPC.sourcesSyncAll),
    syncRemotePresets: (): Promise<ConfigSource[]> => ipcRenderer.invoke(IPC.sourcesSyncRemotePresets),
    pickFile: (): Promise<string | null> => ipcRenderer.invoke(IPC.sourcesPickFile),
    presets: (): Promise<SourcePresetInfo[]> => ipcRenderer.invoke(IPC.sourcesPresets),
    addPreset: (id: string): Promise<ConfigSource> => ipcRenderer.invoke(IPC.sourcesAddPreset, id)
  },

  sites: {
    list: (): Promise<Site[]> => ipcRenderer.invoke(IPC.sitesList),
    setEnabled: (key: string, enabled: boolean): Promise<void> =>
      ipcRenderer.invoke(IPC.sitesSetEnabled, key, enabled),
    setAllEnabled: (keys: string[], enabled: boolean): Promise<void> =>
      ipcRenderer.invoke(IPC.sitesSetAllEnabled, keys, enabled),
    test: (key: string): Promise<TestResult> => ipcRenderer.invoke(IPC.sitesTest, key),
    audit: (key: string): Promise<AuditResult> => ipcRenderer.invoke(IPC.sitesAudit, key),
    /** 忽略订阅里的站点：写墓碑，后续同步不再带回来 */
    ignore: (key: string): Promise<void> => ipcRenderer.invoke(IPC.sitesIgnore, key)
  },

  spider: {
    status: (): Promise<SpiderRuntimeStatus> => ipcRenderer.invoke(IPC.spiderStatus),
    probe: (): Promise<SpiderProbeResult> => ipcRenderer.invoke(IPC.spiderProbe),
    cache: (): Promise<SpiderCacheInfo> => ipcRenderer.invoke(IPC.spiderCache),
    clearCache: (siteKey?: string): Promise<SpiderCacheInfo> =>
      ipcRenderer.invoke(IPC.spiderClearCache, siteKey),
    restart: (): Promise<SpiderProbeResult> => ipcRenderer.invoke(IPC.spiderRestart)
  },

  localSites: {
    list: (): Promise<LocalSite[]> => ipcRenderer.invoke(IPC.localSitesList),
    add: (input: LocalSiteInput): Promise<LocalSite> =>
      ipcRenderer.invoke(IPC.localSitesAdd, input),
    update: (key: string, patch: Partial<LocalSiteInput>): Promise<LocalSite> =>
      ipcRenderer.invoke(IPC.localSitesUpdate, key, patch),
    remove: (key: string): Promise<void> => ipcRenderer.invoke(IPC.localSitesRemove, key),
    detect: (url: string): Promise<DetectResult> =>
      ipcRenderer.invoke(IPC.localSitesDetect, url)
  },

  health: {
    list: (): Promise<Record<string, HealthSummary>> => ipcRenderer.invoke(IPC.healthList),
    clear: (): Promise<void> => ipcRenderer.invoke(IPC.healthClear)
  },

  tombstones: {
    list: (): Promise<Tombstones> => ipcRenderer.invoke(IPC.tombstonesList),
    clear: (): Promise<void> => ipcRenderer.invoke(IPC.tombstonesClear)
  },

  search: {
    run: (wd: string, options?: SearchOptions): Promise<SearchResponse> =>
      ipcRenderer.invoke(IPC.searchRun, wd, options),
    cancel: (): Promise<void> => ipcRenderer.invoke(IPC.searchCancel),
    /** 订阅进度事件，返回取消订阅的函数 */
    onProgress: (cb: (progress: SearchProgress) => void): (() => void) => {
      const listener = (_e: unknown, progress: SearchProgress): void => cb(progress)
      ipcRenderer.on(IPC.searchProgress, listener)
      return () => {
        ipcRenderer.removeListener(IPC.searchProgress, listener)
      }
    }
  },

  detail: {
    get: (siteKey: string, vodId: string): Promise<VodDetail> =>
      ipcRenderer.invoke(IPC.detailGet, siteKey, vodId)
  },

  category: {
    list: (): Promise<CategoryBucket[]> => ipcRenderer.invoke(IPC.categoryList),
    browse: (bucket: string, sub = '', page = 1): Promise<CategoryPage> =>
      ipcRenderer.invoke(IPC.categoryBrowse, bucket, sub, page)
  },

  home: {
    /** 首页内容位。force=true 时忽略 10 分钟缓存重新拉 */
    sections: (force = false): Promise<HomeSection[]> =>
      ipcRenderer.invoke(IPC.homeSections, force)
  },

  live: {
    load: (force = false): Promise<LiveResult> => ipcRenderer.invoke(IPC.liveLoad, force),
    resolve: (url: string): Promise<LiveResolved> => ipcRenderer.invoke(IPC.liveResolve, url),
    health: (): Promise<Record<string, LiveHealth>> => ipcRenderer.invoke(IPC.liveHealth),
    probe: (
      urls: string[],
      options?: { timeout?: number; force?: boolean }
    ): Promise<Record<string, LiveHealth>> => ipcRenderer.invoke(IPC.liveProbe, urls, options),
    clearHealth: (): Promise<Record<string, LiveHealth>> => ipcRenderer.invoke(IPC.liveClearHealth)
  },

  library: {
    get: (): Promise<LibrarySnapshot> => ipcRenderer.invoke(IPC.libraryGet),
    toggleFavorite: (input: Omit<FavoriteItem, 'addedAt'>): Promise<{ favorited: boolean }> =>
      ipcRenderer.invoke(IPC.libraryToggleFavorite, input),
    removeFavorite: (key: string): Promise<void> =>
      ipcRenderer.invoke(IPC.libraryRemoveFavorite, key),
    clearFavorites: (): Promise<void> => ipcRenderer.invoke(IPC.libraryClearFavorites),
    record: (input: Omit<HistoryItem, 'updatedAt'>): Promise<void> =>
      ipcRenderer.invoke(IPC.libraryRecord, input),
    /** key 是归一化片名（HistoryGroup.key），会删掉这部片在所有源上的记录 */
    removeHistory: (key: string): Promise<void> => ipcRenderer.invoke(IPC.libraryRemoveHistory, key),
    clearHistory: (): Promise<void> => ipcRenderer.invoke(IPC.libraryClearHistory)
  },

  player: {
    detect: (): Promise<PlayerInfo[]> => ipcRenderer.invoke(IPC.playerDetect),
    open: (url: string, title: string): Promise<{ player: string; args: string[] }> =>
      ipcRenderer.invoke(IPC.playerOpen, url, title)
  },

  parse: {
    list: (): Promise<ParseInfo[]> => ipcRenderer.invoke(IPC.parseList),
    /** 网页型地址走解析换直链；直链会原样返回（direct=true） */
    resolve: (url: string, options?: { flag?: string; prefer?: string; siteKey?: string }): Promise<ParseResult> =>
      ipcRenderer.invoke(IPC.parseResolve, url, options ?? {}),
    test: (url: string, target?: string): Promise<ParseTestResult> =>
      ipcRenderer.invoke(IPC.parseTest, url, target),
    add: (input: {
      name?: string
      type?: number
      url: string
      flags?: string[]
    }): Promise<ParseInfo[]> => ipcRenderer.invoke(IPC.parseAdd, input),
    remove: (url: string): Promise<ParseInfo[]> => ipcRenderer.invoke(IPC.parseRemove, url),
    resetStats: (): Promise<ParseInfo[]> => ipcRenderer.invoke(IPC.parseResetStats)
  },

  ai: {
    summarize: (input: AiSummaryInput, requestId: string): Promise<AiSummaryResult> =>
      ipcRenderer.invoke(IPC.aiSummary, requestId, input),
    /** frames 是渲染进程从 <video> 抽的帧，走 IPC 传给主进程拼成多模态请求 */
    summarizeVisual: (
      input: AiSummaryInput,
      frames: AiFrame[],
      requestId: string
    ): Promise<AiSummaryResult> => ipcRenderer.invoke(IPC.aiSummaryVisual, requestId, input, frames),
    cancel: (requestId: string): void => ipcRenderer.send(IPC.aiSummaryCancel, requestId)
  }
}

export type DesktopApi = typeof api

contextBridge.exposeInMainWorld('api', api)

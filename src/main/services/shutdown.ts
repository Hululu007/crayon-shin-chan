interface QuitEvent {
  preventDefault(): void
}

interface QuitApplication {
  on(event: 'before-quit', listener: (event: QuitEvent) => void): void
  quit(): void
}

export type ShutdownFailureAction = 'retry' | 'resume' | 'quit-anyway'

export interface DebouncedCommit<T> {
  schedule(value: T): void
  flush(): Promise<void>
  cancel(): void
}

export function createDebouncedCommit<T>(
  delayMs: number,
  commit: (value: T) => Promise<unknown>
): DebouncedCommit<T> {
  let latestValue: T
  let hasPendingValue = false
  let timer: ReturnType<typeof setTimeout> | null = null
  let inFlight: Promise<void> | null = null

  const flush = async (): Promise<void> => {
    if (timer) {
      clearTimeout(timer)
      timer = null
    }

    while (hasPendingValue) {
      if (inFlight) {
        await inFlight
        continue
      }

      const value = latestValue
      const task = Promise.resolve().then(() => commit(value)).then(() => undefined)
      inFlight = task
      try {
        await task
        if (hasPendingValue && Object.is(latestValue, value)) {
          hasPendingValue = false
        }
      } finally {
        if (inFlight === task) inFlight = null
      }
    }
  }

  return {
    schedule(value: T): void {
      latestValue = value
      hasPendingValue = true
      if (timer) clearTimeout(timer)
      timer = setTimeout(() => {
        timer = null
        void flush().catch((error: unknown) => {
          console.error('[shutdown] 防抖写入失败', error)
        })
      }, delayMs)
    },
    flush,
    cancel(): void {
      if (timer) clearTimeout(timer)
      timer = null
    }
  }
}

export interface ShutdownMutationGate {
  run<T>(operation: () => T | Promise<T>): Promise<T>
  stopAccepting(): void
  drain(): Promise<void>
  closeAndDrain(): Promise<void>
  reopen(): void
}

export async function ensureWindowExists(
  hasWindow: () => boolean,
  createWindow: () => Promise<void>
): Promise<void> {
  if (!hasWindow()) await createWindow()
}

export function createShutdownMutationGate(): ShutdownMutationGate {
  let accepting = true
  const active = new Set<Promise<unknown>>()

  const drain = async (): Promise<void> => {
    while (active.size > 0) {
      await Promise.allSettled([...active])
    }
  }

  return {
    run<T>(operation: () => T | Promise<T>): Promise<T> {
      if (!accepting) {
        return Promise.reject(new Error('应用正在关闭，暂不接受新的写入操作'))
      }

      const task = Promise.resolve().then(operation)
      active.add(task)
      void task.then(
        () => active.delete(task),
        () => active.delete(task)
      )
      return task
    },
    stopAccepting(): void {
      accepting = false
    },
    drain,
    async closeAndDrain(): Promise<void> {
      accepting = false
      await drain()
    },
    reopen(): void {
      accepting = true
    }
  }
}

export interface GracefulShutdownSteps {
  cancelActiveRequests(): void
  flushPendingWindowState(): Promise<void>
  stopAcceptingMutations(): void
  stopSpiderHost(): Promise<void>
  drainMutations(): Promise<void>
  flushStore(): Promise<void>
  closeSpiderHost(): Promise<void>
}

export async function runGracefulShutdown(steps: GracefulShutdownSteps): Promise<void> {
  steps.cancelActiveRequests()
  await steps.flushPendingWindowState()
  steps.stopAcceptingMutations()
  await steps.stopSpiderHost()
  await steps.drainMutations()
  await steps.flushStore()
  await steps.closeSpiderHost()
}

export const shutdownMutationGate = createShutdownMutationGate()

export function registerShutdownOnQuit(
  app: QuitApplication,
  shutdown: () => Promise<unknown>,
  onFailure: (error: unknown) => Promise<ShutdownFailureAction>
): void {
  let shutdownStarted = false
  let allowQuit = false

  const runShutdown = async (): Promise<void> => {
    try {
      await shutdown()
    } catch (error) {
      console.error('[shutdown] graceful shutdown failed', error)
      shutdownStarted = false
      try {
        const action = await onFailure(error)
        if (action === 'resume') return
        if (action === 'quit-anyway') allowQuit = true
        app.quit()
      } catch (failureError) {
        console.error('[shutdown] could not present failure action', failureError)
      }
      return
    }

    allowQuit = true
    app.quit()
  }

  app.on('before-quit', (event) => {
    if (allowQuit) return
    event.preventDefault()
    if (shutdownStarted) return
    shutdownStarted = true
    void runShutdown()
  })
}

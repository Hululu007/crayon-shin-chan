import type { WebContents } from 'electron'

type AiRequestSender = Pick<WebContents, 'id' | 'on' | 'removeListener'>

interface SenderRequests {
  sender: AiRequestSender
  controllers: Map<string, AbortController>
  onDestroyed: () => void
  onRenderProcessGone: () => void
}

const activeRequests = new Map<number, SenderRequests>()

function requestsFor(sender: AiRequestSender): SenderRequests {
  let state = activeRequests.get(sender.id)
  if (state) return state

  state = {
    sender,
    controllers: new Map(),
    onDestroyed: () => cancelAiRequestsForSender(sender.id),
    onRenderProcessGone: () => cancelAiRequestsForSender(sender.id)
  }
  sender.on('destroyed', state.onDestroyed)
  sender.on('render-process-gone', state.onRenderProcessGone)
  activeRequests.set(sender.id, state)
  return state
}

function releaseSenderIfIdle(senderId: number, state: SenderRequests): void {
  if (state.controllers.size > 0 || activeRequests.get(senderId) !== state) return
  state.sender.removeListener('destroyed', state.onDestroyed)
  state.sender.removeListener('render-process-gone', state.onRenderProcessGone)
  activeRequests.delete(senderId)
}

export async function runAiRequest<T>(
  sender: AiRequestSender,
  requestId: string,
  run: (signal: AbortSignal) => Promise<T>
): Promise<T> {
  if (typeof requestId !== 'string' || !requestId || requestId.length > 128) {
    throw new Error('无效的 AI 请求标识')
  }

  const state = requestsFor(sender)
  state.controllers.get(requestId)?.abort()
  const controller = new AbortController()
  state.controllers.set(requestId, controller)
  try {
    return await run(controller.signal)
  } finally {
    if (state.controllers.get(requestId) === controller) state.controllers.delete(requestId)
    releaseSenderIfIdle(sender.id, state)
  }
}

export function cancelAiRequest(senderId: number, requestId: unknown): void {
  if (typeof requestId !== 'string' || !requestId || requestId.length > 128) return
  activeRequests.get(senderId)?.controllers.get(requestId)?.abort()
}

export function cancelAiRequestsForSender(senderId: number): void {
  for (const controller of activeRequests.get(senderId)?.controllers.values() ?? []) {
    controller.abort()
  }
}

export function cancelAllAiRequests(): void {
  for (const state of activeRequests.values()) {
    for (const controller of state.controllers.values()) controller.abort()
  }
}

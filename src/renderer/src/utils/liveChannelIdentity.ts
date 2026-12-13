export function liveChannelIdentity(group: string, name: string): string {
  return JSON.stringify([group, name])
}

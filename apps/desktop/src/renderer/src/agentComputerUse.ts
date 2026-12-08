/**
 * The agent's `computer_use` tool asks before every action. This setting, kept
 * on this computer and off by default, has the app answer "allow" for the user.
 */
const KEY = 'brazier.agentComputerUse.withoutAsking'

export function agentComputerWithoutAsking(): boolean {
  try {
    return window.localStorage.getItem(KEY) === 'true'
  } catch {
    return false
  }
}

export function setAgentComputerWithoutAsking(on: boolean): void {
  try {
    window.localStorage.setItem(KEY, on ? 'true' : 'false')
  } catch {
    // Storage is unavailable: the setting stays off.
  }
}

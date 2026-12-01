/**
 * The name other devices see for this computer when they pair with it. Without
 * one the daemon calls every host "Brazier daemon", which tells a phone with two
 * paired hosts nothing. Returns undefined when the OS name is unusable.
 */
export function hostDisplayName(osHostname: string): string | undefined {
  const name = osHostname
    .replace(/\p{Cc}/gu, '')
    .trim()
    .replace(/\.(local|lan|home|localdomain)$/i, '')
  if (!name || /^localhost$/i.test(name)) return undefined
  return [...name].slice(0, 80).join('')
}

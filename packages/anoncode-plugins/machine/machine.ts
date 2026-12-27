/**
 * What the agent should know about the machine before a big or outward step, measured fresh for each request, so it
 * doesn't have to remember to check: free space where data lands (the temp folder first: downloads, unpacking and
 * builds pass through it, and in AnonCode's sandbox it is held in RAM), memory, cores, and whether a VPN or Tor is up.
 *
 * A VPN that was up earlier in the project and is down now is the case that matters most: the next connection shows
 * the real address. `vpnDown` says so, and `networkCommand` spots the shell commands that would connect.
 */
import { existsSync, readFileSync, statfsSync, statSync } from "node:fs"
import { availableParallelism, freemem, totalmem, homedir, networkInterfaces, tmpdir } from "node:os"
import { join } from "node:path"

export type Place = { label: string; path: string; dev?: number; free?: number; total?: number }

export type Snapshot = {
  places: Place[]
  memory?: { available: number; total: number }
  cores: number
  /** Interfaces that look like a VPN and are up. */
  vpn: string[]
  /** A Tor SOCKS port is listening on this machine. */
  tor: boolean
  /** A WireGuard folder exists, so a VPN is set up here even if none is up. */
  vpnSetUp: boolean
  /** The person's own Downloads folder, as the agent sees it, when AnonCode shares it. */
  downloads?: string
}

const VPN_NAME = /^(wg|tun|tap|ppp|ipsec|proton|pvpn|nordlynx|nordtun|mullvad|tailscale|zt|utun|vpn)/i

export function vpnInterfaces(interfaces: ReturnType<typeof networkInterfaces>) {
  return Object.entries(interfaces)
    .filter(([name, addresses]) => VPN_NAME.test(name) && (addresses ?? []).some((a) => !a.internal))
    .map(([name]) => name)
    .sort()
}

/** Whether /proc/net/tcp (or tcp6) text shows a socket listening on Tor's ports 9050 or 9150. */
export function torListening(table: string) {
  return table.split("\n").some((line) => {
    const fields = line.trim().split(/\s+/)
    const port = fields[1]?.split(":")[1]
    return fields[3] === "0A" && (port === "2352" || port === "23BE")
  })
}

export function measure(work: string): Snapshot {
  const home = homedir()
  const downloads = process.env.ANONCODE_DOWNLOADS || undefined
  const wanted: [string, string][] = [
    ["temp folder", process.env.TMPDIR || tmpdir()],
    ["project", work],
    ["home", home],
    ["Downloads", downloads ?? join(home, "Downloads")],
  ]
  const places: Place[] = []
  for (const [label, path] of wanted) {
    if (places.some((p) => p.path === path)) continue
    try {
      const fs = statfsSync(path)
      places.push({ label, path, dev: statSync(path).dev, free: fs.bavail * fs.bsize, total: fs.blocks * fs.bsize })
    } catch {}
  }
  let memory: Snapshot["memory"] = process.platform === "win32" ? { available: freemem(), total: totalmem() } : undefined
  try {
    const info = readFileSync("/proc/meminfo", "utf8")
    const kb = (key: string) => Number(info.match(new RegExp(`^${key}:\\s+(\\d+)`, "m"))?.[1]) * 1024
    memory = { available: kb("MemAvailable"), total: kb("MemTotal") }
  } catch {}
  let tor = false
  for (const file of ["/proc/net/tcp", "/proc/net/tcp6"]) {
    try {
      tor ||= torListening(readFileSync(file, "utf8"))
    } catch {}
  }
  return { places, memory, cores: availableParallelism(), vpn: vpnInterfaces(networkInterfaces()), tor, vpnSetUp: existsSync("/etc/wireguard"), downloads }
}

export function size(bytes: number) {
  if (bytes >= 1e12) return `${(bytes / 1e12).toFixed(1)} TB`
  if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(bytes >= 1e11 ? 0 : 1)} GB`
  return `${Math.round(bytes / 1e6)} MB`
}

/** The note sent with a request. `seen` is the VPN interfaces seen up before in this project. */
export function describe(snap: Snapshot, seen: string[]) {
  const lines = ["This machine right now (measured for this request; check again before a big step if time has passed):"]
  // Folders on the same disk share their free space, so they are listed together.
  const groups = new Map<number | string, Place[]>()
  for (const p of snap.places) groups.set(p.dev ?? p.path, [...(groups.get(p.dev ?? p.path) ?? []), p])
  for (const group of groups.values()) {
    const first = group[0]!
    const names = group.map((p) => `${p.label} ${p.path}`).join(", ")
    const ram = first.label === "temp folder" && snap.memory && first.total !== undefined && Math.abs(first.total - snap.memory.total) / snap.memory.total < 0.6 && !group.some((p) => p.label === "home")
    lines.push(`- ${names}: ${size(first.free ?? 0)} free of ${size(first.total ?? 0)}${ram ? " (likely held in RAM: large files here use memory)" : ""}`)
  }
  if (snap.memory) lines.push(`- memory: ${size(snap.memory.available)} available of ${size(snap.memory.total)}`)
  lines.push(`- cores: ${snap.cores}`)
  const down = vpnDown(snap, seen)
  if (snap.vpn.length) lines.push(`- VPN: up (${snap.vpn.join(", ")})`)
  else if (down) lines.push(`- VPN: DOWN. ${down.join(", ")} was up earlier in this project and is not now. Before anything that goes online, tell the person and ask.`)
  else if (snap.vpnSetUp) lines.push("- VPN: a WireGuard VPN is set up here but none is up. Before signing in to or connecting to an outside service, ask whether that is intended.")
  else lines.push("- VPN: none up")
  if (snap.tor) lines.push("- Tor: listening on this machine")
  if (snap.downloads)
    lines.push(
      `- The person's own Downloads folder is ${snap.downloads}. When they ask you to download or save something for them and name no folder, put it there; don't look for another one.`,
    )
  lines.push("Before a download, unpack, build or copy, compare its size with the free space of every folder it passes through, the temp folder included; if it won't fit, take a route that does (write straight to the destination, or set TMPDIR) or say so before starting.")
  return lines.join("\n")
}

/** The VPNs seen before that are down now, when no other VPN is up. */
export function vpnDown(snap: Snapshot, seen: string[]) {
  if (snap.vpn.length) return undefined
  return seen.length ? seen : undefined
}

const ONLINE = /(^|[\s;&|(])(git\s+(push|pull|fetch|clone|ls-remote|remote\s+update|submodule\s+update)|gh\s|curl\s|wget\s|aria2c\s|ssh\s|scp\s|sftp\s|rsync\s.*:|pip3?\s+install|npm\s+(install|i|publish)\b|bun\s+(install|add|publish)|cargo\s+(install|publish|fetch|update|add)|apt(-get)?\s+(install|update|upgrade)|yt-dlp\s|docker\s+(pull|push|login))/

/** Whether a shell command would connect to another machine. */
export function networkCommand(command: string) {
  return ONLINE.test(command)
}

import { expect, test } from "bun:test"
import { describe, measure, networkCommand, torListening, vpnDown, vpnInterfaces, type Snapshot } from "./machine"

const GB = 1e9
const snap = (over: Partial<Snapshot> = {}): Snapshot => ({
  places: [
    { label: "temp folder", path: "/tmp", dev: 1, free: 8 * GB, total: 16 * GB },
    { label: "project", path: "/home/u/p", dev: 2, free: 200 * GB, total: 500 * GB },
    { label: "home", path: "/home/u", dev: 2, free: 200 * GB, total: 500 * GB },
  ],
  memory: { available: 12 * GB, total: 32 * GB },
  cores: 16,
  vpn: [],
  tor: false,
  vpnSetUp: false,
  ...over,
})

test("folders on one disk are listed together, and a RAM-sized temp folder is called out", () => {
  const text = describe(snap(), [])
  expect(text).toContain("- temp folder /tmp: 8.0 GB free of 16.0 GB (likely held in RAM")
  expect(text).toContain("- project /home/u/p, home /home/u: 200 GB free of 500 GB")
  expect(text).toContain("memory: 12.0 GB available of 32.0 GB")
  expect(text).toContain("cores: 16")
  expect(text).toContain("VPN: none up")
})

test("a temp folder on the home disk is not called RAM", () => {
  const s = snap({ places: [{ label: "temp folder", path: "/tmp", dev: 2, free: 200 * GB, total: 500 * GB }, { label: "home", path: "/home/u", dev: 2, free: 200 * GB, total: 500 * GB }] })
  expect(describe(s, [])).not.toContain("RAM")
})

test("a VPN seen before and down now is flagged; one up is not", () => {
  expect(vpnDown(snap(), ["wg0"])).toEqual(["wg0"])
  expect(describe(snap(), ["wg0"])).toContain("VPN: DOWN. wg0 was up earlier")
  expect(vpnDown(snap({ vpn: ["wg0"] }), ["wg0"])).toBeUndefined()
  expect(describe(snap({ vpn: ["wg0"] }), ["wg0"])).toContain("VPN: up (wg0)")
  expect(vpnDown(snap(), [])).toBeUndefined()
  expect(describe(snap({ vpnSetUp: true }), [])).toContain("WireGuard VPN is set up here but none is up")
})

test("VPN interfaces are told from ordinary ones", () => {
  const addr = (internal: boolean) => [{ address: "10.0.0.2", netmask: "255.0.0.0", family: "IPv4", mac: "", internal, cidr: null }] as never
  expect(vpnInterfaces({ lo: addr(true), eth0: addr(false), wg0: addr(false), tun1: addr(false), proton0: addr(false) })).toEqual(["proton0", "tun1", "wg0"])
})

test("a Tor port listening is found in /proc/net/tcp", () => {
  const head = "  sl  local_address rem_address   st"
  expect(torListening(`${head}\n   0: 0100007F:2352 00000000:0000 0A 00000000`)).toBe(true)
  expect(torListening(`${head}\n   0: 0100007F:2352 0100007F:9999 01 00000000`)).toBe(false)
  expect(torListening(`${head}\n   0: 0100007F:1F90 00000000:0000 0A 00000000`)).toBe(false)
})

test("commands that go online are spotted; local ones are not", () => {
  for (const c of ["git push origin main", "cd x && git clone https://x/y", "curl -L -o f https://x", "wget https://x", "gh auth login", "ssh box", "rsync -a a host:/b", "pip install x", "npm install", "cargo install ripgrep", "sudo apt-get update"])
    expect(networkCommand(c)).toBe(true)
  for (const c of ["git status", "git commit -m 'curl'", "ls ~/Downloads", "cargo build", "rsync -a a b", "df -h"]) expect(networkCommand(c)).toBe(false)
})

test("measuring the real machine works", () => {
  const s = measure(process.cwd())
  expect(s.places[0]!.label).toBe("temp folder")
  expect(s.places.every((p) => (p.total ?? 0) > 0)).toBe(true)
  expect(s.cores).toBeGreaterThan(0)
  expect(s.memory!.total).toBeGreaterThan(0)
})

test("names the person's Downloads folder when it is shared", () => {
  expect(describe(snap({ downloads: "/home/agent/Downloads" }), [])).toContain("The person's own Downloads folder is /home/agent/Downloads")
  expect(describe(snap(), [])).not.toContain("The person's own Downloads")
})

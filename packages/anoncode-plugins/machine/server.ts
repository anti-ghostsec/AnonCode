import { Plugin } from "@opencode/plugin"
import { describe, measure, networkCommand, vpnDown, type Snapshot } from "./machine"

/**
 * The machine's free space, memory, cores and VPN state go with every request (see `machine.ts`). When a VPN that was
 * up earlier in the project is down, the first command in a chat that would go online is stopped once, with the
 * reason, so the agent asks first; run again, it goes ahead.
 */

const SEEN = "machine:vpn-seen"

export default Plugin.define({
  id: "anoncode-machine",
  async setup(ctx) {
    const work = process.env.ANONCODE_WORK || process.cwd()
    let seen: string[] = []
    try {
      const stored = await ctx.storage.get(SEEN)
      if (Array.isArray(stored)) seen = stored.map(String)
    } catch {}
    let last: { at: number; snap: Snapshot } | undefined
    const snapshot = async () => {
      if (!last || Date.now() - last.at > 5000) {
        last = { at: Date.now(), snap: measure(work) }
        const fresh = last.snap.vpn.filter((name) => !seen.includes(name))
        if (fresh.length) {
          seen = [...seen, ...fresh].sort()
          await ctx.storage.set(SEEN, seen).catch(() => {})
        }
      }
      return last.snap
    }
    const warned = new Set<string>()

    await ctx.session.hook("context", async (event) => {
      event.system.push({ type: "text", text: describe(await snapshot(), seen) } as never)
    })

    await ctx.tool.hook("execute.before", async (event) => {
      if (event.tool !== "shell" && event.tool !== "bash") return
      const command = String((event.input as { command?: unknown } | null)?.command ?? "")
      const sessionID = event.sessionID
      if (!networkCommand(command) || warned.has(sessionID)) return
      last = undefined
      const down = vpnDown(await snapshot(), seen)
      if (!down) return
      warned.add(sessionID)
      throw new Error(`Not run: this command goes online, and the VPN (${down.join(", ")}) that was up earlier is down now, so it would show this machine's real address. Tell the person and ask before going on. If they say to go ahead, run it again; it won't be stopped a second time in this chat.`)
    })
  },
})

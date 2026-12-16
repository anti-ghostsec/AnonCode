// Scripted checks that the sub-agent and context features work in the real agent: a subagent in its own checkout and
// its merge, a file lease between two agents, a campaign, and the repository map. A stand-in model acts out each case.
// Current plugins only (the base version has none of these).
import { execFileSync } from "node:child_process"
import { existsSync, readFileSync } from "node:fs"
import { writeFile } from "node:fs/promises"
import path from "node:path"
import { agent, type Body, messages, model, pinCores, type Reply, settle, textOf } from "./lib"

pinCores()

const all = (body: Body) => body.messages.map((m) => textOf(m.content)).join("\n")
const users = (body: Body) => body.messages.filter((m) => m.role === "user").map((m) => textOf(m.content))
const toolResults = (body: Body) => body.messages.filter((m) => m.role === "tool").map((m) => textOf(m.content))
const calls = (body: Body) => body.messages.flatMap((m) => m.tool_calls ?? []).map((c) => ({ name: c.function.name, input: JSON.parse(c.function.arguments || "{}") }))
const isChild = (body: Body) => users(body).some((text) => text.startsWith("You are a subagent spawned by another session") || text.includes("workers on a larger task"))

function side(body: Body): Reply | undefined {
  const text = all(body)
  if (text.includes("You name conversations")) return { text: "Bench task" }
  if (text.includes("You split a coding task into parts"))
    return { text: '{"parts":[{"title":"Write x","instructions":"Create x.txt containing x","files":["x.txt"]},{"title":"Write y","instructions":"Create y.txt containing y","files":["y.txt"]}],"check":"cat x.txt y.txt"}' }
  return undefined
}

const git = (cwd: string, ...args: string[]) => execFileSync("git", ["-C", cwd, ...args], { stdio: "pipe" }).toString()
async function repo(work: string) {
  await writeFile(path.join(work, "a.txt"), "a\n")
  await writeFile(path.join(work, "lib.ts"), "export function totalPrice(items: number[]) {\n  return items.reduce((a, b) => a + b, 0)\n}\n")
  git(work, "init", "-q")
  git(work, "add", "-A")
  git(work, "-c", "user.name=bench", "-c", "user.email=bench@localhost", "commit", "-qm", "init")
}

type Case = { name: string; start: (call: any, id: string) => Promise<void>; worker: (body: Body) => Reply; check: (work: string, transcript: any[], requests: Body[]) => { ok: boolean; outcome: string } }

const prompt = (text: string) => async (call: any, id: string) => void (await call("POST", `/api/session/${id}/prompt`, { text }))
const sessionIDIn = (text: string) => /sessionID: ([\w-]+)/.exec(text)?.[1] ?? /sessionID="([\w-]+)"/.exec(text)?.[1]

let sentNowAt: number | undefined
let readAt: number | undefined
const cases: Case[] = [
  {
    name: "send now stops a long step and reads the new message",
    start: async (call, id) => {
      await call("POST", `/api/session/${id}/prompt`, { text: "Count slowly." })
      await Bun.sleep(4_000)
      await call("POST", `/api/session/${id}/prompt`, { text: "STOP, do something else" })
      sentNowAt = Date.now()
      await call("POST", `/api/session/${id}/interrupt?resume=true`)
    },
    worker: (body) => {
      if (users(body).some((text) => text.includes("STOP, do something else"))) {
        readAt ??= Date.now()
        return { text: "Switching." }
      }
      return calls(body).length ? { text: "Counted." } : { tool: "shell", input: { command: "sleep 90", description: "count", timeout: 120_000 } }
    },
    check: () => {
      const ok = readAt !== undefined && sentNowAt !== undefined && readAt - sentNowAt < 15_000
      return { ok, outcome: readAt && sentNowAt ? `read ${((readAt - sentNowAt) / 1000).toFixed(1)} s after Send now` : "never read" }
    },
  },
  {
    name: "machine note in the system prompt",
    start: prompt("How much room is there for a big download?"),
    worker: (body) => (calls(body).length ? { text: "Done." } : { tool: "shell", input: { command: "df -h /tmp", description: "free space" } }),
    check: (_work, _transcript, requests) => {
      const system = requests.filter((body) => !all(body).includes("You name conversations")).map((body) => body.messages.filter((m) => m.role === "system").map((m) => textOf(m.content)).join("\n"))
      const ok = system.length > 0 && system.every((text) => text.includes("This machine right now") && text.includes("temp folder") && text.includes("cores:"))
      return { ok, outcome: ok ? `note in all ${system.length} requests` : "note missing" }
    },
  },
  {
    name: "subagent in its own checkout, then merged",
    start: prompt("Have a subagent write b.txt."),
    worker: (body) => {
      const made = calls(body)
      if (isChild(body)) {
        if (!made.some((c) => c.name === "write")) return { tool: "write", input: { path: "b.txt", content: "from child\n" } }
        return { text: "Wrote b.txt." }
      }
      const spawned = toolResults(body).find((text) => text.includes("subagent_merge"))
      if (!made.some((c) => c.name === "subagent")) return { tool: "subagent", input: { agent: "general", description: "write b", prompt: "Write b.txt containing: from child", isolation: "worktree" } }
      if (spawned && !made.some((c) => c.name === "subagent_merge")) return { tool: "subagent_merge", input: { sessionID: sessionIDIn(spawned) } }
      return { text: "Merged the subagent's b.txt." }
    },
    check: (work, _transcript, requests) => {
      const file = path.join(work, "b.txt")
      const merged = existsSync(file) && readFileSync(file, "utf8") === "from child\n"
      const commits = git(work, "rev-list", "--count", "HEAD").trim()
      const worktrees = git(work, "worktree", "list").trim().split("\n").length
      const childWroteHere = requests.some((body) => isChild(body) && toolResults(body).some((text) => text.includes(work + "/b.txt")))
      return { ok: merged && commits === "1" && worktrees === 1 && !childWroteHere, outcome: `b.txt ${merged ? "merged" : "MISSING"}; commits ${commits}; worktrees left ${worktrees - 1}` }
    },
  },
  {
    name: "file lease between parent and a running subagent",
    start: prompt("Start a background subagent on a.txt, then edit a.txt yourself."),
    worker: (body) => {
      const made = calls(body)
      if (isChild(body)) {
        if (!made.some((c) => c.name === "write")) return { tool: "write", input: { path: "a.txt", content: "child\n" } }
        if (!made.some((c) => c.name === "shell")) return { tool: "shell", input: { command: "sleep 12" } }
        return { text: "Child done." }
      }
      if (!made.some((c) => c.name === "subagent")) return { tool: "subagent", input: { agent: "general", description: "edit a", prompt: "Write a.txt containing child, then run sleep 12.", background: true } }
      if (!made.some((c) => c.name === "shell")) return { tool: "shell", input: { command: "sleep 4" } }
      if (!made.some((c) => c.name === "write")) return { tool: "write", input: { path: "a.txt", content: "parent\n" } }
      return { text: "Parent done." }
    },
    check: (work, _transcript, requests) => {
      const refused = requests.some((body) => !isChild(body) && toolResults(body).some((text) => text.includes("is being edited right now by another agent")))
      const content = readFileSync(path.join(work, "a.txt"), "utf8").trim()
      return { ok: refused && content === "child", outcome: `parent's edit ${refused ? "refused" : "NOT refused"}; a.txt is "${content}"` }
    },
  },
  {
    name: "campaign: two parts at once, merged",
    start: async (call, id) => void (await call("POST", `/api/session/${id}/command`, { name: "campaign", text: "Create x.txt containing x and y.txt containing y." })),
    worker: (body) => {
      const made = calls(body)
      const first = users(body).find((text) => text.includes("Your part:")) ?? ""
      if (first) {
        const file = first.includes("Your part: Write x") ? "x.txt" : "y.txt"
        if (!made.some((c) => c.name === "write")) return { tool: "write", input: { path: file, content: `${file[0]}\n` } }
        return { text: `Created ${file}.` }
      }
      if (users(body).some((text) => text.includes("The campaign's workers have finished"))) {
        if (!made.some((c) => c.name === "shell")) return { tool: "shell", input: { command: "cat x.txt y.txt" } }
        return { text: "Both parts merged and checked." }
      }
      return { text: "OK." }
    },
    check: (work, transcript, requests) => {
      const x = existsSync(path.join(work, "x.txt")) && readFileSync(path.join(work, "x.txt"), "utf8") === "x\n"
      const y = existsSync(path.join(work, "y.txt")) && readFileSync(path.join(work, "y.txt"), "utf8") === "y\n"
      const handed = transcript.some((m) => m.type === "user" && String(m.text ?? "").includes("The campaign's workers have finished"))
      const worktrees = git(work, "worktree", "list").trim().split("\n").length
      // Shared findings: after the workers, the parent's requests list what they did.
      const shared = requests.some((body) => !users(body).some((text) => text.includes("Your part:")) && all(body).includes('[subagent "Campaign: Write x"] x.txt: created'))
      return { ok: x && y && handed && worktrees === 1 && shared, outcome: `x.txt ${x ? "ok" : "MISSING"}, y.txt ${y ? "ok" : "MISSING"}; ${handed ? "handed back to check" : "NOT handed back"}; worktrees left ${worktrees - 1}; workers' findings ${shared ? "shared" : "NOT shared"} with the parent` }
    },
  },
  {
    name: "repository map",
    start: prompt("Where is the price total computed?"),
    worker: (body) => {
      const result = toolResults(body).at(-1)
      if (!calls(body).some((c) => c.name === "repo_map")) return { tool: "repo_map", input: { query: "price total" } }
      return { text: result?.includes("totalPrice") ? "In lib.ts, totalPrice (line 1)." : "Not found." }
    },
    check: (_work, transcript, requests) => {
      const found = transcript.some((m) => m.type === "assistant" && JSON.stringify(m.content ?? "").includes("totalPrice (line 1)"))
      const seen = requests.map((body) => toolResults(body).at(-1)).filter(Boolean).at(-1) ?? ""
      return { ok: found, outcome: found ? "the map found totalPrice in lib.ts" : `the map did not find it: ${seen.slice(0, 300)}` }
    },
  },
]

const only = process.argv[2]
let failed = 0
for (const item of cases) {
  if (only && !item.name.startsWith(only)) continue
  const llm = model((body) => side(body) ?? item.worker(body))
  const a = await agent("current", llm.url)
  const started = Date.now()
  try {
    await repo(a.work)
    const session = await a.call("POST", "/api/session", { location: { directory: a.work } })
    const id = session.data?.id ?? session.id
    await item.start(a.call, id)
    await settle(llm, 8_000, 240_000)
    const verdict = item.check(a.work, await messages(a, id), llm.requests)
    if (!verdict.ok) failed++
    console.log(JSON.stringify({ case: item.name, ...verdict, requests: llm.requests.length, seconds: Math.round((Date.now() - started) / 1000) }))
    if (!verdict.ok) console.error(a.log().slice(-3000))
  } catch (error) {
    failed++
    console.log(JSON.stringify({ case: item.name, ok: false, outcome: `ERROR ${String(error).slice(0, 300)}` }))
    console.error(a.log().slice(-3000))
  } finally {
    await a.stop()
    llm.stop()
  }
}
process.exit(failed ? 1 : 0)

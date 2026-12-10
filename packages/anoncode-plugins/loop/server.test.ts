import { expect, test } from "bun:test"
import { Bridge } from "../harness/bridge"
import plugin from "./server"

type Handler = (event: any) => Promise<void> | void

/**
 * Drives the loop plugin through its real command and idle hook, with a stand-in context: the reviewer and verifier
 * child chats answer from `replies`, and one-shot model calls answer by which prompt they were sent.
 */
async function start(replies: { review: string[]; verify: string[]; goals: string; strategy: string }) {
  const hooks = new Map<string, Handler>()
  const commands = new Map<string, any>()
  const storage = new Map<string, unknown>()
  const prompts: { sessionID: string; text: string; metadata?: any }[] = []
  const children = new Map<string, string>()
  const main: any[] = [{ type: "user", id: "u1", text: "Make the parser accept trailing commas." }]
  let next = 0
  const ctx = {
    storage: {
      get: async (key: string) => storage.get(key),
      set: async (key: string, value: unknown) => void storage.set(key, value),
      remove: async (key: string) => void storage.delete(key),
      scan: async () => ({ entries: [], next: undefined }),
    },
    rpc: { register: async () => ({ events: { emit: async () => undefined } }) },
    agent: { get: async ({ agentID }: { agentID: string }) => ({ id: agentID }) },
    session: {
      hook: async (name: string, handler: Handler) => void hooks.set(name, handler),
      get: async () => ({ model: { providerID: "deepseek", id: "flash" }, agent: "build", cost: 0 }),
      create: async (input: { title: string }) => {
        const id = `child-${next++}`
        children.set(id, input.title)
        return { id }
      },
      prompt: async (input: { sessionID: string; text: string; metadata?: any }) => {
        prompts.push(input)
        if (!children.has(input.sessionID)) main.push({ type: "user", id: `m${prompts.length}`, text: input.text, metadata: input.metadata })
      },
      wait: async () => undefined,
      context: async ({ sessionID }: { sessionID: string }) => {
        const title = children.get(sessionID)
        if (!title) return main
        const text = (title === "Loop verification" ? replies.verify : replies.review).shift() ?? ""
        return [{ type: "assistant", content: [{ type: "text", text }] }]
      },
      remove: async () => undefined,
      interrupt: async () => undefined,
      compact: async () => undefined,
    },
    experimental: {
      generate: { text: async ({ prompt }: { prompt: string }) => ({ text: prompt.startsWith("Split this") ? replies.goals : replies.strategy }) },
    },
    command: { transform: async (fn: (editor: any) => void) => fn({ add: (command: any) => commands.set(command.name, command) }) },
    model: { list: async () => ({ data: [] }) },
    event: { subscribe: () => ({ async *[Symbol.asyncIterator]() {} }) },
  }
  await plugin.setup(ctx as never)
  const work = (...content: any[]) => main.push({ type: "assistant", content })
  const idle = () => hooks.get("experimental.idle")!({ sessionID: "s", background: [] })
  const state = () => storage.get("session:s") as any
  return { commands, prompts, work, idle, state, main }
}

const tool = { type: "tool", name: "shell", state: { status: "completed", input: { command: "bun test" }, output: "12 pass" } }
const goals = JSON.stringify([{ goal: "trailing commas parse", check: "bun test parser" }, { goal: "README mentions it", check: "grep README" }])
const done = JSON.stringify({ verdict: "done", reason: "both met", remaining: [], evidence: [{ goal: 1, proof: "bun test parser: 12 pass" }, { goal: 2, proof: "README.md:40 trailing commas" }] })

async function armed(replies: Parameters<typeof start>[0]) {
  const run = await start(replies)
  await run.commands.get("loop").execute({ sessionID: "s", prompt: { text: "start" }, delivery: "queue" }).catch(() => undefined)
  return run
}

test("start splits the mission into goals and shows them", async () => {
  const run = await armed({ review: [], verify: [], goals, strategy: "{}" })
  expect(run.state().goals.map((goal: any) => goal.text)).toEqual(["trailing commas parse", "README mentions it"])
  expect(run.prompts.at(-1)!.text).toContain("1. [open] trailing commas parse")
  expect(Bridge.loopActive("s")).toBe(true)
  expect(Bridge.goals("s")).toHaveLength(2)
})

test("done is accepted only after the verifier confirms it", async () => {
  const run = await armed({
    review: [done, done],
    verify: ['{"verdict":"rejected","reason":"README has no mention","fix":"add a line to README"}', '{"verdict":"confirmed","reason":"ran both"}'],
    goals,
    strategy: "{}",
  })
  run.work(tool, { type: "text", text: "Done." })
  await run.idle()
  expect(run.state().status).toBe("active")
  expect(run.prompts.at(-1)!.text).toContain("add a line to README")
  expect(run.prompts.at(-1)!.text).toContain("verifier did not confirm")
  run.work(tool, { type: "text", text: "Added it." })
  await run.idle()
  expect(run.state().status).toBe("complete")
  expect(run.state().goals.every((goal: any) => goal.met)).toBe(true)
  expect(Bridge.loopActive("s")).toBe(false)
})

test("done without evidence for every goal continues", async () => {
  const run = await armed({ review: [JSON.stringify({ verdict: "done", reason: "looks fine", evidence: [{ goal: 1, proof: "bun test: 12 pass" }] })], verify: [], goals, strategy: "{}" })
  run.work(tool, { type: "text", text: "Done." })
  await run.idle()
  expect(run.state().status).toBe("active")
  expect(run.prompts.at(-1)!.text).toContain("Show evidence for: README mentions it")
})

test("a thinking-only ending is sent back before any review", async () => {
  const run = await armed({ review: [], verify: [], goals, strategy: "{}" })
  run.work({ type: "reasoning", text: "so..." })
  const before = run.prompts.length
  await run.idle()
  expect(run.prompts.length).toBe(before + 1)
  expect(run.prompts.at(-1)!.metadata).toEqual({ source: "harness" })
  expect(run.state().nudges).toBe(1)
})

test("the strategist stops a loop that waits on the user twice", async () => {
  const cont = '{"verdict":"continue","reason":"needs the key","instruction":"ask for it"}'
  const run = await armed({ review: [cont, cont], verify: [], goals, strategy: '{"hints":["ask"],"saturated":false,"waiting_on_user":"Which API key should I use?"}' })
  run.work({ type: "text", text: "I need a key." })
  await run.idle()
  expect(run.state().status).toBe("active")
  run.work({ type: "text", text: "Still need it." })
  await run.idle()
  expect(run.state().status).toBe("paused")
  expect(run.prompts.at(-1)!.text).toContain("Which API key should I use?")
})

test("resume keeps rounds and goals", async () => {
  const run = await armed({ review: ['{"verdict":"continue","reason":"r","instruction":"i"}'], verify: [], goals, strategy: "{}" })
  run.work(tool, { type: "text", text: "Working." })
  await run.idle()
  expect(run.state().rounds).toBe(1)
  await run.commands.get("loop").execute({ sessionID: "s", prompt: { text: "pause" } }).catch(() => undefined)
  run.main.push({ type: "assistant", content: [{ type: "tool", name: "shell", state: { status: "running", input: { command: "make deploy" } } }] })
  await run.commands.get("loop").execute({ sessionID: "s", prompt: { text: "resume" } }).catch(() => undefined)
  expect(run.state()).toMatchObject({ status: "active", rounds: 1 })
  expect(run.prompts.at(-1)!.text).toContain("did not finish")
  expect(run.prompts.at(-1)!.text).toContain("trailing commas parse")
})

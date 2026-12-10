import { expect, test } from "bun:test"
import { mkdtemp, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { Bridge } from "./bridge"
import { Compact } from "./compact"
import plugin from "./server"
import { Turns } from "./turns"

type Handler = (event: any) => Promise<void> | void

/** Runs the plugin's setup against a stand-in context and hands back its hooks, tools and commands. */
async function start(context: any[] = []) {
  const hooks = new Map<string, Handler>()
  const tools = new Map<string, any>()
  const commands = new Map<string, any>()
  const storage = new Map<string, unknown>()
  const prompts: { sessionID: string; text: string }[] = []
  const ctx = {
    storage: {
      get: async (key: string) => storage.get(key),
      set: async (key: string, value: unknown) => void storage.set(key, value),
      remove: async (key: string) => void storage.delete(key),
    },
    tool: {
      hook: async (name: string, handler: Handler) => void hooks.set(`tool.${name}`, handler),
      transform: async (fn: (editor: any) => void) => fn({ add: (tool: any) => tools.set(tool.name, tool) }),
    },
    session: {
      hook: async (name: string, handler: Handler) => void hooks.set(`session.${name}`, handler),
      context: async () => context,
      prompt: async (input: { sessionID: string; text: string }) => void prompts.push(input),
      get: async () => ({ model: { providerID: "deepseek", id: "flash" } }),
    },
    command: { transform: async (fn: (editor: any) => void) => fn({ add: (command: any) => commands.set(command.name, command) }) },
    model: { list: async () => ({ data: [{ providerID: "deepseek", id: "flash", limit: { context: 128_000 } }] }) },
    experimental: { generate: { text: async () => ({ text: "[]" }) } },
    event: { subscribe: () => ({ async *[Symbol.asyncIterator]() {} }) },
  }
  await plugin.setup(ctx as never)
  return { hooks, tools, commands, storage, prompts }
}

const shellCall = (sessionID: string, command: string, exit: number) => ({
  tool: "shell",
  sessionID,
  input: { command },
  status: "completed",
  result: { output: { exit, output: exit ? "error: boom" : "ok" }, content: [] },
})

test("tool results feed the record, the brief rides on the last user message", async () => {
  const run = await start()
  const sid = "s-brief"
  await run.hooks.get("tool.execute.after")!(shellCall(sid, "bun test", 1))
  expect(run.storage.get(`record:${sid}`)).toMatchObject({ step: 1 })
  const messages: any[] = [{ role: "user", content: [{ type: "text", text: "fix the tests" }] }]
  await run.hooks.get("session.context")!({ sessionID: sid, messages, model: { providerID: "deepseek", id: "flash" } })
  const note = messages[0].content.at(-1).text as string
  expect(note).toStartWith("<harness_note>")
  expect(note).toContain("tests `bun test`: FAILED (exit 1)")
  expect(messages).toHaveLength(1)
  const lookup = await run.tools.get("task_record").execute({ query: "bun" }, { sessionID: sid })
  expect(lookup.content).toContain("check:tests:bun test")
})

test("the fourth identical failure is refused before it runs", async () => {
  const run = await start()
  const sid = "s-guard"
  const failing = { tool: "read", sessionID: sid, input: { path: "/nope" }, status: "error", error: "ENOENT: no such file" }
  for (let i = 0; i < 3; i++) {
    await run.hooks.get("tool.execute.before")!({ tool: "read", sessionID: sid, input: { path: "/nope" } })
    await run.hooks.get("tool.execute.after")!(failing)
  }
  expect(run.hooks.get("tool.execute.before")!({ tool: "read", sessionID: sid, input: { path: "/nope" } })).rejects.toThrow("failed 3 times")
})

test("an unchanged re-read is answered with a notice once", async () => {
  const run = await start()
  const sid = "s-read"
  const dir = await mkdtemp(path.join(tmpdir(), "harness-"))
  const file = path.join(dir, "a.ts")
  await writeFile(file, "export const a = 1\n")
  const read = () => ({ tool: "read", sessionID: sid, input: { path: file }, status: "completed", result: { output: {}, content: [{ type: "text", text: "1: export const a = 1" }] } })
  const first = read()
  await run.hooks.get("tool.execute.after")!(first)
  expect(first.result.content[0]!.text).toContain("export const a")
  const second = read()
  await run.hooks.get("tool.execute.after")!(second)
  expect(JSON.stringify(second.result.content)).toContain("has not changed")
  const third = read()
  await run.hooks.get("tool.execute.after")!(third)
  expect(third.result.content[0]!.text).toContain("export const a")
})

test("idle nudges a thinking-only ending, but not while a loop runs", async () => {
  const context = [
    { type: "user", id: "u1", text: "do it" },
    { type: "assistant", content: [{ type: "reasoning", text: "hmm" }] },
  ]
  const run = await start(context)
  await run.hooks.get("session.experimental.idle")!({ sessionID: "s-idle", background: [] })
  expect(run.prompts.map((item) => item.text)).toEqual([Turns.THINKING_ONLY])
  Bridge.setLoopActive("s-loop", true)
  await run.hooks.get("session.experimental.idle")!({ sessionID: "s-loop", background: [] })
  expect(run.prompts).toHaveLength(1)
  Bridge.setLoopActive("s-loop", false)
})

test("old reads are cleared from what is sent", async () => {
  const run = await start()
  const messages: any[] = [
    { role: "tool", content: Array.from({ length: 15 }, (_, i) => ({ type: "tool-result", id: `r${i}`, name: "read", result: { type: "text", value: `body ${i}` } })) },
    { role: "user", content: [{ type: "text", text: "next" }] },
  ]
  await run.hooks.get("session.context")!({ sessionID: "s-compact", messages, model: { providerID: "deepseek", id: "flash" } })
  expect(messages[0].content[0].result.value).toBe(Compact.CLEARED)
  expect(messages[0].content[14].result.value).toBe("body 14")
})

test("/lessons forget withdraws a lesson", async () => {
  const run = await start()
  run.storage.set("lessons", [{ id: "abc", cue: "c", action: "a", evidence: "k", at: 1 }])
  const forget = run.commands.get("lessons").execute({ sessionID: "s", prompt: { text: "forget abc" } })
  expect(forget).rejects.toThrow("withdrawn")
  await forget.catch(() => undefined)
  expect((run.storage.get("lessons") as any[])[0].withdrawn).toBe(true)
})

test("a shell command exiting non-zero the same way three times is refused", async () => {
  const run = await start()
  const sid = "s-exit"
  for (let i = 0; i < 3; i++) {
    await run.hooks.get("tool.execute.before")!({ tool: "shell", sessionID: sid, input: { command: "npm run build" } })
    await run.hooks.get("tool.execute.after")!({ ...shellCall(sid, "npm run build", 1), result: { output: { exit: 1, output: `npm error Missing script: "build" (log ${i})` }, content: [] } })
  }
  expect(run.hooks.get("tool.execute.before")!({ tool: "shell", sessionID: sid, input: { command: "npm run build" } })).rejects.toThrow("failed 3 times")
  // Exit 0 is a success and clears it.
  await run.hooks.get("tool.execute.after")!(shellCall(sid, "npm run build", 0))
  expect(await run.hooks.get("tool.execute.before")!({ tool: "shell", sessionID: sid, input: { command: "npm run build" } })).toBeUndefined()
})

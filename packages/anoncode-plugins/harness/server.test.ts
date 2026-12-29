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
  const interrupts: string[] = []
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
      interrupt: async (input: { sessionID: string }) => void interrupts.push(input.sessionID),
      get: async () => ({ model: { providerID: "deepseek", id: "flash" } }),
    },
    command: { transform: async (fn: (editor: any) => void) => fn({ add: (command: any) => commands.set(command.name, command) }) },
    model: { list: async () => ({ data: [{ providerID: "deepseek", id: "flash", limit: { context: 128_000 } }] }) },
    experimental: { generate: { text: async () => ({ text: "[]" }) } },
    event: { subscribe: () => ({ async *[Symbol.asyncIterator]() {} }) },
  }
  await plugin.setup(ctx as never)
  return { hooks, tools, commands, storage, prompts, interrupts }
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

test("a read cut short says how long the file is and to search it", async () => {
  const run = await start()
  const dir = await mkdtemp(path.join(tmpdir(), "harness-"))
  const file = path.join(dir, "big.log")
  await writeFile(file, Array.from({ length: 4_000 }, (_, i) => `line ${i}`).join("\n"))
  const read = { tool: "read", sessionID: "s-big", input: { path: file }, status: "completed", result: { output: { truncated: true }, content: [{ type: "text", text: "Read file big.log, lines 1-828\n1: line 0" }] } }
  await run.hooks.get("tool.execute.after")!(read)
  const said = JSON.stringify(read.result.content)
  expect(said).toContain("lines 1-828")
  expect(said).toContain("the file has 4,000 lines")
  expect(said).toContain("grep -n")
  // A whole read gets no note.
  const whole = { ...read, sessionID: "s-big2", result: { output: { truncated: false }, content: [{ type: "text", text: "1: line 0" }] } }
  await run.hooks.get("tool.execute.after")!(whole)
  expect(whole.result.content).toHaveLength(1)
})

test("a turn that says it can't touch the files, without trying, is sent back once", async () => {
  const context = [
    { type: "user", id: "u1", text: "fix the tests" },
    { type: "assistant", content: [{ type: "text", text: "I'm sorry, but I don't have the capability to directly access or modify the code. Could you paste the errors?" }] },
  ]
  const run = await start(context)
  await run.hooks.get("session.experimental.idle")!({ sessionID: "s-refuse", background: [] })
  await run.hooks.get("session.experimental.idle")!({ sessionID: "s-refuse", background: [] })
  expect(run.prompts.map((item) => item.text)).toEqual([Turns.CAN_ACT])
})

test("three refused calls in a row stop the turn, with the reason left for the loop", async () => {
  const run = await start()
  const sid = "s-stuck"
  const failing = { tool: "edit", sessionID: sid, input: { path: "a.js", oldString: "x", newString: "y" }, status: "error", error: "oldString not found" }
  for (let i = 0; i < 3; i++) {
    await run.hooks.get("tool.execute.before")!(failing)
    await run.hooks.get("tool.execute.after")!(failing)
  }
  const refuse = async () => {
    const thrown = await Promise.resolve(run.hooks.get("tool.execute.before")!(failing)).then(() => undefined, (error: Error) => error.message)
    await run.hooks.get("tool.execute.after")!({ ...failing, error: thrown })
    return thrown
  }
  expect(await refuse()).toStartWith("Refused:")
  expect(await refuse()).toStartWith("Refused:")
  expect(run.interrupts).toEqual([])
  expect(await refuse()).toContain(Turns.STUCK)
  await Bun.sleep(5)
  expect(run.interrupts).toEqual([sid])
  expect(Bridge.takeStuck(sid)).toBe(Turns.STUCK)
  // A call that goes through starts the count again.
  await run.hooks.get("tool.execute.before")!({ tool: "read", sessionID: sid, input: { path: "b.js" } })
  expect(await refuse()).not.toContain(Turns.STUCK)
})

test("open todos are brought up once per state of the list, and never an old list's", async () => {
  const context: any[] = [
    { type: "user", id: "u1", text: "fix the leg" },
    { type: "assistant", content: [{ type: "tool", name: "edit", state: { status: "completed" } }, { type: "text", text: "Done with the first part." }] },
  ]
  const run = await start(context)
  const sid = "s-todo"
  const old = (content: string, step: number) => ({ key: `todo:${content}`, kind: "todo", text: `[pending] ${content}`, step, ok: false })
  run.storage.set(`record:${sid}`, { step: 9, facts: [old("old wording", 3), old("new wording", 9)] })
  const idle = async (turn: string) => {
    context[0].id = turn
    await run.hooks.get("session.experimental.idle")!({ sessionID: sid, background: [] })
  }
  const write = (todos: { content: string; status: string }[]) =>
    run.hooks.get("tool.execute.after")!({ tool: "todowrite", sessionID: sid, input: { todos }, status: "completed", result: { output: { todos }, content: [] } })
  await idle("u1")
  expect(run.prompts.map((item) => item.text)).toEqual([Turns.OPEN_WORK(["[pending] new wording"])])
  await idle("u2")
  expect(run.prompts).toHaveLength(1)
  await write([{ content: "paint it", status: "in_progress" }])
  await idle("u3")
  expect(run.prompts.map((item) => item.text).slice(1)).toEqual([Turns.OPEN_WORK(["[in_progress] paint it"])])
  await write([])
  await idle("u4")
  expect(run.prompts).toHaveLength(2)
})

test("a note the agent saves is sent in another chat and can be forgotten", async () => {
  const run = await start()
  const notes = run.tools.get("notes")
  const saved = await Promise.all([
    notes.execute({ action: "save", title: "Water shader", text: "It needs GLSL 330." }, { sessionID: "s-notes-1" }),
    notes.execute({ action: "save", title: "Release", text: "Tag after the build." }, { sessionID: "s-notes-2" }),
  ])
  expect(saved.map((item: any) => item.content)).toEqual(['Saved the note "Water shader".', 'Saved the note "Release".'])
  const messages: any[] = [{ role: "user", content: [{ type: "text", text: "fix the water shader" }] }]
  await run.hooks.get("session.context")!({ sessionID: "s-notes-3", messages, model: { providerID: "deepseek", id: "flash" } })
  expect(messages[0].content.at(-1).text).toContain("GLSL 330")
  expect((await notes.execute({ action: "search", query: "tag" }, { sessionID: "s" })).content).toContain("Release")
  const forget = run.commands.get("notes").execute({ sessionID: "s", prompt: { text: "forget release" } })
  await expect(forget).rejects.toThrow("Removed")
  expect((run.storage.get("notes") as any[]).map((note) => note.title)).toEqual(["Water shader"])
})

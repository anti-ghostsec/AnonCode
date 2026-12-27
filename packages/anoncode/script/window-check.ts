// Drives the real window with a scripted run and a stand-in model: a chat that runs commands, asks first and waits for a
// background command. `bun script/window-check.ts <app built with --features selftest> <out>`
import { mkdtempSync, mkdirSync, readFileSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"

const app = path.resolve(process.argv[2] ?? "")
const out = path.resolve(process.argv[3] ?? "window-check")
mkdirSync(out, { recursive: true })

type Message = { role: string; content?: string | { text?: string }[] }
const text = (message?: Message) =>
  typeof message?.content === "string" ? message.content : (message?.content ?? []).map((part) => part.text ?? "").join(" ")

const commands: Record<string, object> = {
  "make a file": { command: 'printf "one\\ntwo\\n" > made.txt && wc -l < made.txt && uname -s' },
  "run it in the background": { command: "sleep 9; echo background-done", background: true },
}
const seen: string[] = []

const model = Bun.serve({
  port: 1234,
  hostname: "127.0.0.1",
  async fetch(request) {
    // LM Studio's own model list, which the agent reads.
    if (request.method === "GET")
      return Response.json({
        models: [
          { type: "llm", key: "fake", display_name: "Fake", loaded_instances: [], max_context_length: 32000, capabilities: { vision: false, trained_for_tool_use: true } },
        ],
        data: [{ id: "fake", object: "model" }],
      })
    const body = (await request.json()) as { messages: Message[]; tools?: { function: { name: string } }[]; stream?: boolean }
    const messages = body.messages.filter((message) => message.role !== "system")
    const last = messages.at(-1)
    const agent = body.tools?.some((tool) => tool.function.name === "shell")
    // AnonCode adds its own note after a command's result, so the result isn't always last.
    if (agent) seen.push(...messages.slice(-2).map((message) => `${message.role}: ${text(message)}`))
    const command = last?.role === "user" ? Object.entries(commands).find(([ask]) => text(last).includes(ask))?.[1] : undefined
    const delta =
      agent && command
        ? { role: "assistant", tool_calls: [{ index: 0, id: `call_${messages.length}`, type: "function", function: { name: "shell", arguments: JSON.stringify({ ...command, description: "check" }) } }] }
        : { role: "assistant", content: agent ? "Noted." : "Title" }
    const finish = agent && command ? "tool_calls" : "stop"
    const usage = { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 }
    const base = { id: "x", created: 0, model: "fake" }
    if (!body.stream) return Response.json({ ...base, object: "chat.completion", choices: [{ index: 0, message: delta, finish_reason: finish }], usage })
    const chunks = [{ choices: [{ index: 0, delta }] }, { choices: [{ index: 0, delta: {}, finish_reason: finish }], usage }]
    return new Response(chunks.map((chunk) => `data: ${JSON.stringify({ ...base, object: "chat.completion.chunk", ...chunk })}\n\n`).join("") + "data: [DONE]\n\n", {
      headers: { "content-type": "text/event-stream" },
    })
  },
})

const steps = [
  "login pw12345678",
  "set sandbox off",
  "set approvals ask",
  "create demo",
  "open",
  "provider lmstudio NOPE",
  "model lmstudio fake",
  "sleep 6",
  "say make a file",
  "allow once",
  "sleep 6",
  `snap ${path.join(out, "1-command.ppm")}`,
  "say run it in the background",
  "allow once",
  "sleep 4",
  `snap ${path.join(out, "2-background.ppm")}`,
  "sleep 13",
  `snap ${path.join(out, "3-woken.ppm")}`,
  "settings",
  "sleep 1",
  `snap ${path.join(out, "4-settings.ppm")}`,
  "quit",
]
const home = mkdtempSync(path.join(tmpdir(), "anoncode-check-"))
const log = path.join(out, "window.log")
const run = Bun.spawn([app], {
  env: { ...process.env, ANONCODE_HOME: home, ANONCODE_SELFTEST: steps.join("\n") },
  stdout: "ignore",
  stderr: Bun.file(log),
  // The first start also installs the agent's dependencies.
  timeout: Number(process.env.WINDOW_CHECK_MS ?? 240_000),
})
const code = await run.exited
await model.stop(true)

console.log([...new Set(readFileSync(log, "utf8").split("\n"))].join("\n"))
console.log(seen.map((line) => line.replaceAll("\n", " ").slice(0, 300)).join("\n"))
const wants: [string, boolean][] = [
  ["the window closed by itself", code === 0],
  ["the command ran", seen.some((line) => line.startsWith("tool:") && /\b2\b/.test(line))],
  ["the chat was woken by the background command", seen.some((line) => line.startsWith("user:") && line.includes("background-done"))],
]
for (const [what, ok] of wants) console.log(`${ok ? "ok" : "FAILED"}: ${what}`)
process.exit(wants.every(([, ok]) => ok) ? 0 : 1)

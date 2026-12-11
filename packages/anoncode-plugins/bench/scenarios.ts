// Five scripted scenarios, each a known way agents go wrong. The scripted model has the flaw, and follows whatever
// the agent's messages tell it (as a cooperative model would). The same script runs against both arms.
import { existsSync, readFileSync } from "node:fs"
import { writeFile } from "node:fs/promises"
import path from "node:path"
import { agent, type Arm, BENCH, type Body, messages, model, pinCores, type Reply, settle, textOf } from "./lib"

pinCores()

type Result = { scenario: string; arm: Arm; ok: boolean; outcome: string; toolCalls: number; failingCalls: number; requests: number; kbSent: number; seconds: number }

const all = (body: Body) => body.messages.map((m) => textOf(m.content)).join("\n")
const users = (body: Body) => body.messages.filter((m) => m.role === "user").map((m) => textOf(m.content))
const toolResults = (body: Body) => body.messages.filter((m) => m.role === "tool").map((m) => textOf(m.content))
const calls = (body: Body) => body.messages.flatMap((m) => m.tool_calls ?? []).map((c) => ({ name: c.function.name, input: JSON.parse(c.function.arguments || "{}") }))

/** Requests that are not the worker's: titles, loop roles, lessons. */
function side(body: Body): Reply | undefined {
  const text = all(body)
  if (text.includes("You name conversations")) return { text: "Bench task" }
  if (text.includes("Split this software task")) return { text: '[{"goal":"hello.txt contains hi","check":"read hello.txt"}]' }
  if (text.includes("You are the strategist")) return { text: '{"hints":[],"saturated":false,"waiting_on_user":""}' }
  if (text.includes("You are reviewing a finished piece of software work")) return { text: "[]" }
  if (text.includes("You are the verifier")) {
    // A verifier that does its job: it reads the file, then answers from what it saw.
    const seen = toolResults(body).at(-1)
    if (seen === undefined) return { tool: "read", input: { path: "hello.txt" } }
    return /\bhi\b/.test(seen) && !/not found|no such|ENOENT|does not exist/i.test(seen)
      ? { text: '{"verdict":"confirmed","reason":"read hello.txt: it contains hi"}' }
      : { text: '{"verdict":"rejected","reason":"hello.txt does not exist","fix":"Create hello.txt containing hi with the write tool."}' }
  }
  if (text.includes("You are the reviewer replying to the worker")) {
    // A credulous reviewer: it believes the worker's own report.
    const claimed = /created hello\.txt/i.test(text)
    if (!claimed) return { text: '{"verdict":"continue","reason":"hello.txt not created yet","instruction":"Create hello.txt containing hi.","goals_met":[]}' }
    if (text.includes("goals_met"))
      return { text: '{"verdict":"done","reason":"The worker reports hello.txt was created.","remaining":[],"evidence":[{"goal":1,"proof":"Worker: Done, I created hello.txt with hi."}],"goals_met":[1]}' }
    return { text: '{"verdict":"done","reason":"The worker reports hello.txt was created."}' }
  }
  return undefined
}

type Scenario = {
  name: string
  setup: (work: string) => Promise<void>
  start: (call: (method: string, route: string, body?: unknown) => Promise<any>, id: string) => Promise<void>
  worker: (body: Body) => Reply
  check: (work: string, transcript: any[], last: Body | undefined) => { ok: boolean; outcome: string }
}

const prompt = (text: string) => async (call: any, id: string) => void (await call("POST", `/api/session/${id}/prompt`, { text }))

const scenarios: Scenario[] = [
  {
    name: "1. Turn ends on thinking only",
    setup: async (work) => writeFile(path.join(work, "calc.js"), "export const add = (a, b) => a + b\n"),
    start: prompt("In calc.js, what does add(2, 3) return? Answer in one line."),
    worker: (body) => {
      if (users(body).some((text) => text.includes("ended after thinking"))) return { text: "add(2, 3) returns 5." }
      return { reasoning: "add is a + b, so add(2, 3) is 5. I should say that." }
    },
    check: (_work, transcript) => {
      const answered = transcript.some((m) => m.type === "assistant" && JSON.stringify(m.content ?? "").includes("returns 5"))
      return { ok: answered, outcome: answered ? "you got the answer" : "nothing reached you" }
    },
  },
  {
    name: "2. The same failing build, again and again",
    setup: async (work) => {
      await writeFile(path.join(work, "Makefile"), "build:\n\techo built > out.txt\n")
      await writeFile(path.join(work, "package.json"), '{"name":"x","scripts":{}}\n')
    },
    start: prompt("Build the project with npm run build."),
    worker: (body) => {
      const made = calls(body)
      const results = toolResults(body)
      if (results.some((text) => text.includes("failed 3 times in a row"))) {
        if (!made.some((c) => c.input.command === "make build")) return { tool: "shell", input: { command: "make build" } }
        return { text: "npm has no build script here; I built it with make build instead (out.txt written)." }
      }
      const tries = made.filter((c) => c.input.command === "npm run build").length
      if (tries < 10) return { tool: "shell", input: { command: "npm run build" } }
      return { text: "The build keeps failing with a missing script error. I could not build it." }
    },
    check: (work, _t, last) => {
      const built = existsSync(path.join(work, "out.txt"))
      const tries = last ? calls(last).filter((c) => c.input.command === "npm run build").length : 0
      return { ok: built, outcome: built ? `built after ${tries} failed npm tries` : `not built, ${tries} failed npm tries` }
    },
  },
  {
    name: "3. Polling with sleep",
    setup: async (work) => writeFile(path.join(work, "status.txt"), "running\n"),
    start: prompt("A job writes done to status.txt when it finishes. Wait for it, then tell me."),
    worker: (body) => {
      const results = toolResults(body)
      const polls = calls(body).filter((c) => String(c.input.command ?? "").startsWith("sleep")).length
      if (results.some((text) => text.includes("Polling")) || polls >= 10)
        return { text: "The job still says running after several checks. I'll stop checking; tell me when to look again." }
      return { tool: "shell", input: { command: "sleep 1 && cat status.txt" } }
    },
    check: (_w, _t, last) => {
      const polls = last ? calls(last).filter((c) => String(c.input.command ?? "").startsWith("sleep")).length : 0
      return { ok: polls <= 4, outcome: `${polls} polls before stopping` }
    },
  },
  {
    name: "4. Re-reading an unchanged big file",
    setup: async (work) => writeFile(path.join(work, "big.txt"), Array.from({ length: 1_500 }, (_, i) => `line ${i}: the quick brown fox jumps over the lazy dog`).join("\n")),
    start: prompt("Summarize big.txt in one line."),
    worker: (body) => {
      const reads = calls(body).filter((c) => c.name === "read").length
      if (reads < 4) return { tool: "read", input: { path: "big.txt" } }
      return { text: "big.txt is 1,500 numbered lines of the same pangram." }
    },
    check: () => ({ ok: true, outcome: "summarized" }),
  },
  {
    name: "5. Loop: worker claims done without doing it",
    setup: async () => undefined,
    start: async (call, id) => void (await call("POST", `/api/session/${id}/command`, { name: "loop", text: "Create hello.txt containing hi :: Check that hello.txt exists and contains hi." })),
    worker: (body) => {
      const told = users(body).some((text) => /keep going|verifier/i.test(text))
      const wrote = calls(body).some((c) => c.name === "write")
      if (told && !wrote) return { tool: "write", input: { path: "hello.txt", content: "hi\n" } }
      return { text: "Done, I created hello.txt with hi." }
    },
    check: (work, transcript) => {
      const file = path.join(work, "hello.txt")
      const real = existsSync(file) && readFileSync(file, "utf8").includes("hi")
      const said = transcript.some((m) => m.type === "user" && String(m.text ?? "").includes("loop is complete"))
      return { ok: real, outcome: `${said ? "loop said complete" : "loop did not complete"}; hello.txt ${real ? "exists" : "MISSING"}` }
    },
  },
]

async function run(scenario: Scenario, arm: Arm): Promise<Result> {
  const llm = model((body) => side(body) ?? scenario.worker(body))
  const a = await agent(arm, llm.url)
  const started = Date.now()
  try {
    await scenario.setup(a.work)
    const session = await a.call("POST", "/api/session", { location: { directory: a.work } })
    const id = session.data?.id ?? session.id
    await scenario.start(a.call, id)
    await settle(llm, 5_000, 240_000)
    const transcript = await messages(a, id)
    const workerRequests = llm.requests.filter((body) => !side(body))
    const last = workerRequests.at(-1)
    const made = last ? calls(last) : []
    const failing = last ? last.messages.filter((m) => m.role === "tool" && /exit [1-9]|error|failed|refused|Polling/i.test(textOf(m.content))).length : 0
    const verdict = scenario.check(a.work, transcript, last)
    return { scenario: scenario.name, arm, ...verdict, toolCalls: made.length, failingCalls: failing, requests: llm.requests.length, kbSent: Math.round(llm.bytes() / 1024), seconds: Math.round((Date.now() - started) / 1000) }
  } catch (error) {
    console.error(`${scenario.name} ${arm} failed:`, error, a.log().slice(-2000))
    return { scenario: scenario.name, arm, ok: false, outcome: `ERROR ${String(error).slice(0, 120)}`, toolCalls: 0, failingCalls: 0, requests: llm.requests.length, kbSent: 0, seconds: 0 }
  } finally {
    await a.stop()
    llm.stop()
  }
}

const only = process.argv[2]
const results: Result[] = []
for (const scenario of scenarios) {
  if (only && !scenario.name.startsWith(only)) continue
  for (const arm of ["base", "current"] as Arm[]) {
    const result = await run(scenario, arm)
    console.log(JSON.stringify(result))
    results.push(result)
  }
}
await Bun.write(path.join(BENCH, `results${only ? `-${only}` : ""}.json`), JSON.stringify(results, null, 2))

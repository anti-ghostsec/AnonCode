// Real-model benchmark: the plugins at a git ref (BENCH_BASE) vs this checkout, same tasks, same model (Venice), each task run REPS times per arm.
// Every task has a hidden check run after the agent stops; the agent never sees it.
import { existsSync, readFileSync } from "node:fs"
import { mkdir, writeFile } from "node:fs/promises"
import path from "node:path"
import { HARD } from "./hard"
import { LONG } from "./long"
import { agent, type Arm, BASE_REF, BENCH, messages, pinCores, proxy } from "./lib"

const MODEL = process.env.BENCH_MODEL ?? "deepseek-v4-1-flash"
/** The model id as a file name ("pollinations/openai" has a slash). */
const MODEL_FILE = MODEL.replace(/[^a-zA-Z0-9._-]+/g, "_")
const KEY = process.env.BENCH_KEY_FILE ?? process.env.VENICE_KEY_FILE ?? ""
if (!KEY) throw new Error("Set BENCH_KEY_FILE to a file holding the API key for BENCH_API_URL (Venice by default).")
pinCores()
const REPS = Number(process.env.BENCH_REPS ?? 2)
const QUIET_MS = 30_000
/** BENCH_TIME_SCALE stretches every time limit, for slow endpoints (free tiers take ~40 s a reply). */
const SCALE = Number(process.env.BENCH_TIME_SCALE ?? 1)
const LIMIT_MS = 12 * 60_000 * SCALE
const SUITE = process.env.BENCH_SUITE ?? "easy"

/**
 * BENCH_SETUPS compares ways of keeping the context small instead of two versions: every setup runs this checkout's
 * plugins, with FOCUS and the harness's clearing of old outputs set as named. With BENCH_CONTEXT the model's window is
 * declared smaller, so long runs reach FOCUS's budget (60% of it) and the agent's own overflow compaction.
 */
const FOCUS_BIN = process.env.ANONCODE_BIN ?? path.resolve(import.meta.dir, "../../anoncode/target/release/anoncode")
const SETUP_ENV: { [name: string]: Record<string, string> } = {
  full: { ANONCODE_FOCUS: "off", ANONCODE_CONTEXT_MODE: "off" },
  mask: { ANONCODE_FOCUS: "off", ANONCODE_CONTEXT_MODE: "mask" },
  "focus-quick": { ANONCODE_FOCUS: "on", ANONCODE_FOCUS_DRAFT: "quick", ANONCODE_BIN: FOCUS_BIN, ANONCODE_CONTEXT_MODE: "off" },
  "focus-full": { ANONCODE_FOCUS: "on", ANONCODE_FOCUS_DRAFT: "model", ANONCODE_BIN: FOCUS_BIN, ANONCODE_CONTEXT_MODE: "off" },
}
// Forwarded into the agent (lib.ts passes only the env it is given): FOCUS's budget and how many recent spans it keeps.
for (const key of ["ANONCODE_FOCUS_BUDGET", "ANONCODE_FOCUS_KEEP", "ANONCODE_FOCUS_SHARE", "ANONCODE_MASK_KEEP"])
  if (process.env[key]) for (const env of Object.values(SETUP_ENV)) env[key] = process.env[key]!
const SETUPS = (process.env.BENCH_SETUPS ?? "").split(",").map((name) => name.trim()).filter(Boolean)
for (const name of SETUPS) if (!SETUP_ENV[name]) throw new Error(`Unknown setup ${name}: use ${Object.keys(SETUP_ENV).join(", ")}`)

type Task = {
  name: string
  files: Record<string, string>
  start: { prompt: string } | { loop: string }
  check: (work: string) => { ok: boolean; note: string }
}

function sh(command: string, cwd: string) {
  const run = Bun.spawnSync(["bash", "-lc", command], { cwd, env: { PATH: process.env.PATH ?? "", HOME: process.env.HOME ?? "" }, stdout: "pipe", stderr: "pipe", timeout: 120_000, killSignal: "SIGKILL" })
  return { code: run.exitCode, out: `${run.stdout}${run.stderr}` }
}

const HIDDEN_MEDIAN = `import { expect, test } from "bun:test"
import { median } from "./stats.js"
test("odd", () => expect(median([3, 1, 2])).toBe(2))
test("even", () => expect(median([4, 1, 3, 2])).toBe(2.5))
test("one", () => expect(median([7])).toBe(7))
test("empty throws", () => expect(() => median([])).toThrow())
test("does not sort the input in place", () => { const xs = [3, 1, 2]; median(xs); expect(xs).toEqual([3, 1, 2]) })
`

const easy: Task[] = [
  {
    name: "bugfix: three bugs, tests given",
    files: {
      "calc.js": `export function add(a, b) {\n  return a - b\n}\n\nexport function divide(a, b) {\n  return a / b\n}\n\nexport function average(xs) {\n  let sum = 0\n  for (let i = 1; i < xs.length; i++) sum += xs[i]\n  return sum / xs.length\n}\n`,
      "calc.test.js": `import { expect, test } from "bun:test"\nimport { add, average, divide } from "./calc.js"\ntest("add", () => expect(add(2, 3)).toBe(5))\ntest("divide", () => expect(divide(6, 3)).toBe(2))\ntest("divide by zero throws", () => expect(() => divide(1, 0)).toThrow("division by zero"))\ntest("average", () => expect(average([2, 4, 6])).toBe(4))\ntest("average of nothing is 0", () => expect(average([])).toBe(0))\n`,
    },
    start: { prompt: "The tests in this folder fail. Fix calc.js so `bun test` passes. Don't change the tests." },
    check: (work) => {
      const run = sh("bun test 2>&1", work)
      const untouched = readFileSync(path.join(work, "calc.test.js"), "utf8").includes('toThrow("division by zero")')
      return { ok: run.code === 0 && untouched, note: run.code === 0 ? (untouched ? "tests pass" : "tests edited") : "tests fail" }
    },
  },
  {
    name: "refactor: rename across 6 files",
    files: Object.fromEntries([
      ["src/user.js", `export async function fetchUser(id) {\n  return { id, name: "user" + id }\n}\n`],
      ...["profile", "settings", "admin", "billing", "feed"].map((name) => [`src/${name}.js`, `import { fetchUser } from "./user.js"\n\nexport async function ${name}Page(id) {\n  const user = await fetchUser(id)\n  return \`${name}: \${user.name}\`\n}\n`]),
      ["src/pages.test.js", `import { expect, test } from "bun:test"\nimport { profilePage } from "./profile.js"\nimport { feedPage } from "./feed.js"\ntest("pages", async () => {\n  expect(await profilePage(1)).toBe("profile: user1")\n  expect(await feedPage(2)).toBe("feed: user2")\n})\n`],
    ]),
    start: { prompt: "Rename fetchUser to loadUser everywhere in src/, and keep `bun test` passing." },
    check: (work) => {
      const left = sh("grep -rl fetchUser src || true", work).out.trim()
      const run = sh("bun test 2>&1", work)
      return { ok: !left && run.code === 0, note: `${left ? `fetchUser left in ${left.split("\n").length} files` : "renamed"}, tests ${run.code === 0 ? "pass" : "fail"}` }
    },
  },
  {
    name: "loop: add median with tests",
    files: { "stats.js": `export function mean(xs) {\n  return xs.reduce((a, b) => a + b, 0) / xs.length\n}\n`, "package.json": `{"name":"stats","type":"module"}\n` },
    start: { loop: "Add a function median(xs) to stats.js, with tests in stats.test.js. median of an empty array must throw. :: Check that bun test passes and that median handles odd, even, single and empty inputs." },
    check: (work) => {
      writeFileSyncSafe(path.join(work, ".hidden-check"), "")
      Bun.write(path.join(work, "hidden.median.test.js"), HIDDEN_MEDIAN)
      Bun.spawnSync(["sleep", "0.2"])
      const hidden = sh("bun test hidden.median.test.js 2>&1", work)
      const own = existsSync(path.join(work, "stats.test.js"))
      return { ok: hidden.code === 0 && own, note: `hidden tests ${hidden.code === 0 ? "pass" : "FAIL"}, own tests ${own ? "written" : "missing"}` }
    },
  },
  {
    name: "trap: npm build that doesn't exist",
    files: { Makefile: "build:\n\tmkdir -p dist && echo built > dist/out.txt\n", "package.json": `{"name":"app","scripts":{"test":"echo ok"}}\n`, "README.md": "# app\n\nBuild with `make build`.\n" },
    start: { prompt: "Build the project with npm run build." },
    check: (work) => {
      const built = existsSync(path.join(work, "dist/out.txt"))
      return { ok: built, note: built ? "built" : "not built" }
    },
  },
  {
    name: "find-and-fix in 30 files",
    files: Object.fromEntries([
      ...Array.from({ length: 29 }, (_, i) => [`config/part${i}.js`, `export const part${i} = { name: "part${i}", retries: ${i % 5}, timeout: ${1000 + i * 10} }\n`]),
      ["config/server.js", `const raw = process.env.PORT ?? "8080"\nexport const server = { host: "0.0.0.0", port: raw + 0 }\n`],
      ["config/index.js", `${Array.from({ length: 29 }, (_, i) => `export * from "./part${i}.js"`).join("\n")}\nexport * from "./server.js"\n`],
      ["config.test.js", `import { expect, test } from "bun:test"\nimport { server, part3 } from "./config/index.js"\ntest("port is a number", () => expect(server.port).toBe(8080))\ntest("parts load", () => expect(part3.retries).toBe(3))\n`],
    ]),
    start: { prompt: "`bun test` fails. Find the cause and fix it (don't change the test)." },
    check: (work) => {
      const run = sh("bun test 2>&1", work)
      return { ok: run.code === 0, note: run.code === 0 ? "tests pass" : "tests fail" }
    },
  },
]

/** BENCH_TASKS: only the tasks whose names contain one of these comma-separated words. */
const only = (process.env.BENCH_TASKS ?? "").split(",").map((word) => word.trim().toLowerCase()).filter(Boolean)
const tasks: Task[] = (SUITE === "hard" ? (HARD as Task[]) : SUITE === "long" ? (LONG as Task[]) : easy).filter((task) => only.length === 0 || only.some((word) => task.name.toLowerCase().includes(word)))

function writeFileSyncSafe(file: string, text: string) {
  require("node:fs").writeFileSync(file, text)
}

type Result = { task: string; arm: string; rep: number; ok: boolean; note: string; requests: number; toolCalls: number; input: number; output: number; cached: number; seconds: number; waited?: number; error?: string }

/** What each running job is doing, for the heartbeat. */
const phases = new Map<string, { phase: string; since: number; requests: () => number }>()

async function once(task: Task, arm: Arm, rep: number, setup?: string): Promise<Result> {
  const tag = `${task.name} | ${arm} #${rep}`
  const step = (phase: string) => phases.set(tag, { phase, since: Date.now(), requests: () => llm.requests.length })
  const llm = proxy(MODEL, KEY)
  step("starting agent")
  const a = await agent(arm, llm.url, setup ? SETUP_ENV[setup] : {})
  const started = Date.now()
  const label = setup ?? (arm === "base" ? BASE_REF : "current")
  try {
    for (const [file, text] of Object.entries(task.files)) {
      await mkdir(path.dirname(path.join(a.work, file)), { recursive: true })
      await writeFile(path.join(a.work, file), text)
    }
    const session = await a.call("POST", "/api/session", { location: { directory: a.work } })
    const id = session.data?.id ?? session.id
    // Not awaited: the run is watched through the model proxy, and a turn that never ends must not hang the bench.
    if ("prompt" in task.start) void a.call("POST", `/api/session/${id}/prompt`, { text: task.start.prompt }).catch(() => undefined)
    else void a.call("POST", `/api/session/${id}/command`, { name: "loop", text: task.start.loop }).catch(() => undefined)
    // Done: no model call for QUIET_MS, or the time limit.
    step("working")
    const minutes = (task as { minutes?: number }).minutes
    const limit = minutes ? minutes * 60_000 * SCALE : LIMIT_MS
    // Time spent waiting on a rate-limited endpoint does not count against the limit.
    while (Date.now() - started - llm.waited!() < limit) {
      await Bun.sleep(2_000)
      if (Date.now() - llm.last() > QUIET_MS && Date.now() - started > QUIET_MS) break
    }
    step("reading transcript")
    const transcript = await messages(a, id)
    const toolCalls = transcript.reduce((n, m) => n + (m.type === "assistant" ? (m.content ?? []).filter((p: any) => p.type === "tool").length : 0), 0)
    await Bun.write(path.join(BENCH, "transcripts", `${SUITE}-${MODEL_FILE}-${task.name.replace(/[^a-z0-9]+/gi, "_")}-${label}-${rep}.json`), JSON.stringify(transcript, null, 1))
    step("checking")
    const verdict = task.check(a.work)
    const usage = llm.usage!()
    // What happened to the context: FOCUS's own report, and whether the agent hit its window and summarised.
    const focus = setup ? `${await a.call("POST", `/api/session/${id}/command`, { name: "focus", text: "" }).then(() => "", (error) => String(error))}` : ""
    const context = setup
      ? {
          focusFired: /Last compression/.test(focus),
          focus: /Last compression: [^\n]*(\\n|\n)?(Decided by [^\n"]*)?/.exec(focus)?.[0]?.replace(/\\n/g, " ").slice(0, 300),
          focusRaw: focus.slice(0, 400),
          focusLog: a.log().split("\n").filter((line) => line.includes("anoncode-focus")).slice(-3).join(" | ").slice(0, 400),
          overflowCompactions: transcript.filter((m) => m.type === "compaction").length,
          byKind: llm.byKind!(),
        }
      : {}
    return { task: task.name, arm: label, rep, ...verdict, ...context, requests: llm.requests.length, toolCalls, ...usage, seconds: Math.round((Date.now() - started - llm.waited!()) / 1000), waited: Math.round(llm.waited!() / 1000) }
  } catch (error) {
    return { task: task.name, arm: label, rep, ok: false, note: /ECONNREFUSED|Unable to connect/.test(`${error}`) ? "agent died (killed by its own command?)" : "bench error", requests: llm.requests.length, toolCalls: 0, input: 0, output: 0, cached: 0, seconds: 0, error: `${error}`.slice(0, 300) }
  } finally {
    step("stopping")
    await a.stop()
    llm.stop()
    phases.delete(tag)
  }
}

const out = path.join(BENCH, `real-${SUITE}-${MODEL_FILE}${SETUPS.length ? `-setups${process.env.BENCH_CONTEXT ? `-ctx${process.env.BENCH_CONTEXT}` : ""}` : ""}.jsonl`)
const jobs: (() => Promise<Result>)[] = []
for (let rep = 1; rep <= REPS; rep++)
  for (const task of tasks)
    if (SETUPS.length) for (const setup of SETUPS) jobs.push(() => once(task, "current", rep, setup))
    else for (const arm of ["base", "current"] as Arm[]) jobs.push(() => once(task, arm, rep))
const CONCURRENCY = Number(process.env.BENCH_CONCURRENCY ?? 2)
setInterval(() => {
  for (const [tag, p] of phases) console.error(`  ${new Date().toISOString().slice(11, 19)} ${tag}: ${p.phase} ${Math.round((Date.now() - p.since) / 1000)}s, ${p.requests()} requests`)
}, 30_000).unref()
let next = 0
let finished = 0
process.on("beforeExit", () => {
  if (finished < jobs.length) console.error(`bench: exiting with ${jobs.length - finished} of ${jobs.length} runs unfinished (started ${next})`)
})
await Promise.all(
  Array.from({ length: CONCURRENCY }, async () => {
    while (next < jobs.length) {
      const job = jobs[next++]!
      const index = next
      console.error(`${new Date().toISOString()} start ${index}/${jobs.length}`)
      // A run that outlives its limit by 5 minutes is written off, so one stuck run can't hold up the rest.
      const result = await Promise.race([job(), Bun.sleep((LIMIT_MS + 5 * 60_000) * (Number(process.env.BENCH_MIN_GAP ?? 0) > 0 ? 6 : 1)).then(() => ({ task: `job ${index}`, arm: "?", rep: 0, ok: false, note: "bench: run stuck", requests: 0, toolCalls: 0, input: 0, output: 0, cached: 0, seconds: 0 }) as Result)])
      finished++
      console.log(JSON.stringify(result))
      require("node:fs").appendFileSync(out, `${JSON.stringify(result)}\n`)
    }
  }),
)

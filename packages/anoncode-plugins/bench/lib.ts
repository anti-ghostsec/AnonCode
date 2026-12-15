// Benchmark plumbing: a scripted OpenAI-compatible model on localhost, and the real agent server started the way
// AnonCode's supervisor starts it (minus the sandbox), with the plugins of a git ref or of this checkout.
import { mkdir, mkdtemp } from "node:fs/promises"
import path from "node:path"

export const REPO = path.resolve(import.meta.dir, "../../..")
/** Runs, old plugins and results go here, outside the repo. */
export const BENCH = process.env.BENCH_DIR ?? path.join(require("node:os").tmpdir(), "anoncode-bench")

/** "base": the plugins at the git ref in BENCH_BASE (default v0.1.3). "current": the plugins in this checkout. */
export type Arm = "base" | "current"
export const BASE_REF = process.env.BENCH_BASE ?? "v0.1.3"

/** The base plugins, extracted once from git, with their two outside imports linked in. */
let baseReady: Promise<string> | undefined
function basePlugins() {
  baseReady ??= extractBase()
  return baseReady
}

function link(target: string, at: string) {
  try {
    require("node:fs").symlinkSync(target, at)
  } catch (error) {
    // Another bench run on this machine linked it first.
    if ((error as { code?: string }).code !== "EEXIST") throw error
  }
}

async function extractBase() {
  const dir = path.join(BENCH, `base-${BASE_REF}`)
  const plugins = path.join(dir, "packages/anoncode-plugins")
  if (require("node:fs").existsSync(plugins)) return plugins
  await mkdir(dir, { recursive: true })
  const archive = Bun.spawnSync(["bash", "-c", `git -C "${REPO}" archive "${BASE_REF}" packages/anoncode-plugins | tar -x -C "${dir}"`])
  if (archive.exitCode !== 0) throw new Error(`could not extract ${BASE_REF}: ${archive.stderr}`)
  const effect = require("node:fs").realpathSync(path.join(REPO, "packages/anoncode-plugins/node_modules/effect"))
  await mkdir(path.join(plugins, "node_modules/@opencode"), { recursive: true })
  link(effect, path.join(plugins, "node_modules/effect"))
  link(path.join(REPO, "packages/plugin"), path.join(plugins, "node_modules/@opencode/plugin"))
  return plugins
}
export type Body = { messages: { role: string; content: unknown; tool_calls?: { function: { name: string; arguments: string } }[] }[]; tools?: { function: { name: string } }[] }
export type Reply =
  | { text: string; reasoning?: string }
  | { reasoning: string }
  | { tool: string; input: unknown; text?: string }

/** Text of a message's content, whatever its shape. */
export function textOf(content: unknown): string {
  if (typeof content === "string") return content
  if (Array.isArray(content)) return content.map((part) => (typeof part === "string" ? part : (part?.text ?? ""))).join("\n")
  return ""
}

function stream(reply: Reply) {
  const chunks: unknown[] = []
  if ("reasoning" in reply && reply.reasoning) chunks.push({ choices: [{ delta: { role: "assistant", reasoning_content: reply.reasoning }, finish_reason: null }] })
  if ("text" in reply && reply.text) chunks.push({ choices: [{ delta: { role: "assistant", content: reply.text }, finish_reason: null }] })
  if ("tool" in reply) {
    const id = `call_${Math.random().toString(36).slice(2, 10)}`
    chunks.push({ choices: [{ delta: { role: "assistant", tool_calls: [{ index: 0, id, type: "function", function: { name: reply.tool, arguments: JSON.stringify(reply.input) } }] }, finish_reason: null }] })
    chunks.push({ choices: [{ delta: {}, finish_reason: "tool_calls" }] })
  } else chunks.push({ choices: [{ delta: {}, finish_reason: "stop" }] })
  chunks.push({ choices: [], usage: { prompt_tokens: 100, completion_tokens: 10, total_tokens: 110 } })
  return `${chunks.map((chunk) => `data: ${JSON.stringify(chunk)}\n\n`).join("")}data: [DONE]\n\n`
}

export type Model = { url: string; requests: Body[]; last: () => number; stop: () => void; bytes: () => number; usage?: () => { input: number; output: number; cached: number }; waited?: () => number; byKind?: () => { [kind: string]: { requests: number; input: number; output: number; maxPrompt: number } } }

/**
 * Forwards to a real model on Venice and records what passes: request bytes and the token usage in each streamed
 * reply. The agent is told the model is "test/scripted"; the proxy swaps in the real model's id.
 */
/** The OpenAI-compatible endpoint real runs go to: Venice by default, or e.g. a local freellmpool. */
export const API_URL = (process.env.BENCH_API_URL ?? "https://api.venice.ai/api/v1").replace(/\/$/, "")

/**
 * Keeps the bench, and every agent and test it starts (they inherit it), on four cores at low priority, so a run can't
 * load the whole machine. BENCH_CORES changes the set; BENCH_CORES=all turns it off.
 */
export function pinCores() {
  const cores = process.env.BENCH_CORES ?? "0-3"
  if (cores === "all") return
  const pin = Bun.spawnSync(["taskset", "-a", "-cp", cores, String(process.pid)], { stdout: "pipe", stderr: "pipe" })
  if (pin.exitCode !== 0) throw new Error(`could not pin the bench to cores ${cores}: ${pin.stderr}`)
  Bun.spawnSync(["renice", "-n", "10", "-p", String(process.pid)], { stdout: "pipe", stderr: "pipe" })
}

/** Seconds between upstream requests, across every run in this bench (BENCH_MIN_GAP): free endpoints allow about one
 * request every 15-45 s per IP. */
const MIN_GAP_MS = Number(process.env.BENCH_MIN_GAP ?? 0) * 1000
let nextSlot = 0
async function slot() {
  const now = Date.now()
  const at = Math.max(now, nextSlot)
  nextSlot = at + MIN_GAP_MS
  if (at > now) await Bun.sleep(at - now)
}

/** A rate limit rather than a bad key or no credit: free tiers answer 402 "Free limit reached… Retry after 45s". */
function rateLimited(status: number, text: string) {
  return status === 429 || (status === 402 && /limit|retry after/i.test(text))
}

function retryAfter(response: Response, text: string) {
  const header = Number(response.headers.get("retry-after"))
  const said = Number(/retry after (\d+)/i.exec(text)?.[1])
  return Math.min(120, header || said || 30) * 1000
}

export function proxy(realModel: string, keyFile: string): Model {
  const key = require("node:fs").readFileSync(keyFile, "utf8").trim()
  const requests: Body[] = []
  let last = Date.now()
  let bytes = 0
  let waited = 0
  // While a reply is still coming, the agent is not quiet.
  let inflight = 0
  const usage = { input: 0, output: 0, cached: 0 }
  /** Token use by kind of request: the agent's own steps, FOCUS's drafted plans and reviews, and the rest. */
  const byKind: { [kind: string]: { requests: number; input: number; output: number; maxPrompt: number } } = {}
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 255,
    async fetch(request) {
      if (request.method !== "POST" || !new URL(request.url).pathname.endsWith("/chat/completions")) return new Response("Not found", { status: 404 })
      inflight++
      try {
        return await forward(request)
      } finally {
        inflight--
        last = Date.now()
      }
    },
  })
  async function forward(request: Request): Promise<Response> {
      const raw = await request.text()
      bytes += raw.length
      const body = JSON.parse(raw)
      requests.push(body)
      last = Date.now()
      body.model = realModel
      if (body.stream) body.stream_options = { include_usage: true }
      let upstream: Response | undefined
      for (let attempt = 0; attempt < 10; attempt++) {
        const before = Date.now()
        await slot()
        const queued = Date.now() - before
        upstream = await fetch(`${API_URL}/chat/completions`, { method: "POST", headers: { authorization: `Bearer ${key}`, "content-type": "application/json" }, body: JSON.stringify(body) }).catch(() => undefined)
        let pause = 0
        if (!upstream || upstream.status >= 500) pause = 3_000 * (attempt + 1)
        else if (rateLimited(upstream.status, await upstream.clone().text())) pause = retryAfter(upstream, await upstream.clone().text())
        if (!pause) {
          waited += queued
          break
        }
        await Bun.sleep(pause)
        // Waiting on the endpoint is not the agent being quiet, and is not counted as the agent's time.
        waited += Date.now() - before
        last = Date.now()
      }
      if (!upstream) return new Response("upstream failed", { status: 502 })
      if ((upstream.status === 402 || upstream.status === 401) && !rateLimited(upstream.status, await upstream.clone().text())) {
        // Out of credit or a bad key: every later run would fail the same way, so the bench stops.
        console.error(`bench: ${API_URL} said ${upstream.status}: ${(await upstream.clone().text()).slice(0, 200)}`)
        process.exit(3)
      }
      const text = await upstream.text()
      if (process.env.BENCH_DUMP) require("node:fs").appendFileSync(process.env.BENCH_DUMP, JSON.stringify({ request: body, status: upstream.status, response: text.slice(0, 20_000) }) + "\n")
      last = Date.now()
      const first = JSON.stringify(body.messages?.find((m: any) => m.role === "user")?.content ?? "")
      const kind = first.includes("You are planning the next actions for a coding task") ? "focus-plan" : first.includes("You are checking a context-compression decision") ? "focus-review" : body.tools?.length ? "agent" : "other"
      const bucket = (byKind[kind] ??= { requests: 0, input: 0, output: 0, maxPrompt: 0 })
      bucket.requests++
      const add = (found: any) => {
        if (!found) return
        bucket.input += found.prompt_tokens ?? 0
        bucket.output += found.completion_tokens ?? 0
        bucket.maxPrompt = Math.max(bucket.maxPrompt, found.prompt_tokens ?? 0)
        usage.input += found.prompt_tokens ?? 0
        usage.output += found.completion_tokens ?? 0
        usage.cached += found.prompt_tokens_details?.cached_tokens ?? found.prompt_cache_hit_tokens ?? 0
      }
      const lines = text.startsWith("{") ? [text] : text.split("\n").filter((line) => line.startsWith("data: {")).map((line) => line.slice(6))
      for (const line of lines) {
        try {
          add(JSON.parse(line).usage)
        } catch {}
      }
      return new Response(text, { status: upstream.status, headers: { "content-type": upstream.headers.get("content-type") ?? "text/event-stream" } })
  }
  return { url: `http://127.0.0.1:${server.port}/v1`, requests, last: () => (inflight > 0 ? Date.now() : last), stop: () => server.stop(true), bytes: () => bytes, usage: () => usage, waited: () => waited, byKind: () => byKind }
}

/** Serves the policy; every request body is kept, with the bytes the agent sent. */
export function model(policy: (body: Body) => Reply): Model {
  const requests: Body[] = []
  let last = Date.now()
  let bytes = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 120,
    async fetch(request) {
      if (request.method !== "POST" || !new URL(request.url).pathname.endsWith("/chat/completions")) return new Response("Not found", { status: 404 })
      const raw = await request.text()
      bytes += raw.length
      const body = JSON.parse(raw) as Body
      requests.push(body)
      last = Date.now()
      const reply = policy(body)
      return new Response(stream(reply), { headers: { "content-type": "text/event-stream" } })
    },
  })
  return { url: `http://127.0.0.1:${server.port}/v1`, requests, last: () => last, stop: () => server.stop(true), bytes: () => bytes }
}

export type Agent = { work: string; call: (method: string, path: string, body?: unknown) => Promise<any>; stop: () => Promise<void>; log: () => string }

export async function agent(arm: Arm, llm: string, env: Record<string, string> = {}): Promise<Agent> {
  await mkdir(BENCH, { recursive: true })
  const root = await mkdtemp(path.join(BENCH, `run-${arm}-`))
  const work = path.join(root, "work")
  const home = path.join(root, "home")
  for (const dir of [work, home, path.join(home, "data"), path.join(home, "config"), path.join(home, "state"), path.join(root, "cache"), path.join(root, "tmp")]) await mkdir(dir, { recursive: true })
  const pluginRoot = arm === "base" ? await basePlugins() : path.join(REPO, "packages/anoncode-plugins")
  const names = ["loop", "focus", "privacy", "tidy", "limits", "harness", "campaign", "prompts", "writing", "machine"].filter((name) => require("node:fs").existsSync(path.join(pluginRoot, name)))
  const modelInfo = { capabilities: { tools: true, input: ["text"], output: ["text"] }, cost: { input: 0, output: 0 }, limit: { context: Number(process.env.BENCH_CONTEXT) || 128_000, output: 8_000 }, name: "Scripted" }
  const config: Record<string, unknown> = {
    // BENCH_EXTRA_PLUGINS: more plugin folders (comma-separated), as the user's own plugins are added.
    // BENCH_FOCUS_KEEP: FOCUS's keepRecent option (how many recent steps it never drops), set through the plugin's options.
    plugins: [...names.map((name) => (name === "focus" && process.env.BENCH_FOCUS_KEEP ? { package: path.join(pluginRoot, name), options: { keepRecent: Number(process.env.BENCH_FOCUS_KEEP) } } : path.join(pluginRoot, name))), ...(process.env.BENCH_EXTRA_PLUGINS ?? "").split(",").filter(Boolean)],
    share: "disabled",
    model: "test/scripted",
    providers: { test: { name: "Test", package: "aisdk:@ai-sdk/openai-compatible", settings: { apiKey: "local", baseURL: llm }, models: { scripted: modelInfo } } },
    // No one is there to answer a question, so the model has to go on without asking.
    permissions: [{ action: "*", resource: "*", effect: "allow" }, { action: "question", resource: "*", effect: "deny" }],
  }
  // BENCH_CONFIG_EXTRA: JSON merged into the agent's config (for checking a setting the supervisor writes).
  if (process.env.BENCH_CONFIG_EXTRA) Object.assign(config, JSON.parse(process.env.BENCH_CONFIG_EXTRA))
  // The supervisor adds these two agents when the harness plugin is present.
  if (names.includes("harness")) {
    const rule = (action: string, effect: string) => ({ action, resource: "*", effect })
    config.agents = {
      inspect: { mode: "subagent", description: "Read-only inspector.", permissions: [rule("*", "deny"), rule("read", "allow"), rule("grep", "allow"), rule("glob", "allow"), rule("task_record", "allow")] },
      "loop-verifier": { mode: "subagent", hidden: true, description: "Loop verifier.", permissions: [rule("edit", "deny"), rule("write", "deny"), rule("patch", "deny"), rule("subagent", "deny"), rule("todowrite", "deny")] },
    }
  }
  const port = 40_000 + Math.floor(Math.random() * 20_000)
  const password = crypto.randomUUID()
  let log = ""
  // In its own PID namespace, as in the app's sandbox: a model that runs `pkill bun` ends its own agent, not the bench.
  const child = Bun.spawn(["unshare", "--user", "--map-root-user", "--pid", "--fork", "--mount-proc", "--kill-child=SIGTERM", "bun", "run", "--cwd", path.join(REPO, "packages/cli"), "src/index.ts", "serve", "--port", String(port), "--hostname", "127.0.0.1"], {
    cwd: work,
    env: {
      PATH: process.env.PATH ?? "/usr/bin:/bin",
      HOME: home,
      OPENCODE_APP_NAME: "anoncode",
      XDG_DATA_HOME: path.join(home, "data"),
      XDG_CONFIG_HOME: path.join(home, "config"),
      XDG_STATE_HOME: path.join(home, "state"),
      XDG_CACHE_HOME: path.join(root, "cache"),
      TMPDIR: path.join(root, "tmp"),
      OPENCODE_PASSWORD: password,
      OPENCODE_DISABLE_CHANNEL_DB: "1",
      OPENCODE_DISABLE_MODELS_FETCH: "1",
      OPENCODE_DISABLE_AUTOUPDATE: "1",
      OPENCODE_CONFIG_CONTENT: JSON.stringify(config),
      ANONCODE_WORK: work,
      ANONCODE_FOCUS: "off",
      ANONCODE_CONTEXT_MODE: "auto",
      ANONCODE_LESSONS: "shadow",
      ...env,
    },
    stdout: "pipe",
    stderr: "pipe",
  })
  const drain = async (stream: ReadableStream<Uint8Array>) => {
    for await (const chunk of stream) log += new TextDecoder().decode(chunk)
  }
  void drain(child.stdout)
  void drain(child.stderr)
  const auth = `Basic ${Buffer.from(`opencode:${password}`).toString("base64")}`
  const call = async (method: string, route: string, body?: unknown) => {
    const response = await fetch(`http://127.0.0.1:${port}${route}`, {
      method,
      headers: { authorization: auth, "x-opencode-directory": encodeURIComponent(work), ...(body ? { "content-type": "application/json" } : {}) },
      body: body ? JSON.stringify(body) : undefined,
      signal: AbortSignal.timeout(60_000),
    })
    const text = await response.text()
    if (!response.ok) throw new Error(`${method} ${route}: ${response.status} ${text.slice(0, 400)}`)
    return text ? JSON.parse(text) : null
  }
  for (let i = 0; i < 120; i++) {
    const ok = await fetch(`http://127.0.0.1:${port}/api/info`, { headers: { authorization: auth } }).then((r) => r.ok).catch(() => false)
    if (ok) break
    if (child.exitCode !== null) throw new Error(`server exited:\n${log}`)
    await Bun.sleep(250)
  }
  return {
    work,
    call,
    log: () => log,
    stop: async () => {
      child.kill("SIGTERM")
      const stopped = await Promise.race([child.exited.then(() => true), Bun.sleep(10_000).then(() => false)])
      if (!stopped) child.kill("SIGKILL")
    },
  }
}

/** Waits until the model has had no request for `quiet` ms (and at most `limit` ms). */
export async function settle(llm: Model, quiet = 4_000, limit = 180_000) {
  const start = Date.now()
  while (Date.now() - start < limit) {
    await Bun.sleep(500)
    if (Date.now() - llm.last() > quiet) return
  }
}

export async function messages(agent: Agent, sessionID: string) {
  const page = await agent.call("GET", `/api/session/${sessionID}/message?limit=200`)
  return ((page?.data ?? []) as any[]).sort((a, b) => String(a.id).localeCompare(String(b.id)))
}

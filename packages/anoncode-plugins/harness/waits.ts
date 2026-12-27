export * as Waits from "./waits"

import { readFileSync } from "node:fs"

/**
 * Work a chat waits for that AnonCode didn't start, so nothing would say when it ends: a process looked at by its PID,
 * or a GitHub run. The harness watches it itself, which takes no model calls, and wakes the chat when it ends.
 */
export type Target = { kind: "pid"; key: string; label: string; pid: number; started?: string } | { kind: "run"; key: string; label: string; ids: string[]; repo?: string }

/** How often each kind is looked at. */
export const EVERY_MS = { pid: 5_000, run: 60_000 }

/** What a looking command (see `Guards.statusCheck`) looks at, if it can be watched. Undefined ids mean "the runs of the current commit". */
export function parse(command: string): { pid: number } | { ids?: string[]; repo?: string } | undefined {
  const pid = /\bps\b[^|;&]*\s-?-?p(?:id)?[\s=]*(\d+)|\bkill\s+-0\s+(\d+)|\/proc\/(\d+)/.exec(command)
  if (pid) return { pid: Number(pid[1] ?? pid[2] ?? pid[3]) }
  const repo = /\s(?:-R|--repo)[\s=]+([\w.-]+\/[\w.-]+)/.exec(command)?.[1] ?? /\brepos\/([\w.-]+\/[\w.-]+)\/actions\//.exec(command)?.[1]
  const id = /\bgh\s+run\s+view\s+(?:-\S+\s+(?:\S+\/\S+\s+)?)*(\d+)/.exec(command)?.[1] ?? /\/actions\/runs\/(\d+)/.exec(command)?.[1]
  if (id) return { ids: [id], repo }
  if (/\bgh\s+(?:run\s+(?:list|view)|pr\s+(?:checks|status))\b/.test(command)) return { repo }
  return undefined
}

/** The target of a looking command if it is still running now, "over" if it has ended, undefined if that can't be told. */
export async function find(command: string, cwd: string): Promise<Target | "over" | undefined> {
  const looked = parse(command)
  if (!looked) return undefined
  if ("pid" in looked) {
    const started = startOf(looked.pid)
    if (!alive(looked.pid, started)) return "over"
    return { kind: "pid", key: `pid:${looked.pid}`, label: `process ${looked.pid}`, pid: looked.pid, started }
  }
  const ids = looked.ids ?? (await unfinished(cwd, looked.repo))
  if (ids.length === 0) return undefined
  const target: Target = { kind: "run", key: `run:${ids.join(",")}`, label: `GitHub run ${ids.join(", ")}`, ids, repo: looked.repo }
  const state = await running(target, cwd)
  return state === undefined ? undefined : state ? target : "over"
}

/** Whether it is still running; undefined when that can't be told now (no network, not signed in). */
export async function running(target: Target, cwd: string): Promise<boolean | undefined> {
  if (target.kind === "pid") return alive(target.pid, target.started)
  const states = await Promise.all(target.ids.map((id) => gh(["run", "view", id, "--json", "status", "-q", ".status"], cwd, target.repo)))
  if (states.some((state) => state !== undefined && state !== "completed")) return true
  return states.every((state) => state === "completed") ? false : undefined
}

async function unfinished(cwd: string, repo?: string) {
  const head = Bun.spawnSync(["git", "-C", cwd, "rev-parse", "HEAD"], { stdout: "pipe", stderr: "ignore" })
  if (head.exitCode !== 0) return []
  const listed = await gh(
    ["run", "list", "--commit", head.stdout.toString().trim(), "--json", "databaseId,status", "-q", '.[] | select(.status != "completed") | .databaseId'],
    cwd,
    repo,
  )
  return (listed ?? "").split("\n").filter(Boolean)
}

/** Only fixed, read-only gh commands are run here, never the agent's own command again. */
async function gh(args: string[], cwd: string, repo?: string) {
  if (!Bun.which("gh")) return undefined
  const child = Bun.spawn(["gh", ...args, ...(repo ? ["-R", repo] : [])], { cwd, stdin: "ignore", stdout: "pipe", stderr: "ignore", timeout: 20_000 })
  const text = await new Response(child.stdout).text()
  return (await child.exited) === 0 ? text.trim() : undefined
}

/** When a process started, so another one given the same PID later isn't taken for it. Linux only. */
function startOf(pid: number) {
  return stat(pid)?.[19]
}

function alive(pid: number, started: string | undefined) {
  const fields = stat(pid)
  if (fields) return fields[0] !== "Z" && (started === undefined || fields[19] === started)
  if (process.platform === "linux") return false
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return (error as { code?: string }).code === "EPERM"
  }
}

/** The fields of /proc/PID/stat after the name, which may itself hold spaces and brackets. */
function stat(pid: number) {
  try {
    const text = readFileSync(`/proc/${pid}/stat`, "utf8")
    return text.slice(text.lastIndexOf(")") + 2).split(" ")
  } catch {
    return undefined
  }
}

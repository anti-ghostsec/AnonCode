export * as SubagentCheckout from "./subagent-checkout.js"

import { execFileSync } from "node:child_process"
import { copyFileSync, existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs"
import path from "node:path"

/**
 * A subagent's own checkout: a git worktree that starts as the parent's folder is now (its uncommitted edits and new
 * files included), so parallel subagents never edit the same files. What the subagent changed is the difference from
 * that starting point, which the parent brings in with `merge`.
 *
 * The starting point is a tree object, not a commit: nothing is added to any branch or to the history.
 */

const BASELINE = "anoncode-subagent-baseline"
/** New files bigger than this are not copied into the checkout. */
const MAX_COPY_BYTES = 50 * 1024 * 1024

function git(cwd: string, args: string[], input?: string | Buffer) {
  return execFileSync("git", ["-C", cwd, ...args], {
    input,
    maxBuffer: 512 * 1024 * 1024,
    stdio: ["pipe", "pipe", "pipe"],
    env: { ...process.env, GIT_TERMINAL_PROMPT: "0" },
  })
}

export function isRepository(directory: string) {
  try {
    return git(directory, ["rev-parse", "--is-inside-work-tree"]).toString().trim() === "true"
  } catch {
    return false
  }
}

function baselineFile(checkout: string) {
  const dir = git(checkout, ["rev-parse", "--absolute-git-dir"]).toString().trim()
  return path.join(dir, BASELINE)
}

/** Brings the parent's uncommitted edits and new files into a fresh checkout and records that as the starting point. */
export function prepare(source: string, checkout: string) {
  const changes = git(source, ["diff", "--binary", "HEAD"])
  if (changes.length > 0) git(checkout, ["apply", "--binary", "--whitespace=nowarn"], changes)
  const untracked = git(source, ["ls-files", "--others", "--exclude-standard", "-z"])
    .toString()
    .split("\0")
    .filter(Boolean)
  for (const file of untracked) {
    const from = path.join(source, file)
    try {
      const size = statSync(from).size
      if (size > MAX_COPY_BYTES) continue
      mkdirSync(path.dirname(path.join(checkout, file)), { recursive: true })
      copyFileSync(from, path.join(checkout, file))
    } catch {
      // A file that vanished or can't be read stays out of the checkout.
    }
  }
  git(checkout, ["add", "-A"])
  const tree = git(checkout, ["write-tree"]).toString().trim()
  writeFileSync(baselineFile(checkout), tree)
  return tree
}

export type Changes = { patch: Buffer; files: string[] }

/** What the subagent changed in its checkout since it started. */
export function changes(checkout: string): Changes {
  const file = baselineFile(checkout)
  if (!existsSync(file)) throw new Error(`${checkout} is not a subagent checkout (no starting point recorded)`)
  const tree = readFileSync(file, "utf8").trim()
  git(checkout, ["add", "-A"])
  const patch = git(checkout, ["diff", "--cached", "--binary", tree])
  const files = git(checkout, ["diff", "--cached", "--name-only", tree]).toString().split("\n").filter(Boolean)
  return { patch, files }
}

export type Merged = { applied: true; files: string[] } | { applied: false; files: string[]; reason: string; patchFile?: string }

/**
 * Applies the subagent's changes to the parent's folder. Nothing is applied unless all of it applies cleanly; then the
 * patch is kept next to the checkout so it can be looked at or applied by hand.
 */
export function merge(checkout: string, target: string): Merged {
  const found = changes(checkout)
  if (found.files.length === 0) return { applied: true, files: [] }
  try {
    git(target, ["apply", "--binary", "--check", "--whitespace=nowarn"], found.patch)
  } catch (error) {
    const patchFile = `${checkout.replace(/\/+$/, "")}.patch`
    writeFileSync(patchFile, found.patch)
    const stderr = (error as { stderr?: Buffer }).stderr?.toString().trim() ?? String(error)
    return { applied: false, files: found.files, reason: stderr.split("\n").slice(0, 8).join("\n"), patchFile }
  }
  git(target, ["apply", "--binary", "--whitespace=nowarn"], found.patch)
  return { applied: true, files: found.files }
}

/** A short summary of the subagent's changes, for its result. */
export function summary(checkout: string) {
  try {
    const found = changes(checkout)
    if (found.files.length === 0) return "It changed no files."
    const shown = found.files.slice(0, 20)
    return `It changed ${found.files.length} file${found.files.length === 1 ? "" : "s"} in its own checkout: ${shown.join(", ")}${found.files.length > shown.length ? ", …" : ""}.`
  } catch (error) {
    return `Its changes could not be read: ${String(error).slice(0, 200)}`
  }
}

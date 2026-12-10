export * as Guards from "./guards"

/**
 * Guards against two ways an agent spins (from ARTEX's fail-loop and anti-poll guards), and the re-read skip (from
 * ArtexV2's read dedup). All three are per conversation and pure: the plugin feeds them tool calls and results.
 */

/** Three identical failures mean a fourth try can't turn out differently. */
export const REPEAT_LIMIT = 3

export type State = {
  /** Failures in a row per (tool, input, error). A success on the same call clears it. */
  failures: { [signature: string]: { count: number; error: string } }
  /** The last polling command (with its sleep taken out) and how many times in a row it ran. */
  poll?: { command: string; count: number }
  /** Files read, by path: the version that was read and whether its one skip was used. */
  reads: { [path: string]: { version: string; skipped: boolean } }
}

export const fresh = (): State => ({ failures: {}, reads: {} })

export function callSignature(tool: string, input: unknown) {
  return `${tool} ${stable(input)}`
}

/** Before a call: the reason to refuse it, if it is a repeat that can't help. */
export function refusal(guards: State, tool: string, input: unknown) {
  const failed = guards.failures[callSignature(tool, input)]
  if (failed && failed.count >= REPEAT_LIMIT)
    return `Refused: this exact ${tool} call has failed ${failed.count} times in a row with the same error ("${clip(failed.error, 200)}"). Running it again can't give a different result. Change the input or the approach, or tell the user what is blocking you.`
  const command = pollingCommand(tool, input)
  if (command && guards.poll?.command === command && guards.poll.count >= REPEAT_LIMIT)
    return `Refused: you have run "${clip(command, 120)}" with a sleep ${guards.poll.count} times in a row. Polling does not make it finish sooner. Wait for the notice that background work has ended, do something else meanwhile, or tell the user what you are waiting for.`
  return undefined
}

/** After a call: count it. */
export function after(guards: State, tool: string, input: unknown, failed: boolean, error = ""): State {
  const signature = callSignature(tool, input)
  const failures = { ...guards.failures }
  const previous = failures[signature]
  if (failed && previous && previous.error === normalizeError(error)) failures[signature] = { count: previous.count + 1, error: previous.error }
  else if (failed) failures[signature] = { count: 1, error: normalizeError(error) }
  else delete failures[signature]
  const command = pollingCommand(tool, input)
  const poll = command ? { command, count: guards.poll?.command === command ? guards.poll.count + 1 : 1 } : tool === "shell" || tool === "bash" ? undefined : guards.poll
  return { ...guards, failures, poll }
}

/**
 * A shell command that sleeps and then checks something: `sleep 5 && curl …`, `cat x; sleep 10`. Returns the command
 * with the sleep taken out, so the same check with different waits counts as one.
 */
export function pollingCommand(tool: string, input: unknown) {
  if (tool !== "shell" && tool !== "bash") return undefined
  const command = typeof (input as { command?: unknown })?.command === "string" ? (input as { command: string }).command : ""
  if (!/\bsleep\s+\d/.test(command)) return undefined
  const rest = command
    .replace(/\bsleep\s+[\d.]+[smhd]?/g, "")
    .replace(/^[\s;&|]+|[\s;&|]+$/g, "")
    .replace(/\s*(&&|;)\s*(&&|;)\s*/g, " && ")
    .trim()
  return rest || undefined
}

/**
 * Before a read: whether to skip it, because the file has not changed since this conversation read it. Each version
 * of a file is skipped once at most; reading it again goes through, so a read that context compression left out can
 * always be had again.
 */
export function skipRead(guards: State, path: string, version: string) {
  const seen = guards.reads[path]
  return seen !== undefined && seen.version === version && !seen.skipped
}

export function noteRead(guards: State, path: string, version: string, skipped: boolean): State {
  return { ...guards, reads: { ...guards.reads, [path]: { version, skipped } } }
}

/** A file was written: whatever was read of it before is out of date. */
export function forgetRead(guards: State, path: string): State {
  const reads = { ...guards.reads }
  delete reads[path]
  return { ...guards, reads }
}

/** Errors differ in numbers that don't matter (times, ports, line counts). */
function normalizeError(error: string) {
  return error.replace(/\d+(\.\d+)?/g, "#").replace(/\s+/g, " ").trim().slice(0, 300)
}

/** JSON with sorted keys, so the same input always gives the same signature. */
function stable(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(stable).join(",")}]`
  if (value && typeof value === "object")
    return `{${Object.keys(value)
      .sort()
      .map((key) => `${JSON.stringify(key)}:${stable((value as { [key: string]: unknown })[key])}`)
      .join(",")}}`
  return JSON.stringify(value) ?? "null"
}

function clip(text: string, length: number) {
  return text.length > length ? `${text.slice(0, length - 1)}…` : text
}

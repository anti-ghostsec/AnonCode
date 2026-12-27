export * as Guards from "./guards"

/**
 * Guards against two ways an agent spins (from ARTEX's fail-loop and anti-poll guards), the re-read skip (from
 * ArtexV2's read dedup), and a kill-by-name that would take the agent down with it. All three are per conversation and pure: the plugin feeds them tool calls and results.
 */

/** Three identical failures mean a fourth try can't turn out differently. */
export const REPEAT_LIMIT = 3

/** The longest cycle of calls caught, and how many calls are kept to find it. */
const MAX_PERIOD = 3
const RECENT = MAX_PERIOD * REPEAT_LIMIT

/**
 * Whether the next call would go round a cycle of 1 to 3 calls for the fourth time, each call coming out the same way
 * each time: the same edit made again and again, the same file read with nothing in between, edit-then-run with the
 * same edit. A call whose outcome changed (failed, then worked) is not going round in circles. Returns the cycle's
 * length.
 */
export function cycle(recent: readonly { call: string; outcome: string }[], next: string) {
  for (let period = 1; period <= MAX_PERIOD; period++) {
    const span = period * REPEAT_LIMIT
    if (recent.length < span) break
    const tail = recent.slice(-span)
    const repeats = tail.every((item, index) => index < period || (item.call === tail[index - period]!.call && item.outcome === tail[index - period]!.outcome))
    if (repeats && tail[0]!.call === next) return period
  }
  return undefined
}

export type State = {
  /** Failures in a row per (tool, input, error). A success on the same call clears it. */
  failures: { [signature: string]: { count: number; error: string } }
  /** The last polling command (with its sleep taken out), how many times in a row it ran with the same result, and
   * that result. */
  poll?: { command: string; count: number; result?: string }
  /** The latest calls that ran and how each came out, oldest first, for the cycle check. */
  recent?: { call: string; outcome: string }[]
  /** Files read, by path: the version that was read, whether its one skip was used, which refetchable output it was
   * (see `refetched`) and how long it was. */
  reads: { [path: string]: { version: string; skipped: boolean; at?: number; length?: number } }
  /** How many outputs of refetchable tools (read, grep, …) came back so far: micro-compaction clears all but the newest. */
  refetched?: number
  /** Looks at whether something is still running, since the chat was last woken (see `statusCheck`), and when the last
   * one was. */
  checks?: { count: number; at: number }
  /** A screen capture refused once: the same command again goes through (see `screenGrab`). */
  screenWarned?: string
}

export const fresh = (): State => ({ failures: {}, reads: {} })

export function callSignature(tool: string, input: unknown) {
  return `${tool} ${stable(input)}`
}

/**
 * A login token or key written into a shell command: `GH_TOKEN=gho_…`, `ghp_…`, `github_pat_…`, `sk-…`, `AKIA…`,
 * `xoxb-…`, or a `…TOKEN=`/`…PASSWORD=`/`…API_KEY=` set to a literal. Returns it, cut short. A command shows in the chat,
 * in the process list and in logs, so a token in one leaks. Reading one from where it is kept (`$(gh auth token)`,
 * `$GH_TOKEN`) is fine.
 */
export function secretInCommand(tool: string, input: unknown) {
  if (tool !== "shell" && tool !== "bash") return undefined
  const command = typeof (input as { command?: unknown })?.command === "string" ? (input as { command: string }).command : ""
  const known =
    /\b(?:gh[opsur]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}|sk-(?:ant-|proj-)?[A-Za-z0-9_-]{20,}|AKIA[0-9A-Z]{16}|xox[abpr]-[A-Za-z0-9-]{10,})/.exec(command)
  const assigned = /\b[A-Z0-9_]*(?:TOKEN|SECRET|PASSWORD|PASSWD|API_KEY|APIKEY)=(?!["']?\$)["']?([^\s"'$;&|]{12,})/.exec(command)
  const found = known?.[0] ?? assigned?.[0]
  return found ? `${found.slice(0, found.indexOf("=") + 1 || 6)}…` : undefined
}

/**
 * A command that captures the person's real screen: `ffmpeg -f x11grab`, `import -window root`, `xwd -root`, scrot,
 * maim, grim, gnome-screenshot, or Python's ImageGrab, pyautogui and mss. Returns the part that does it. It shows
 * everything on the screen, private windows included, and a desktop that guards the screen asks the person to allow
 * it. Inside a private virtual display (xvfb-run, Xvfb) it captures nothing of theirs, so it is fine there.
 */
export function screenGrab(tool: string, input: unknown) {
  if (tool !== "shell" && tool !== "bash") return undefined
  const command = typeof (input as { command?: unknown })?.command === "string" ? (input as { command: string }).command : ""
  if (/\b(?:xvfb-run|Xvfb)\b/.test(command)) return undefined
  return /-f\s+x11grab\b|\bimport\s+(?:-\S+\s+)*-window\s+root\b|\bxwd\b[^\n|;&]*-root\b|\b(?:scrot|maim|grim|gnome-screenshot|spectacle|flameshot|xfce4-screenshooter)\b|\bImageGrab\.grab\b|\bpyautogui\.screenshot\b|\bmss\s*\(\s*\)/.exec(
    command,
  )?.[0]
}

/** Looks at something still running that are let through each time the chat is woken, and how long until one more is. */
export const FREE_CHECKS = 2
export const CHECK_AGAIN_MS = 30 * 60_000

/** How a refused look at running work begins: the harness pauses the chat sooner for these. */
export const WAITING = "Refused: it is still running."

/**
 * A command that only looks at whether something is still running: `ps -o etime -p 123 || echo finished`, `pgrep`,
 * `kill -0`, `gh run view`, `gh pr checks`, or reading a background command's output file. Every part of it must be a
 * look (or plumbing such as echo, grep, sleep), so a command that also does work never counts. One that blocks until
 * the end (`gh run watch`, an `until` loop) isn't a look: it is the right way to wait. Nor is reading a failed run's log.
 */
export function statusCheck(tool: string, input: unknown) {
  const value = (input ?? {}) as { command?: unknown; path?: unknown }
  if (tool === "read") return typeof value.path === "string" && /\bsh_\w+\.out$/.test(value.path)
  if ((tool !== "shell" && tool !== "bash") || typeof value.command !== "string") return false
  if (/\bgh\s+run\s+watch\b|--watch\b|--log\b|--log-failed\b/.test(value.command)) return false
  const looks =
    /^(?:ps\b.*\s-?-?p(?:id)?[\s=]*\d|pgrep\b|kill\s+-0\b|gh\s+run\s+(?:list|view)\b|gh\s+pr\s+(?:checks|status)\b|gh\s+api\b.*(?:\/actions\/|check-runs|check-suites|\/status\b)|glab\s+ci\s+(?:status|list|get)\b|(?:cat|tail|head|wc|ls|stat|grep)\b.*(?:\bsh_\w+\.out|\/proc\/\d+))/
  const plumbing = /^(?:echo|printf|sleep|date|true|cd|grep|head|tail|cat|wc|ls|jq|awk|sed|cut|sort|tr|test|\[|ps|git\s+(?:-C\s+\S+\s+)?(?:status|log|diff|show|branch|rev-parse|rev-list|remote|ls-remote|ls-files))(?:\s|$)/
  const all = parts(value.command)
  return all.some((part) => looks.test(part)) && all.every((part) => looks.test(part) || plumbing.test(part))
}

const stillRunning = (looks: number) =>
  `${WAITING} You have looked ${looks} times, and looking again doesn't make it finish sooner; each look costs the person credits. You are woken when it ends: AnonCode watches your background commands, and a process or GitHub run you have looked at. So just end your turn now, saying in one line what you are waiting for. If there is other work that doesn't depend on it, do that instead.`

/** The simple commands a command line is made of. */
function parts(command: string) {
  return command
    .replace(/\d*>&\d|\d*>\s*\/dev\/null/g, "")
    // Quoted text is an argument: a `|` in a jq filter doesn't start another command.
    .replace(/'[^']*'|"[^"]*"/g, (quoted) => quoted.replace(/[|;&\n]/g, " "))
    .split(/&&|\|\||[;|\n]/)
    .map((part) => part.trim())
    .filter(Boolean)
}

/** The chat was woken, or its background work ended: there is something new to look at. */
export function woken(guards: State): State {
  return { ...guards, checks: undefined }
}

/**
 * Before a call: the reason to refuse it, if it is a repeat that can't help or would leak a secret. `busy`: a command
 * this chat started is still running in the background, so a harmless command repeated is a wait for it.
 */
export function refusal(guards: State, tool: string, input: unknown, now = Date.now(), busy = false) {
  const secret = secretInCommand(tool, input)
  if (secret)
    return `Refused: this command has a login token or key written into it ("${secret}"). Commands show in the chat, the process list and logs, so it would leak. Don't copy tokens into commands: git and gh already have the person's GitHub login (check with \`gh auth status\`), and a key that must be passed can be read where it is kept, as in \`GH_TOKEN=$(gh auth token)\`. If no login works, tell the person.`
  const grab = screenGrab(tool, input)
  if (grab && guards.screenWarned !== callSignature(tool, input))
    return `Refused once: "${grab}" captures the person's real screen. That shows everything on it, other programs' private windows included, and their desktop may stop to ask them to allow it. Make the picture without their screen: the program's own screenshot or render-to-file, a headless browser (\`google-chrome --headless=new --hide-scrollbars --screenshot=out.png URL\`), or a private virtual display (\`xvfb-run\`) if one is installed. Then read the image file so it shows in the chat. Only if the person asked for a picture of their own screen, run this same command again and it goes through.`
  const failed = guards.failures[callSignature(tool, input)]
  if (failed && failed.count >= REPEAT_LIMIT)
    return `Refused: this exact ${tool} call has failed ${failed.count} times in a row with the same error ("${clip(failed.error, 200)}"). Running it again can't give a different result. Change the input or the approach, or tell the user what is blocking you.`
  if (guards.checks && guards.checks.count >= FREE_CHECKS && now - guards.checks.at < CHECK_AGAIN_MS && statusCheck(tool, input))
    return stillRunning(guards.checks.count)
  // Polling is a cycle too, but its own message says what to do instead, so it is checked first.
  const command = pollingCommand(tool, input)
  const waits = busy && (tool === "shell" || tool === "bash") && !works(tool, input)
  if (command && guards.poll?.command === command && guards.poll.count >= REPEAT_LIMIT) {
    if (waits) return stillRunning(guards.poll.count)
    return `Refused: you have run "${clip(command, 120)}" with a sleep ${guards.poll.count} times in a row, and it gave the same answer each time. Polling does not make it finish sooner. Wait for the notice that background work has ended, do something else meanwhile, or tell the user what you are waiting for.`
  }
  const period = cycle(guards.recent ?? [], callSignature(tool, input))
  if (period && waits) return stillRunning(REPEAT_LIMIT)
  if (period)
    return period === 1
      ? `Refused: this exact ${tool} call has already run ${REPEAT_LIMIT} times in a row. Nothing changed in between, so it can't give anything new (an edit is already made, a file already read, a command already run). Take a different step: look at what the result says, change something, or tell the user what is blocking you.`
      : `Refused: your last ${period * REPEAT_LIMIT} calls are the same ${period} calls repeated ${REPEAT_LIMIT} times, and this one would start the cycle again. Going round again can't give anything new. Take a different step: look at what the results say, change the approach, or tell the user what is blocking you.`
  const killer = killsAgent(tool, input)
  if (killer)
    return `Refused: "${clip(killer, 80)}" stops every process with that name, and the agent you are running in is one of them (it runs on bun), so this would end the session. Stop only your own process: by its PID (\`kill <pid>\`; \`$!\` right after starting it with &), by its port (\`fuser -k 3917/tcp\`), or by its script (\`pkill -f server.js\`).`
  return undefined
}

/**
 * After a call: count it. `output` is what a call that worked returned: a check whose answer changes (a download at
 * 10%, then 40%, then 80%) is making progress, so it is neither a cycle nor a stuck poll. Only the same answer again
 * counts as a repeat.
 */
export function after(guards: State, tool: string, input: unknown, failed: boolean, error = "", output?: string, now = Date.now()): State {
  // A call this guard refused never ran: it says nothing new about the call.
  if (failed && error.startsWith("Refused:")) return guards
  const signature = callSignature(tool, input)
  const failures = { ...guards.failures }
  const previous = failures[signature]
  if (failed && previous && previous.error === normalizeError(error)) failures[signature] = { count: previous.count + 1, error: previous.error }
  else if (failed) failures[signature] = { count: 1, error: normalizeError(error) }
  else delete failures[signature]
  const outcome = failed ? normalizeError(error) : output === undefined ? "ok" : `ok ${digest(output)}`
  const recent = [...(guards.recent ?? []), { call: signature, outcome }].slice(-RECENT)
  const command = pollingCommand(tool, input)
  const same = guards.poll?.command === command && guards.poll?.result === outcome
  const poll = command ? { command, count: same ? guards.poll!.count + 1 : 1, result: outcome } : tool === "shell" || tool === "bash" ? undefined : guards.poll
  // Other work in between (an edit, a build) makes a look worth something again.
  const checks = statusCheck(tool, input) ? { count: (guards.checks?.count ?? 0) + 1, at: now } : works(tool, input) ? undefined : guards.checks
  return { ...guards, failures, poll, recent, checks }
}

/**
 * What a command line does, without how its output is looked at: `cd kit && cargo test 2>&1 | grep error` and the same
 * piped to `tail` are the same work. The folder counts; a command that only reads is no work.
 */
export function workOf(command: string, workdir?: unknown) {
  const all = parts(command)
  const work = all.filter((part) => works("shell", { command: part }) && !/^(?:tee|less|more|uniq|column|xargs echo)\b/.test(part))
  if (!work.length) return undefined
  const folder = all.filter((part) => /^cd\s/.test(part))
  return [typeof workdir === "string" ? workdir : "", ...folder, ...work].map((part) => part.replace(/\s*(?:&|\d)?>{1,2}\s*[^\s>&]+/g, "").replace(/\s+/g, " ").trim()).join("\n")
}

/** The reason to refuse a command whose work this chat already has running: twice only makes both slower. */
export function duplicate(tool: string, input: unknown, running: { command: string; workdir?: unknown; pid?: number; since?: number }[], now = Date.now()) {
  if (tool !== "shell" && tool !== "bash") return undefined
  const { command, workdir } = (input ?? {}) as { command?: unknown; workdir?: unknown }
  const work = typeof command === "string" ? workOf(command, workdir) : undefined
  const twin = work && running.find((other) => workOf(other.command, other.workdir) === work)
  if (!twin) return undefined
  const minutes = twin.since === undefined ? 0 : Math.floor((now - twin.since) / 60_000)
  const age = minutes ? ` ${minutes} min ago` : ""
  const stop = twin.pid === undefined ? "" : ` (\`kill -- -${twin.pid}\`)`
  return `${WAITING} You already started this${age} and it hasn't ended ("${clip(twin.command, 160)}"). Filtering its output another way doesn't make it another command. A second copy makes both slower and can freeze the person's computer. You are woken with its output when it ends, so end your turn now, saying in one line what you are waiting for, or do work that doesn't depend on it. If you want the new one instead, stop the running one first${stop}, then start it.`
}

/** Whether a call gets on with something: an edit, a helper agent, or a command that does more than read. */
function works(tool: string, input: unknown) {
  if (tool !== "shell" && tool !== "bash") return ["edit", "write", "patch", "subagent"].includes(tool)
  const command = (input as { command?: unknown })?.command
  if (typeof command !== "string") return false
  const reads = /^(?:echo|printf|sleep|date|true|cd|grep|head|tail|cat|wc|ls|jq|awk|cut|sort|tr|test|\[|sed\s+-n|pwd|whoami|uptime|free|df|du|find|rg|file|which|git\s+(?:-C\s+\S+\s+)?(?:status|log|diff|show|branch|rev-parse|rev-list|remote|ls-remote|ls-files)|gh\s+(?:run|pr|auth|repo|release)\s+(?:view|list|status|checks)|ps|pgrep|kill\s+-0)(?:\s|$)/
  return !parts(command).every((part) => reads.test(part))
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
 * A shell command that kills processes by a name the agent itself runs under: `pkill bun`, `killall node`,
 * `pkill -f anoncode`, `kill -9 -1`. Returns the offending part. Killing by PID, port or a script's own name is left alone.
 */
export function killsAgent(tool: string, input: unknown) {
  if (tool !== "shell" && tool !== "bash") return undefined
  const command = typeof (input as { command?: unknown })?.command === "string" ? (input as { command: string }).command : ""
  const byName = /\b(?:pkill|killall)\b(?:\s+-(?:-?[a-zA-Z]+(?:[= ]\w+)?|\d+))*\s+['"]?(bun|node|nodejs|anoncode|opencode|bash|sh)['"]?(?=\s*(?:$|[;&|)]))/.exec(command)
  if (byName) return byName[0].trim()
  const everything = /\bkill\s+(?:-(?:9|KILL|TERM|s\s+\w+)\s+)?-1\b/.exec(command)
  return everything?.[0].trim()
}

/**
 * Before a read: whether to skip it, because the file has not changed since this conversation read it and that read is
 * still in what the model sees. Each version of a file is skipped once at most; reading it again goes through, so a
 * read that context compression left out can always be had again. `window` is what micro-compaction keeps: the newest
 * `keep` refetchable outputs, each clipped to `clip` characters (0: not clipped). An earlier read it cleared or clipped
 * is not skipped, since the model no longer has it.
 */
export function skipRead(guards: State, path: string, version: string, window?: { keep: number; clip: number }) {
  const seen = guards.reads[path]
  if (seen === undefined || seen.version !== version || seen.skipped) return false
  if (!window) return true
  if (seen.at !== undefined && (guards.refetched ?? 0) - seen.at >= window.keep) return false
  if (window.clip > 0 && (seen.length ?? 0) > window.clip) return false
  return true
}

export function noteRead(guards: State, path: string, version: string, skipped: boolean, length?: number): State {
  // A skipped read leaves the earlier one as the copy the model has.
  const earlier = guards.reads[path]
  const entry = skipped && earlier ? { ...earlier, skipped } : { version, skipped, at: guards.refetched ?? 0, length }
  return { ...guards, reads: { ...guards.reads, [path]: entry } }
}

/** A refetchable tool's output came back (see `refetched`). */
export function refetchable(guards: State): State {
  return { ...guards, refetched: (guards.refetched ?? 0) + 1 }
}

/** A file was written: whatever was read of it before is out of date. */
export function forgetRead(guards: State, path: string): State {
  const reads = { ...guards.reads }
  delete reads[path]
  return { ...guards, reads }
}

/** Errors differ in numbers that don't matter (times, line counts), but an exit code or HTTP status is kept: a retry
 * that now fails differently is not the same failure. */
export function normalizeError(error: string) {
  const kept: string[] = []
  const marked = error.replace(/\b(exit(?:ed)?(?: with)?(?: code| status)?|code|status|signal)\s*[:=]?\s*(\d+)\b/gi, (_, word: string, n: string) => {
    kept.push(`${word.toLowerCase()} ${n}`)
    return "\u0000"
  })
  return marked
    .replace(/\d+(\.\d+)?/g, "#")
    .replace(/\u0000/g, () => kept.shift() ?? "")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 300)
}

/** JSON with sorted keys, so the same input always gives the same signature. */
/** A short fingerprint of a result (FNV-1a), so the recent calls don't hold whole outputs. */
function digest(text: string) {
  let hash = 0x811c9dc5
  for (let i = 0; i < text.length; i++) hash = Math.imul(hash ^ text.charCodeAt(i), 0x01000193)
  return `${(hash >>> 0).toString(36)}:${text.length}`
}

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

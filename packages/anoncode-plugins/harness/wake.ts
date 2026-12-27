export * as Wake from "./wake"

/**
 * The fallback for a chat that ends its turn to wait for something and is never woken.
 *
 * A chat is woken when one of its own background commands or helper agents ends. That can fail: a wake-up recovered
 * after a restart waits for the next one, a command started with `&` or `nohup` isn't tracked at all, and a model that
 * says "I'll carry on once it finishes" may be waiting for nothing of its own. When a chat goes idle this keeps a
 * watch on it, and a tick reminds it once each when:
 *
 * - everything it was waiting on has ended, but it wasn't woken within LOST_WAKE_MS;
 * - its last reply promises to carry on later, but nothing of its own is running (after EMPTY_PROMISE_MS);
 * - work it waited on that AnonCode didn't start (a process, a GitHub run: see waits.ts) has ended;
 * - it has waited LONG_WAIT_MS on work that is still running: a check that the work isn't stuck.
 *
 * A chat that answers a reminder with "still waiting" goes idle again with a new watch, so the second reminder about the
 * same promise comes only after REMIND_AGAIN_MS: the caller passes how many it has had since the person last wrote.
 *
 * Anything that starts the chat again (a wake, a message, an interrupt) ends the watch. A command that hangs forever is
 * also handled by the shell tool itself: one that prints nothing for long is reported, then stopped.
 */

export const LOST_WAKE_MS = 45_000
/** After outside work ends: a moment for a notice from the chat's own command, which may be the same work, to come first. */
export const OUTSIDE_MS = 8_000
export const EMPTY_PROMISE_MS = 20_000
export const LONG_WAIT_MS = 30 * 60_000
export const REMIND_AGAIN_MS = 30 * 60_000

export type Item = { key: string; label: string; outside?: boolean; server?: boolean }

/** A command that is meant to keep running, so waiting long on it means nothing. */
export const SERVER = /\b(?:serve|server|dev|start|watch|vite|nodemon|http\.server|runserver|uvicorn|gunicorn|nginx)\b|\btail\s+-[fF]/

export type Watch = {
  since: number
  /** Work of its own still running when it went idle. */
  pending: Item[]
  /** Work that has ended since, and when the last of it did. */
  ended: Item[]
  endedAt?: number
  /** When outside work ended. That wakes the chat whatever else still runs. */
  outsideAt?: number
  /** The last reply says it will carry on later. */
  promised: boolean
  /** How long to leave a promise with nothing running before reminding. */
  emptyAfter: number
  /** Each reminder is sent once per watch. */
  sent: { outside?: boolean; lost?: boolean; empty?: boolean; long?: boolean }
}

export type Background =
  | { kind: "shell"; sessionID: string; shellID: string; command: string }
  | { kind: "subagent"; sessionID: string; childSessionID: string; description: string }
  | { kind: "image"; sessionID: string; path: string }

export function key(work: Background) {
  if (work.kind === "shell") return `shell:${work.shellID}`
  if (work.kind === "subagent") return `subagent:${work.childSessionID}`
  return `image:${work.path}`
}

function label(work: Background) {
  const clip = (text: string) => (text.length > 80 ? `${text.slice(0, 79)}…` : text)
  if (work.kind === "shell") return `the command \`${clip(work.command.split("\n")[0] ?? "")}\``
  if (work.kind === "subagent") return `the helper agent "${clip(work.description)}"`
  return "the image being made"
}

/** Phrases that say the turn ends to wait for something: "I'll push once it finishes", "when the build is done". */
const PROMISE =
  /\b(?:once|when|after|as soon as)\s+(?:it|this|that|they|these|those|the\s+[\w./-]+(?:\s+[\w./-]+){0,2})\s+(?:finish(?:es)?|is\s+(?:done|finished|complete|over|ready)|are\s+(?:done|finished)|complete[sd]?|ends|passes|pass|succeeds|lands|comes\s+back|returns)\b|\bI'?ll\s+(?:wait|check\s+back|come\s+back|be\s+(?:notified|woken|told)|get\s+(?:notified|woken))\b|\b(?:when|once)\s+I'?m\s+(?:notified|woken|told)\b|\bwaiting\s+(?:for|on)\s+(?:it|the|that|this)\b/i

export function promises(text: string) {
  return PROMISE.test(text)
}

/** A new watch, as a chat goes idle. `background` is everything listed; only the chat's own work wakes it. */
export function start(now: number, sessionID: string, background: readonly Background[], lastText: string, reminded = 0): Watch {
  const pending = background
    .filter((work) => work.sessionID === sessionID)
    .map((work) => ({ key: key(work), label: label(work), server: work.kind === "shell" && SERVER.test(work.command) }))
  return { since: now, pending, ended: [], promised: promises(lastText), emptyAfter: reminded > 0 ? REMIND_AGAIN_MS : EMPTY_PROMISE_MS, sent: {} }
}

/** The chat also waits on this work, which AnonCode didn't start. */
export function outside(watch: Watch, item: { key: string; label: string }): Watch {
  if (watch.pending.some((known) => known.key === item.key)) return watch
  return { ...watch, pending: [...watch.pending, { key: item.key, label: item.label, outside: true }] }
}

/** Work with this key ended. */
export function ended(watch: Watch, workKey: string, now: number): Watch {
  const done = watch.pending.find((item) => item.key === workKey)
  if (!done) return watch
  const pending = watch.pending.filter((item) => item.key !== workKey)
  return { ...watch, pending, ended: [...watch.ended, done], endedAt: pending.length === 0 ? now : watch.endedAt, outsideAt: done.outside ? now : watch.outsideAt }
}

const list = (items: readonly Item[]) => items.map((item) => item.label).join(", ")

/** The reminder due now, if any. */
export function due(watch: Watch, now: number): { kind: "lost" | "empty" | "long" | "outside"; text: string } | undefined {
  if (watch.outsideAt !== undefined) {
    if (watch.sent.outside || now - watch.outsideAt < OUTSIDE_MS) return undefined
    return { kind: "outside", text: OUTSIDE(list(watch.ended.filter((item) => item.outside))) }
  }
  if (watch.pending.length === 0 && watch.endedAt !== undefined) {
    if (!watch.sent.lost && now - watch.endedAt >= LOST_WAKE_MS) return { kind: "lost", text: LOST(list(watch.ended)) }
    return undefined
  }
  if (watch.pending.length === 0) {
    if (watch.promised && !watch.sent.empty && now - watch.since >= watch.emptyAfter) return { kind: "empty", text: EMPTY }
    return undefined
  }
  const waited = watch.promised ? watch.pending : watch.pending.filter((item) => !item.server)
  if (waited.length > 0 && !watch.sent.long && now - watch.since >= LONG_WAIT_MS)
    return { kind: "long", text: LONG(list(waited), Math.round((now - watch.since) / 60_000)) }
  return undefined
}

export const OUTSIDE = (what: string) => `What you were waiting for has ended: ${what}. Look at its result once and carry on with what you said you'd do next.`

export const LOST = (what: string) =>
  `Wake-up check: ${what} has ended, but this chat wasn't woken to hear about it. Look at how it ended (its output or the notice above) and carry on with what you said you'd do next.`

export const EMPTY = `Wake-up check: you ended your turn saying you'd carry on once something finishes, but nothing of yours is running in the background, so nothing would have woken you. Check now whether it has finished (its output, the process, the file it writes) and carry on. If you're waiting on a GitHub run, start \`gh run watch <run id> --exit-status\` once with the shell tool's background option and end your turn: it wakes you when the run ends. If it is something else outside this chat and it isn't done, don't keep checking: tell the person what you're waiting for and end your turn. Start long commands with the shell tool's background option, so you're woken when they end: a command started with &, nohup or setsid isn't tracked.`

export const LONG = (what: string, minutes: number) =>
  `Wake-up check: this chat has waited ${minutes} minutes on ${what}, which is still running. Look at what it has printed. If it is stuck, stop it and do it another way; if it is still making progress, say so in one line and end your turn again.`

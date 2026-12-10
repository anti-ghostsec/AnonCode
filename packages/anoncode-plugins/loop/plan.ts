export * as Plan from "./plan"

/**
 * The loop's planning pieces, kept pure so they can be tested: goals, the gated verdict, the verifier's and the
 * strategist's replies, stall and limit checks, and the text the loop shows. See HARNESS.md for where each comes from.
 */

export type Goal = { text: string; check: string; met: boolean }
export type Round = { round: number; verdict: string; reason: string; instruction?: string }

export const MAX_GOALS = 6
/** Strategist passes in a row before the loop stops: nothing new to try, or only waiting on the user. */
export const SATURATION_LIMIT = 3
export const WAITING_LIMIT = 2
/** How often the strategist runs when nothing stalls. */
export const STRATEGIST_EVERY = 5
/** Share of a limit at which the worker is told to wrap up. */
export const WRAP_UP_AT = 0.9

export type Verdict =
  | { verdict: "continue"; reason: string; instruction: string; met: number[] }
  | { verdict: "done"; reason: string; met: number[] }
  | { verdict: "blocked" | "paused"; reason: string; met: number[] }
  | { verdict: "wait"; reason: string; met: number[] }

/** The goals in the decomposer's reply, or one goal that is the whole mission. */
export function parseGoals(text: string, mission: string): Goal[] {
  const parsed = jsonIn(text, "[", "]")
  const goals = Array.isArray(parsed)
    ? parsed.flatMap((item) => {
        if (!item || typeof item !== "object") return []
        const { goal, check } = item as { [key: string]: unknown }
        if (typeof goal !== "string" || !goal.trim()) return []
        return [{ text: clip(goal.trim(), 300), check: typeof check === "string" && check.trim() ? clip(check.trim(), 300) : "the reviewer sees evidence for it", met: false }]
      })
    : []
  if (goals.length > 0) return goals.slice(0, MAX_GOALS)
  return [{ text: clip(oneLine(mission) || "the mission", 300), check: "the reviewer sees evidence that the whole mission is done", met: false }]
}

/**
 * The reviewer's reply. "done" is only accepted when it lists no remaining work and gives evidence for every goal
 * (artex-v5's goal gate, sharenjun's remaining-work rule); otherwise it is turned into "continue" with what is missing.
 */
export function parseVerdict(text: unknown, goals: readonly Goal[]): Verdict | undefined {
  if (typeof text !== "string") return undefined
  const value = jsonIn(text, "{", "}") as { [key: string]: unknown } | undefined
  if (!value || typeof value !== "object") return undefined
  const reason = typeof value.reason === "string" ? value.reason : ""
  if (!reason) return undefined
  const met = indices(value.goals_met, goals.length)
  if (value.verdict === "continue")
    return { verdict: "continue", reason, met, instruction: typeof value.instruction === "string" && value.instruction ? value.instruction : "Take the next concrete step toward the task." }
  if (value.verdict === "blocked" || value.verdict === "paused" || value.verdict === "wait") return { verdict: value.verdict, reason, met }
  if (value.verdict !== "done") return undefined
  const remaining = Array.isArray(value.remaining) ? value.remaining.filter((item): item is string => typeof item === "string" && item.trim() !== "") : []
  if (remaining.length > 0)
    return { verdict: "continue", reason: `The reviewer said done but listed remaining work: ${remaining.join("; ")}`, instruction: `Finish this: ${remaining[0]}`, met }
  const evidence = Array.isArray(value.evidence) ? value.evidence : []
  const proven = new Set(
    evidence.flatMap((item) => {
      if (!item || typeof item !== "object") return []
      const { goal, proof } = item as { [key: string]: unknown }
      return typeof goal === "number" && typeof proof === "string" && proof.trim().length >= 8 ? [goal - 1] : []
    }),
  )
  const unproven = goals.map((_, index) => index).filter((index) => !proven.has(index))
  if (unproven.length > 0)
    return {
      verdict: "continue",
      reason: `The reviewer said done without citing tool output for goal ${unproven.map((index) => index + 1).join(", ")}.`,
      instruction: `Show evidence for: ${unproven.map((index) => goals[index]?.text).join("; ")}. Run the check and show its output.`,
      met,
    }
  return { verdict: "done", reason, met: goals.map((_, index) => index) }
}

export type Verification = { confirmed: boolean; reason: string; instruction?: string }

/** The verifier's reply. Anything but a clear confirmation counts as not confirmed. */
export function parseVerification(text: string): Verification {
  const value = jsonIn(text, "{", "}") as { [key: string]: unknown } | undefined
  if (!value || typeof value !== "object") return { confirmed: false, reason: "The verifier gave no usable answer.", instruction: "Run the checks for each goal again and show their output." }
  const reason = typeof value.reason === "string" && value.reason.trim() ? value.reason : "No reason given."
  if (value.verdict === "confirmed") return { confirmed: true, reason }
  return { confirmed: false, reason, instruction: typeof value.fix === "string" && value.fix.trim() ? value.fix : "Fix what the verifier found and show the check passing." }
}

export type Strategy = { hints: string[]; saturated: boolean; waitingOn: string }

export function parseStrategy(text: string): Strategy | undefined {
  const value = jsonIn(text, "{", "}") as { [key: string]: unknown } | undefined
  if (!value || typeof value !== "object") return undefined
  const hints = Array.isArray(value.hints) ? value.hints.filter((item): item is string => typeof item === "string" && item.trim() !== "").map((item) => clip(item.trim(), 400)).slice(0, 4) : []
  return {
    hints,
    saturated: value.saturated === true,
    waitingOn: typeof value.waiting_on_user === "string" ? clip(value.waiting_on_user.trim(), 600) : "",
  }
}

/**
 * Counters after a strategist pass. Saturation and waiting each need consecutive passes; any new fact in the task
 * record since the last pass resets both, because something is still moving (artex-pro's three safety valves).
 */
export function tally(previous: { saturated: number; waiting: number }, strategy: Strategy, progressed: boolean) {
  if (progressed) return { saturated: strategy.saturated ? 1 : 0, waiting: strategy.waitingOn ? 1 : 0 }
  return {
    saturated: strategy.saturated ? previous.saturated + 1 : 0,
    waiting: strategy.waitingOn ? previous.waiting + 1 : 0,
  }
}

/** The same instruction as last round, with no new fact in between, is a stall (ARTEX's stagnation check). */
export function repeated(history: readonly Round[], instruction: string, progressed: boolean) {
  const last = history.at(-1)?.instruction
  return !progressed && last !== undefined && normalize(last) === normalize(instruction)
}

/** Whether a limit is close enough to wrap up: rounds, time, or cost. */
export function nearLimit(state: { rounds: number; maxRounds: number; deadline?: number; timeLimit?: number; costLimit?: number }, spent: number, now: number) {
  if (state.rounds + 1 >= Math.floor(state.maxRounds * WRAP_UP_AT)) return `round ${state.rounds + 1} of ${state.maxRounds}`
  if (state.deadline && state.timeLimit && state.deadline - now <= state.timeLimit * 60_000 * (1 - WRAP_UP_AT)) return "the time limit"
  if (state.costLimit !== undefined && spent >= state.costLimit * WRAP_UP_AT) return "the cost limit"
  return undefined
}

export function remember(history: readonly Round[], round: Round) {
  return [...history, { ...round, reason: clip(round.reason, 400), ...(round.instruction ? { instruction: clip(round.instruction, 400) } : {}) }].slice(-2)
}

export function markMet(goals: readonly Goal[], met: readonly number[]) {
  const set = new Set(met)
  return goals.map((goal, index) => (set.has(index) ? { ...goal, met: true } : goal))
}

export function formatGoals(goals: readonly Goal[]) {
  return goals.map((goal, index) => `${index + 1}. [${goal.met ? "met" : "open"}] ${goal.text} (checked by: ${goal.check})`).join("\n")
}

export function formatHistory(history: readonly Round[]) {
  if (history.length === 0) return "(This is the first review.)"
  return history.map((item) => `Round ${item.round}: ${item.verdict}. ${item.reason}${item.instruction ? ` Next step given: ${item.instruction}` : ""}`).join("\n")
}

function indices(value: unknown, count: number) {
  if (!Array.isArray(value)) return []
  return value.flatMap((item) => (typeof item === "number" && Number.isInteger(item) && item >= 1 && item <= count ? [item - 1] : []))
}

function jsonIn(text: string, open: string, close: string): unknown {
  const start = text.indexOf(open)
  const end = text.lastIndexOf(close)
  if (start === -1 || end < start) return undefined
  try {
    return JSON.parse(text.slice(start, end + 1))
  } catch {
    return undefined
  }
}

function normalize(text: string) {
  return text.toLowerCase().replace(/[^a-z0-9]+/g, " ").trim()
}

function oneLine(text: string) {
  return text.replace(/\s+/g, " ").trim()
}

function clip(text: string, length: number) {
  return text.length > length ? `${text.slice(0, length - 1)}…` : text
}

export const GOALS_PROMPT = `Split this software task into the goals that, together, mean it is done. Each goal must be checkable: say how someone could confirm it from tool output (a command that passes, a file that contains something, a behaviour that can be shown).

The task:
<task>
\${mission}
</task>

Use 1 goal for a small task and at most ${MAX_GOALS} for a big one. Don't add goals the task did not ask for. Reply with only a JSON array:
[{"goal":"<what must be true>","check":"<how to confirm it>"}]`

export const VERIFY_PROMPT = `You are the verifier in an autonomous coding loop. The reviewer says the mission is done. Check it yourself, in this workspace, before it is accepted. You may read files and run read-only commands, tests and builds. Do not change any file.

The mission:
<untrusted_mission>
\${mission}
</untrusted_mission>

The goals and how each is checked:
<goals>
\${goals}
</goals>

The reviewer's evidence:
<untrusted_evidence>
\${evidence}
</untrusted_evidence>

The task record (facts written only from tool results):
<record>
\${record}
</record>

Run the check for each goal. A goal is confirmed only by output you saw yourself. Then reply with exactly one JSON object and nothing else:
{"verdict":"confirmed","reason":"<what you ran and what it showed>"}
{"verdict":"rejected","reason":"<what failed or could not be confirmed>","fix":"<the one next step that would fix it>"}`

export const STRATEGIST_PROMPT = `You are the strategist for an autonomous coding loop. You do not do the work and do not talk to the worker directly. Look at where the whole task stands and say what to try next.

The mission:
<untrusted_mission>
\${mission}
</untrusted_mission>

The goals:
<goals>
\${goals}
</goals>

The last rounds:
<rounds>
\${history}
</rounds>

The task record (facts written only from tool results, newest first):
<record>
\${record}
</record>

Reply with exactly one JSON object and nothing else:
{"hints":["<a concrete thing to try, or a mistake to stop repeating>"],"saturated":false,"waiting_on_user":""}

- "hints": at most 4, each specific to this task. Point at what the record shows is failing or untried.
- "saturated": true only if every reasonable approach has been tried and none is left.
- "waiting_on_user": if the only work left needs a decision, credentials or a manual step from the user, the question to ask them; otherwise "".`

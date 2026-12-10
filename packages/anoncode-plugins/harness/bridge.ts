export * as Bridge from "./bridge"

/**
 * What the loop and harness plugins share. Both run in the agent's server process, but each location loads its own
 * plugin instances, so the shared state lives on one process-wide object (as the loop's boot ID already does).
 *
 * - The loop writes a conversation's goals; the harness shows them in the brief and its stop checks read them.
 * - The harness writes the task record; the loop's verifier, strategist and stall check read it.
 * - The loop says when it finishes, so the harness can extract lessons.
 * - The harness says why it stopped a turn, so a loop that pauses on that stop gives the real reason.
 */
import type { TaskRecord } from "./record"

export type Goal = { text: string; check: string; met: boolean }

type Shared = {
  goals: Map<string, Goal[]>
  loops: Set<string>
  records: Map<string, TaskRecord.State>
  finished: ((sessionID: string, task: string) => void)[]
  stuck: Map<string, string>
}

const holder = globalThis as { __anoncodeHarness?: Shared }
const shared: Shared = (holder.__anoncodeHarness ??= {
  goals: new Map(),
  loops: new Set(),
  records: new Map(),
  finished: [],
  stuck: new Map(),
})

export const goals = (sessionID: string) => shared.goals.get(sessionID) ?? []
export const setGoals = (sessionID: string, list: Goal[] | undefined) =>
  list ? shared.goals.set(sessionID, list) : shared.goals.delete(sessionID)

/** Whether a reviewer loop is running in a conversation (its own checks then replace the harness's stop checks). */
export const loopActive = (sessionID: string) => shared.loops.has(sessionID)
export const setLoopActive = (sessionID: string, active: boolean) =>
  active ? shared.loops.add(sessionID) : shared.loops.delete(sessionID)

export const record = (sessionID: string) => shared.records.get(sessionID)
export const setRecord = (sessionID: string, value: TaskRecord.State) => shared.records.set(sessionID, value)

export const onLoopFinished = (listener: (sessionID: string, task: string) => void) => {
  shared.finished.push(listener)
  return () => {
    shared.finished = shared.finished.filter((item) => item !== listener)
  }
}
export const loopFinished = (sessionID: string, task: string) => shared.finished.forEach((listener) => listener(sessionID, task))

/** The harness stopped this conversation's turn, and why. Read once by whoever reports the stop. */
export const setStuck = (sessionID: string, reason: string) => shared.stuck.set(sessionID, reason)
export const takeStuck = (sessionID: string) => {
  const reason = shared.stuck.get(sessionID)
  shared.stuck.delete(sessionID)
  return reason
}

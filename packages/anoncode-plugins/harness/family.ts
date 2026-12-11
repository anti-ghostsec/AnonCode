export * as Family from "./family"

import type { TaskRecord } from "./record"

/**
 * Shared findings (from ARTEX workers posting facts to a shared graph): a parent and its subagents see what the
 * others' tool results showed (checks run, failures, files changed), so none of them redoes work another has done.
 * Each agent still writes only its own record; this only reads the others'.
 */

export type Member = { sessionID: string; label: string; record: TaskRecord.State | undefined }

const PER_MEMBER = 8
const TOTAL = 24

export function brief(members: readonly Member[]) {
  const lines: string[] = []
  for (const member of members) {
    const facts = (member.record?.facts ?? []).filter((fact) => fact.text !== "" && (fact.kind === "check" || fact.kind === "failure" || fact.kind === "file"))
    // Checks and failures say the most; files changed after them. Newest first within each.
    const ranked = [...facts.filter((fact) => fact.kind !== "file").toReversed(), ...facts.filter((fact) => fact.kind === "file").toReversed()]
    for (const fact of ranked.slice(0, PER_MEMBER)) lines.push(`- [${member.label}] ${fact.text}`)
  }
  if (lines.length === 0) return ""
  return [
    "Found by the other agents on this task (from their tool results; their file paths are in their own folders). Don't redo what they did; build on it:",
    ...lines.slice(0, TOTAL),
  ].join("\n")
}

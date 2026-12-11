export * as Leases from "./leases"

/**
 * File leases (from ARTEX's leases on what each worker is working on): the first agent to edit a file holds it while
 * it keeps working, and another agent in the same folder (the parent, or a subagent running beside it) is refused an
 * edit to it, so two agents never clobber each other's changes. A subagent in its own checkout edits other paths, so
 * it never clashes. A lease ends when its holder's turn ends, or after it has not edited for `TTL_MS`.
 */

export const TTL_MS = 10 * 60_000

export type Lease = { sessionID: string; label: string; at: number }
export type Table = Map<string, Lease>

/**
 * Takes or renews the lease on `file`; returns who holds it instead, if someone else does. A subagent takes over its
 * parent's lease (`parentID`): the parent handed the work down and is waiting or doing other things, while the parent
 * is refused a file its running subagent holds.
 */
export function claim(table: Table, file: string, sessionID: string, label: string, now: number, parentID?: string): Lease | undefined {
  const held = table.get(file)
  if (held && held.sessionID !== sessionID && held.sessionID !== parentID && now - held.at < TTL_MS) return held
  table.set(file, { sessionID, label, at: now })
  return undefined
}

/** Ends every lease a session holds. */
export function release(table: Table, sessionID: string) {
  for (const [file, lease] of table) if (lease.sessionID === sessionID) table.delete(file)
}

/** The files an edit, write or patch call is about to change, as written in its input. */
export function targets(tool: string, input: unknown): string[] {
  const value = (input ?? {}) as { path?: unknown; patchText?: unknown }
  if ((tool === "edit" || tool === "write") && typeof value.path === "string") return [value.path]
  if (tool === "patch" && typeof value.patchText === "string")
    return [...value.patchText.matchAll(/^\*\*\* (?:Add File|Update File|Delete File|Move to): (.+)$/gm)].map((match) => match[1]!.trim())
  return []
}

export const REFUSED = (file: string, holder: Lease) =>
  `Refused: ${file} is being edited right now by another agent working in this folder (${holder.label}). Editing it too would clobber its changes. Work on other files, wait until it has finished, or leave the edits to that file to it. For subagents that edit the same files at once, start them with isolation "worktree".`

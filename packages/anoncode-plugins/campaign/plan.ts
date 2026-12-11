export * as CampaignPlan from "./plan"

/**
 * The campaign planner's prompt and the checks on its plan (from ARTEX's campaign layer over many workers): a big task
 * is split into parts that touch different files, each part goes to its own worker in its own checkout, and the parts
 * are merged and checked as a whole at the end.
 */

export const MAX_PARTS = 4

export type Part = { title: string; instructions: string; files: string[] }
export type Plan = { parts: Part[]; check: string }

export const PLAN_PROMPT = `You split a coding task into parts that separate workers can do at the same time, each in its own copy of the project, without talking to each other.

The task:
<task>
\${task}
</task>

A map of the project's source files (path, length, and the line and first line of what each defines):
<map>
\${map}
</map>

Rules:
- 2 to ${MAX_PARTS} parts, only if the task really splits that way. Parts must not edit the same files: give each part the files it will change, and no file in two parts. Creating a new file counts as changing it.
- Each part's instructions must stand alone: the worker sees only its own part and the task, not the other parts' work.
- If the task does not split into independent parts (one change everything else depends on, or all of it in one or two files), give exactly one part.
- "check" is one shell command that shows the whole task works once all parts are merged (the project's tests or build), or "" if there is none.

Reply with JSON only:
{"parts": [{"title": "3-6 words", "instructions": "what to do, in full", "files": ["path/one.ts", "path/two.ts"]}], "check": "bun test"}`

/** Reads the planner's reply. A plan with overlapping parts, or none, is not usable: the caller runs the task as one. */
export function parse(reply: string): { plan?: Plan; problem?: string } {
  const json = /\{[\s\S]*\}/.exec(reply.replace(/<think>[\s\S]*?<\/think>/g, ""))?.[0]
  if (!json) return { problem: "The planner did not answer with a plan." }
  let value: unknown
  try {
    value = JSON.parse(json)
  } catch {
    return { problem: "The planner's plan is not valid JSON." }
  }
  const raw = (value as { parts?: unknown }).parts
  if (!Array.isArray(raw) || raw.length === 0) return { problem: "The plan has no parts." }
  const parts: Part[] = raw.slice(0, MAX_PARTS).flatMap((item) => {
    const part = item as { title?: unknown; instructions?: unknown; files?: unknown }
    if (typeof part.instructions !== "string" || !part.instructions.trim()) return []
    const files = Array.isArray(part.files) ? part.files.filter((file): file is string => typeof file === "string" && file.trim() !== "").map(normalize) : []
    return [{ title: typeof part.title === "string" && part.title.trim() ? part.title.trim().slice(0, 80) : "part", instructions: part.instructions.trim(), files }]
  })
  if (parts.length === 0) return { problem: "The plan has no usable parts." }
  const owner = new Map<string, string>()
  for (const part of parts)
    for (const file of part.files) {
      const other = owner.get(file)
      if (other !== undefined && other !== part.title) return { problem: `Two parts ("${other}" and "${part.title}") would both change ${file}.` }
      owner.set(file, part.title)
    }
  if (parts.length > 1 && parts.some((part) => part.files.length === 0)) return { problem: "A part does not say which files it changes, so it can't be kept apart from the others." }
  const check = typeof (value as { check?: unknown }).check === "string" ? ((value as { check: string }).check).trim() : ""
  return { plan: { parts, check } }
}

function normalize(file: string) {
  return file.trim().replace(/^\.\//, "")
}

export function workerPrompt(task: string, part: Part, others: readonly Part[], checkout: string) {
  return [
    `You are one of ${others.length + 1} workers on a larger task. Each worker has its own copy of the project; you work in ${checkout}. The parts are merged when all workers have finished.`,
    "",
    `The whole task, for context:\n${task}`,
    "",
    `Your part: ${part.title}\n${part.instructions}`,
    "",
    part.files.length ? `Change only these files: ${part.files.join(", ")}. If your part truly needs another file changed, say so in your report instead of changing it.` : "",
    others.length ? `The other workers are doing these parts; don't do them:\n${others.map((other) => `- ${other.title}${other.files.length ? ` (${other.files.join(", ")})` : ""}`).join("\n")}` : "",
    "",
    "Don't commit. When your part is done, run what checks it (its tests, or a build), and end with a short report: what you changed, what you checked and how it came out, and anything left for the others.",
  ]
    .filter((line, index, all) => line !== "" || all[index - 1] !== "")
    .join("\n")
}

export type Outcome = { part: Part; sessionID?: string; report: string; merged: "applied" | "nothing" | "conflict" | "failed"; files: string[]; detail?: string }

export function finalPrompt(task: string, outcomes: readonly Outcome[], check: string) {
  const lines = outcomes.map((outcome) => {
    const state =
      outcome.merged === "applied"
        ? `merged (${outcome.files.length} file${outcome.files.length === 1 ? "" : "s"}: ${outcome.files.join(", ")})`
        : outcome.merged === "nothing"
          ? "changed nothing"
          : outcome.merged === "conflict"
            ? `NOT merged: its changes clash with this folder. ${outcome.detail ?? ""}`
            : `FAILED: ${outcome.detail ?? "the worker did not finish"}`
    return `### ${outcome.part.title}: ${state}\nWorker's report:\n${outcome.report.trim().slice(0, 3_000) || "(none)"}`
  })
  const failed = outcomes.some((outcome) => outcome.merged === "conflict" || outcome.merged === "failed")
  return [
    "The campaign's workers have finished, and their changes are merged into this folder where they applied cleanly.",
    "",
    `The task:\n${task}`,
    "",
    ...lines,
    "",
    "Now check the whole thing:",
    check ? `- Run \`${check}\`, and anything else that shows the task works as a whole.` : "- Run the project's tests or build, whatever shows the task works as a whole.",
    "- Fix what fails, especially where the parts meet.",
    failed ? "- Finish the parts that did not merge or failed: do them here, using their reports (a kept patch can be applied by hand)." : "",
    "- Then tell the user what was done and what the checks showed.",
  ]
    .filter(Boolean)
    .join("\n")
}

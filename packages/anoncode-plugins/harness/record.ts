export * as TaskRecord from "./record"

/**
 * The task record: what really happened in a conversation, taken from tool results only.
 *
 * From the step-net research: facts come from watched outcomes, never from the model's own description; there is one
 * fact per thing, the newest one wins, and each kind of fact has one fixed wording. Each fact has a key that names the
 * thing it is about (`file:src/a.ts`, `check:test:bun test`), so a later result about the same thing replaces it.
 */

export type Kind = "file" | "command" | "check" | "failure" | "todo"

export type Fact = {
  key: string
  kind: Kind
  /** The fixed one-line wording. */
  text: string
  /** More detail (an error's first lines, a command's output tail), shown only when it is relevant. */
  detail?: string
  /** The step (tool call count in this conversation) when it was last written. */
  step: number
  ok: boolean
}

export type State = { step: number; facts: Fact[] }

export const empty = (): State => ({ step: 0, facts: [] })

const MAX_FACTS = 400
const MAX_DETAIL = 1_200

/** Writes a fact, replacing an older one with the same key. */
export function put(record: State, fact: Omit<Fact, "step">): State {
  const facts = record.facts.filter((item) => item.key !== fact.key)
  facts.push({ ...fact, detail: fact.detail ? clip(fact.detail, MAX_DETAIL) : undefined, step: record.step })
  return { step: record.step, facts: facts.slice(-MAX_FACTS) }
}

export function get(record: State, key: string) {
  return record.facts.find((fact) => fact.key === key)
}

export type ToolEvent = {
  tool: string
  input: unknown
  status: "completed" | "error"
  /** The tool's structured output, when it has one. */
  output?: unknown
  /** The text the model was shown. */
  text?: string
  error?: string
}

/** The facts one tool result writes. Each tool result also counts as one step. */
export function observe(record: State, event: ToolEvent): State {
  const next = { ...record, step: record.step + 1 }
  // Each call sends the whole list, so the new one replaces the old: a todo that was reworded or dropped is gone.
  const facts = replacesTodos(event) ? next.facts.filter((fact) => fact.kind !== "todo") : next.facts
  return factsOf(event).reduce(put, { ...next, facts })
}

function replacesTodos(event: ToolEvent) {
  return (event.tool === "todowrite" || event.tool === "todo") && event.status === "completed" && isRecord(event.input) && Array.isArray(event.input.todos)
}

/** A saved record without the leftovers of older todo lists, which earlier versions kept. One list is one step. */
export function latestTodos(record: State): State {
  const newest = Math.max(...record.facts.filter((fact) => fact.kind === "todo").map((fact) => fact.step))
  return { ...record, facts: record.facts.filter((fact) => fact.kind !== "todo" || fact.step === newest) }
}

function factsOf(event: ToolEvent): Omit<Fact, "step">[] {
  const input = (event.input ?? {}) as { [key: string]: unknown }
  const failed = event.status === "error"
  const error = event.error ?? ""
  const tool = event.tool

  if (tool === "edit" || tool === "write") {
    const path = typeof input.path === "string" ? input.path : "(unknown file)"
    if (failed) return [failure(tool, path, error)]
    const verb = tool === "write" ? (isRecord(event.output) && event.output.existed === false ? "created" : "rewritten") : "edited"
    return [{ key: `file:${path}`, kind: "file", text: `${path}: ${verb}`, ok: true }, clearFailure(tool, path)]
  }

  if (tool === "patch") {
    if (failed) return [failure(tool, "patch", error)]
    const applied = isRecord(event.output) && Array.isArray(event.output.applied) ? event.output.applied : []
    return applied.flatMap((item) => {
      if (!isRecord(item) || typeof item.target !== "string") return []
      const verb = item.type === "add" ? "created" : item.type === "delete" ? "deleted" : "edited"
      return [{ key: `file:${item.target}`, kind: "file" as const, text: `${item.target}: ${verb}`, ok: true }]
    })
  }

  if (tool === "shell" || tool === "bash") {
    const command = typeof input.command === "string" ? input.command.trim() : ""
    if (!command) return []
    const output = isRecord(event.output) ? event.output : {}
    if (output.status === "running") return [{ key: `command:${command}`, kind: "command", text: `\`${clip(oneLine(command), 120)}\`: running in the background`, ok: true }]
    const exit = typeof output.exit === "number" ? output.exit : failed ? undefined : 0
    const timedOut = output.timeout === true
    const ok = !failed && exit === 0 && !timedOut
    const outcome = timedOut ? "timed out" : exit === undefined ? `failed (${clip(oneLine(error), 120)})` : ok ? "exit 0" : `exit ${exit}`
    const tail = typeof output.output === "string" ? output.output : event.text ?? error
    const check = checkKind(command)
    const facts: Omit<Fact, "step">[] = [
      { key: `command:${command}`, kind: "command", text: `\`${clip(oneLine(command), 120)}\`: ${outcome}`, detail: ok ? undefined : tailOf(tail), ok },
    ]
    if (check) facts.push({ key: `check:${check}:${command}`, kind: "check", text: `${check} \`${clip(oneLine(command), 100)}\`: ${ok ? "passed" : `FAILED (${outcome})`}`, detail: ok ? undefined : firstError(tail), ok })
    return facts
  }

  if (tool === "todowrite" || tool === "todo") {
    if (failed) return [failure(tool, "todo list", error)]
    const todos = Array.isArray(input.todos) ? input.todos : []
    return [
      ...todos.flatMap((item) => {
        if (!isRecord(item) || typeof item.content !== "string") return []
        const status = typeof item.status === "string" ? item.status : "pending"
        return [{ key: `todo:${item.content}`, kind: "todo" as const, text: `[${status}] ${clip(oneLine(item.content), 140)}`, ok: status === "completed" || status === "cancelled" }]
      }),
      clearFailure(tool, "todo list"),
    ]
  }

  if (failed) return [failure(tool, signatureOf(input), error)]
  return []
}

function failure(tool: string, subject: string, error: string): Omit<Fact, "step"> {
  return { key: `failure:${tool}:${subject}`, kind: "failure", text: `${tool} ${clip(oneLine(subject), 100)} failed: ${clip(oneLine(error), 160)}`, detail: error, ok: false }
}

/** A later success on the same thing replaces its failure with nothing worth showing. */
function clearFailure(tool: string, subject: string): Omit<Fact, "step"> {
  return { key: `failure:${tool}:${subject}`, kind: "failure", text: "", ok: true }
}

/** What kind of check a command runs, if it is one. */
export function checkKind(command: string) {
  const c = command.toLowerCase()
  if (/\b(pytest|jest|vitest|mocha|rspec|phpunit|ctest)\b|\b(cargo|go|bun|npm|pnpm|yarn|deno|mix|dotnet|make|gradle|mvn)\s+(run\s+)?test/.test(c)) return "tests"
  if (/\b(tsc|cargo (build|check)|go (build|vet)|(npm|pnpm|yarn|bun) run (build|typecheck|check)|bun (check|typecheck)|make\b(?! test)|gradle build|mvn (package|compile)|dotnet build)/.test(c)) return "build"
  if (/\b(eslint|clippy|ruff|flake8|golangci-lint|prettier --check|biome (check|lint))\b/.test(c)) return "lint"
  return undefined
}

/** The lines most likely to say what went wrong: the first lines naming an error, else the end of the output. */
function firstError(text: string) {
  const lines = text.split("\n")
  const at = lines.findIndex((line) => /\b(error|failed|failure|panicked|assert|exception|traceback)\b/i.test(line))
  return (at === -1 ? lines.slice(-12) : lines.slice(at, at + 12)).join("\n")
}

function tailOf(text: string) {
  return text.split("\n").slice(-12).join("\n")
}

function signatureOf(input: { [key: string]: unknown }) {
  const subject = ["path", "command", "pattern", "url", "query"].map((key) => input[key]).find((value) => typeof value === "string")
  return typeof subject === "string" ? subject : JSON.stringify(input).slice(0, 120)
}

/** Facts worth showing: failures cleared by a later success are empty and left out. */
export function visible(record: State) {
  return record.facts.filter((fact) => fact.text !== "")
}

/**
 * The brief sent with each request. Facts whose words overlap `focus` (the current goal and the latest request) come
 * with their detail; the rest are one line each (context layering, from artex-pro). Newest first within each group.
 */
export function brief(record: State, focus: string, goals: readonly { text: string; met: boolean }[] = [], limit = 40) {
  const facts = visible(record)
  if (facts.length === 0 && goals.length === 0) return ""
  const words = terms(focus)
  const relevant = (fact: Fact) => words.size > 0 && [...terms(`${fact.key} ${fact.text}`)].some((word) => words.has(word))
  const section = (title: string, kind: Kind, filter: (fact: Fact) => boolean = () => true) => {
    const items = facts.filter((fact) => fact.kind === kind && filter(fact)).toReversed().slice(0, limit)
    if (items.length === 0) return []
    return [
      `${title}:`,
      ...items.map((fact) => {
        const line = `- ${fact.text}  (step ${fact.step})`
        return fact.detail && !fact.ok && relevant(fact) ? `${line}\n${indent(fact.detail)}` : line
      }),
    ]
  }
  return [
    "Task record. Written only from tool results in this conversation (not from anything said), newest first. Ask the task_record tool for any key in full.",
    ...(goals.length ? ["Goals:", ...goals.map((goal) => `- [${goal.met ? "met" : "open"}] ${goal.text}`)] : []),
    ...section("Checks", "check"),
    ...section("Failing now", "failure"),
    ...section("Commands that failed", "command", (fact) => !fact.ok),
    ...section("Files changed", "file"),
    ...section("Todo", "todo"),
  ].join("\n")
}

/** The record as JSON-friendly lines, for the task_record tool. */
export function lookup(record: State, query: string) {
  const q = query.trim().toLowerCase()
  const found = visible(record).filter((fact) => !q || fact.key.toLowerCase().includes(q) || fact.text.toLowerCase().includes(q))
  if (found.length === 0) return q ? `No fact matches "${query}".` : "The record is empty."
  return found
    .toReversed()
    .slice(0, 60)
    .map((fact) => [`${fact.key}  (step ${fact.step}, ${fact.ok ? "ok" : "not ok"})`, `  ${fact.text}`, fact.detail ? indent(fact.detail) : undefined].filter(Boolean).join("\n"))
    .join("\n\n")
}

const STOP = new Set(["the", "and", "for", "with", "that", "this", "from", "into", "then", "when", "have", "make", "sure", "file", "files", "run", "test", "tests"])

export function terms(text: string) {
  return new Set(
    text
      .toLowerCase()
      .split(/[^a-z0-9_]+/)
      .filter((word) => word.length > 2 && !STOP.has(word)),
  )
}

function indent(text: string) {
  return text
    .split("\n")
    .map((line) => `    ${line}`)
    .join("\n")
}

function oneLine(text: string) {
  return text.replace(/\s+/g, " ").trim()
}

function clip(text: string, length: number) {
  return text.length > length ? `${text.slice(0, length - 1)}…` : text
}

function isRecord(value: unknown): value is { [key: string]: unknown } {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

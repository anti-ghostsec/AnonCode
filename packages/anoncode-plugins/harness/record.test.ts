import { expect, test } from "bun:test"
import { TaskRecord } from "./record"

const shell = (record: TaskRecord.State, command: string, exit: number, output = "") =>
  TaskRecord.observe(record, { tool: "shell", input: { command }, status: "completed", output: { exit, output, truncated: false } })

test("facts come from tool results, newest wins per thing", () => {
  let record = TaskRecord.empty()
  record = shell(record, "bun test", 1, "running\nerror: expected 2 got 3\n  at a.test.ts:4")
  record = TaskRecord.observe(record, { tool: "edit", input: { path: "src/a.ts" }, status: "completed", output: {} })
  expect(TaskRecord.get(record, "check:tests:bun test")?.text).toBe("tests `bun test`: FAILED (exit 1)")
  expect(TaskRecord.get(record, "check:tests:bun test")?.detail).toContain("error: expected 2 got 3")
  record = shell(record, "bun test", 0)
  const check = TaskRecord.get(record, "check:tests:bun test")
  expect(check?.text).toBe("tests `bun test`: passed")
  expect(check?.step).toBe(3)
  expect(record.facts.filter((fact) => fact.key === "check:tests:bun test")).toHaveLength(1)
  expect(TaskRecord.get(record, "file:src/a.ts")?.text).toBe("src/a.ts: edited")
})

test("a failure is cleared by a later success on the same thing", () => {
  let record = TaskRecord.empty()
  record = TaskRecord.observe(record, { tool: "edit", input: { path: "a.ts" }, status: "error", error: "oldString not found" })
  expect(TaskRecord.visible(record).map((fact) => fact.kind)).toEqual(["failure"])
  record = TaskRecord.observe(record, { tool: "edit", input: { path: "a.ts" }, status: "completed", output: {} })
  expect(TaskRecord.visible(record).map((fact) => fact.kind)).toEqual(["file"])
})

test("write, patch, todos and checks get their fixed wordings", () => {
  let record = TaskRecord.empty()
  record = TaskRecord.observe(record, { tool: "write", input: { path: "new.ts" }, status: "completed", output: { existed: false } })
  record = TaskRecord.observe(record, { tool: "patch", input: {}, status: "completed", output: { applied: [{ type: "delete", target: "old.ts" }] } })
  record = TaskRecord.observe(record, { tool: "todowrite", input: { todos: [{ content: "add the flag", status: "in_progress" }] }, status: "completed" })
  record = shell(record, "cargo build --release", 0)
  record = shell(record, "ls", 0)
  expect(TaskRecord.get(record, "file:new.ts")?.text).toBe("new.ts: created")
  expect(TaskRecord.get(record, "file:old.ts")?.text).toBe("old.ts: deleted")
  expect(TaskRecord.get(record, "todo:add the flag")).toMatchObject({ text: "[in_progress] add the flag", ok: false })
  expect(TaskRecord.get(record, "check:build:cargo build --release")?.ok).toBe(true)
  expect(TaskRecord.get(record, "command:ls")?.text).toBe("`ls`: exit 0")
})

test("check kinds", () => {
  expect(TaskRecord.checkKind("cd x && pytest -q")).toBe("tests")
  expect(TaskRecord.checkKind("bun run typecheck")).toBe("build")
  expect(TaskRecord.checkKind("cargo clippy")).toBe("lint")
  expect(TaskRecord.checkKind("git status")).toBeUndefined()
})

test("the brief layers detail by relevance", () => {
  let record = TaskRecord.empty()
  record = shell(record, "cargo test parser", 101, "error[E0308]: mismatched types in parser")
  record = shell(record, "npm run build", 2, "error: webpack exploded")
  const brief = TaskRecord.brief(record, "fix the parser", [{ text: "parser tests pass", met: false }])
  expect(brief).toContain("[open] parser tests pass")
  expect(brief).toContain("error[E0308]")
  expect(brief).not.toContain("webpack exploded")
  expect(brief).toContain("build `npm run build`: FAILED (exit 2)")
  expect(TaskRecord.brief(TaskRecord.empty(), "")).toBe("")
})

test("lookup filters by key or text", () => {
  const record = shell(TaskRecord.empty(), "bun test", 0)
  expect(TaskRecord.lookup(record, "tests")).toContain("check:tests:bun test")
  expect(TaskRecord.lookup(record, "nothing")).toBe('No fact matches "nothing".')
})

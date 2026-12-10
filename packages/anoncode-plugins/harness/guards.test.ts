import { expect, test } from "bun:test"
import { Guards } from "./guards"

test("the fourth identical failure is refused, a success clears it", () => {
  let guards = Guards.fresh()
  const input = { command: "make", workdir: "/w" }
  for (let i = 0; i < 3; i++) {
    expect(Guards.refusal(guards, "shell", input)).toBeUndefined()
    guards = Guards.after(guards, "shell", { workdir: "/w", command: "make" }, true, `make: *** No rule (took ${i}ms)`)
  }
  expect(Guards.refusal(guards, "shell", input)).toContain("failed 3 times in a row")
  expect(Guards.refusal(guards, "shell", { command: "make all" })).toBeUndefined()
  guards = Guards.after(guards, "shell", input, false)
  expect(Guards.refusal(guards, "shell", input)).toBeUndefined()
})

test("different errors don't add up", () => {
  let guards = Guards.fresh()
  guards = Guards.after(guards, "read", { path: "a" }, true, "not found")
  guards = Guards.after(guards, "read", { path: "a" }, true, "permission denied")
  guards = Guards.after(guards, "read", { path: "a" }, true, "not found")
  expect(Guards.refusal(guards, "read", { path: "a" })).toBeUndefined()
})

test("polling with sleeps is refused after three", () => {
  let guards = Guards.fresh()
  for (const wait of [5, 10, 30]) {
    const input = { command: `sleep ${wait} && curl -s localhost:3000/health` }
    expect(Guards.refusal(guards, "shell", input)).toBeUndefined()
    guards = Guards.after(guards, "shell", input, false)
  }
  expect(Guards.refusal(guards, "shell", { command: "sleep 60; curl -s localhost:3000/health" })).toContain("Polling")
  guards = Guards.after(guards, "shell", { command: "cat log.txt" }, false)
  expect(Guards.refusal(guards, "shell", { command: "sleep 5 && curl -s localhost:3000/health" })).toBeUndefined()
  expect(Guards.pollingCommand("shell", { command: "ls" })).toBeUndefined()
})

test("an unchanged re-read is skipped once, then goes through", () => {
  let guards = Guards.fresh()
  expect(Guards.skipRead(guards, "/w/a.ts", "1:10")).toBe(false)
  guards = Guards.noteRead(guards, "/w/a.ts", "1:10", false)
  expect(Guards.skipRead(guards, "/w/a.ts", "1:10")).toBe(true)
  guards = Guards.noteRead(guards, "/w/a.ts", "1:10", true)
  expect(Guards.skipRead(guards, "/w/a.ts", "1:10")).toBe(false)
  expect(Guards.skipRead(Guards.noteRead(guards, "/w/a.ts", "1:10", false), "/w/a.ts", "2:12")).toBe(false)
  expect(Guards.skipRead(Guards.forgetRead(Guards.noteRead(guards, "/w/a.ts", "1:10", false), "/w/a.ts"), "/w/a.ts", "1:10")).toBe(false)
})

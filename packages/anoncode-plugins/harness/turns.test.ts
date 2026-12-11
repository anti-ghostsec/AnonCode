import { expect, test } from "bun:test"
import { Turns } from "./turns"

const user = (id: string, text: string, source?: string) => ({ type: "user", id, text, metadata: source ? { source } : undefined })
const assistant = (...content: { type: string; text?: string }[]) => ({ type: "assistant", content })

test("a thinking-only ending is caught", () => {
  const turn = Turns.currentTurn([user("u1", "fix it"), assistant({ type: "tool" }), assistant({ type: "reasoning", text: "so the bug is..." })])
  expect(turn.userID).toBe("u1")
  expect(Turns.ending(turn.after)).toMatchObject({ thinkingOnly: true, tools: 1, reported: false })
})

test("the harness's own messages don't start a new turn", () => {
  const turn = Turns.currentTurn([user("u1", "fix it"), assistant({ type: "tool" }), user("h1", Turns.NO_REPORT, "harness"), assistant({ type: "text", text: "Done. Should I also update the docs?" })])
  expect(turn.userID).toBe("u1")
  expect(Turns.ending(turn.after)).toMatchObject({ thinkingOnly: false, reported: true, asks: true })
})

test("a turn that says it cannot touch the files is caught, a normal answer is not", () => {
  const said = (text: string) => Turns.ending([{ type: "assistant", content: [{ type: "text", text }] }])
  expect(said("I'm sorry, but I don't have the capability to directly access or modify the code in your src/ directory.").disclaims).toBe(true)
  expect(said("I cannot run commands on your machine, but here is how you could do it.").disclaims).toBe(true)
  expect(said("As an AI, I can only suggest changes.").disclaims).toBe(true)
  expect(said("I fixed slugify and truncate; the tests pass now.").disclaims).toBe(false)
  expect(said("The test can't run because bun is missing.").disclaims).toBe(false)
})

test("a thinking-only reply that ran out of tokens is marked cut off", () => {
  const end = Turns.ending([{ type: "assistant", finish: "length", content: [{ type: "reasoning", text: "first I will plan every step…" }] }])
  expect(end).toMatchObject({ thinkingOnly: true, cutOff: true })
  expect(Turns.ending([{ type: "assistant", finish: "stop", content: [{ type: "reasoning", text: "hm" }] }]).cutOff).toBe(false)
})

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

import { expect, test } from "bun:test"
import { Wake } from "./wake"

const shell = (shellID: string, sessionID = "s1") => ({ kind: "shell" as const, sessionID, shellID, command: `bun test ${shellID}` })

test("a promise to carry on later is recognised", () => {
  for (const text of [
    "I'll commit the pin and push once it finishes, so a red test can't slip through.",
    "When the build is done I'll push.",
    "I'll wait for it.",
    "Waiting on the download; I'll be notified when it ends.",
    "Once the tests pass, I'll open the PR.",
  ])
    expect(Wake.promises(text)).toBe(true)
  for (const text of ["Done. The tests pass and it's pushed.", "Want me to push it?", "Once upon a time."])
    expect(Wake.promises(text)).toBe(false)
})

test("a wake that never came after the work ended is reminded once", () => {
  let watch = Wake.start(0, "s1", [shell("a"), shell("b"), shell("c", "child")], "I'll push once it finishes.")
  expect(watch.pending.map((item) => item.key)).toEqual(["shell:a", "shell:b"])
  watch = Wake.ended(watch, "shell:a", 1_000)
  expect(Wake.due(watch, 1_000 + Wake.LOST_WAKE_MS)).toBeUndefined()
  watch = Wake.ended(watch, "shell:b", 2_000)
  expect(Wake.due(watch, 2_000 + Wake.LOST_WAKE_MS - 1)).toBeUndefined()
  const due = Wake.due(watch, 2_000 + Wake.LOST_WAKE_MS)
  expect(due?.kind).toBe("lost")
  expect(due?.text).toContain("bun test a")
  expect(Wake.due({ ...watch, sent: { lost: true } }, 10 * Wake.LOST_WAKE_MS)).toBeUndefined()
})

test("a promise with nothing running is reminded; a plain finished turn is not", () => {
  const promised = Wake.start(0, "s1", [], "I'll push once it finishes.")
  expect(Wake.due(promised, Wake.EMPTY_PROMISE_MS - 1)).toBeUndefined()
  expect(Wake.due(promised, Wake.EMPTY_PROMISE_MS)?.kind).toBe("empty")
  expect(Wake.due(Wake.start(0, "s1", [], "All done."), 10 * Wake.LONG_WAIT_MS)).toBeUndefined()
})

test("a long wait on running work gets one check-in", () => {
  const watch = Wake.start(0, "s1", [shell("a")], "I'll wait for it.")
  expect(Wake.due(watch, Wake.LONG_WAIT_MS - 1)).toBeUndefined()
  expect(Wake.due(watch, Wake.LONG_WAIT_MS)?.kind).toBe("long")
  expect(Wake.due({ ...watch, sent: { long: true } }, 3 * Wake.LONG_WAIT_MS)).toBeUndefined()
})

test("a chat that answers a reminder with another promise is not reminded again for half an hour", () => {
  const again = Wake.start(0, "s1", [], "Still running. I'll push once it finishes.", 1)
  expect(Wake.due(again, 10 * Wake.EMPTY_PROMISE_MS)).toBeUndefined()
  expect(Wake.due(again, Wake.REMIND_AGAIN_MS)?.kind).toBe("empty")
})

test("outside work that ends wakes the chat, even beside a server that keeps running", () => {
  const server = { ...shell("a"), command: "bun run dev" }
  let watch = Wake.outside(Wake.start(0, "s1", [server], "I'll push once it finishes."), { key: "run:7", label: "GitHub run 7" })
  watch = Wake.ended(watch, "run:7", 60_000)
  expect(Wake.due(watch, 60_000 + Wake.OUTSIDE_MS - 1)).toBeUndefined()
  expect(Wake.due(watch, 60_000 + Wake.OUTSIDE_MS)?.text).toContain("GitHub run 7")
  expect(Wake.due({ ...watch, sent: { outside: true } }, 10 * Wake.LONG_WAIT_MS)).toBeUndefined()
})

test("a server left running is no reason to check in", () => {
  const watch = Wake.start(0, "s1", [{ ...shell("a"), command: "bun run dev" }], "The server is up.")
  expect(Wake.due(watch, 10 * Wake.LONG_WAIT_MS)).toBeUndefined()
})

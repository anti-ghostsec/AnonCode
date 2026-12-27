import { expect, test } from "bun:test"
import { Waits } from "./waits"

test("what a looking command looks at", () => {
  expect(Waits.parse("ps -o etime -p 3163118 2>/dev/null || echo finished")).toEqual({ pid: 3163118 })
  expect(Waits.parse("kill -0 991 && echo running")).toEqual({ pid: 991 })
  expect(Waits.parse("gh run view 52135 --json status")).toEqual({ ids: ["52135"], repo: undefined })
  expect(Waits.parse("gh run view -R o/r 52135")).toEqual({ ids: ["52135"], repo: "o/r" })
  expect(Waits.parse("gh api repos/o/r/actions/runs/77 --jq .status")).toEqual({ ids: ["77"], repo: "o/r" })
  expect(Waits.parse("gh run list --limit 1")).toEqual({ repo: undefined })
  expect(Waits.parse("pgrep -f clothes")).toBeUndefined()
})

test("a process is seen running, then ended", async () => {
  const child = Bun.spawn(["sleep", "30"])
  const target = await Waits.find(`ps -o etime -p ${child.pid} || echo finished`, "/")
  if (!target || target === "over") throw new Error("not seen running")
  expect(target.key).toBe(`pid:${child.pid}`)
  expect(await Waits.running(target, "/")).toBe(true)
  child.kill()
  await child.exited
  expect(await Waits.running(target, "/")).toBe(false)
  expect(await Waits.find(`kill -0 ${child.pid}`, "/")).toBe("over")
})

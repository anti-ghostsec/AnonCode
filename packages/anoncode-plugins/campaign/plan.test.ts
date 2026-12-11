import { expect, test } from "bun:test"
import { CampaignPlan } from "./plan"

test("a plan with separate files per part is accepted", () => {
  const { plan, problem } = CampaignPlan.parse('Sure!\n{"parts":[{"title":"Parser","instructions":"Fix the parser","files":["./src/parse.ts"]},{"title":"CLI","instructions":"Add the flag","files":["src/cli.ts"]}],"check":"bun test"}')
  expect(problem).toBeUndefined()
  expect(plan!.parts.map((part) => part.files[0])).toEqual(["src/parse.ts", "src/cli.ts"])
  expect(plan!.check).toBe("bun test")
})

test("parts that would change the same file are refused", () => {
  expect(CampaignPlan.parse('{"parts":[{"title":"A","instructions":"x","files":["a.ts"]},{"title":"B","instructions":"y","files":["./a.ts"]}]}').problem).toContain("a.ts")
  expect(CampaignPlan.parse('{"parts":[{"title":"A","instructions":"x","files":["a.ts"]},{"title":"B","instructions":"y"}]}').problem).toContain("which files")
  expect(CampaignPlan.parse("no plan here").problem).toBeDefined()
})

test("one part is a plan too", () => {
  expect(CampaignPlan.parse('{"parts":[{"title":"All","instructions":"do it"}],"check":""}').plan!.parts).toHaveLength(1)
})

test("the final prompt lists what merged and what did not", () => {
  const part = { title: "Parser", instructions: "x", files: ["a.ts"] }
  const text = CampaignPlan.finalPrompt("task", [{ part, report: "done", merged: "conflict", files: ["a.ts"], detail: "patch kept at /p" }], "bun test")
  expect(text).toContain("NOT merged")
  expect(text).toContain("`bun test`")
  expect(text).toContain("did not merge")
})

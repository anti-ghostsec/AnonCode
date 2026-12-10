import { expect, test } from "bun:test"
import { Plan } from "./plan"

const goals = [
  { text: "the parser accepts trailing commas", check: "bun test parser", met: false },
  { text: "the docs mention it", check: "grep README", met: false },
]

test("goals from the reply, or the mission as one goal", () => {
  expect(Plan.parseGoals('[{"goal":"a","check":"b"},{"goal":""},{"nope":1}]', "m")).toEqual([{ text: "a", check: "b", met: false }])
  expect(Plan.parseGoals("I think the goals are...", "Fix   the bug")).toEqual([{ text: "Fix the bug", check: "the reviewer sees evidence that the whole mission is done", met: false }])
  expect(Plan.parseGoals(JSON.stringify(Array.from({ length: 9 }, (_, i) => ({ goal: `g${i}` }))), "m")).toHaveLength(Plan.MAX_GOALS)
})

test("done needs evidence for every goal and nothing remaining", () => {
  const full = JSON.stringify({ verdict: "done", reason: "all good", remaining: [], evidence: [{ goal: 1, proof: "bun test parser: 12 pass" }, { goal: 2, proof: "README.md line 40 says so" }] })
  expect(Plan.parseVerdict(full, goals)).toEqual({ verdict: "done", reason: "all good", met: [0, 1] })
  const missing = Plan.parseVerdict(JSON.stringify({ verdict: "done", reason: "ok", evidence: [{ goal: 1, proof: "bun test parser: 12 pass" }] }), goals)
  expect(missing).toMatchObject({ verdict: "continue", reason: expect.stringContaining("goal 2") })
  const remaining = Plan.parseVerdict(JSON.stringify({ verdict: "done", reason: "ok", remaining: ["update the changelog"], evidence: [] }), goals)
  expect(remaining).toMatchObject({ verdict: "continue", instruction: "Finish this: update the changelog" })
})

test("continue keeps which goals are met", () => {
  expect(Plan.parseVerdict('{"verdict":"continue","reason":"docs missing","instruction":"edit README","goals_met":[1,7]}', goals)).toEqual({
    verdict: "continue",
    reason: "docs missing",
    instruction: "edit README",
    met: [0],
  })
  expect(Plan.parseVerdict("no json", goals)).toBeUndefined()
  expect(Plan.markMet(goals, [0]).map((goal) => goal.met)).toEqual([true, false])
})

test("verifier and strategist replies", () => {
  expect(Plan.parseVerification('{"verdict":"confirmed","reason":"ran it"}')).toEqual({ confirmed: true, reason: "ran it" })
  expect(Plan.parseVerification('{"verdict":"rejected","reason":"test 3 fails","fix":"handle empty input"}')).toEqual({ confirmed: false, reason: "test 3 fails", instruction: "handle empty input" })
  expect(Plan.parseVerification("garbage").confirmed).toBe(false)
  expect(Plan.parseStrategy('{"hints":["try X"," "],"saturated":true,"waiting_on_user":"which API key?"}')).toEqual({ hints: ["try X"], saturated: true, waitingOn: "which API key?" })
})

test("saturation and waiting need passes in a row, progress resets them", () => {
  const saturated = { hints: [], saturated: true, waitingOn: "" }
  let counts = { saturated: 0, waiting: 0 }
  counts = Plan.tally(counts, saturated, false)
  counts = Plan.tally(counts, saturated, false)
  counts = Plan.tally(counts, saturated, false)
  expect(counts.saturated).toBe(Plan.SATURATION_LIMIT)
  expect(Plan.tally(counts, saturated, true).saturated).toBe(1)
  expect(Plan.tally(counts, { hints: [], saturated: false, waitingOn: "" }, false).saturated).toBe(0)
})

test("a repeated instruction with no new fact is a stall", () => {
  const history = [{ round: 3, verdict: "continue", reason: "r", instruction: "Run the tests." }]
  expect(Plan.repeated(history, "run the tests", false)).toBe(true)
  expect(Plan.repeated(history, "run the tests", true)).toBe(false)
  expect(Plan.repeated(history, "fix the import", false)).toBe(false)
})

test("limits near enough to wrap up", () => {
  expect(Plan.nearLimit({ rounds: 44, maxRounds: 50 }, 0, 0)).toBe("round 45 of 50")
  expect(Plan.nearLimit({ rounds: 1, maxRounds: 50, timeLimit: 60, deadline: 5 * 60_000 }, 0, 0)).toBe("the time limit")
  expect(Plan.nearLimit({ rounds: 1, maxRounds: 50, costLimit: 10 }, 9.5, 0)).toBe("the cost limit")
  expect(Plan.nearLimit({ rounds: 1, maxRounds: 50, costLimit: 10 }, 1, 0)).toBeUndefined()
})

test("working memory keeps the last two rounds", () => {
  const history = [1, 2, 3].reduce<Plan.Round[]>((list, round) => Plan.remember(list, { round, verdict: "continue", reason: `r${round}` }), [])
  expect(history.map((item) => item.round)).toEqual([2, 3])
  expect(Plan.formatHistory(history)).toContain("Round 3: continue. r3")
})

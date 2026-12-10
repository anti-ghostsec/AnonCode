import { Schema } from "effect"

export const Status = Schema.Literals(["active", "paused", "complete"])
export type Status = typeof Status.Type

export const ModelRef = Schema.Struct({
  providerID: Schema.String,
  id: Schema.String,
  variant: Schema.optionalKey(Schema.String),
}).annotate({ identifier: "AgenticLoop.ModelRef" })
export type ModelRef = typeof ModelRef.Type

export const Goal = Schema.Struct({ text: Schema.String, check: Schema.String, met: Schema.Boolean }).annotate({ identifier: "AgenticLoop.Goal" })
export type Goal = typeof Goal.Type

export const Round = Schema.Struct({
  round: Schema.Number,
  verdict: Schema.String,
  reason: Schema.String,
  instruction: Schema.optionalKey(Schema.String),
}).annotate({ identifier: "AgenticLoop.Round" })
export type Round = typeof Round.Type

export interface State extends Schema.Schema.Type<typeof State> {}
export const State = Schema.Struct({
  id: Schema.String,
  status: Status,
  /** Optional mission override. When absent, `goal` holds the user's request at arm time. */
  task: Schema.optionalKey(Schema.String),
  /** The user request captured when the loop was armed, used to detect goal drift. */
  goal: Schema.optionalKey(Schema.String),
  review: Schema.String,
  reason: Schema.optionalKey(Schema.String),
  /** Reviewer cost reported by its transient child session, in USD. */
  reviewCost: Schema.optionalKey(Schema.Number),
  /** Optional combined session + reviewer cost ceiling, in USD. */
  costLimit: Schema.optionalKey(Schema.Number),
  /** Optional wall-clock limit in minutes. */
  timeLimit: Schema.optionalKey(Schema.Number),
  /** Epoch milliseconds when the time limit expires. */
  deadline: Schema.optionalKey(Schema.Number),
  rounds: Schema.Number,
  maxRounds: Schema.Number,
  stalls: Schema.optionalKey(Schema.Number),
  model: Schema.optionalKey(
    Schema.Struct({
      providerID: Schema.String,
      id: Schema.String,
      variant: Schema.optionalKey(Schema.String),
    }),
  ),
  boot: Schema.String,
  updatedAt: Schema.Number,
  /** The mission split into goals that can each be checked, with whether the reviewer found each met. */
  goals: Schema.optionalKey(Schema.Array(Goal)),
  /** The last two verdicts: the reviewer's short working memory. */
  history: Schema.optionalKey(Schema.Array(Round)),
  /** Hints from the last strategist pass, for the next round's message. */
  hints: Schema.optionalKey(Schema.Array(Schema.String)),
  /** Strategist passes in a row that found nothing new to try, and that found only work waiting on the user. */
  saturated: Schema.optionalKey(Schema.Number),
  waiting: Schema.optionalKey(Schema.Number),
  /** The task record's size at the last round, to tell whether a round produced any new fact. */
  facts: Schema.optionalKey(Schema.Number),
  /** The wrap-up message was sent because a limit is near. */
  wrapped: Schema.optionalKey(Schema.Boolean),
  /** Thinking-only endings answered in the current round. */
  nudges: Schema.optionalKey(Schema.Number),
}).annotate({ identifier: "AgenticLoop.State" })

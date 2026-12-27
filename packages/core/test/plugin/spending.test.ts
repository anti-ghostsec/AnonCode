import { describe, expect } from "bun:test"
import { Effect, Fiber, Layer } from "effect"
import { Form } from "@opencode/core/form"
import { KV } from "@opencode/core/kv"
import { SpendingPlugin } from "@opencode/core/plugin/spending"
import { Session } from "@opencode/core/session"
import { testEffect } from "../lib/effect"
import { host } from "./host"

const chat = Session.ID.make("ses_spending_chat")
const helper = Session.ID.make("ses_spending_helper")
const costs = new Map<string, number>()
const stored = new Map<string, KV.Value>()
const asked: Form.CreateInput[] = []
const interrupted: string[] = []
let reply: Form.TerminalState = { status: "cancelled" }

const info = (id: Session.ID) =>
  ({ id, cost: costs.get(id) ?? 0, ...(id === helper ? { parentID: chat } : {}) }) as unknown as Session.Info

const it = testEffect(
  Layer.mergeAll(
    Layer.mock(Form.Service, {
      ask: (input: Form.CreateInput) => Effect.sync(() => asked.push(input)).pipe(Effect.as(reply)),
    }),
    Layer.mock(KV.Service, {
      get: (key: string) => Effect.sync(() => stored.get(key)),
      set: (key: string, value: KV.Value) => Effect.sync(() => void stored.set(key, value)),
    }),
    Layer.mock(Session.Service, {
      get: (id: Session.ID) => Effect.sync(() => info(id)),
      list: (input?: Session.ListInput) =>
        Effect.sync(() => ({ data: input?.parentID === chat ? [info(helper)] : [] })) as never,
      interrupt: (id: Session.ID) => Effect.sync(() => interrupted.push(id) > 0),
    } as never),
  ),
)

const start = (limit: number, answer?: string) =>
  Effect.gen(function* () {
    costs.clear()
    stored.clear()
    asked.length = 0
    interrupted.length = 0
    reply = answer === undefined ? { status: "cancelled" } : { status: "answered", answer: { q0: answer } }
    let request: ((event: never) => Effect.Effect<void>) | undefined
    yield* SpendingPlugin.make(limit).effect(
      host({
        session: {
          hook: ((_name: string, callback: typeof request) =>
            Effect.sync(() => {
              request = callback
              return { dispose: Effect.void }
            })) as never,
        },
      }),
    )
    return (sessionID: Session.ID) => request?.({ sessionID } as never) ?? Effect.void
  })

describe("SpendingPlugin", () => {
  it.effect("asks at the limit, counting helpers, and again after what was allowed", () =>
    Effect.gen(function* () {
      const request = yield* start(1, "Spend up to $1.00 more")
      costs.set(chat, 0.6).set(helper, 0.3)
      yield* request(chat)
      expect(asked).toHaveLength(0)
      costs.set(helper, 0.6)
      yield* request(helper)
      expect(asked).toHaveLength(1)
      expect(asked[0]).toMatchObject({ sessionID: chat, metadata: { kind: "spending" } })
      costs.set(chat, 1.5)
      yield* request(chat)
      expect(asked).toHaveLength(1)
      costs.set(chat, 1.7)
      yield* request(chat)
      expect(asked).toHaveLength(2)
    }),
  )

  it.effect("asks once for helpers that reach the limit together", () =>
    Effect.gen(function* () {
      const request = yield* start(1, "No limit for this chat")
      costs.set(chat, 2)
      yield* Effect.all([request(chat), request(helper), request(helper)], { concurrency: "unbounded" })
      costs.set(chat, 200)
      yield* request(chat)
      expect(asked).toHaveLength(1)
    }),
  )

  it.effect("stops the chat, and never sends the request, when told to or dismissed", () =>
    Effect.gen(function* () {
      for (const answer of ["Stop here", undefined]) {
        const request = yield* start(1, answer)
        costs.set(chat, 2)
        const waiting = yield* request(helper).pipe(Effect.forkChild({ startImmediately: true }))
        while (interrupted.length < 2) yield* Effect.yieldNow
        expect(interrupted).toEqual([helper, chat])
        expect(waiting.pollUnsafe()).toBeUndefined()
        yield* Fiber.interrupt(waiting)
      }
    }),
  )

  it.effect("does nothing without a limit", () =>
    Effect.gen(function* () {
      const request = yield* start(0)
      costs.set(chat, 50)
      yield* request(chat)
      expect(asked).toHaveLength(0)
    }),
  )
})

export * as SpendingPlugin from "./spending.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Scope, Semaphore } from "effect"
import { Form } from "../form.js"
import { KV } from "../kv.js"
import { Session } from "../session.js"
import type { SessionSchema } from "../session/schema.js"

const NO_LIMIT = "none"
const key = (chat: SessionSchema.ID) => `spending:${chat}`
export const dollars = (value: number) => `$${value.toFixed(2)}`

/**
 * A spending limit per chat (ANONCODE_SPEND_LIMIT, in dollars; none when unset or 0). Before each request to the model
 * the chat's cost, with every helper agent and reviewer it started, is compared with what the person allowed. Over it,
 * the request waits and the person is asked. A model without listed prices costs nothing here, so it is never stopped.
 */
export const make = (limit: number) => ({
  id: "anoncode.spending",
  effect: Effect.fn("SpendingPlugin")(function* (ctx: Context) {
    if (!Number.isFinite(limit) || limit <= 0) return
    const forms = yield* Form.Service
    const kv = yield* KV.Service
    const sessions = yield* Session.Service
    const scope = yield* Scope.Scope
    // Each option's value is its label: the window and the phone answer with what was clicked.
    const more = `Spend up to ${dollars(limit)} more`
    const unlimited = "No limit for this chat"
    // One question per chat, however many of its helpers reach the limit together.
    const chats = new Map<SessionSchema.ID, { lock: Semaphore.Semaphore; stopped: number }>()

    const root = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
      let session = yield* sessions.get(sessionID)
      while (session.parentID) session = yield* sessions.get(session.parentID)
      return session
    })
    const spent = Effect.fnUntraced(function* (chat: Session.Info) {
      const family = [chat]
      for (const member of family) family.push(...(yield* sessions.list({ parentID: member.id }).pipe(Effect.orDie)).data)
      return family.reduce((sum, member) => sum + member.cost, 0)
    })
    /** What the chat has cost, when that is as much as the person allowed; undefined when it is less. */
    const over = Effect.fnUntraced(function* (chat: Session.Info) {
      const allowed = yield* kv.get(key(chat.id))
      if (allowed === NO_LIMIT) return undefined
      const cost = yield* spent(chat)
      return cost >= (typeof allowed === "number" ? allowed : limit) ? cost : undefined
    })
    // The turn ends as it does when the person presses Stop; this request never goes out.
    const stop = (ids: readonly SessionSchema.ID[]) =>
      Effect.forEach(ids, (id) => sessions.interrupt(id).pipe(Effect.ignore), { discard: true }).pipe(
        Effect.forkIn(scope),
        Effect.andThen(Effect.never),
      )

    yield* ctx.session.hook("context", (event) =>
      Effect.gen(function* () {
        const arrived = Date.now()
        const chat = yield* root(event.sessionID)
        if ((yield* over(chat)) === undefined) return
        const state = chats.get(chat.id) ?? { lock: Semaphore.makeUnsafe(1), stopped: 0 }
        chats.set(chat.id, state)
        const go = yield* state.lock.withPermits(1)(
          Effect.gen(function* () {
            if (state.stopped >= arrived) return false
            // Answered for another helper while this one waited.
            const cost = yield* over(chat)
            if (cost === undefined) return true
            const answer = yield* forms
              .ask({
                sessionID: chat.id,
                title: "Spending limit",
                metadata: { kind: "spending" },
                fields: [
                  {
                    key: "q0",
                    title: "Spending limit reached",
                    description: `This chat has cost ${dollars(cost)} so far. Nothing more is spent until you answer.`,
                    type: "string",
                    options: [
                      { value: more, label: more, description: "Then ask again" },
                      { value: unlimited, label: unlimited, description: "Don't ask again here" },
                      { value: "Stop here", label: "Stop here", description: "The agent stops; write to it to go on" },
                    ],
                    custom: false,
                    required: true,
                  },
                ],
              })
              .pipe(Effect.orDie)
            const choice = answer.status === "answered" ? answer.answer.q0 : undefined
            if (choice === more) yield* kv.set(key(chat.id), cost + limit)
            if (choice === unlimited) yield* kv.set(key(chat.id), NO_LIMIT)
            if (choice === more || choice === unlimited) return true
            state.stopped = Date.now()
            return false
          }),
        )
        if (!go) yield* stop([...new Set([event.sessionID, chat.id])])
      }).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void)),
    )
  }),
})

export const Plugin = make(Number(process.env.ANONCODE_SPEND_LIMIT ?? 0))

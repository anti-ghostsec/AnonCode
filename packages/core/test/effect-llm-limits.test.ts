import { describe, expect, test } from "bun:test"
import { LLMLimits } from "@opencode/core/effect/llm-limits"
import { LLMClient, type LLMClientService } from "@opencode/ai/route"
import type { LLMRequest } from "@opencode/ai/effect"
import { Deferred, Effect, Fiber, Layer, Stream } from "effect"

const request = (provider: string, extra: object = {}) =>
  ({ model: { provider }, tools: [], messages: [], ...extra }) as unknown as LLMRequest

const run = (
  body: (state: { seen: LLMRequest[]; gates: Deferred.Deferred<void>[] }) => Effect.Effect<void, unknown, LLMClientService>,
) => {
  const state = { seen: [] as LLMRequest[], gates: [] as Deferred.Deferred<void>[] }
  const held = (input: LLMRequest) =>
    Effect.gen(function* () {
      const gate = yield* Deferred.make<void>()
      state.seen.push(input)
      state.gates.push(gate)
      yield* Deferred.await(gate)
    })
  const client = Layer.succeed(
    LLMClient.Service,
    LLMClient.Service.of({
      stream: (input: LLMRequest) => Stream.fromEffect(held(input)),
      generate: held,
      compact: () => Effect.void,
    } as never),
  )
  return Effect.runPromise(body(state).pipe(Effect.provide(LLMLimits.layer.pipe(Layer.provide(client)))) as Effect.Effect<void>)
}

const settle = Effect.sleep("20 millis")

describe("LLMLimits", () => {
  test("Arli AI requests run one at a time, and a cancelled one gives up its place", () =>
    run(({ seen, gates }) =>
      Effect.gen(function* () {
        const llm = yield* LLMClient.Service
        const start = Effect.forkChild(Stream.runDrain(llm.stream(request("arliai"))))
        const first = yield* start
        yield* settle
        const second = yield* start
        const waiting = yield* start
        const last = yield* Effect.forkChild(llm.generate(request("arliai")))
        yield* settle
        expect(seen).toHaveLength(1)
        yield* Fiber.interrupt(waiting)
        yield* Fiber.interrupt(first)
        yield* settle
        expect(seen).toHaveLength(2)
        yield* Deferred.succeed(gates[1], undefined)
        yield* Fiber.join(second)
        yield* settle
        expect(seen).toHaveLength(3)
        yield* Deferred.succeed(gates[2], undefined)
        yield* Fiber.join(last)
      }),
    ))

  test("other providers are not held back", () =>
    run(({ seen }) =>
      Effect.gen(function* () {
        const llm = yield* LLMClient.Service
        yield* Effect.forkChild(Stream.runDrain(llm.stream(request("venice"))))
        yield* Effect.forkChild(Stream.runDrain(llm.stream(request("venice"))))
        yield* settle
        expect(seen).toHaveLength(2)
      }),
    ))

  test("Arli AI is told the tools may be used, and an explicit choice is kept", () => {
    const tools = [{ name: "read" }]
    expect(LLMLimits.withToolChoice(request("arliai", { tools })).toolChoice).toMatchObject({ type: "auto" })
    expect(LLMLimits.withToolChoice(request("arliai")).toolChoice).toBeUndefined()
    expect(LLMLimits.withToolChoice(request("venice", { tools })).toolChoice).toBeUndefined()
    const none = { type: "none" }
    expect(LLMLimits.withToolChoice(request("arliai", { tools, toolChoice: none })).toolChoice).toMatchObject(none)
  })
})

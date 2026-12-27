export * as LLMLimits from "./llm-limits.js"

import { ToolChoice, type LLMRequest } from "@opencode/ai/effect"
import { LLMClient } from "@opencode/ai/route"
import { Effect, Layer, Semaphore, Stream } from "effect"

// Arli AI blocks requests over the plan's parallel limit and may restrict the account for repeating them. Its Core and
// Plus plans allow one at a time; ARLIAI_PARALLEL raises it for the larger plans.
const PARALLEL: Readonly<Record<string, () => number>> = {
  arliai: () => {
    const value = Math.floor(Number(process.env.ARLIAI_PARALLEL))
    return value > 0 ? value : 1
  },
}

// Arli AI treats a missing tool_choice as "none", which turns the tools off.
const EXPLICIT_TOOL_CHOICE: ReadonlySet<string> = new Set(["arliai"])

export const withToolChoice = (request: LLMRequest): LLMRequest =>
  EXPLICIT_TOOL_CHOICE.has(request.model.provider) && request.tools.length > 0 && request.toolChoice === undefined
    ? { ...request, toolChoice: ToolChoice.make("auto") }
    : request

/**
 * Makes requests to a provider with a parallel limit wait their turn. A request holds its place until its response ends,
 * fails or is cancelled. The limit covers this process: another server using the same account has its own queue.
 */
export const layer = Layer.effect(
  LLMClient.Service,
  Effect.gen(function* () {
    const client = yield* LLMClient.Service
    const queues = new Map(
      Object.entries(PARALLEL).map(([provider, limit]) => [provider, Semaphore.makeUnsafe(limit())] as const),
    )
    return LLMClient.Service.of({
      stream: (request, options) => {
        const queue = queues.get(request.model.provider)
        const stream = client.stream(withToolChoice(request), options)
        if (!queue) return stream
        return Stream.unwrap(
          Effect.acquireRelease(queue.take(1), () => queue.release(1), { interruptible: true }).pipe(Effect.as(stream)),
        )
      },
      generate: (request, options) => {
        const queue = queues.get(request.model.provider)
        const result = client.generate(withToolChoice(request), options)
        return queue ? queue.withPermit(result) : result
      },
      // Providers listed here have no compaction endpoint.
      compact: client.compact,
    })
  }),
)

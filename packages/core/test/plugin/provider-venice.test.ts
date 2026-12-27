import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { KV } from "@opencode/core/kv"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { VenicePlugin } from "@opencode/core/plugin/provider/venice"
import { Provider } from "@opencode/core/provider"
import { drain } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const providerID = Provider.ID.make("venice")
const integrationID = Integration.ID.make("venice")

const listed = (id: string, spec: Record<string, unknown> = {}, capabilities: Record<string, unknown> = {}) => ({
  id,
  created: 1_797_379_200,
  model_spec: {
    name: `Name of ${id}`,
    pricing: { input: { usd: 0.075 }, cache_input: { usd: 0.00375 }, output: { usd: 0.3 } },
    availableContextTokens: 1_000_000,
    maxCompletionTokens: 131_072,
    capabilities: { supportsFunctionCalling: true, supportsVision: true, ...capabilities },
    ...spec,
  },
})

const LIST = [
  listed("new-flash", {}, { reasoningEffortOptions: ["none", "low", "max"] }),
  listed("known"),
  listed("tiered", {
    pricing: {
      input: { usd: 1 },
      output: { usd: 2 },
      extended: { context_token_threshold: 256_000, input: { usd: 3 }, output: { usd: 4 } },
    },
  }),
  listed("plain", {}, { supportsFunctionCalling: false, supportsVision: false }),
  listed("offline", { offline: true }),
  listed("encrypted", {}, { supportsE2EE: true }),
  { id: "described-in-a-new-way" },
]

const setup = (respond: () => Response) =>
  Effect.gen(function* () {
    const requests: HttpClientRequest.HttpClientRequest[] = []
    const http = HttpClient.make((request) =>
      Effect.sync(() => {
        requests.push(request)
        return HttpClientResponse.fromWeb(request, respond())
      }),
    )
    const host = yield* PluginHost.make(yield* Plugin.Service, "test")
    // Stands in for the bundled catalog.
    yield* host.integration.transform((draft) => {
      draft.update(integrationID, (integration) => {
        integration.name = "Venice AI"
      })
      draft.method.update({ integrationID, method: { type: "key" } })
    })
    yield* host.provider.transform((draft) => {
      draft.update(providerID, (provider) => {
        provider.name = "Venice AI"
        provider.package = "@opencode/ai/providers/venice"
        provider.integrationID = integrationID
      })
      for (const id of ["known", "gone"])
        draft.models.update(providerID, id, (model) => {
          model.name = id
        })
    })
    return { requests, install: VenicePlugin.effect(host).pipe(Effect.provideService(HttpClient.HttpClient, http)) }
  })

const connect = Effect.gen(function* () {
  yield* (yield* Credential.Service).create({
    integrationID,
    value: Credential.Key.make({ type: "key", key: "venice-key" }),
  })
})

const get = (id: string) =>
  Effect.gen(function* () {
    return yield* (yield* Model.Service).get(providerID, Model.ID.make(id))
  })

describe("VenicePlugin", () => {
  test("is registered alongside the other provider plugins", () => {
    expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.venice")
  })

  it.effect("asks Venice for nothing until a key is added", () =>
    Effect.gen(function* () {
      const remote = yield* setup(() => Response.json({ data: LIST }))
      yield* remote.install
      yield* drain
      expect(remote.requests).toHaveLength(0)
      expect(yield* get("new-flash")).toBeUndefined()
    }),
  )

  it.effect("adds new models and current prices, without sending the key", () =>
    Effect.gen(function* () {
      yield* connect
      const remote = yield* setup(() => Response.json({ data: LIST }))
      yield* remote.install
      yield* drain
      const flash = yield* get("new-flash")
      expect(flash?.name).toBe("Name of new-flash")
      expect(flash?.limit).toEqual({ context: 1_000_000, output: 131_072 })
      expect(flash?.capabilities).toEqual({ tools: true, input: ["text", "image"], output: ["text"] })
      expect(flash?.variants?.map((variant) => String(variant.id))).toEqual(["none", "low", "max"])
      const price = [{ input: 0.075, output: 0.3, cache: { read: 0.00375, write: 0.075 } }]
      expect(JSON.parse(JSON.stringify(flash?.cost))).toEqual(price)
      const known = yield* get("known")
      expect(known?.name).toBe("known")
      expect(JSON.parse(JSON.stringify(known?.cost))).toEqual(price)
      expect(JSON.parse(JSON.stringify((yield* get("tiered"))?.cost))).toEqual([
        { input: 1, output: 2, cache: { read: 1, write: 1 } },
        { input: 3, output: 4, cache: { read: 3, write: 3 }, tier: { type: "context", size: 256_000 } },
      ])
      expect((yield* get("plain"))?.capabilities).toEqual({ tools: false, input: ["text"], output: ["text"] })
      expect(yield* get("offline")).toBeUndefined()
      expect(yield* get("encrypted")).toBeUndefined()
      expect(remote.requests).toHaveLength(1)
      expect(remote.requests[0].headers.authorization).toBeUndefined()
    }),
  )

  it.effect("keeps a model Venice dropped, marked as retired", () =>
    Effect.gen(function* () {
      yield* connect
      const remote = yield* setup(() => Response.json({ data: LIST }))
      yield* remote.install
      yield* drain
      expect((yield* get("gone"))?.name).toBe("gone (retired)")
    }),
  )

  it.effect("uses the saved list when Venice's is down", () =>
    Effect.gen(function* () {
      yield* (yield* KV.Service).set("venice:v1:models", [listed("saved")])
      yield* connect
      const remote = yield* setup(() => new Response("down", { status: 503 }))
      yield* remote.install
      expect(yield* get("saved")).toBeDefined()
      yield* drain
      expect(yield* get("saved")).toBeDefined()
    }),
  )
})

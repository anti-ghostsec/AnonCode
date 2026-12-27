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
import { ArliAIPlugin } from "@opencode/core/plugin/provider/arliai"
import { Provider } from "@opencode/core/provider"
import { drain } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const providerID = Provider.ID.make("arliai")
const integrationID = Integration.ID.make("arliai")

const setup = Effect.gen(function* () {
  const requests: HttpClientRequest.HttpClientRequest[] = []
  const http = HttpClient.make((request) =>
    Effect.sync(() => {
      requests.push(request)
      return HttpClientResponse.fromWeb(
        request,
        Response.json([
          { name: "Gemma-4-31B-it", contextSize: "262144", modelGroup: "Gemma-4-31B", vlm: true, reasoning: true, status: true },
          { name: "Small", contextSize: "16384", modelGroup: null, vlm: false, reasoning: false, status: true },
          { name: "Offline", contextSize: "262144", vlm: true, reasoning: true, status: false },
        ]),
      )
    }),
  )
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  return { requests, install: ArliAIPlugin.effect(host).pipe(Effect.provideService(HttpClient.HttpClient, http)) }
})

describe("ArliAIPlugin", () => {
  test("is registered alongside the other provider plugins", () => {
    expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.arliai")
  })

  it.effect("offers a key and asks Arli for nothing until one is added", () =>
    Effect.gen(function* () {
      const remote = yield* setup
      yield* remote.install
      yield* drain
      const integration = yield* (yield* Integration.Service).get(integrationID)
      expect(integration?.name).toBe("Arli AI")
      expect(integration?.methods.map((method) => method.type)).toEqual(["key", "env"])
      expect(remote.requests).toHaveLength(0)
      expect(yield* (yield* Model.Service).get(providerID, Model.ID.make("Gemma-4-31B-it"))).toBeUndefined()
    }),
  )

  it.effect("lists the running models within the plan's context, without sending the key", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      yield* credentials.create({ integrationID, value: Credential.Key.make({ type: "key", key: "arli-key" }) })
      const remote = yield* setup
      yield* remote.install
      yield* drain
      const models = yield* Model.Service
      const gemma = yield* models.get(providerID, Model.ID.make("Gemma-4-31B-it"))
      expect(gemma?.limit).toEqual({ context: 128_000, output: 16_384 })
      expect(gemma?.capabilities).toEqual({ tools: true, input: ["text", "image"], output: ["text"] })
      expect(gemma?.variants?.map((variant) => String(variant.id))).toEqual(["low", "medium", "high"])
      const small = yield* models.get(providerID, Model.ID.make("Small"))
      expect(small?.limit).toEqual({ context: 16_384, output: 4_096 })
      expect(small?.capabilities.input).toEqual(["text"])
      expect(yield* models.get(providerID, Model.ID.make("Offline"))).toBeUndefined()
      expect(remote.requests).toHaveLength(1)
      expect(remote.requests[0].headers.authorization).toBeUndefined()
      const provider = yield* (yield* Provider.Service).get(providerID)
      expect(provider?.settings?.baseURL).toBe("https://api.arliai.com/v1")
      expect(yield* (yield* KV.Service).get("arliai:v1:models")).toHaveLength(2)
    }),
  )

  it.effect("starts from the saved list when Arli's is down", () =>
    Effect.gen(function* () {
      yield* (yield* KV.Service).set("arliai:v1:models", [{ name: "Saved", contextSize: "262144" }])
      yield* (yield* Credential.Service).create({
        integrationID,
        value: Credential.Key.make({ type: "key", key: "arli-key" }),
      })
      const host = yield* PluginHost.make(yield* Plugin.Service, "test")
      const down = HttpClient.make((request) =>
        Effect.sync(() => HttpClientResponse.fromWeb(request, new Response("down", { status: 503 }))),
      )
      yield* ArliAIPlugin.effect(host).pipe(Effect.provideService(HttpClient.HttpClient, down))
      const models = yield* Model.Service
      expect(yield* models.get(providerID, Model.ID.make("Saved"))).toBeDefined()
      yield* drain
      expect(yield* models.get(providerID, Model.ID.make("Saved"))).toBeDefined()
    }),
  )

  it.effect("starts from the saved list with a key from the environment", () =>
    Effect.gen(function* () {
      yield* (yield* KV.Service).set("arliai:v1:models", [{ name: "Saved", contextSize: "262144" }])
      yield* Effect.acquireRelease(
        Effect.sync(() => {
          const previous = process.env.ARLIAI_API_KEY
          process.env.ARLIAI_API_KEY = "arli-key"
          return previous
        }),
        (previous) =>
          Effect.sync(() => {
            if (previous === undefined) delete process.env.ARLIAI_API_KEY
            if (previous !== undefined) process.env.ARLIAI_API_KEY = previous
          }),
      )
      const host = yield* PluginHost.make(yield* Plugin.Service, "test")
      const down = HttpClient.make((request) =>
        Effect.sync(() => HttpClientResponse.fromWeb(request, new Response("down", { status: 503 }))),
      )
      yield* ArliAIPlugin.effect(host).pipe(Effect.provideService(HttpClient.HttpClient, down))
      const models = yield* Model.Service
      expect(yield* models.get(providerID, Model.ID.make("Saved"))).toBeDefined()
      yield* drain
      expect(yield* models.get(providerID, Model.ID.make("Saved"))).toBeDefined()
    }),
  )
})

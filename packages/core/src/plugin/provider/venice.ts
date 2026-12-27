import { define } from "@opencode/plugin/effect/plugin"
import { Money } from "@opencode/schema/money"
import { Cause, Effect, Option, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Integration } from "../../integration.js"
import { KV } from "../../kv.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { activeCredential } from "./credential-settings.js"
import { ProviderRefresh } from "./refresh.js"

const providerID = Provider.ID.make("venice")
const integrationID = Integration.ID.make("venice")

const modelsEndpoint = "https://api.venice.ai/api/v1/models?type=text"
const savedKey = "venice:v1:models"

const Price = Schema.Struct({ usd: Schema.Finite })
const Prices = Schema.Struct({
  input: Price,
  output: Price,
  cache_input: Schema.optional(Price),
  cache_write: Schema.optional(Price),
})
const VeniceModel = Schema.Struct({
  id: Schema.NonEmptyString,
  created: Schema.optional(Schema.Finite),
  model_spec: Schema.Struct({
    name: Schema.optional(Schema.String),
    pricing: Schema.Struct({
      ...Prices.fields,
      extended: Schema.optional(Schema.Struct({ ...Prices.fields, context_token_threshold: Schema.Finite })),
    }),
    availableContextTokens: Schema.Finite,
    maxCompletionTokens: Schema.Finite,
    capabilities: Schema.Struct({
      supportsFunctionCalling: Schema.optional(Schema.Boolean),
      supportsVision: Schema.optional(Schema.Boolean),
      supportsE2EE: Schema.optional(Schema.Boolean),
      reasoningEffortOptions: Schema.optional(Schema.Array(Schema.String)),
    }),
    offline: Schema.optional(Schema.Boolean),
  }),
})
type Models = readonly (typeof VeniceModel.Type)[]

const decodeModel = Schema.decodeUnknownOption(VeniceModel)
const ModelsResponse = Schema.Struct({ data: Schema.Array(Schema.Unknown) })

/** Keeps the bundled catalog's Venice models and prices current from Venice's own list. */
export const VenicePlugin = define({
  id: "opencode.provider.venice",
  effect: Effect.fn(function* (ctx) {
    const cache = yield* SharedCache.Service
    const kv = yield* KV.Service
    const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
    // The last good list, so models are there right after a restart and while Venice's list is down.
    const saved = Effect.gen(function* () {
      if (!(yield* activeCredential(ctx, integrationID)).connection) return []
      return Option.getOrElse(
        Schema.decodeUnknownOption(Schema.Array(VeniceModel))(yield* kv.get(savedKey)),
        (): Models => [],
      )
    })
    const discovered = yield* ProviderRefresh.start({
      integrationID,
      initial: yield* saved,
      active: ctx.integration.connection.active(integrationID),
      reload: ctx.provider.reload(),
      load: Effect.fn("VenicePlugin.load")(function* (current, options) {
        const { connection } = yield* activeCredential(ctx, integrationID)
        if (!connection) return { connection, value: [] }
        // The list is public, so it is asked for without the key.
        const models = yield* cache
          .get({
            key: "venice:models",
            ...options,
            load: http
              .execute(
                HttpClientRequest.get(modelsEndpoint).pipe(
                  HttpClientRequest.acceptJson,
                  HttpClientRequest.setHeader("User-Agent", App.useragent(ctx.app)),
                ),
              )
              .pipe(
                Effect.flatMap(HttpClientResponse.schemaBodyJson(ModelsResponse)),
                Effect.timeout("20 seconds"),
                // One by one, so a model described in a new way does not lose the others.
                Effect.map((response): Models => response.data.flatMap((item) => Option.toArray(decodeModel(item)))),
                Effect.tap((models) =>
                  kv.set(savedKey, models).pipe(
                    Effect.catchCauseIf(
                      (cause) => !Cause.hasInterruptsOnly(cause),
                      (cause) => Effect.logWarning("Failed to save Venice's model list", { cause }),
                    ),
                  ),
                ),
              ),
          })
          .pipe(Effect.orElseSucceed(() => current))
        return { connection, value: models }
      }),
    })

    yield* ctx.provider.transform((evt) => {
      const provider = evt.get(providerID)
      if (!provider || discovered.current.length === 0) return
      const listed = new Set(discovered.current.map((item) => item.id))
      // Kept, because Venice may still route a retired name to its replacement and a chat may be using it.
      for (const [id, model] of [...provider.models]) {
        if ((model.type ?? "chat") !== "chat" || listed.has(model.modelID ?? id)) continue
        evt.models.update(providerID, id, (draft) => {
          draft.name = `${draft.name} (retired)`
        })
      }
      for (const item of discovered.current) {
        const id = Model.ID.make(item.id)
        const spec = item.model_spec
        if (provider.models.has(id)) {
          evt.models.update(providerID, id, (draft) => {
            draft.cost = cost(spec.pricing)
          })
          continue
        }
        // End-to-end encrypted models need the client to encrypt, which is not supported here.
        if (spec.offline || spec.capabilities.supportsE2EE) continue
        evt.models.update(providerID, id, (draft) => {
          draft.modelID = id
          draft.name = spec.name ?? item.id
          draft.capabilities = {
            tools: spec.capabilities.supportsFunctionCalling === true,
            input: spec.capabilities.supportsVision ? ["text", "image"] : ["text"],
            output: ["text"],
          }
          draft.limit = { context: spec.availableContextTokens, output: spec.maxCompletionTokens }
          draft.cost = cost(spec.pricing)
          if (item.created) draft.time = { released: item.created * 1000 }
          const values = spec.capabilities.reasoningEffortOptions
          if (values?.length)
            draft.variants = Variant.resolve(
              { ...draft, package: "@opencode/ai/providers/venice" } as Model.Info,
              [{ type: "effort", values }],
            ).map((variant) => ({ ...variant }))
        })
      }
    })
  }),
} satisfies PluginInternal.InternalPlugin)

function cost(pricing: Models[number]["model_spec"]["pricing"]) {
  const usd = (price: typeof Price.Type | undefined) => Money.USDPerMillionTokens.make(price?.usd ?? 0)
  const prices = (item: typeof Prices.Type) => ({
    input: usd(item.input),
    output: usd(item.output),
    // Without a cache price, cached input costs the same as the rest.
    cache: { read: usd(item.cache_input ?? item.input), write: usd(item.cache_write ?? item.input) },
  })
  return [
    prices(pricing),
    ...(pricing.extended
      ? [{ ...prices(pricing.extended), tier: { type: "context" as const, size: pricing.extended.context_token_threshold } }]
      : []),
  ]
}

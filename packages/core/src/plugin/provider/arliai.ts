import { define } from "@opencode/plugin/effect/plugin"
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

const providerID = Provider.ID.make("arliai")
const integrationID = Integration.ID.make("arliai")

const modelsEndpoint = "https://api.arliai.com/model/all"
// The plan caps the context below what many models support, and the API does not report the plan's cap. This is the
// Plus plan's; ARLIAI_CONTEXT sets another.
const PLAN_CONTEXT = 128_000
const OUTPUT = 16_384
const savedKey = "arliai:v1:models"

const ModelsResponse = Schema.Array(
  Schema.Struct({
    name: Schema.NonEmptyString,
    contextSize: Schema.optional(Schema.NullOr(Schema.Union([Schema.String, Schema.Number]))),
    modelGroup: Schema.optional(Schema.NullOr(Schema.String)),
    vlm: Schema.optional(Schema.NullOr(Schema.Boolean)),
    reasoning: Schema.optional(Schema.NullOr(Schema.Boolean)),
    status: Schema.optional(Schema.NullOr(Schema.Boolean)),
  }),
)
type Models = typeof ModelsResponse.Type

export const ArliAIPlugin = define({
  id: "opencode.provider.arliai",
  effect: Effect.fn(function* (ctx) {
    const cache = yield* SharedCache.Service
    const kv = yield* KV.Service
    const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
    // The last good list, so models are there right after a restart and while Arli's list is down.
    const saved = Effect.gen(function* () {
      if (!(yield* activeCredential(ctx, integrationID)).connection) return []
      return Option.getOrElse(Schema.decodeUnknownOption(ModelsResponse)(yield* kv.get(savedKey)), (): Models => [])
    })
    // Registered first: the key from the environment counts as a connection only after this.
    yield* ctx.integration.transform((draft) => {
      draft.update(integrationID, (integration) => {
        integration.name = "Arli AI"
      })
      draft.method.update({ integrationID, method: { type: "key" } })
      draft.method.update({ integrationID, method: { type: "env", names: ["ARLIAI_API_KEY"] } })
    })
    const discovered = yield* ProviderRefresh.start({
      integrationID,
      initial: yield* saved,
      active: ctx.integration.connection.active(integrationID),
      reload: ctx.provider.reload(),
      load: Effect.fn("ArliAIPlugin.load")(function* (current, options) {
        const { connection } = yield* activeCredential(ctx, integrationID)
        if (!connection) return { connection, value: [] }
        // The list is public, so it is asked for without the key.
        const models = yield* cache
          .get({
            key: "arliai:models",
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
                Effect.map((models) => models.filter((model) => model.status !== false)),
                Effect.tap((models) =>
                  kv.set(savedKey, models).pipe(
                    Effect.catchCauseIf(
                      (cause) => !Cause.hasInterruptsOnly(cause),
                      (cause) => Effect.logWarning("Failed to save Arli AI's model list", { cause }),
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
      if (discovered.current.length === 0) return
      evt.update(providerID, (provider) => {
        provider.name = "Arli AI"
        provider.package = "@opencode/ai/providers/openai-compatible"
        provider.settings = { baseURL: "https://api.arliai.com/v1", provider: providerID, ...provider.settings }
        provider.integrationID = integrationID
      })
      const plan = positive(process.env.ARLIAI_CONTEXT) ?? PLAN_CONTEXT
      for (const item of discovered.current) {
        const id = Model.ID.make(item.name)
        if (evt.get(providerID)?.models.has(id)) continue
        const context = Math.min(positive(item.contextSize) ?? plan, plan)
        evt.models.update(providerID, id, (draft) => {
          draft.modelID = id
          draft.name = item.name
          draft.family = item.modelGroup ? Model.Family.make(item.modelGroup) : undefined
          draft.capabilities = { tools: true, input: item.vlm ? ["text", "image"] : ["text"], output: ["text"] }
          draft.limit = { context, output: Math.min(OUTPUT, Math.floor(context / 4)) }
          if (item.reasoning)
            draft.variants = Variant.resolve({
              ...draft,
              package: "@opencode/ai/providers/openai-compatible",
            } as Model.Info).map((variant) => ({ ...variant }))
        })
      }
    })
  }),
} satisfies PluginInternal.InternalPlugin)

function positive(value: string | number | null | undefined) {
  const number = Number(value ?? 0)
  return Number.isFinite(number) && number > 0 ? Math.floor(number) : undefined
}

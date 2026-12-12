export * as Compact from "./compact"

/**
 * Micro-compaction (from AntiFox's engine): old outputs of tools that can simply be run again
 * are cleared from what the model is sent, keeping the most recent ones word for word. Errors are never cleared. The
 * stored conversation is not changed, and a cleared output says how to get it back.
 *
 * Context modes (from ARTEX-BT): a local model with a small window keeps fewer old outputs and has long ones clipped;
 * a cloud model keeps more.
 */

/**
 * "off" and "mask" are for experiments (the bench's context comparison): "off" clears nothing, "mask" is plain
 * observation masking (Lindenbauer et al. 2025): every tool's output but the newest `keep` is replaced by a placeholder,
 * whatever the tool and errors included.
 */
export type Mode = "local" | "cloud" | "off" | "mask"

export const REFETCHABLE = new Set(["read", "grep", "glob", "list", "ls", "webfetch", "websearch", "codesearch"])

export const SETTINGS: { [mode in Mode]: { keep: number; clip: number } } = {
  // Outputs kept whole, newest first; and how long a kept output may be (0: no limit).
  local: { keep: 4, clip: 6_000 },
  cloud: { keep: 12, clip: 0 },
  off: { keep: Number.POSITIVE_INFINITY, clip: 0 },
  mask: { keep: Number(process.env.ANONCODE_MASK_KEEP) || 10, clip: 0 },
}

export const CLEARED = "[Output cleared from the context to save room. Run the tool again if you need it.]"

type ResultPart = { type: "tool-result"; id: string; name: string; result: { type: string; value: unknown } }
type Part = { type: string; [key: string]: unknown }
type Message = { role: string; content: string | Part[] }

/** Clears and clips in place. Returns how many outputs were cleared and clipped. */
export function microCompact(messages: Message[], mode: Mode) {
  const settings = SETTINGS[mode]
  if (mode === "off") return { cleared: 0, clipped: 0 }
  const isRefetchable = mode === "mask" ? isAnyResult : isRefetchableResult
  const results = messages.flatMap((message) =>
    typeof message.content === "string" ? [] : message.content.filter((part): part is ResultPart & Part => isRefetchable(part)),
  )
  const old = new Set(results.slice(0, Math.max(0, results.length - settings.keep)))
  let cleared = 0
  let clipped = 0
  for (const message of messages) {
    if (typeof message.content === "string") continue
    message.content = message.content.map((part) => {
      if (!isRefetchable(part)) return part
      if (old.has(part)) {
        cleared++
        return { ...part, result: { type: "text", value: CLEARED } }
      }
      if (settings.clip > 0) {
        const text = textOf(part.result)
        if (text.length > settings.clip) {
          clipped++
          return { ...part, result: { type: "text", value: `${text.slice(0, settings.clip)}\n[… ${text.length - settings.clip} more characters left out. Read a smaller range to see them.]` } }
        }
      }
      return part
    })
  }
  return { cleared, clipped }
}

function isAnyResult(part: Part): part is ResultPart & Part {
  return part.type === "tool-result" && textOf(part.result as { type?: string; value?: unknown } | undefined) !== CLEARED
}

function isRefetchableResult(part: Part): part is ResultPart & Part {
  if (part.type !== "tool-result" || typeof part.name !== "string" || !REFETCHABLE.has(part.name)) return false
  const result = part.result as { type?: string; value?: unknown } | undefined
  return result?.type !== "error" && textOf(result) !== CLEARED
}

function textOf(result: { type?: string; value?: unknown } | undefined): string {
  if (!result) return ""
  if (typeof result.value === "string") return result.value
  if (result.type === "content" && Array.isArray(result.value))
    return result.value.map((item) => (typeof item?.text === "string" ? item.text : "")).join("\n")
  return JSON.stringify(result.value ?? "")
}

/**
 * Which mode a model gets in "auto": local for providers that run on this machine or a small window, cloud otherwise.
 */
export function autoMode(providerID: string, baseURL: string | undefined, window: number | undefined): Mode {
  const local = /ollama|lmstudio|lm-studio|llama|llamacpp|vllm|localai|koboldcpp|text-generation|local/i
  if (local.test(providerID)) return "local"
  if (baseURL && /\/\/(localhost|127\.|0\.0\.0\.0|\[::1\]|192\.168\.|10\.|host\.docker\.internal)/i.test(baseURL)) return "local"
  if (window !== undefined && window > 0 && window < 64_000) return "local"
  return "cloud"
}

export * as Turns from "./turns"

/**
 * Checks on how a turn ended, for the stop hooks (ArtexV2) and the thinking-only guard (vulnhunter).
 */

export type TurnMessage = {
  type: string
  id?: string
  text?: string
  metadata?: { [key: string]: unknown }
  content?: ReadonlyArray<{ type: string; text?: string }>
}

/** Messages this harness or the loop wrote: they are not the user's own. */
export const OWN_SOURCES = new Set(["harness", "loop"])

/** The user's latest own message, and everything after it. */
export function currentTurn(messages: readonly TurnMessage[]) {
  const start = messages.findLastIndex((message) => message.type === "user" && !OWN_SOURCES.has(String(message.metadata?.source ?? "")))
  return { userID: start === -1 ? undefined : messages[start]?.id, after: start === -1 ? messages : messages.slice(start + 1) }
}

export type Ending = {
  /** The last assistant message thought and stopped: no text and no tool call. */
  thinkingOnly: boolean
  /** Tool calls in this turn. */
  tools: number
  /** The last assistant message has text. */
  reported: boolean
  /** The last text asks the user something. */
  asks: boolean
}

export function ending(turn: readonly TurnMessage[]): Ending {
  const assistants = turn.filter((message) => message.type === "assistant")
  const last = assistants.at(-1)
  const parts = last?.content ?? []
  const text = parts.flatMap((part) => (part.type === "text" && part.text?.trim() ? [part.text] : [])).join("\n")
  const thought = parts.some((part) => part.type === "reasoning" && part.text?.trim())
  const called = parts.some((part) => part.type === "tool")
  return {
    thinkingOnly: last !== undefined && thought && !called && text === "",
    tools: assistants.reduce((sum, message) => sum + (message.content ?? []).filter((part) => part.type === "tool").length, 0),
    reported: text !== "",
    asks: /\?\s*$|\?\s*\n|\b(should i|do you want|would you like|let me know|which (one|option)|can you (confirm|provide))\b/i.test(text),
  }
}

export const THINKING_ONLY = `Your last turn ended after thinking, with no reply and no tool call, so nothing reached the user. Continue from where your thinking got to: take the next step, or give your answer.`

export const NO_REPORT = `You ran several tools this turn and ended without saying anything. Tell the user what you found and did, in a few lines, and what is left if anything.`

export const OPEN_WORK = (items: readonly string[]) => `You stopped while this work is still open:
${items.map((item) => `- ${item}`).join("\n")}

Finish it, or mark what is done or no longer needed, or tell the user what you need from them to go on.`

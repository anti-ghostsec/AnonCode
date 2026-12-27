export * as Turns from "./turns"

/**
 * Checks on how a turn ended, for the stop hooks (ArtexV2) and the thinking-only guard (vulnhunter).
 */

export type TurnMessage = {
  type: string
  id?: string
  text?: string
  metadata?: { [key: string]: unknown }
  /** Why the model stopped: "length" when it ran out of output tokens. */
  finish?: string
  content?: ReadonlyArray<{ type: string; text?: string }>
}

/** Messages this harness or the loop wrote: they are not the user's own. */
export const OWN_SOURCES = new Set(["harness", "loop"])

/** The user's latest own message, and everything after it. */
export function currentTurn(messages: readonly TurnMessage[]) {
  const start = messages.findLastIndex((message) => message.type === "user" && !OWN_SOURCES.has(String(message.metadata?.source ?? "")))
  return { userID: start === -1 ? undefined : messages[start]?.id, after: start === -1 ? messages : messages.slice(start + 1) }
}

/** The text of the last reply, to see whether it promises to carry on later. */
export function lastReply(messages: readonly TurnMessage[]) {
  const reply = messages.findLast((message) => message.type === "assistant")
  if (!reply) return ""
  return reply.text ?? (reply.content ?? []).flatMap((part) => (part.type === "text" && part.text ? [part.text] : [])).join("\n")
}

export type Ending = {
  /** The last assistant message thought and stopped: no text and no tool call. */
  thinkingOnly: boolean
  /** The last assistant message ran out of output tokens. */
  cutOff: boolean
  /** Tool calls in this turn. */
  tools: number
  /** The last assistant message has text. */
  reported: boolean
  /** The last text asks the user something. */
  asks: boolean
  /** The last text says it cannot reach the files or run commands, which an agent with tools can. */
  disclaims: boolean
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
    cutOff: last?.finish === "length",
    tools: assistants.reduce((sum, message) => sum + (message.content ?? []).filter((part) => part.type === "tool").length, 0),
    reported: text !== "",
    disclaims: DISCLAIMS.test(text),
    asks: /\?\s*$|\?\s*\n|\b(should i|do you want|would you like|let me know|which (one|option)|can you (confirm|provide))\b/i.test(text),
  }
}

const DISCLAIMS =
  /\b(i (do not|don't|cannot|can't|am unable to|am not able to)( directly)? (have (the )?(ability|capability|access)|access|read|see|open|modify|edit|run|execute|browse)|as an ai\b|i('m| am) (just )?a (text-based|language model))/i

export const THINKING_ONLY = `Your last turn ended after thinking, with no reply and no tool call, so nothing reached the user. Continue from where your thinking got to: take the next step, or give your answer.`

/** A reasoning model that spent its whole reply on thinking: asking it to continue just repeats that, so ask for less. */
export const THOUGHT_TOO_LONG = `Your thinking used up the whole reply before you answered or called a tool, so nothing happened. Don't plan the whole task at once. Think briefly, then make one tool call for the very next step; you can plan the rest as results come in.`

export const NO_REPORT = `You ran several tools this turn and ended without saying anything. Tell the user what you found and did, in a few lines, and what is left if anything.`

/** For a helper agent, whose caller waits for its answer: it can't wait, so it reports. */
export const HELPER_WAITING = `Refused: it is still running. Looking again doesn't make it finish sooner. You are a helper agent and your caller is waiting for your answer, so don't wait for it either: finish now with what you know, and say that it was still running.`

export const PAUSED = `Paused: this chat kept checking on something that is still running. It is woken when that ends, and otherwise checks in every 30 minutes. You can also write to it at any time.`

export const STUCK = `Stopped: the last three tool calls were all refused as repeats that can't help, and the model kept sending them. Look at what is failing, or give the task to a stronger model.`

export const CAN_ACT = `You do have access here: you have tools that read, search and edit the files in this project and run shell commands in it. Don't ask the user to paste things or do the steps; use the tools and do the task yourself.`

export const PARTIAL_READ = (file: string, shown: string | undefined, total: number) =>
  `Note: this is only part of ${file}${shown ? ` (lines ${shown})` : ""}; the file has ${total.toLocaleString("en")} lines. To find something in a long file, search it (for example grep -n with a pattern such as ERROR or the name you're after) instead of reading it page by page.`

export const OPEN_WORK = (items: readonly string[]) => `You stopped while this work is still open:
${items.map((item) => `- ${item}`).join("\n")}

Finish it, or tell the user what you need from them to go on. If the list is out of date, send the todo tool the correct one: it replaces the old list, and an empty list clears it.`

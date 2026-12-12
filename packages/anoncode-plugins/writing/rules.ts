export * as Writing from "./rules"

/** Always sent: the short form of the guide, for everything the agent writes for the user or a repository. */
export const MIN = `Writing (replies, docs, READMEs, commit messages):
- No chatbot wrappers: "Great question", "Certainly", "I hope this helps", "Let me know if you'd like...".
- No "it's not X, it's Y" / "not just X but Y" unless X is something the reader actually believes. Say Y.
- No staged run-ups ("Here's the thing", "Let's dive in", "The key is") and no one-line closer that repeats the point.
- No triads or em dashes used for rhythm. No bold or headings as decoration.
- No AI words: delve, crucial, robust (figurative), seamless, leverage, landscape, testament, pivotal, showcase, underscore, additionally.
- Don't re-explain what the reader already knows. Lead with the answer or decision.
- Code, commands, quotes and data are left as they are.`

const ASKS = [
  /\bhumani[sz]e/i,
  /\b(sound|read|write|seem)s?\b[^.?!\n]{0,30}\b(more )?(human|natural|like a (real )?person|like i wrote it)/i,
  /\b(less|not)\b[^.?!\n]{0,15}\b(ai|robotic|chatgpt|gpt)[- ]?(ish|like|sounding|y)?\b/i,
  /\b(de-?ai|de-?slop|anti-?slop|unslop)\b/i,
  /\bai (tells|patterns|slop|writing)\b/i,
  /\bhuman[- ](sounding|written|like)\b/i,
]

/** Whether the user's message asks for text to sound like a person wrote it. */
export function wantsFull(text: string) {
  return ASKS.some((pattern) => pattern.test(text))
}

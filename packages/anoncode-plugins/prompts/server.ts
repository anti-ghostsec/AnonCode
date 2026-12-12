import { readFileSync, statSync } from "node:fs"
import { Plugin } from "@opencode/plugin"

/**
 * The user's own instructions, sent with every request as part of the system prompt:
 * - for every chat: the text in AnonCode's Settings, which the app writes to the file named by ANONCODE_INSTRUCTIONS;
 * - for one chat: whatever `/prompt <text>` set in it.
 * A project's own AGENTS.md is read by the agent as before; these come on top.
 */

const PREFIX = "prompt:"
const LIMIT = 32_000

export default Plugin.define({
  id: "anoncode-prompts",
  async setup(ctx) {
    const file = process.env.ANONCODE_INSTRUCTIONS
    let cached: { mtime: number; text: string } | undefined
    const global = () => {
      if (!file) return ""
      try {
        const mtime = statSync(file).mtimeMs
        if (cached?.mtime !== mtime) cached = { mtime, text: readFileSync(file, "utf8").slice(0, LIMIT).trim() }
        return cached.text
      } catch {
        return ""
      }
    }
    const perChat = new Map<string, string>()
    const chat = async (sessionID: string) => {
      if (!perChat.has(sessionID)) perChat.set(sessionID, String((await ctx.storage.get(PREFIX + sessionID).catch(() => "")) ?? ""))
      return perChat.get(sessionID) ?? ""
    }

    await ctx.session.hook("context", async (event) => {
      const parts = [global() && `Instructions from the user for every chat:\n${global()}`, (await chat(event.sessionID)) && `Instructions from the user for this chat:\n${await chat(event.sessionID)}`].filter(Boolean)
      for (const text of parts) event.system.push({ type: "text", text } as never)
    })

    await ctx.command.transform((editor) => {
      editor.add({
        name: "prompt",
        description: "instructions for this chat only, on top of the ones in Settings [text|clear]",
        execute: async (input) => {
          const text = input.prompt.text.trim()
          if (text === "") {
            const current = await chat(input.sessionID)
            throw new Error(current ? `This chat's instructions:\n${current}\n\n/prompt clear removes them.` : "This chat has no instructions of its own. /prompt <text> sets them; the ones for every chat are in Settings.")
          }
          const next = text === "clear" ? "" : text.slice(0, LIMIT)
          perChat.set(input.sessionID, next)
          await ctx.storage.set(PREFIX + input.sessionID, next)
          throw new Error(next ? "Saved: these instructions go with every request in this chat." : "This chat's instructions are cleared.")
        },
      })
    })
  },
})

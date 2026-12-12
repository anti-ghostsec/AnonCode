import { readFileSync } from "node:fs"
import path from "node:path"
import { Plugin } from "@opencode/plugin"
import { Writing } from "./rules"

/**
 * Plain, human writing (from the Humanizer skill, MIT). Every request carries the short rules; when the user asks for
 * text to sound human (or uses /humanize), that request carries the full guide as well.
 */

export default Plugin.define({
  id: "anoncode-writing",
  async setup(ctx) {
    const guide = readFileSync(path.join(import.meta.dir, "guide.md"), "utf8")

    await ctx.session.hook("context", (event) => {
      const messages = event.messages as unknown as { role: string; content: string | { type: string; text?: string }[] }[]
      const last = [...messages].reverse().find((message) => message.role === "user")
      const text = !last ? "" : typeof last.content === "string" ? last.content : last.content.map((part) => part.text ?? "").join("\n")
      event.system.push({ type: "text", text: Writing.wantsFull(text) ? `${Writing.MIN}\n\nThe user asked for human-sounding text, so follow this full guide for it:\n\n${guide}` : Writing.MIN } as never)
    })

    await ctx.command.transform((editor) => {
      editor.add({
        name: "humanize",
        description: "rewrite text, or a file, so it reads like a person wrote it (full writing guide)",
        execute: async (input) => {
          const text = input.prompt.text.trim()
          if (!text) throw new Error("Usage: /humanize <text or a file path>")
          await ctx.session.prompt({ sessionID: input.sessionID, text: `Humanize this, using the full writing guide: rewrite it so it reads like a person wrote it, keeping what it says.\n\n${text}` })
        },
      })
    })
  },
})

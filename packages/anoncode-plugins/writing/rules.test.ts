import { expect, test } from "bun:test"
import { Writing } from "./rules"

test("asks for human writing get the full guide", () => {
  for (const text of ["Humanize this paragraph", "make it sound more human", "rewrite the README so it reads like a person wrote it", "make this less AI-sounding", "remove the AI tells", "anti-slop pass on docs/intro.md", "can you make it sound human please"]) expect(Writing.wantsFull(text)).toBe(true)
})

test("ordinary requests get the short rules only", () => {
  for (const text of ["fix the failing test", "write a README for this project", "add a human player to the game", "what does this function do?"]) expect(Writing.wantsFull(text)).toBe(false)
})

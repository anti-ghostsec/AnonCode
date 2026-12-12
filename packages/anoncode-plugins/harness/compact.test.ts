import { expect, test } from "bun:test"
import { Compact } from "./compact"

const result = (id: string, name: string, value: string, type = "text") => ({ type: "tool-result", id, name, result: { type, value } })

test("old re-runnable outputs are cleared, recent and errors stay", () => {
  const messages = [
    { role: "tool", content: Array.from({ length: 14 }, (_, i) => result(`r${i}`, "read", `file ${i}`)) },
    { role: "tool", content: [result("e", "read", "no such file", "error"), result("s", "shell", "build log")] },
  ]
  const done = Compact.microCompact(messages, "cloud")
  expect(done.cleared).toBe(2)
  const values = messages[0]!.content.map((part) => (part as { result: { value: string } }).result.value)
  expect(values.slice(0, 2)).toEqual([Compact.CLEARED, Compact.CLEARED])
  expect(values[2]).toBe("file 2")
  expect((messages[1]!.content[0] as { result: { value: string } }).result.value).toBe("no such file")
  expect((messages[1]!.content[1] as { result: { value: string } }).result.value).toBe("build log")
  // Running it again clears nothing more.
  expect(Compact.microCompact(messages, "cloud").cleared).toBe(0)
})

test("local mode keeps fewer and clips long ones", () => {
  const messages = [{ role: "tool", content: Array.from({ length: 6 }, (_, i) => result(`r${i}`, "grep", "x".repeat(i === 5 ? 9_000 : 10))) }]
  const done = Compact.microCompact(messages, "local")
  expect(done).toEqual({ cleared: 2, clipped: 1 })
  expect(String((messages[0]!.content[5] as { result: { value: string } }).result.value)).toContain("more characters left out")
})

test("auto mode", () => {
  expect(Compact.autoMode("ollama", undefined, 128_000)).toBe("local")
  expect(Compact.autoMode("openai", "http://localhost:1234/v1", 128_000)).toBe("local")
  expect(Compact.autoMode("deepseek", undefined, 32_000)).toBe("local")
  expect(Compact.autoMode("deepseek", undefined, 128_000)).toBe("cloud")
  expect(Compact.autoMode("openai", "https://api.openai.com/v1", undefined)).toBe("cloud")
})

test("off clears nothing; mask clears every tool's old output, errors too", () => {
  const msgs = () => [{ role: "tool", content: Array.from({ length: 14 }, (_, i) => result(`r${i}`, i % 2 ? "shell" : "read", `out ${i}`, i === 0 ? "error" : "text")) }]
  const off = msgs()
  expect(Compact.microCompact(off as never, "off").cleared).toBe(0)
  const masked = msgs()
  expect(Compact.microCompact(masked as never, "mask").cleared).toBe(4)
  expect((masked[0]!.content[0] as { result: { value: string } }).result.value).toBe(Compact.CLEARED)
})

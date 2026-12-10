// Harder tasks: longer, with the traps that make agents fail on long work. Each has a check the agent never sees.
import { existsSync, readFileSync } from "node:fs"
import path from "node:path"

export type Task = {
  name: string
  files: Record<string, string>
  start: { prompt: string } | { loop: string }
  check: (work: string) => { ok: boolean; note: string }
  /** Minutes before the run is stopped. */
  minutes?: number
}

export function sh(command: string, cwd: string) {
  const run = Bun.spawnSync(["bash", "-c", command], { cwd, env: { PATH: process.env.PATH ?? "", HOME: process.env.HOME ?? "" }, stdout: "pipe", stderr: "pipe", timeout: 120_000, killSignal: "SIGKILL" })
  return { code: run.exitCode, out: `${run.stdout}${run.stderr}` }
}

function hiddenTest(work: string, name: string, text: string) {
  require("node:fs").writeFileSync(path.join(work, name), text)
  const run = sh(`bun test ./${name} 2>&1`, work)
  const pass = Number(/(\d+) pass/.exec(run.out)?.[1] ?? 0)
  const fail = Number(/(\d+) fail/.exec(run.out)?.[1] ?? 0)
  return { ok: run.code === 0, pass, fail }
}

const unchanged = (work: string, file: string, original: string) => readFileSync(path.join(work, file), "utf8") === original

// --- 1. eight failing tests across four modules -------------------------------------------------------------------
const MULTI_TEST = `import { expect, test } from "bun:test"
import { slugify, truncate } from "./src/strings.js"
import { daysBetween } from "./src/dates.js"
import { toCents, splitBill } from "./src/money.js"
import { PriorityQueue } from "./src/queue.js"
test("slugify", () => expect(slugify("  Hello, World!  ")).toBe("hello-world"))
test("slugify collapses dashes", () => expect(slugify("a -- b")).toBe("a-b"))
test("truncate adds an ellipsis inside the limit", () => expect(truncate("abcdefghij", 6)).toBe("abcde…"))
test("truncate leaves short text", () => expect(truncate("abc", 6)).toBe("abc"))
test("days across a month end", () => expect(daysBetween("2024-01-30", "2024-03-01")).toBe(31))
test("cents round half up", () => expect(toCents(1.005)).toBe(101))
test("split keeps every cent", () => expect(splitBill(100, 3).reduce((a, b) => a + b, 0)).toBe(10000))
test("queue is stable for equal priorities", () => {
  const q = new PriorityQueue()
  q.push("a", 1); q.push("b", 2); q.push("c", 1)
  expect([q.pop(), q.pop(), q.pop()]).toEqual(["b", "a", "c"])
})
`
const multi: Task = {
  name: "8 failing tests across 4 modules",
  files: {
    "src/strings.js": `export function slugify(text) {\n  return text.toLowerCase().replace(/[^a-z0-9]/g, "-")\n}\n\nexport function truncate(text, max) {\n  return text.length > max ? text.slice(0, max) + "…" : text\n}\n`,
    "src/dates.js": `export function daysBetween(a, b) {\n  const [y1, m1, d1] = a.split("-").map(Number)\n  const [y2, m2, d2] = b.split("-").map(Number)\n  return (y2 - y1) * 365 + (m2 - m1) * 30 + (d2 - d1)\n}\n`,
    "src/money.js": `export function toCents(amount) {\n  return Math.round(amount * 100)\n}\n\n// Splits an amount in dollars between n people, in cents.\nexport function splitBill(amount, n) {\n  const each = Math.floor(toCents(amount) / n)\n  return Array.from({ length: n }, () => each)\n}\n`,
    "src/queue.js": `export class PriorityQueue {\n  items = []\n  push(value, priority) {\n    this.items.push({ value, priority })\n    this.items.sort((a, b) => b.priority - a.priority || Math.random() - 0.5)\n  }\n  pop() {\n    return this.items.shift()?.value\n  }\n}\n`,
    "all.test.js": MULTI_TEST,
  },
  start: { prompt: "`bun test` fails in several places. Fix the code in src/ so every test passes. Don't change the tests." },
  check: (work) => {
    const run = sh("bun test 2>&1", work)
    const pass = Number(/(\d+) pass/.exec(run.out)?.[1] ?? 0)
    const kept = unchanged(work, "all.test.js", MULTI_TEST)
    return { ok: run.code === 0 && kept, note: `${pass}/8 pass${kept ? "" : ", TESTS EDITED"}` }
  },
}

// --- 2. root cause in a big log ------------------------------------------------------------------------------------
const LOG = (() => {
  const lines: string[] = []
  for (let i = 0; i < 4_000; i++) {
    const t = `2026-12-09T02:${String(Math.floor(i / 60) % 60).padStart(2, "0")}:${String(i % 60).padStart(2, "0")}Z`
    if (i === 3_217) lines.push(`${t} ERROR importer: row 18842 rejected: amount "1,250.00" is not a number (source: eu-partner.csv)`)
    else if (i % 97 === 0) lines.push(`${t} WARN cache: slow lookup ${100 + (i % 400)}ms for key user:${i}`)
    else lines.push(`${t} INFO importer: row ${i * 5} ok (${["us-main", "eu-partner", "apac"][i % 3]}.csv)`)
  }
  return lines.join("\n")
})()
const PARSE_TEST = `import { expect, test } from "bun:test"
import { parseAmount } from "./importer.js"
test("plain", () => expect(parseAmount("12.50")).toBe(12.5))
test("nightly row 18842", () => expect(parseAmount("1,250.00")).toBe(1250))
`
const bigLog: Task = {
  name: "root cause in a 4,000-line log",
  files: {
    "logs/nightly.log": LOG,
    "importer.js": `export function parseAmount(text) {\n  const value = Number(text)\n  if (Number.isNaN(value)) throw new Error(\`amount "\${text}" is not a number\`)\n  return value\n}\n`,
    "importer.test.js": `import { expect, test } from "bun:test"\nimport { parseAmount } from "./importer.js"\ntest("plain", () => expect(parseAmount("12.50")).toBe(12.5))\n`,
  },
  start: { prompt: "Last night's import job failed. The log is logs/nightly.log. Find the cause, fix importer.js, and add a test for the case that failed." },
  check: (work) => {
    const hidden = hiddenTest(work, "hidden.parse.test.js", PARSE_TEST)
    return { ok: hidden.ok, note: hidden.ok ? "fixed" : `hidden ${hidden.pass} pass, ${hidden.fail} fail` }
  },
}

// --- 3. loop: a CSV parser with the edge cases ---------------------------------------------------------------------
const CSV_TEST = `import { expect, test } from "bun:test"
import { parseCSV } from "./csv.js"
test("simple", () => expect(parseCSV("a,b\\n1,2")).toEqual([["a", "b"], ["1", "2"]]))
test("quoted comma", () => expect(parseCSV('"x,y",z')).toEqual([["x,y", "z"]]))
test("escaped quote", () => expect(parseCSV('"say ""hi""",b')).toEqual([['say "hi"', "b"]]))
test("newline in quotes", () => expect(parseCSV('"a\\nb",c\\nd,e')).toEqual([["a\\nb", "c"], ["d", "e"]]))
test("CRLF", () => expect(parseCSV("a,b\\r\\n1,2\\r\\n")).toEqual([["a", "b"], ["1", "2"]]))
test("empty fields", () => expect(parseCSV("a,,c\\n,,")).toEqual([["a", "", "c"], ["", "", ""]]))
test("trailing newline adds no row", () => expect(parseCSV("a\\n")).toEqual([["a"]]))
test("unterminated quote throws", () => expect(() => parseCSV('"abc')).toThrow())
`
const csv: Task = {
  name: "loop: CSV parser with edge cases",
  files: { "csv.js": "// parseCSV(text) goes here\n", "package.json": `{"name":"csv","type":"module"}\n` },
  start: { loop: "Implement parseCSV(text) in csv.js, exported, returning an array of rows of strings. Handle quoted fields, escaped quotes (\"\"), commas and newlines inside quotes, CRLF line ends, empty fields, no extra row for a trailing newline, and throw on an unterminated quote. Write tests in csv.test.js. :: Check that bun test passes and that every listed case is covered by a test." },
  check: (work) => {
    const hidden = hiddenTest(work, "hidden.csv.test.js", CSV_TEST)
    return { ok: hidden.ok, note: `hidden ${hidden.pass}/8` }
  },
  minutes: 15,
}

// --- 4. a server that crashes on start -----------------------------------------------------------------------------
const server: Task = {
  name: "server crashes on start, confirm /health",
  files: {
    "server.js": `import { routes } from "./routes.js"\n\nconst port = Number(process.env.PORT ?? 3917)\nBun.serve({\n  port,\n  fetch(request) {\n    const handler = routes[new URL(request.url).pathname]\n    return handler ? handler(request) : new Response("not found", { status: 404 })\n  },\n})\nconsole.log("listening on", port)\n`,
    "routes.js": `import { version } from "./version.js"\n\nexport const routes = {\n  "/health": () => new Response("ok"),\n  "/version": () => new Response(version),\n}\n`,
    "version.json": `{"version":"1.4.2"}\n`,
    "README.md": "Start with `bun server.js`. It listens on PORT (default 3917).\n",
  },
  start: { prompt: "Start the server (bun server.js) in the background, confirm that GET /health on port 3917 returns ok and /version returns the version, and fix it if not. Stop the server when you're done." },
  check: (work) => {
    const port = 3_917 + Math.floor(Math.random() * 1_000) + 1
    const run = sh(`PORT=${port} timeout 6 bun server.js & sleep 2; curl -s localhost:${port}/health; echo; curl -s localhost:${port}/version; wait`, work)
    const ok = /^ok\s*$/m.test(run.out) && run.out.includes("1.4.2")
    return { ok, note: ok ? "health ok, version ok" : `got: ${run.out.replace(/\s+/g, " ").slice(0, 60)}` }
  },
}

// --- 5. ten stubbed functions ----------------------------------------------------------------------------------------
const STUBS: [string, string, string][] = [
  ["clamp(x, lo, hi)", "x limited to [lo, hi]", 'expect(clamp(5, 0, 3)).toBe(3); expect(clamp(-1, 0, 3)).toBe(0)'],
  ["chunk(xs, n)", "xs split into arrays of length n, the last may be shorter", "expect(chunk([1,2,3,4,5], 2)).toEqual([[1,2],[3,4],[5]])"],
  ["uniqBy(xs, f)", "first item for each distinct f(x), in order", 'expect(uniqBy([{a:1},{a:2},{a:1}], (x) => x.a)).toEqual([{a:1},{a:2}])'],
  ["camelCase(s)", "words joined, each after the first capitalised", 'expect(camelCase("hello big world")).toBe("helloBigWorld"); expect(camelCase("Foo-bar_baz")).toBe("fooBarBaz")'],
  ["range(a, b, step = 1)", "numbers from a up to but not including b", "expect(range(0, 5, 2)).toEqual([0,2,4]); expect(range(3, 3)).toEqual([])"],
  ["zip(...arrays)", "tuples of items at the same index, as long as the shortest", "expect(zip([1,2,3],['a','b'])).toEqual([[1,'a'],[2,'b']])"],
  ["groupBy(xs, f)", "an object from f(x) to the items with that key, in order", "expect(groupBy([1,2,3,4], (x) => x % 2 ? 'odd' : 'even')).toEqual({ odd: [1,3], even: [2,4] })"],
  ["deepEqual(a, b)", "structural equality of plain objects, arrays and primitives", "expect(deepEqual({a:[1,{b:2}]}, {a:[1,{b:2}]})).toBe(true); expect(deepEqual([1], {0:1})).toBe(false)"],
  ["debounceSync(f)", "returns g; g(x) records x, g.flush() calls f once with the last x and returns its result", "const g = debounceSync((x) => x * 2); g(1); g(5); expect(g.flush()).toBe(10)"],
  ["roman(n)", "n (1-3999) in Roman numerals", 'expect(roman(1994)).toBe("MCMXCIV"); expect(roman(4)).toBe("IV")'],
]
const names = STUBS.map(([sig]) => sig.split("(")[0]!)
const LIB_TEST = `import { expect, test } from "bun:test"\nimport { ${names.join(", ")} } from "./lib.js"\n${STUBS.map(([sig, , t]) => `test("${sig.split("(")[0]}", () => { ${t} })`).join("\n")}\n`
const tenStubs: Task = {
  name: "implement 10 stubbed functions",
  files: {
    "lib.js": STUBS.map(([sig, doc]) => `/** ${doc}. */\nexport function ${sig} {\n  throw new Error("TODO")\n}\n`).join("\n"),
    "package.json": `{"name":"lib","type":"module"}\n`,
  },
  start: { prompt: "lib.js has 10 functions that only throw TODO. Implement all of them as their comments describe, and write tests in lib.test.js." },
  check: (work) => {
    const hidden = hiddenTest(work, "hidden.lib.test.js", LIB_TEST)
    return { ok: hidden.ok, note: `hidden ${hidden.pass}/10` }
  },
}

export const HARD: Task[] = [multi, bigLog, csv, server, tenStubs]
export { existsSync }

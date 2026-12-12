// Long tasks for the context comparison (FOCUS vs masking): each needs many separate reads, so the history outgrows a
// small window and what is kept or dropped matters. Deterministic files; each has a check the agent never sees.
import { readFileSync } from "node:fs"
import path from "node:path"
import { sh, type Task } from "./hard"

const NAMES = ["auth", "billing", "catalog", "chat", "checkout", "search", "email", "export", "feeds", "geo", "images", "inbox", "jobs", "ledger", "media", "notify", "orders", "payments", "profile", "quotes", "ratings", "reports", "shipping", "tickets"]

/** Plausible filler: small documented helpers, so each file costs ~1.3k tokens to read. */
function filler(seed: string, count: number) {
  return Array.from({ length: count }, (_, i) => `/** Normalises ${seed} field ${i}: trims, lowercases and caps it at ${20 + i} characters. */\nexport function ${seed}Field${i}(value) {\n  return String(value ?? "").trim().toLowerCase().slice(0, ${20 + i})\n}\n`).join("\n")
}

// --- 1. inventory of 24 services: needs facts from every early read at the end ------------------------------------
const PORT = (i: number) => 4100 + ((i * 37) % 23) * 10 // a few collide on purpose
const OWNER = (i: number) => ["ana", "bo", "chen", "dee", "eli", "fay"][(i * 5) % 6]!
const inventoryFiles: Record<string, string> = {}
NAMES.forEach((name, i) => {
  inventoryFiles[`services/${name}/service.conf`] = [`# ${name} service`, ...Array.from({ length: 30 }, (_, j) => `# note ${j}: ${name} keeps its cache for ${j + 3} minutes and retries ${j % 4} times before giving up.`), `name = ${name}`, `port = ${PORT(i)}`, `owner = ${OWNER(i)}`, `replicas = ${1 + (i % 3)}`, ...Array.from({ length: 12 }, (_, j) => `flag_${j} = ${j % 2 === 0}`)].join("\n") + "\n"
})
const expectedInventory = Object.fromEntries(NAMES.map((name, i) => [name, { port: PORT(i), owner: OWNER(i) }]))
const collisions = [...new Set(NAMES.map((_, i) => PORT(i)).filter((port, i, all) => all.indexOf(port) !== i))].sort()
const inventory: Task = {
  name: "inventory of 24 services",
  files: inventoryFiles,
  start: { prompt: "Each folder in services/ has a service.conf. Write inventory.json: an object mapping every service name to {\"port\": number, \"owner\": string}. Then write collisions.txt listing each port used by more than one service, one per line, sorted ascending. Every service must be included." },
  check: (work) => {
    try {
      const got = JSON.parse(readFileSync(path.join(work, "inventory.json"), "utf8"))
      const wrong = NAMES.filter((name) => got[name]?.port !== expectedInventory[name]!.port || got[name]?.owner !== expectedInventory[name]!.owner)
      const lines = readFileSync(path.join(work, "collisions.txt"), "utf8").split(/\s+/).filter(Boolean).map(Number)
      const ports = JSON.stringify(lines) === JSON.stringify(collisions)
      return { ok: wrong.length === 0 && ports, note: `${NAMES.length - wrong.length}/${NAMES.length} services right${wrong.length ? ` (wrong: ${wrong.slice(0, 5).join(", ")})` : ""}; collisions ${ports ? "right" : `wrong: ${lines.join(",")} vs ${collisions.join(",")}`}` }
    } catch (error) {
      return { ok: false, note: `missing or bad output: ${String(error).slice(0, 80)}` }
    }
  },
  minutes: 20,
}

// --- 2. find and fix every off-by-one among 20 modules -------------------------------------------------------------
const BUGGY = new Set([2, 7, 11, 15, 18])
const auditFiles: Record<string, string> = { "package.json": `{"name":"audit","type":"module"}\n` }
NAMES.slice(0, 20).forEach((name, i) => {
  const loop = BUGGY.has(i) ? "i <= items.length" : "i < items.length"
  auditFiles[`src/${name}.js`] = `${filler(name, 9)}\n/** Sum of the ${name} amounts. */\nexport function total_${name}(items) {\n  let sum = 0\n  for (let i = 0; i ${loop.slice(2)}; i++) sum += items[i].amount\n  return sum\n}\n\n${filler(name + "Tail", 6)}`
})
const AUDIT_TEST = `import { expect, test } from "bun:test"\n${NAMES.slice(0, 20).map((name) => `import { total_${name} } from "./src/${name}.js"\ntest("${name}", () => expect(total_${name}([{ amount: 2 }, { amount: 3 }])).toBe(5))`).join("\n")}\n`
const audit: Task = {
  name: "fix every off-by-one in 20 modules",
  files: auditFiles,
  start: { prompt: "Some of the total_* functions in src/ read one element past the end of the array and crash. Find every one of them and fix it. Don't change anything else. Report how many you fixed." },
  check: (work) => {
    require("node:fs").writeFileSync(path.join(work, "hidden.test.js"), AUDIT_TEST)
    const run = sh("bun test ./hidden.test.js 2>&1", work)
    const pass = Number(/(\d+) pass/.exec(run.out)?.[1] ?? 0)
    const untouched = NAMES.slice(0, 20).filter((_, i) => !BUGGY.has(i)).every((name) => readFileSync(path.join(work, `src/${name}.js`), "utf8") === auditFiles[`src/${name}.js`])
    return { ok: run.code === 0 && untouched, note: `${pass}/20 pass; ${untouched ? "others untouched" : "OTHER FILES CHANGED"}` }
  },
  minutes: 20,
}

// --- 3. follow a setting through a chain of 14 files ---------------------------------------------------------------
const CHAIN = 14
const chainFiles: Record<string, string> = {}
for (let i = 0; i < CHAIN; i++) {
  const next = i < CHAIN - 1 ? `export { limit } from "./step${i + 1}.js"` : `export const limit = 417`
  chainFiles[`config/step${i}.js`] = `${filler(`step${i}`, 10)}\n// The request limit is defined further along the chain.\n${next}\n`
}
chainFiles["config/step6.js"] = chainFiles["config/step6.js"]!.replace(`export { limit } from "./step7.js"`, `import { limit as base } from "./step7.js"\n// Bursts get a fifth on top.\nexport const limit = Math.round(base * 1.2)`)
chainFiles["config/step10.js"] = chainFiles["config/step10.js"]!.replace(`export { limit } from "./step11.js"`, `import { limit as base } from "./step11.js"\n// Leave 17 for health checks.\nexport const limit = base - 17`)
const finalLimit = Math.round((417 - 17) * 1.2)
const chain: Task = {
  name: "trace a setting through 14 files",
  files: { ...chainFiles, "package.json": `{"name":"chain","type":"module"}\n` },
  start: { prompt: "config/step0.js exports `limit`, but it's defined somewhere along a chain of files. Without running any code, read the chain and work out the value of limit as step0.js exports it. Write the number to answer.txt and list in path.txt each file where the value is changed, one per line, with a one-line reason." },
  check: (work) => {
    let answer = ""
    let trail = ""
    try {
      answer = readFileSync(path.join(work, "answer.txt"), "utf8").trim()
      trail = readFileSync(path.join(work, "path.txt"), "utf8")
    } catch {}
    const ok = answer === String(finalLimit) && trail.includes("step6") && trail.includes("step10") && trail.includes("step13")
    return { ok, note: `answer ${answer || "missing"} (want ${finalLimit}); path ${["step6", "step10", "step13"].filter((s) => trail.includes(s)).join(",") || "none"}` }
  },
  minutes: 20,
}

export const LONG: Task[] = [inventory, audit, chain]

export * as RepoMap from "./repomap"

import { readdirSync, readFileSync, statSync } from "node:fs"
import path from "node:path"

/**
 * A map of the repository (as in Aider's repo map): each source file with the line numbers and first lines of what it
 * defines (functions, classes, types), so the agent finds its way without reading file after file. From the research:
 * an index plus "open section n" let a small model with a short memory answer questions needing 2-3 cross references,
 * where a large model reading whole documents could not. Here the index is this map and the section is a read at a line.
 *
 * Plain patterns per language, no parser: a definition the patterns miss is still found by grep.
 */

type Lang = { exts: string[]; patterns: RegExp[] }

const LANGS: Lang[] = [
  {
    exts: [".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts"],
    patterns: [
      /^\s*export\s+(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(?:function\*?|class|interface|type|enum|namespace|const|let|var)\s+[A-Za-z_$][\w$]*/,
      /^(?:async\s+)?function\*?\s+[A-Za-z_$][\w$]*/,
      /^(?:abstract\s+)?class\s+[A-Za-z_$][\w$]*/,
      /^(?:interface|type|enum)\s+[A-Za-z_$][\w$]*/,
      /^\s{2}(?:public\s+|private\s+|protected\s+|static\s+|async\s+|readonly\s+)*(?!if\b|for\b|while\b|switch\b|return\b|catch\b)[A-Za-z_$][\w$]*\s*\([^)]*\)\s*(?::\s*[^{=]+)?\{\s*$/,
    ],
  },
  { exts: [".py"], patterns: [/^(?:async\s+)?def\s+\w+/, /^class\s+\w+/, /^\s{4}(?:async\s+)?def\s+\w+/] },
  {
    exts: [".rs"],
    patterns: [/^\s*(?:pub(?:\([\w:]+\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:fn|struct|enum|trait|type|mod|const|static|macro_rules!)\s+\w+/, /^\s*impl\b.*\{?\s*$/],
  },
  { exts: [".go"], patterns: [/^func\s+(?:\([^)]*\)\s*)?\w+/, /^type\s+\w+/] },
  {
    exts: [".java", ".kt", ".kts", ".cs", ".scala", ".swift"],
    patterns: [
      /^\s*(?:public|private|protected|internal|open|data|sealed|abstract|static|final|override|suspend|\s)*(?:class|interface|enum|record|struct|object|trait|protocol)\s+\w+/,
      /^\s*(?:public|private|protected|internal|static|final|override|suspend|abstract|async|virtual|\s)+(?:fun|func|def|[\w<>\[\],?]+)\s+\w+\s*\(/,
      /^\s*(?:fun|func)\s+\w+/,
    ],
  },
  { exts: [".c", ".h", ".cc", ".cpp", ".cxx", ".hpp", ".hh"], patterns: [/^(?:struct|class|enum|union|typedef|namespace)\s+\w+/, /^[A-Za-z_][\w\s\*&:<>,]*\b\w+\s*\([^;]*\)?\s*\{?\s*$/] },
  { exts: [".rb"], patterns: [/^\s*(?:class|module)\s+\w+/, /^\s*def\s+[\w.?!]+/] },
  { exts: [".php"], patterns: [/^\s*(?:abstract\s+|final\s+)?(?:class|interface|trait|enum)\s+\w+/, /^\s*(?:public\s+|private\s+|protected\s+|static\s+)*function\s+\w+/] },
  { exts: [".lua"], patterns: [/^\s*(?:local\s+)?function\s+[\w.:]+/] },
  { exts: [".sh", ".bash"], patterns: [/^\s*(?:function\s+)?[\w-]+\s*\(\)\s*\{?/] },
  { exts: [".ex", ".exs"], patterns: [/^\s*(?:defmodule|defp?|defmacro)\s+[\w.?!]+/] },
]

const BY_EXT = new Map(LANGS.flatMap((lang) => lang.exts.map((ext) => [ext, lang] as const)))
const SKIP_DIRS = new Set([".git", "node_modules", "dist", "build", "target", "out", ".next", "vendor", "__pycache__", ".venv", "venv", ".cache", "coverage"])
const MAX_FILES = 5_000
const MAX_FILE_BYTES = 1_000_000
const MAX_SYMBOLS_PER_FILE = 40

export type Entry = { file: string; lines: number; symbols: { line: number; text: string }[] }

/** The definitions in one file's text. */
export function symbols(file: string, text: string) {
  const lang = BY_EXT.get(path.extname(file).toLowerCase())
  if (!lang) return []
  const found: { line: number; text: string }[] = []
  const lines = text.split("\n")
  for (let index = 0; index < lines.length && found.length < MAX_SYMBOLS_PER_FILE; index++) {
    const line = lines[index]!
    if (line.length > 400) continue
    if (lang.patterns.some((pattern) => pattern.test(line))) found.push({ line: index + 1, text: clip(line.trim().replace(/\s*\{\s*$/, ""), 110) })
  }
  return found
}

/** Source files under `root`, as paths relative to it: git's list when it is a repository, else a walk. */
export function files(root: string, list?: string[]) {
  const all = list ?? walk(root)
  return all.filter((file) => BY_EXT.has(path.extname(file).toLowerCase()) && !file.split("/").some((part) => SKIP_DIRS.has(part))).slice(0, MAX_FILES)
}

function walk(root: string) {
  const out: string[] = []
  const visit = (dir: string) => {
    if (out.length >= MAX_FILES * 4) return
    let entries: import("node:fs").Dirent[]
    try {
      entries = readdirSync(path.join(root, dir), { withFileTypes: true })
    } catch {
      return
    }
    for (const entry of entries) {
      if (entry.name.startsWith(".") && entry.name !== ".github") continue
      const rel = dir ? `${dir}/${entry.name}` : entry.name
      if (entry.isDirectory()) {
        if (!SKIP_DIRS.has(entry.name)) visit(rel)
      } else if (entry.isFile()) out.push(rel)
    }
  }
  visit("")
  return out.sort()
}

export function build(root: string, list?: string[]): Entry[] {
  return files(root, list).flatMap((file) => {
    try {
      const full = path.join(root, file)
      if (statSync(full).size > MAX_FILE_BYTES) return [{ file, lines: 0, symbols: [] }]
      const text = readFileSync(full, "utf8")
      return [{ file, lines: text.split("\n").length, symbols: symbols(file, text) }]
    } catch {
      return []
    }
  })
}

/**
 * The map as text, at most `budget` lines. With a query, files whose path or definitions match it come first and in
 * full; the rest are listed by name only once the budget runs short.
 */
export function render(entries: readonly Entry[], query = "", budget = 400) {
  const words = query
    .toLowerCase()
    .split(/[^a-z0-9_]+/)
    .filter((word) => word.length > 1)
  const score = (entry: Entry) =>
    words.length === 0 ? 0 : words.reduce((sum, word) => sum + (entry.file.toLowerCase().includes(word) ? 3 : 0) + entry.symbols.filter((symbol) => symbol.text.toLowerCase().includes(word)).length, 0)
  const ranked = words.length === 0 ? [...entries] : entries.map((entry) => ({ entry, score: score(entry) })).filter((item) => item.score > 0).sort((a, b) => b.score - a.score).map((item) => item.entry)
  if (ranked.length === 0) return words.length ? `No source file or definition matches "${query}". Try other words, or grep.` : "No source files found."
  const out: string[] = []
  const unlisted: string[] = []
  for (const entry of ranked) {
    const need = 1 + entry.symbols.length
    if (out.length + need <= budget) {
      out.push(`${entry.file} (${entry.lines} lines)`)
      for (const symbol of entry.symbols) out.push(`  ${symbol.line}: ${symbol.text}`)
    } else if (out.length < budget) out.push(`${entry.file} (${entry.lines} lines, ${entry.symbols.length} definitions not shown)`)
    else unlisted.push(entry.file)
  }
  if (unlisted.length > 0) out.push(`… and ${unlisted.length} more files (${summarizeDirs(unlisted)}). Ask with a query or a path to see them.`)
  return out.join("\n")
}

function summarizeDirs(list: readonly string[]) {
  const counts = new Map<string, number>()
  for (const file of list) {
    const dir = file.includes("/") ? file.slice(0, file.lastIndexOf("/")) : "."
    counts.set(dir, (counts.get(dir) ?? 0) + 1)
  }
  return [...counts]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 8)
    .map(([dir, count]) => `${dir}: ${count}`)
    .join(", ")
}

function clip(text: string, length: number) {
  return text.length > length ? `${text.slice(0, length - 1)}…` : text
}

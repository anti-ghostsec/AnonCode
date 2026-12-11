import { expect, test } from "bun:test"
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { RepoMap } from "./repomap"

test("definitions are found per language", () => {
  expect(RepoMap.symbols("a.ts", "import x from 'y'\nexport function parse(text: string) {\n  return 1\n}\nexport class Store {\n  get(key: string): number {\n  }\n}\nconst inner = 2\n").map((s) => s.line)).toEqual([2, 5, 6])
  expect(RepoMap.symbols("a.py", "import os\nclass Cart:\n    def total(self):\n        pass\ndef main():\n    x = 1\n").map((s) => s.text)).toEqual(["class Cart:", "def total(self):", "def main():"])
  expect(RepoMap.symbols("a.rs", "pub fn run() -> u8 {\n}\nstruct S;\nimpl S {\n    fn go(&self) {}\n}\n").map((s) => s.line)).toEqual([1, 3, 4, 5])
  expect(RepoMap.symbols("a.go", "package x\nfunc (s *S) Go() {}\ntype S struct{}\n").length).toBe(2)
  expect(RepoMap.symbols("a.txt", "def x():")).toEqual([])
})

test("the map puts matching files first and stays within its budget", () => {
  const root = mkdtempSync(path.join(tmpdir(), "repomap-"))
  mkdirSync(path.join(root, "src"))
  mkdirSync(path.join(root, "node_modules"))
  writeFileSync(path.join(root, "src/cart.ts"), "export function total() {}\nexport function tax() {}\n")
  writeFileSync(path.join(root, "src/user.ts"), "export class User {}\n")
  writeFileSync(path.join(root, "node_modules/lib.ts"), "export function hidden() {}\n")
  const entries = RepoMap.build(root)
  expect(entries.map((e) => e.file)).toEqual(["src/cart.ts", "src/user.ts"])
  const text = RepoMap.render(entries, "user")
  expect(text.split("\n")[0]).toBe("src/user.ts (2 lines)")
  expect(text).not.toContain("cart")
  const small = RepoMap.render(entries, "", 2)
  expect(small.split("\n").length).toBeLessThanOrEqual(3)
  expect(RepoMap.render(entries, "zzz")).toContain("No source file")
})

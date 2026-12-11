import { describe, expect, test } from "bun:test"
import { execFileSync } from "node:child_process"
import { mkdtempSync, readFileSync, writeFileSync, existsSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { SubagentCheckout } from "../../src/tool/plugin/subagent-checkout"

const git = (cwd: string, ...args: string[]) => execFileSync("git", ["-C", cwd, ...args], { stdio: "pipe" }).toString()

function repo() {
  const dir = mkdtempSync(path.join(tmpdir(), "checkout-test-"))
  git(dir, "init", "-q")
  writeFileSync(path.join(dir, "a.txt"), "one\n")
  writeFileSync(path.join(dir, "b.txt"), "bee\n")
  git(dir, "add", "-A")
  git(dir, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init")
  return dir
}

function checkoutOf(dir: string) {
  const checkout = path.join(mkdtempSync(path.join(tmpdir(), "checkout-wt-")), "wt")
  git(dir, "worktree", "add", "-q", "--detach", checkout, "HEAD")
  return checkout
}

describe("subagent checkout", () => {
  test("starts from the parent's uncommitted state and merges only the subagent's changes", () => {
    const dir = repo()
    writeFileSync(path.join(dir, "a.txt"), "one\nparent edit\n")
    writeFileSync(path.join(dir, "new.txt"), "parent's new file\n")
    const checkout = checkoutOf(dir)
    SubagentCheckout.prepare(dir, checkout)
    expect(readFileSync(path.join(checkout, "a.txt"), "utf8")).toBe("one\nparent edit\n")
    expect(readFileSync(path.join(checkout, "new.txt"), "utf8")).toBe("parent's new file\n")
    expect(SubagentCheckout.changes(checkout).files).toEqual([])

    writeFileSync(path.join(checkout, "b.txt"), "bee\nsubagent edit\n")
    writeFileSync(path.join(checkout, "c.txt"), "subagent's file\n")
    expect(SubagentCheckout.changes(checkout).files.sort()).toEqual(["b.txt", "c.txt"])

    const merged = SubagentCheckout.merge(checkout, dir)
    expect(merged.applied).toBe(true)
    expect(readFileSync(path.join(dir, "b.txt"), "utf8")).toBe("bee\nsubagent edit\n")
    expect(readFileSync(path.join(dir, "c.txt"), "utf8")).toBe("subagent's file\n")
    expect(readFileSync(path.join(dir, "a.txt"), "utf8")).toBe("one\nparent edit\n")
    // Nothing was committed: the branch still has only the first commit.
    expect(git(dir, "rev-list", "--count", "HEAD").trim()).toBe("1")
  })

  test("a conflicting merge applies nothing and keeps the patch", () => {
    const dir = repo()
    const checkout = checkoutOf(dir)
    SubagentCheckout.prepare(dir, checkout)
    writeFileSync(path.join(checkout, "a.txt"), "subagent\n")
    writeFileSync(path.join(checkout, "b.txt"), "bee\nsubagent\n")
    writeFileSync(path.join(dir, "a.txt"), "parent changed it meanwhile\n")
    const merged = SubagentCheckout.merge(checkout, dir)
    expect(merged.applied).toBe(false)
    if (!merged.applied) expect(existsSync(merged.patchFile!)).toBe(true)
    expect(readFileSync(path.join(dir, "b.txt"), "utf8")).toBe("bee\n")
  })
})

export * as ShellPriority from "./priority.js"

import { existsSync, writeFileSync } from "node:fs"
import os from "node:os"

const LOWER = 10
const NICE = "/usr/bin/nice"
const nice = process.platform !== "win32" && existsSync(NICE)

/**
 * A heavy command still uses every idle core, but the person's own programs come first, so the desktop stays usable.
 * It starts that way: what it starts inherits it, and a pipeline has started its programs before anyone could change it.
 */
export function start(file: string, args: string[]): [string, string[]] {
  return nice ? [NICE, ["-n", String(LOWER), file, ...args]] : [file, args]
}

/** The rest, which needs the running process. */
export function started(pid: number) {
  // Linux shares the processor between sessions first, and a command has a session of its own.
  if (process.platform === "linux") return lowerSession(pid, 20)
  if (nice) return
  try {
    os.setPriority(pid, LOWER)
  } catch {
    // It has ended already, or this system doesn't allow it: it runs as it is.
  }
}

// The kernel takes one of these every tenth of a second from everyone together, and tells the rest to try again.
function lowerSession(pid: number, tries: number) {
  try {
    writeFileSync(`/proc/${pid}/autogroup`, String(LOWER))
  } catch (error) {
    if (tries > 0 && (error as NodeJS.ErrnoException).code === "EAGAIN")
      setTimeout(() => lowerSession(pid, tries - 1), 110 + Math.random() * 60).unref()
  }
}

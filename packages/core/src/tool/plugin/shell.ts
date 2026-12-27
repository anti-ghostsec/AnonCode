export * as ShellTool from "./shell.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import type { ShellCreateBefore } from "@opencode/plugin/effect/shell"
import type { Tool } from "@opencode/schema/tool"
import { Deferred, Duration, Effect, Fiber, Schema, Scope, Stream } from "effect"
import { closeSync, existsSync, openSync, readdirSync, readFileSync, readlinkSync, readSync, statSync } from "node:fs"
import { Bus } from "../../bus.js"
import { Environment } from "../../environment/index.js"
import { Job } from "../../job.js"
import { FileAccess } from "../../file-access.js"
import { Permission } from "../../permission.js"
import { NonNegativeInt } from "../../schema.js"
import { Session } from "../../session.js"
import { SessionEvent } from "../../session/event.js"
import { SessionSchema } from "../../session/schema.js"
import { Shell } from "../../shell.js"
import { ShellParse } from "../../shell/parse.js"
import { ShellSelect } from "../../shell/select.js"
import { ShellResult } from "../../shell/result.js"

export const name = "shell"
export const DEFAULT_TIMEOUT_MS = 2 * 60 * 1_000
// A foreground command with no timeout of its own is moved to the background
// after this long, so a stuck one can't hold the turn (and the Stop button) forever.
// Both can be shortened for tests (ANONCODE_SHELL_MOVE_MS, ANONCODE_SHELL_SILENT_MS).
const fromEnv = (name: string, fallback: number) => {
  const value = Number(process.env[name])
  return Number.isFinite(value) && value > 0 ? value : fallback
}
export const MOVE_AFTER_MS = fromEnv("ANONCODE_SHELL_MOVE_MS", DEFAULT_TIMEOUT_MS)
// Any foreground command that prints nothing for this long is moved to the
// background too: it is most likely waiting for input that will never come.
export const SILENT_MS = fromEnv("ANONCODE_SHELL_SILENT_MS", 60 * 1_000)
// When the person writes while a command holds the turn, it gets this long to finish by itself and is
// then moved to the background, so the agent reads the message now and not when the command ends.
const MESSAGE_GRACE_MS = 2 * 1_000
const WATCH_EVERY_MS = Math.min(5 * 1_000, SILENT_MS / 4)
// A background command that prints nothing for long is reported to the chat (which wakes it), then
// again, then stopped: one that hangs forever can't sit there unseen. Output starts the count over.
export const QUIET_NOTICE_MS = [fromEnv("ANONCODE_SHELL_QUIET_MS", 20 * 60_000), fromEnv("ANONCODE_SHELL_QUIET_MS", 20 * 60_000) * 3]
export const QUIET_STOP_MS = fromEnv("ANONCODE_SHELL_QUIET_MS", 20 * 60_000) * 6

const BACKGROUND_INSTRUCTION =
  "You will be notified automatically when the command finishes. The notification will include the command's output. Unless the user explicitly asks otherwise, DO NOT poll for completion, even if you need the final result to continue. Repeatedly sleeping and reading or searching the output file is polling, not useful work. You may read the current output if it lets you do useful work now, but do not repeatedly check it while waiting for the command to finish. Keep working on anything that does not depend on the result. If you have nothing else to do, end your response; you will be resumed automatically when the command finishes."
const OS =
  process.platform === "darwin"
    ? "macOS"
    : process.platform === "win32"
      ? "Windows"
      : process.platform === "linux"
        ? "Linux"
        : process.platform
const description = (shell?: string) =>
  [
    "Execute a shell command and return its output.",
    ...(shell ? [`Commands run on ${OS} using ${shell}.`] : []),
    "Quote file paths containing spaces or special characters.",
    "Prefer dedicated tools over shell commands when possible.",
    "When output is large, the full result is saved to a file and a truncated preview is returned.",
    "Rely on automatic truncation unless filtering the output is more useful.",
    "Commands accept an optional timeout, background commands have no timeout by default.",
    "Background commands return immediately, and you will be notified when they complete.",
  ].join(" ")

export const Input = Schema.Struct({
  command: Schema.String.annotate({ description: "Shell command string to execute" }),
  workdir: Schema.optionalKey(Schema.String).annotate({
    description:
      "Working directory to execute the command in. Defaults to the current working directory. When possible, avoid changing directories in the command and set the working directory here instead.",
  }),
  timeout: Schema.optionalKey(NonNegativeInt).annotate({
    description: `Timeout in milliseconds: the command is killed after it. Without one (or 0), a foreground command still running after ${DEFAULT_TIMEOUT_MS / 1000} seconds is moved to the background and you are told. Any foreground command that prints nothing for ${SILENT_MS / 1000} seconds is moved too. Background commands have no timeout by default.`,
  }),
  background: Schema.optionalKey(Schema.Boolean).annotate({
    description:
      "Run the command in the background and return immediately (useful for dev servers and long-running builds). You do not need to use '&' at the end of the command when using this parameter. You will be notified when it completes. DO NOT poll for completion.",
  }),
  wake_on: Schema.optionalKey(Schema.Array(Schema.String)).annotate({
    description:
      'Texts to look for in a background command\'s output, for example ["listening on", "error"]. You are told once, with the line, as soon as one is printed (upper and lower case are the same), as well as when the command ends. Use it to wait for a server to be ready or to hear of a failure early.',
  }),
})

const StructuredOutput = Schema.Struct({
  exit: Schema.optionalKey(Schema.Number),
  signal: Schema.optionalKey(Schema.String),
  shellID: Schema.optionalKey(Schema.String),
  truncated: Schema.Boolean,
  timeout: Schema.optionalKey(Schema.Boolean),
})

const Output = Schema.Struct({
  ...StructuredOutput.fields,
  output: Schema.String,
  status: Schema.optionalKey(Schema.Literals(["completed", "running"])),
  // The process group of a command still running, to stop it by.
  pid: Schema.optionalKey(Schema.Number),
})

type Output = typeof Output.Type

const resultMessages = (output: Output, timeout?: number) => {
  const notice = output.status === "running" ? BACKGROUND_INSTRUCTION : ShellResult.notice(output, timeout)
  return [...(output.output ? [output.output] : []), ...(notice ? [notice] : [])]
}

const toolResult = (output: Output, timeout?: number) => {
  return {
    output,
    content: resultMessages(output, timeout).map((text) => ({ type: "text" as const, text })),
    metadata: {
      status: output.status,
      ...ShellResult.metadata(output),
      ...(output.shellID !== undefined ? { shellID: output.shellID } : {}),
    },
  }
}

// What the model is told when a foreground command was moved to the background for it.
const movedResult = (why: "slow" | "silent" | "message", elapsed: number, shellID: string, pid: number | undefined, tail: string) => ({
  output: [
    why === "message"
      ? `The person sent you a message while this command was running, so it was moved to the background (shell ID: ${shellID}${pid ? `, process group ${pid}` : ""}) for you to read it now. It is still running and you are told when it ends: don't start it again. Deal with the message first.`
      : why === "silent"
      ? `The command has printed nothing for ${Math.round(SILENT_MS / 1000)} seconds, so it was moved to the background (shell ID: ${shellID}${pid ? `, process group ${pid}` : ""}). It is still running.`
      : `The command was still running after ${Math.round(elapsed / 1000)} seconds, so it was moved to the background (shell ID: ${shellID}${pid ? `, process group ${pid}` : ""}).`,
    tail.trim() ? `Output so far (the end of it):\n${tail}` : "It has printed nothing yet.",
    ...(why === "message"
      ? []
      : [
    "Commands here have no terminal and no keyboard: one that waits for a password, a passphrase, a yes/no or a login never gets an answer. Network transfers can also stall.",
    `If it should have finished by now, stop it${pid ? ` with \`kill -- -${pid}\`` : ""} and do it another way: for git, check \`gh auth status\` and the remote, and never put a token in a command. If it is only slow (a build, a big download), leave it and don't start it again: you will be told when it ends.`,
        ]),
  ].join("\n\n"),
  shellID,
  truncated: false,
  status: "running" as const,
  ...(pid === undefined ? {} : { pid }),
})

// Whether a process in the group listens on a TCP port. Only Linux tells it this way; elsewhere it is never known.
const serving = (group: number) => {
  try {
    const listening = new Set(
      ["/proc/net/tcp", "/proc/net/tcp6"]
        .filter((file) => existsSync(file))
        .flatMap((file) => readFileSync(file, "utf8").split("\n").slice(1))
        .map((line) => line.trim().split(/\s+/))
        .flatMap((fields) => (fields[3] === "0A" && fields[9] ? [`socket:[${fields[9]}]`] : [])),
    )
    return readdirSync("/proc")
      .filter((name) => /^\d+$/.test(name))
      .some((pid) => {
        try {
          const stat = readFileSync(`/proc/${pid}/stat`, "utf8")
          if (Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[2]) !== group) return false
          return readdirSync(`/proc/${pid}/fd`).some((fd) => listening.has(readlinkSync(`/proc/${pid}/fd/${fd}`)))
        } catch {
          // It ended meanwhile, or isn't ours to look into.
          return false
        }
      })
  } catch {
    return false
  }
}

// Messages the harness, the loop and a campaign write as the person: not a reason to interrupt a command.
const OWN_SOURCES = new Set(["harness", "loop", "campaign"])

// Reads what was added to a growing file since the last call, as lines. An unfinished last line is
// looked at too (a prompt has no line break) and again with its rest next time.
const lineReader = (file: string) => {
  const buffer = Buffer.alloc(256 * 1024)
  let offset = 0
  let rest = ""
  return () => {
    try {
      const handle = openSync(file, "r")
      try {
        const read = readSync(handle, buffer, 0, buffer.length, offset)
        offset += read
        const lines = (rest + buffer.toString("utf8", 0, read)).split(/[\r\n]+/)
        rest = (lines.at(-1) ?? "").slice(-4_000)
        return lines
      } finally {
        closeSync(handle)
      }
    } catch {
      return []
    }
  }
}

const minutes = (ms: number) => (ms >= 60_000 ? `${Math.round(ms / 60_000)} minutes` : `${Math.round(ms / 1000)} seconds`)

const quietNotice = (command: string, quiet: number, shellID: string, pid: number | undefined) =>
  [
    `Still running in the background, and it has printed nothing for ${minutes(quiet)}: \`${command.split("\n")[0]}\` (shell ID: ${shellID}${pid ? `, process group ${pid}` : ""}).`,
    `If it is stuck (waiting for input it will never get, or a stalled network), stop it${pid ? ` with \`kill -- -${pid}\`` : ""} and do it another way. If it is working quietly, leave it.`,
    `If it stays silent for ${minutes(QUIET_STOP_MS)} in all it is stopped for you.`,
  ].join(" ")

const backgroundResult = (shellID: string, file: string, pid: number | undefined) => ({
  output: `Command moved to the background (shell ID: ${shellID}).\nOutput is streaming to: ${file}`,
  shellID,
  truncated: false,
  status: "running" as const,
  ...(pid === undefined ? {} : { pid }),
})

export const Plugin = {
  id: "opencode.tool.shell",
  effect: Effect.fn("ShellTool.Plugin")(function* (ctx: Context) {
    const sessions = yield* Session.Service
    const jobs = yield* Job.Service
    const bus = yield* Bus.Service
    const scope = yield* Scope.Scope
    const environment = yield* Environment.Service
    const access = yield* FileAccess.Service
    const shell = yield* Shell.Service
    const shellSelect = yield* ShellSelect.Service
    const compatibleShell = shellSelect.resolve({ priority: "compat" })
    const permission = yield* Permission.Service

    const prepare = Effect.fn("ShellTool.prepare")(function* (invocation: ShellCreateBefore, context: Tool.Context) {
      const target = yield* access.resolve({ path: invocation.cwd, kind: "directory" })
      invocation.cwd = target.absolute
      const timeout = invocation.timeout
      const parsed = yield* ShellParse.scan(invocation.command, invocation.shell, target.absolute)
      const directories = yield* Effect.forEach(parsed.directories, (directory) =>
        access.resolve({
          path: FileAccess.resolvePath(target.absolute, directory),
          kind: "directory",
        }),
      )
      yield* access.authorizeExternal([target, ...directories], context)
      if (parsed.commands.length > 0)
        yield* permission.assert({
          action: name,
          resources: parsed.commands.map((command) => command.resource),
          save: parsed.commands.map((command) => command.save),
          ...Permission.invocation(context),
        })
      // Approval can outlive the directory, so validate immediately before spawning.
      const workdir = yield* Environment.typeFollowing(environment.files, target.absolute).pipe(
        Effect.catchTag("Environment.NotFound", () =>
          Effect.fail(new Error(`Working directory does not exist: ${target.absolute}`)),
        ),
      )
      if (workdir !== "directory")
        return yield* Effect.fail(new Error(`Working directory is not a directory: ${target.absolute}`))
      return timeout
    })

    const notifyWhenDone = Effect.fn("ShellTool.notifyWhenDone")(
      function* (
        sessionID: SessionSchema.ID,
        id: string,
        shellID: string,
        command: string,
        settled: Deferred.Deferred<Output>,
      ) {
        const info = (yield* jobs.wait({ id })).info
        if (!info || info.status === "running") return
        const output = info.status === "completed" ? yield* Deferred.await(settled) : undefined
        const text = output
          ? (info.output ?? "")
          : info.status === "error"
            ? (info.error ?? "Command failed")
            : "Cancelled"
        yield* sessions.synthetic({
          ...(info.notificationID ? { id: info.notificationID } : {}),
          sessionID,
          description: command,
          ...ShellResult.notification({
            jobID: id,
            shellID,
            command,
            state: info.status,
            text,
            output,
          }),
        })
        if (info.notificationID) yield* jobs.completeBackground(info.notificationID)
      },
      Effect.forkIn(scope, { startImmediately: true }),
    )

    // The sessions whose running commands were just moved because the person wrote.
    const wrote = new Set<SessionSchema.ID>()
    // The person's messages the agent has not read yet. One it has read started the command, or came before it.
    const unread = new Set<string>()
    yield* bus.subscribe([SessionEvent.InboxDelivered, SessionEvent.InboxCancelled]).pipe(
      Stream.runForEach(({ data }) => Effect.sync(() => unread.delete(data.inboxID))),
      Effect.forkIn(scope, { startImmediately: true }),
    )
    yield* bus.subscribe(SessionEvent.InboxEnqueued).pipe(
      Stream.filter(({ data }) => data.item.type === "user" && data.item.delivery === "steer" && !OWN_SOURCES.has(String(data.item.payload.metadata?.source))),
      Stream.runForEach(({ data }) =>
        Effect.gen(function* () {
          unread.add(data.inboxID)
          yield* Effect.sleep(Duration.millis(MESSAGE_GRACE_MS))
          if (!unread.delete(data.inboxID)) return
          wrote.add(data.sessionID)
          yield* jobs.backgroundAll({ sessionID: data.sessionID })
          // Long enough for each moved call to have read it.
          yield* Effect.sleep(Duration.seconds(1))
          wrote.delete(data.sessionID)
        }).pipe(Effect.forkIn(scope, { startImmediately: true })),
      ),
      Effect.forkIn(scope, { startImmediately: true }),
    )

    // Tells the chat once when a background command prints one of the texts it asked to hear of.
    const watchOutput = Effect.fn("ShellTool.watchOutput")(
      function* (sessionID: SessionSchema.ID, info: { id: Parameters<typeof shell.get>[0]; file: string; command: string }, texts: readonly string[]) {
        const wanted = texts.map((text) => text.trim().toLowerCase()).filter(Boolean)
        if (wanted.length === 0) return
        const reader = lineReader(info.file)
        while (true) {
          const current = yield* shell.get(info.id).pipe(Effect.option)
          // Ended: the notice of that has its output.
          if (current._tag === "None" || current.value.status !== "running") return
          const line = reader().find((text) => wanted.some((want) => text.toLowerCase().includes(want)))
          if (line !== undefined) {
            yield* sessions
              .synthetic({
                sessionID,
                description: info.command,
                text: `The background command \`${info.command.split("\n")[0]}\` (shell ID: ${info.id}) printed what you asked to be told of:\n${line.trim().slice(0, 500)}\nIt is still running. You are told again only when it ends.`,
                metadata: { source: "shell", shellID: info.id, state: "matched" },
              })
              .pipe(Effect.ignore)
            return
          }
          yield* Effect.sleep(Duration.millis(500))
        }
      },
      Effect.forkIn(scope, { startImmediately: true }),
    )

    // Watches a command running in the background for one that hangs: see QUIET_NOTICE_MS.
    const watchQuiet = Effect.fn("ShellTool.watchQuiet")(
      function* (sessionID: SessionSchema.ID, info: { id: Parameters<typeof shell.get>[0]; file: string; command: string; pid?: number }) {
        const size = () => {
          try {
            return statSync(info.file).size
          } catch {
            return -1
          }
        }
        const every = Math.min(30_000, Math.max(1_000, QUIET_NOTICE_MS[0] / 10))
        let last = size()
        let quietSince = Date.now()
        let told = 0
        while (true) {
          yield* Effect.sleep(Duration.millis(every))
          const current = yield* shell.get(info.id).pipe(Effect.option)
          if (current._tag === "None" || current.value.status !== "running") return
          const now = Date.now()
          const bytes = size()
          if (bytes !== last) {
            last = bytes
            quietSince = now
            told = 0
            continue
          }
          // A server waiting for connections is quiet because nobody has called it.
          if (info.pid !== undefined && now - quietSince >= QUIET_NOTICE_MS[0] && serving(info.pid)) {
            quietSince = now
            continue
          }
          const quiet = now - quietSince
          if (quiet >= QUIET_STOP_MS) {
            // Ends it as a timeout: the usual notice of how it ended follows.
            yield* shell.timeout(info.id, 1).pipe(Effect.ignore)
            return
          }
          if (told < QUIET_NOTICE_MS.length && quiet >= QUIET_NOTICE_MS[told]) {
            told++
            yield* sessions
              .synthetic({
                sessionID,
                description: info.command,
                text: quietNotice(info.command, quiet, info.id, info.pid),
                metadata: { source: "shell", shellID: info.id, state: "quiet" },
              })
              .pipe(Effect.ignore)
          }
        }
      },
      Effect.forkIn(scope, { startImmediately: true }),
    )

    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name,
          options: { codemode: false },
          description: description(),
          input: Input,
          output: Output,
          execute: (input, context) => {
            // No timeout of its own (or 0): it isn't killed, it is moved to the background instead.
            const implicit = input.background !== true && !input.timeout
            const timeout = input.background === true ? (input.timeout ?? 0) : implicit ? 0 : (input.timeout as number)
            let finalTimeout = timeout
            return Effect.gen(function* () {
              const info = yield* shell.create(
                {
                  command: input.command,
                  cwd: input.workdir,
                  timeout,
                  shell: yield* compatibleShell,
                  metadata: { sessionID: context.sessionID },
                },
                (invocation) =>
                  Effect.gen(function* () {
                    invocation.env.AGENT = "1"
                    invocation.env.OPENCODE = "1"
                    invocation.env.AI_AGENT ||= "opencode"
                    invocation.env.OPENCODE_SESSION_ID = context.sessionID
                    finalTimeout = yield* prepare(invocation, context)
                  }),
              )
              yield* context.progress({ shellID: info.id })

              const settled = yield* Deferred.make<Output>()
              const run = Effect.gen(function* () {
                const result = yield* shell.result(info)
                if (!result.capture) return yield* new Shell.NotFoundError({ id: info.id })
                return { ...ShellResult.output(result), status: "completed" as const }
              }).pipe(
                // Removed while it ran: the person killed it from the window's list.
                Effect.catchTag("Shell.NotFoundError", () =>
                  Effect.succeed({
                    output:
                      "The person stopped this command from the window before it finished. Don't run it again as it was: if it was stuck, find out why (a prompt it was waiting on, the network) or ask them.",
                    truncated: false,
                    status: "completed" as const,
                  }),
                ),
                Effect.tap((output) => Deferred.succeed(settled, output)),
                Effect.map((output) => resultMessages(output, finalTimeout).join("\n\n")),
                Effect.onInterrupt(() => shell.remove(info.id).pipe(Effect.ignore)),
              )
              const job = yield* jobs.start({
                // CodeMode children share a tool-call ID, but each shell must own its job.
                id: info.id,
                type: name,
                title: info.command,
                metadata: { sessionID: context.sessionID, shellID: info.id },
                recovery: {
                  kind: "shell",
                  sessionID: context.sessionID,
                  shellID: info.id,
                  command: info.command,
                },
                run,
              })

              if (input.background === true) {
                yield* jobs.background(job.id)
                yield* notifyWhenDone(context.sessionID, job.id, info.id, info.command, settled)
                yield* watchQuiet(context.sessionID, info)
                yield* watchOutput(context.sessionID, info, input.wake_on ?? [])
                return backgroundResult(info.id, info.file, info.pid)
              }

              // Watches the command while the turn waits on it: one that is slow (with no
              // timeout of its own) or silent is moved to the background, and the model
              // is told, so it can carry on or stop it.
              const started = Date.now()
              let moved: "slow" | "silent" | undefined
              const size = () => {
                try {
                  return statSync(info.file).size
                } catch {
                  return -1
                }
              }
              const watcher = yield* Effect.gen(function* () {
                let last = size()
                let quietSince = Date.now()
                while (true) {
                  yield* Effect.sleep(Duration.millis(WATCH_EVERY_MS))
                  const now = Date.now()
                  const current = size()
                  if (current !== last) {
                    last = current
                    quietSince = now
                  }
                  if (now - quietSince >= SILENT_MS) moved = "silent"
                  else if (implicit && now - started >= MOVE_AFTER_MS) moved = "slow"
                  if (moved) {
                    yield* jobs.background(job.id)
                    return
                  }
                }
              }).pipe(Effect.forkIn(scope, { startImmediately: true }))
              const result = yield* jobs
                .block({ id: job.id, sessionID: context.sessionID })
                .pipe(
                  Effect.onInterrupt(() => jobs.cancel(job.id).pipe(Effect.ignore)),
                  Effect.ensuring(Fiber.interrupt(watcher)),
                )
              if (result?.type === "backgrounded") {
                yield* shell.timeout(info.id, 0)
                finalTimeout = 0
                yield* notifyWhenDone(context.sessionID, job.id, info.id, info.command, settled)
                yield* watchQuiet(context.sessionID, info)
                yield* watchOutput(context.sessionID, info, input.wake_on ?? [])
                const why = moved ?? (wrote.has(context.sessionID) ? ("message" as const) : undefined)
                if (why) {
                  const total = Math.max(0, size())
                  const tail = yield* shell.output(info.id, { cursor: Math.max(0, total - 2_000) }).pipe(
                    Effect.map((page) => page.output),
                    Effect.orElseSucceed(() => ""),
                  )
                  return movedResult(why, Date.now() - started, info.id, info.pid, tail)
                }
                return backgroundResult(info.id, info.file, info.pid)
              }
              if (result?.info.status === "error")
                return yield* Effect.fail(new Error(result.info.error ?? "Command failed"))
              if (result?.info.status === "cancelled") return yield* Effect.fail(new Error("Command cancelled"))

              return yield* Deferred.await(settled)
            }).pipe(
              // Shell spans, including the job that waits for a backgrounded command, name the call that started them.
              Effect.annotateSpans({
                "gen_ai.tool.call.id": context.id,
                ...(input.background === true ? { "opencode.shell.background": true } : {}),
              }),
              Effect.map((output) => toolResult(output, finalTimeout)),
              Effect.mapError(
                (error) => new ToolFailure({ message: `Unable to execute command: ${input.command}`, error }),
              ),
            )
          },
        }),
      )
      .pipe(Effect.orDie)

    const hook = (event: SessionHooks["context"]) =>
      Effect.gen(function* () {
        const tool = event.tools[name]
        if (!tool) return
        tool.description = description(ShellSelect.name(yield* compatibleShell))
      })
    yield* ctx.session.hook("context", hook)
    yield* ctx.session.hook("compaction", hook)
    yield* ctx.session.hook("generate", hook)
  }),
}

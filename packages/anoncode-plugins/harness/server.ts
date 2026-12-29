import { stat } from "node:fs/promises"
import path from "node:path"
import { Plugin } from "@opencode/plugin"
import { Bridge } from "./bridge"
import { Compact } from "./compact"
import { Family } from "./family"
import { Leases } from "./leases"
import { Untrusted } from "./untrusted"
import { Guards } from "./guards"
import { Lessons } from "./lessons"
import { Notes } from "./notes"
import { RepoMap } from "./repomap"
import { TaskRecord } from "./record"
import { Turns } from "./turns"
import { Waits } from "./waits"
import { Wake } from "./wake"

/**
 * The harness: what keeps a long run on track, around the agent rather than inside it. See HARNESS.md for where each
 * piece comes from.
 *
 * - A task record written from tool results only, sent as a short brief after the conversation on every request.
 * - Guards: repeated identical failures, polling and killing the agent by name are refused, and three refusals in a
 *   row stop the turn; an unchanged file read again is skipped once.
 * - Stop checks: a turn that ends thinking-only, silent after work, with open todos, or saying it can't touch the
 *   files without trying is sent back (not in a loop, whose reviewer does this itself).
 * - A read cut short says how long the file is and to search it rather than page through.
 * - Micro-compaction of old re-runnable tool outputs, by context mode.
 * - Lessons kept with evidence after a loop finishes, in shadow or use mode.
 * - Notes the agent writes for itself, kept across conversations.
 *
 * Nothing here changes the stored conversation. The brief, the cleared outputs, the lessons and the notes exist only in the
 * request the model is sent.
 */

type Session = { record: TaskRecord.State; guards: Guards.State; refusals: number; reminded?: string; nudges: { turn?: string; thinking: number; report: boolean; open: boolean; refused: boolean; waits: number } }

const MAX_THINKING_NUDGES = 2
/** Refused calls in a row before the turn is stopped: a model that keeps sending them is not reading the refusals. */
const MAX_REFUSALS = 3
/** The same for looks at work that is still running: the chat has nothing to do but wait, so it is paused sooner. */
const MAX_WAITING_REFUSALS = 2
/** Files up to this size get their line count in a cut-short read's note. */
const MAX_COUNTED_BYTES = 64 * 1024 * 1024

export default Plugin.define({
  id: "anoncode-harness",
  async setup(ctx) {
    const sessions = new Map<string, Session>()
    const mode = (process.env.ANONCODE_CONTEXT_MODE ?? "auto").toLowerCase()
    const lessonMode = (process.env.ANONCODE_LESSONS ?? "shadow").toLowerCase()
    const work = process.env.ANONCODE_WORK ?? process.cwd()
    const windows = new Map<string, number | undefined>()

    // The context mode each session was last sent with, so the re-read skip knows what micro-compaction kept.
    const modes = new Map<string, Compact.Mode>()
    const load = async (sessionID: string) => {
      const known = sessions.get(sessionID)
      if (known) return known
      const stored = (await ctx.storage.get(`record:${sessionID}`)) as TaskRecord.State | undefined
      const session: Session = { record: stored && Array.isArray(stored.facts) ? TaskRecord.latestTodos(stored) : TaskRecord.empty(), guards: Guards.fresh(), refusals: 0, nudges: { thinking: 0, report: false, open: false, refused: false, waits: 0 } }
      sessions.set(sessionID, session)
      Bridge.setRecord(sessionID, session.record)
      if (!Bridge.sessionInfo(sessionID)) {
        const info = (await Promise.resolve()
          .then(() => ctx.session.get({ sessionID }))
          .catch(() => undefined)) as { parentID?: string; title?: string; location?: { directory?: string } } | undefined
        Bridge.setSession(sessionID, {
          parentID: info?.parentID,
          label: info?.parentID ? `subagent "${info.title ?? sessionID}"` : "the main agent",
          directory: info?.location?.directory,
        })
      }
      return session
    }
    /** The folder a session works in: a subagent in its own checkout works somewhere other than the project. */
    const folderOf = (sessionID: string) => Bridge.sessionInfo(sessionID)?.directory ?? work
    const saveRecord = async (sessionID: string, session: Session) => {
      Bridge.setRecord(sessionID, session.record)
      await ctx.storage.set(`record:${sessionID}`, session.record)
    }

    // Guards: refuse a call that is a repeat that can't help.
    await ctx.tool.hook("execute.before", async (event) => {
      const session = await load(event.sessionID)
      // A server runs until it is stopped, so nothing is waited for there.
      const own = [...running.values()].filter((work) => work.sessionID === event.sessionID && !Wake.SERVER.test(work.command))
      const refused = Guards.duplicate(event.tool, event.input, own) ?? Guards.refusal(session.guards, event.tool, event.input, Date.now(), own.length > 0)
      // What it waits for may have ended since its last look: then this look is worth it.
      const target = refused?.startsWith(Guards.WAITING) ? Bridge.awaiting(event.sessionID) : undefined
      const over = target !== undefined && (await Waits.running(target, folderOf(event.sessionID))) === false
      if (over) Bridge.setAwaiting(event.sessionID, undefined)
      const reason = over ? undefined : refused
      if (!reason) {
        session.refusals = 0
        // Leases: an edit to a file another agent in this folder is editing right now is refused. Not counted as a
        // repeat refusal: waiting for the other agent is a fair reason to try again later.
        const label = Bridge.sessionInfo(event.sessionID)?.label ?? "another agent"
        for (const file of Leases.targets(event.tool, event.input)) {
          const holder = Leases.claim(Bridge.leases(), resolve(folderOf(event.sessionID), file), event.sessionID, label, Date.now(), Bridge.sessionInfo(event.sessionID)?.parentID)
          if (holder) throw new Error(Leases.REFUSED(file, holder))
        }
        return
      }
      if (reason.startsWith("Refused once:")) session.guards = { ...session.guards, screenWarned: Guards.callSignature(event.tool, event.input) }
      session.refusals++
      // A helper agent isn't paused: its caller waits for its answer.
      const helper = Bridge.sessionInfo(event.sessionID)?.parentID !== undefined
      const waiting = reason.startsWith(Guards.WAITING) && !helper
      if (session.refusals >= (waiting ? MAX_WAITING_REFUSALS : MAX_REFUSALS)) {
        session.refusals = 0
        const stopped = waiting ? Turns.PAUSED : Turns.STUCK
        if (waiting) Bridge.setPaused(event.sessionID, true)
        else Bridge.setStuck(event.sessionID, stopped)
        // After this call's refusal is delivered, not from inside the hook that is still running it.
        setTimeout(() => void ctx.session.interrupt({ sessionID: event.sessionID, resume: false }).catch(() => undefined), 0)
        throw new Error(`${reason}\n\n${stopped}`)
      }
      throw new Error(helper && reason.startsWith(Guards.WAITING) ? Turns.HELPER_WAITING : reason)
    })

    // Background commands still running, and the chat each belongs to.
    const running = new Map<string, Wake.Background & { kind: "shell"; workdir?: unknown; pid?: number; since: number }>()

    // Every result: the record, the guards, and the re-read skip.
    await ctx.tool.hook("execute.after", async (event) => {
      const session = await load(event.sessionID)
      const failed = event.status === "error"
      const error = failed ? event.error.message : undefined
      const text = failed ? undefined : contentText(event.result.content)
      session.record = TaskRecord.observe(session.record, {
        tool: event.tool,
        input: event.input,
        status: event.status,
        output: failed ? undefined : event.result.output,
        text,
        error,
      })
      // A shell command that exits non-zero comes back "completed": for the guards it failed, with its output's tail
      // as the error, so the same build failing the same way is caught like any other repeated failure.
      const exited = failed ? undefined : shellFailure(event.tool, event.result.output)
      // What a call returned, so a check whose answer keeps changing (a download's progress) isn't taken for a loop.
      const output = failed ? undefined : (text ?? stableText(event.result.output))
      session.guards = Guards.after(session.guards, event.tool, event.input, failed || exited !== undefined, error ?? exited, output)
      const background = failed ? undefined : (event.result.output as { status?: unknown; shellID?: unknown; pid?: number } | undefined)
      if (background?.status === "running" && typeof background.shellID === "string")
        running.set(background.shellID, { kind: "shell", sessionID: event.sessionID, shellID: background.shellID, command: String((event.input as { command?: unknown })?.command ?? ""), workdir: (event.input as { workdir?: unknown })?.workdir, pid: background.pid, since: Date.now() })
      // Something outside AnonCode it looked at and that still runs: watched from here on, so it needn't look again.
      if (Guards.statusCheck(event.tool, event.input) && event.tool !== "read") {
        const { sessionID } = event
        void Waits.find(String((event.input as { command?: unknown }).command), folderOf(sessionID))
          .then((found) => {
            const target = found === "over" ? undefined : found
            Bridge.setAwaiting(sessionID, target)
            // It has ended, so the looks spent waiting for it no longer count.
            if (found === "over") session.guards = Guards.woken(session.guards)
            const watch = watches.get(sessionID)
            if (target && watch?.promised) watches.set(sessionID, Wake.outside(watch, target))
          })
          .catch((error) => console.warn("[anoncode-harness] could not watch outside work", error))
      }
      for (const file of writtenFiles(event.tool, event.input, failed ? undefined : event.result.output)) session.guards = Guards.forgetRead(session.guards, resolve(folderOf(event.sessionID), file))
      if (!failed && Compact.REFETCHABLE.has(event.tool)) session.guards = Guards.refetchable(session.guards)
      if (event.tool === "read" && !failed) {
        const input = (event.input ?? {}) as { path?: unknown; offset?: unknown; limit?: unknown }
        if (typeof input.path === "string") {
          const file = resolve(folderOf(event.sessionID), input.path)
          const info = await stat(file).catch(() => undefined)
          if (info?.isFile()) {
            const key = `${file}#${String(input.offset ?? "")}:${String(input.limit ?? "")}`
            // Small files are hashed too: a shell edit (sed -i, git checkout) that keeps the size within the same mtime
            // tick would otherwise look unchanged.
            const version = `${info.mtimeMs}:${info.size}${info.size <= 256_000 ? `:${Bun.hash(await Bun.file(file).arrayBuffer()).toString(36)}` : ""}`
            // Skipped only while micro-compaction still shows the earlier read whole.
            const skip = Guards.skipRead(session.guards, key, version, Compact.SETTINGS[modes.get(event.sessionID) ?? "cloud"])
            session.guards = Guards.noteRead(session.guards, key, version, skip, (text ?? "").length)
            if (skip)
              event.result = {
                ...event.result,
                content: `${input.path} has not changed since you last read it in this conversation, so it is not shown again. If that earlier output is no longer in your context, read it again and it will be shown.`,
              }
            else if (isTruncated(event.result.output) && info.size <= MAX_COUNTED_BYTES) {
              const total = (await Bun.file(file).text()).split("\n").length
              const shown = /lines (\d+)-(\d+)/.exec(text ?? "")
              const note = Turns.PARTIAL_READ(input.path, shown ? `${shown[1]}-${shown[2]}` : undefined, total)
              event.result = { ...event.result, content: appendText(event.result.content, note) }
            }
          }
        }
      }
      if (!failed && Untrusted.applies(event.tool))
        event.result = { ...event.result, content: Untrusted.wrap(event.result.content, Untrusted.sourceOf(event.tool, event.input)) as typeof event.result.content }
      await saveRecord(event.sessionID, session)
    })

    // Every request: micro-compaction, then the brief (and lessons in use mode) after the conversation.
    await ctx.session.hook("context", async (event) => {
      const session = await load(event.sessionID)
      const messages = event.messages as unknown as { role: string; content: string | { type: string; [key: string]: unknown }[] }[]
      const compactMode = await contextMode(event.model)
      modes.set(event.sessionID, compactMode)
      Compact.microCompact(messages, compactMode)
      const goals = Bridge.goals(event.sessionID)
      const focus = [goals.find((goal) => !goal.met)?.text, lastUserText(messages)].filter(Boolean).join("\n")
      const brief = TaskRecord.brief(session.record, focus, goals)
      const learned = lessonMode === "use" ? Lessons.block(Lessons.search(await allLessons(), focus, 6)) : ""
      const shared = Family.brief(Bridge.family(event.sessionID))
      const notes = Notes.block(await allNotes(), focus)
      const note = [brief, shared, learned, notes].filter(Boolean).join("\n\n")
      if (!note) return
      const text = `<harness_note>\n${note}\n</harness_note>`
      const last = messages.at(-1)
      if (last?.role === "user" && Array.isArray(last.content)) {
        last.content = [...last.content, { type: "text", text }]
        return
      }
      event.messages.push({ role: "user", content: [{ type: "text", text }] } as unknown as (typeof event.messages)[number])
    })

    const contextMode = async (model: { providerID: string; id: string }): Promise<Compact.Mode> => {
      if (mode === "local" || mode === "cloud" || mode === "off" || mode === "mask") return mode
      const key = `${model.providerID}/${model.id}`
      if (!windows.has(key)) {
        const listed = await ctx.model.list().catch(() => undefined)
        const found = (listed?.data ?? []).find((item) => item.providerID === model.providerID && item.id === model.id)
        windows.set(key, found ? Math.min(found.limit.input ?? found.limit.context, found.limit.context) : undefined)
      }
      return Compact.autoMode(model.providerID, undefined, windows.get(key))
    }

    // Chats gone idle, watched until something starts them again (see wake.ts).
    const watches = new Map<string, Wake.Watch>()
    const ended = (workKey: string) => {
      for (const [sessionID, watch] of watches) watches.set(sessionID, Wake.ended(watch, workKey, Date.now()))
    }
    /** A new watch for an idle chat, with the outside work it waits on. */
    const watchFor = (sessionID: string, watch: Wake.Watch) => {
      const target = watch.promised ? Bridge.awaiting(sessionID) : undefined
      watches.set(sessionID, target ? Wake.outside(watch, target) : watch)
    }
    const polled = new Map<string, number>()
    const pollOutside = async (sessionID: string, watch: Wake.Watch) => {
      const target = Bridge.awaiting(sessionID)
      if (!target || !watch.pending.some((item) => item.key === target.key)) return
      if (Date.now() - (polled.get(sessionID) ?? 0) < Waits.EVERY_MS[target.kind] - 500) return
      polled.set(sessionID, Date.now())
      if ((await Waits.running(target, folderOf(sessionID))) !== false) return
      const now = watches.get(sessionID)
      if (now) watches.set(sessionID, Wake.ended(now, target.key, Date.now()))
    }
    const tick = setInterval(() => {
      for (const [sessionID, watch] of watches) {
        void pollOutside(sessionID, watch).catch((error) => console.warn("[anoncode-harness] outside work check failed", error))
        const due = Wake.due(watch, Date.now())
        if (!due) continue
        watches.set(sessionID, { ...watch, sent: { ...watch.sent, [due.kind]: true } })
        const session = sessions.get(sessionID)
        if (due.kind === "empty" && session) session.nudges.waits++
        void ctx.session
          .synthetic({ sessionID, text: due.text, description: "Wake-up check", metadata: { source: "harness" } })
          .catch((error) => console.warn("[anoncode-harness] wake-up check failed", error))
      }
    }, 5_000)

    // Stop checks, when no loop runs: a turn that ended thinking-only, silent after work, or with open todos or goals.
    await ctx.session.hook("experimental.idle", async (event) => {
      // The turn ended: the files it was editing are free for the other agents.
      Leases.release(Bridge.leases(), event.sessionID)
      const messages = (await ctx.session.context({ sessionID: event.sessionID })) as unknown as Turns.TurnMessage[]
      const session = await load(event.sessionID)
      const turn = Turns.currentTurn(messages)
      if (session.nudges.turn !== turn.userID) session.nudges = { turn: turn.userID, thinking: 0, report: false, open: false, refused: false, waits: 0 }
      // A loop drives its chat itself, except while the chat waits on outside work, which the loop leaves to the watch.
      if (Bridge.loopActive(event.sessionID) && !(Bridge.awaiting(event.sessionID) && Wake.promises(Turns.lastReply(messages)))) return
      // The wake-up watch: reminded if it waits for something that never wakes it. Not a helper agent: it has reported
      // to its caller, and nobody would read what it did after that.
      if (Bridge.sessionInfo(event.sessionID)?.parentID === undefined) watchFor(event.sessionID, Wake.start(Date.now(), event.sessionID, event.background as readonly Wake.Background[], Turns.lastReply(messages), session.nudges.waits))
      if (Bridge.loopActive(event.sessionID) || watches.get(event.sessionID)?.pending.some((item) => item.outside)) return
      if (event.background.some((work) => work.sessionID === event.sessionID)) return
      if (!turn.userID) return
      const end = Turns.ending(turn.after)
      const nudge = async (text: string) => ctx.session.prompt({ sessionID: event.sessionID, text, metadata: { source: "harness" } })
      if (end.thinkingOnly && session.nudges.thinking < MAX_THINKING_NUDGES) {
        session.nudges.thinking++
        return void (await nudge(end.cutOff ? Turns.THOUGHT_TOO_LONG : Turns.THINKING_ONLY))
      }
      if (end.thinkingOnly) return
      if (end.tools === 0 && end.disclaims && !session.nudges.refused) {
        session.nudges.refused = true
        return void (await nudge(Turns.CAN_ACT))
      }
      if (end.tools >= 3 && !end.reported && !session.nudges.report) {
        session.nudges.report = true
        return void (await nudge(Turns.NO_REPORT))
      }
      // One that says it is waiting knows its work is open: the watch reminds it.
      if (end.asks || session.nudges.open || end.tools === 0 || watches.get(event.sessionID)?.promised) return
      const open = [
        ...Bridge.goals(event.sessionID).filter((goal) => !goal.met).map((goal) => goal.text),
        ...TaskRecord.visible(session.record).filter((fact) => fact.kind === "todo" && !fact.ok).map((fact) => fact.text),
      ]
      // Once for each state of the list: told again in a later turn with nothing changed, it only nags.
      const list = open.join("\n")
      if (open.length === 0 || session.reminded === list) return
      session.reminded = list
      session.nudges.open = true
      await nudge(Turns.OPEN_WORK(open.slice(0, 12)))
    })

    // Lessons: kept after a loop finishes.
    const allLessons = async () => ((await ctx.storage.get("lessons")) as Lessons.Lesson[] | undefined) ?? []
    const allNotes = async () => ((await ctx.storage.get("notes")) as Notes.Note[] | undefined) ?? []
    // One change at a time: two chats saving at once must not lose either note.
    const pending = { change: Promise.resolve("") }
    const changeNotes = (change: (notes: readonly Notes.Note[]) => Notes.Saved) => {
      const next = pending.change
        .catch(() => "")
        .then(async () => {
          const before = await allNotes()
          const result = change(before)
          if (result.notes !== before) await ctx.storage.set("notes", [...result.notes])
          return result.message
        })
      pending.change = next
      return next
    }
    const stopLessons = Bridge.onLoopFinished((sessionID, task) => {
      if (lessonMode === "off") return
      void (async () => {
        const session = await load(sessionID)
        const facts = TaskRecord.visible(session.record)
        if (facts.length === 0) return
        const parent = await ctx.session.get({ sessionID })
        const values: { [key: string]: string } = {
          task: task.slice(0, 4_000),
          record: facts
            .slice(-120)
            .map((fact) => `${fact.key} => ${fact.text}`)
            .join("\n"),
        }
        const prompt = Lessons.EXTRACT_PROMPT.replace(/\$\{(task|record)\}/g, (_, key: string) => values[key] ?? "")
        const reply = await ctx.experimental.generate.text({ prompt, model: parent.model })
        const existing = await allLessons()
        const admitted = Lessons.admit(Lessons.parse(reply.text), facts.map((fact) => fact.key), existing)
        if (admitted.length === 0) return
        await ctx.storage.set("lessons", [...existing, ...admitted.map((item) => ({ ...item, id: crypto.randomUUID().slice(0, 8), at: Date.now() }))])
      })().catch((error) => console.warn("[anoncode-harness] lesson extraction failed", error))
    })

    await ctx.tool.transform((editor) => {
      editor.add({
        name: "repo_map",
        // A direct tool, not only reachable from code mode: it is meant to be the first thing a model reaches for.
        options: { codemode: false },
        description:
          "A map of the project's source files: each file with its length and the line number and first line of each function, class and type it defines. Use it first to find where things are, instead of reading file after file; then read just the lines you need (read with an offset at the line number shown). Give a query (names or words) to see the files that match first, or a path to map one folder.",
        input: {
          type: "object",
          properties: {
            query: { type: "string", description: "Names or words to look for; matching files come first" },
            path: { type: "string", description: "A folder to map instead of the whole project" },
          },
        },
        execute: async (input, context) => {
          const value = (input ?? {}) as { query?: unknown; path?: unknown }
          const base = folderOf(context.sessionID)
          const root = typeof value.path === "string" && value.path.trim() ? resolve(base, value.path.trim()) : base
          const listed = Bun.spawnSync(["git", "-C", root, "ls-files", "--cached", "--others", "--exclude-standard"], { stdout: "pipe", stderr: "pipe" })
          const list = listed.exitCode === 0 ? listed.stdout.toString().split("\n").filter(Boolean) : undefined
          return { content: RepoMap.render(RepoMap.build(root, list), typeof value.query === "string" ? value.query : "") }
        },
      })
      editor.add({
        name: "task_record",
        description:
          "Look up the task record: facts about this conversation's work written only from tool results (files changed, commands and their exit status, test and build results, failures, todos). Give part of a key or text to filter, or nothing for all. Use it to check what really happened before claiming something is done.",
        input: { type: "object", properties: { query: { type: "string", description: "Part of a key or text to filter by" } } },
        execute: async (input, context) => ({ content: TaskRecord.lookup((await load(context.sessionID)).record, queryOf(input)) }),
      })
      editor.add({
        name: "notes",
        options: { codemode: false },
        description:
          "Your own notes on this project, kept across conversations. Save what would save time next time and is not already in the repository: the command that really builds or tests here, a trap and its fix, a decision the user made and why. One fact per note, with a short title; saving under an existing title replaces it. Remove a note that turns out wrong. Notes that match the task are sent to you automatically; list or search to read the others. Never save keys, passwords or personal details.",
        input: {
          type: "object",
          properties: {
            action: { type: "string", enum: ["save", "remove", "list", "search"] },
            title: { type: "string", description: "The note's title (save, remove)" },
            text: { type: "string", description: "What to remember (save)" },
            query: { type: "string", description: "Words to look for (search)" },
          },
          required: ["action"],
        },
        execute: async (input) => {
          const value = (input ?? {}) as { action?: unknown; title?: unknown; text?: unknown }
          const title = typeof value.title === "string" ? value.title : ""
          const text = typeof value.text === "string" ? value.text : ""
          if (value.action === "save") return { content: await changeNotes((notes) => Notes.save(notes, title, text, Date.now())) }
          if (value.action === "remove") return { content: await changeNotes((notes) => Notes.remove(notes, title)) }
          return { content: Notes.format(Notes.search(await allNotes(), value.action === "search" ? queryOf(input) : "")) }
        },
      })
      if (lessonMode !== "off")
        editor.add({
          name: "lessons",
          description:
            "Search lessons kept from earlier work in this project (a cue, an action, and the evidence behind it). Use it when starting on something that may have been done before, such as building, testing or a tricky part of the code.",
          input: { type: "object", properties: { query: { type: "string", description: "What you are about to do" } }, required: ["query"] },
          execute: async (input) => ({ content: Lessons.format(Lessons.search(await allLessons(), queryOf(input))) }),
        })
    })

    await ctx.command.transform((editor) => {
      editor.add({
        name: "record",
        description: "show the task record: what tool results say happened in this conversation",
        execute: async (input) => {
          const session = await load(input.sessionID)
          throw new Error(TaskRecord.brief(session.record, "", Bridge.goals(input.sessionID)) || "The record is empty: no tool has run in this conversation yet.")
        },
      })
      editor.add({
        name: "notes",
        description: "show the notes the agent keeps on this project [forget <title>]",
        execute: async (input) => {
          const text = input.prompt.text.trim()
          if (text.startsWith("forget ")) throw new Error(await changeNotes((notes) => Notes.remove(notes, text.slice("forget ".length))))
          throw new Error(`${Notes.format(Notes.search(await allNotes(), ""))}\n\n/notes forget <title>   remove one`)
        },
      })
      editor.add({
        name: "lessons",
        description: "show lessons kept from earlier work [forget <id>]",
        execute: async (input) => {
          const text = input.prompt.text.trim()
          const list = await allLessons()
          if (text.startsWith("forget ")) {
            const id = text.slice("forget ".length).trim()
            if (!list.some((lesson) => lesson.id === id)) throw new Error(`No lesson ${id}.`)
            await ctx.storage.set("lessons", list.map((lesson) => (lesson.id === id ? { ...lesson, withdrawn: true } : lesson)))
            throw new Error(`Lesson ${id} withdrawn: it is no longer sent or searched.`)
          }
          const header =
            lessonMode === "off"
              ? "Lessons are off in Settings: none are kept."
              : lessonMode === "use"
                ? "Lessons are on: matching ones are sent with each request, as reference."
                : "Lessons are in shadow mode: kept and shown here, never sent to the model."
          throw new Error(`${header}\n\n${Lessons.format(list)}\n\n/lessons forget <id>   withdraw one`)
        },
      })
    })

    const controller = new AbortController()
    void (async () => {
      for await (const event of ctx.event.subscribe({
        types: [
          "session.deleted",
          "session.execution.started",
          "session.step.started",
          "session.execution.interrupted",
          "session.execution.succeeded",
          "session.execution.failed",
          "shell.exited",
        ],
        signal: controller.signal,
      })) {
        if (event.type === "shell.exited") {
          ended(`shell:${event.data.id}`)
          const session = sessions.get(running.get(event.data.id)?.sessionID ?? "")
          if (session) session.guards = Guards.woken(session.guards)
          running.delete(event.data.id)
          continue
        }
        // Started again (woken, a message, a reminder) or stopped by the person: the watch is over.
        if (event.type === "session.execution.started" || event.type === "session.step.started" || event.type === "session.execution.interrupted") {
          watches.delete(event.data.sessionID)
          const session = sessions.get(event.data.sessionID)
          if (event.type === "session.execution.started") {
            if (session) session.guards = Guards.woken(session.guards)
            Bridge.setPaused(event.data.sessionID, false)
            Bridge.setAwaiting(event.data.sessionID, undefined)
            polled.delete(event.data.sessionID)
          }
          // Paused by the harness, not by the person: it still waits, so it is still watched.
          if (event.type === "session.execution.interrupted" && Bridge.isPaused(event.data.sessionID))
            watchFor(event.data.sessionID, { ...Wake.start(Date.now(), event.data.sessionID, [...running.values()], "", 1), promised: true })
          continue
        }
        // A helper agent's chat finished: its parent's wait on it is over.
        if (event.type === "session.execution.succeeded" || event.type === "session.execution.failed") {
          ended(`subagent:${event.data.sessionID}`)
          continue
        }
        watches.delete(event.data.sessionID)
        sessions.delete(event.data.sessionID)
        Leases.release(Bridge.leases(), event.data.sessionID)
        Bridge.forgetSession(event.data.sessionID)
        Bridge.setGoals(event.data.sessionID, undefined)
        await ctx.storage.remove(`record:${event.data.sessionID}`)
      }
    })().catch((error) => {
      if (!controller.signal.aborted) console.error("[anoncode-harness] event stream failed", error)
    })
    return () => {
      controller.abort()
      clearInterval(tick)
      stopLessons()
    }
  },
})

/** A finished shell command that did not succeed: its outcome and output tail, or undefined. */
function shellFailure(tool: string, output: unknown) {
  if (tool !== "shell" && tool !== "bash") return undefined
  if (!output || typeof output !== "object") return undefined
  const result = output as { exit?: unknown; timeout?: unknown; status?: unknown; output?: unknown }
  if (result.status === "running") return undefined
  const timedOut = result.timeout === true
  if (!timedOut && (typeof result.exit !== "number" || result.exit === 0)) return undefined
  const tail = typeof result.output === "string" ? result.output.trim().split("\n").slice(-5).join("\n") : ""
  return `${timedOut ? "timed out" : `exit ${result.exit}`}: ${tail}`
}

/** A read cut short by the read tool's own limit. */
function isTruncated(output: unknown) {
  return !!output && typeof output === "object" && (output as { truncated?: unknown }).truncated === true
}

function appendText(content: unknown, note: string) {
  if (typeof content === "string") return `${content}\n\n${note}`
  if (Array.isArray(content)) return [...content, { type: "text", text: note }]
  return note
}

function queryOf(input: unknown) {
  const query = (input as { query?: unknown } | undefined)?.query
  return typeof query === "string" ? query : ""
}

function contentText(content: unknown) {
  if (typeof content === "string") return content
  if (Array.isArray(content)) return content.map((item) => (typeof item?.text === "string" ? item.text : "")).join("\n")
  return undefined
}

/** The files a successful write, edit or patch changed. */
function writtenFiles(tool: string, input: unknown, output: unknown): string[] {
  const value = (input ?? {}) as { path?: unknown }
  if ((tool === "edit" || tool === "write") && typeof value.path === "string") return [value.path]
  if (tool === "patch" && output && typeof output === "object" && Array.isArray((output as { applied?: unknown }).applied))
    return (output as { applied: { target?: unknown }[] }).applied.flatMap((item) => (typeof item.target === "string" ? [item.target] : []))
  return []
}

function resolve(root: string, file: string) {
  return path.isAbsolute(file) ? path.normalize(file) : path.join(root, file)
}

function lastUserText(messages: readonly { role: string; content: unknown }[]) {
  const user = messages.findLast((message) => message.role === "user")
  if (!user) return ""
  if (typeof user.content === "string") return user.content
  return (user.content as { type: string; text?: string }[]).flatMap((part) => (part.type === "text" && part.text ? [part.text] : [])).join("\n")
}

function stableText(value: unknown) {
  if (typeof value === "string") return value
  try {
    return JSON.stringify(value) ?? ""
  } catch {
    return ""
  }
}

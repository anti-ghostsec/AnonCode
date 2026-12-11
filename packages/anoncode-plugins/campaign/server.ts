import { Plugin } from "@opencode/plugin"
import { SubagentCheckout } from "../../core/src/tool/plugin/subagent-checkout"
import { RepoMap } from "../harness/repomap"
import { CampaignPlan } from "./plan"

/**
 * Campaigns (from ARTEX's campaign layer): `/campaign <task>` has a planner split a big task into parts that change
 * different files, runs each part as a subagent in its own checkout at the same time, merges the parts back into the
 * project, and hands the merged result to this conversation's agent to check as a whole and finish.
 *
 * Workers edit through the normal tools, with the normal permissions, in their own checkouts. Only the merge writes to
 * the project from here, and it applies a part only if all of that part applies cleanly.
 */

/** Workers running at once. */
const CONCURRENCY = 3
/** A worker that has not finished in this long is stopped. */
const WORKER_LIMIT_MS = 45 * 60_000
const MAX_TASK = 16_000

type Running = { task: string; parts: { title: string; sessionID?: string; state: string }[]; stop: AbortController }

const USAGE = [
  "Usage:",
  "  /campaign <task>     split the task into parts, run them at once in separate checkouts, merge and check",
  "  /campaign            show the running campaign",
  "  /campaign stop       stop it (finished parts are still merged)",
].join("\n")

export default Plugin.define({
  id: "anoncode-campaign",
  async setup(ctx) {
    const running = new Map<string, Running>()

    const say = (sessionID: string, text: string) =>
      ctx.session.synthetic({ sessionID, text, description: "campaign", metadata: { source: "campaign" } }).catch(() => undefined)

    const runWorker = async (parentID: string, model: unknown, task: string, part: CampaignPlan.Part, others: CampaignPlan.Part[], campaign: Running, slot: Running["parts"][number]): Promise<CampaignPlan.Outcome> => {
      const parent = await ctx.session.get({ sessionID: parentID })
      const source = parent.location.directory
      let checkout: string | undefined
      try {
        const created = await ctx.worktree.create({ projectID: ctx.location.project.id, name: `campaign-${slug(part.title)}` })
        checkout = created.directory
        SubagentCheckout.prepare(source, checkout)
        const child = await ctx.session.create({ parentID, title: `Campaign: ${part.title}`, ...(model ? { model: model as never } : {}), metadata: { source: "campaign" } })
        slot.sessionID = child.id
        slot.state = "working"
        await ctx.session.move({ sessionID: child.id, directory: checkout as never })
        await ctx.session.prompt({ sessionID: child.id, delivery: "queue", text: CampaignPlan.workerPrompt(task, part, others, checkout), metadata: { source: "campaign" } })
        const finished = await Promise.race([
          ctx.session.wait({ sessionID: child.id }).then(() => true),
          sleep(WORKER_LIMIT_MS, campaign.stop.signal).then(() => false),
        ])
        if (!finished) await ctx.session.interrupt({ sessionID: child.id }).catch(() => undefined)
        const reply = [...(await ctx.session.context({ sessionID: child.id }))].reverse().find((message) => message.type === "assistant")
        const report = reply ? assistantText(reply as never) : ""
        slot.state = "merging"
        const merged = SubagentCheckout.merge(checkout, source)
        if (merged.applied) {
          await ctx.worktree.remove({ projectID: ctx.location.project.id, directory: checkout as never, force: true }).catch(() => undefined)
          slot.state = merged.files.length ? "merged" : "changed nothing"
          return { part, sessionID: child.id, report: finished ? report : `${report}\n(Stopped: it ran out of time.)`, merged: merged.files.length ? "applied" : "nothing", files: merged.files }
        }
        slot.state = "not merged"
        return { part, sessionID: child.id, report, merged: "conflict", files: merged.files, detail: `${merged.reason}\nIts patch is kept at ${merged.patchFile}; its checkout at ${checkout}.` }
      } catch (error) {
        slot.state = "failed"
        return { part, sessionID: slot.sessionID, report: "", merged: "failed", files: [], detail: `${messageOf(error)}${checkout ? ` (its checkout: ${checkout})` : ""}` }
      }
    }

    const run = async (sessionID: string, task: string, campaign: Running) => {
      const parent = await ctx.session.get({ sessionID })
      const folder = parent.location.directory
      if (!SubagentCheckout.isRepository(folder)) {
        await say(sessionID, "A campaign needs a git repository, so each worker can have its own checkout. This folder is not one: running the task here instead.")
        await ctx.session.prompt({ sessionID, text: task, metadata: { source: "campaign" } })
        return
      }
      const listed = Bun.spawnSync(["git", "-C", folder, "ls-files", "--cached", "--others", "--exclude-standard"], { stdout: "pipe", stderr: "pipe" })
      const map = RepoMap.render(RepoMap.build(folder, listed.exitCode === 0 ? listed.stdout.toString().split("\n").filter(Boolean) : undefined), task, 250)
      const reply = await ctx.experimental.generate.text({ model: parent.model, prompt: CampaignPlan.PLAN_PROMPT.replace("${task}", task).replace("${map}", map) })
      const { plan, problem } = CampaignPlan.parse(reply.text)
      if (!plan || plan.parts.length < 2) {
        await say(sessionID, `${problem ?? "The task does not split into independent parts."} Running it here as one task instead.`)
        await ctx.session.prompt({ sessionID, text: task, metadata: { source: "campaign" } })
        return
      }
      campaign.parts = plan.parts.map((part) => ({ title: part.title, state: "waiting" }))
      await say(sessionID, `Campaign plan, ${plan.parts.length} parts run at once, each in its own checkout:\n${plan.parts.map((part) => `- ${part.title}: ${part.files.join(", ")}`).join("\n")}${plan.check ? `\nChecked at the end with \`${plan.check}\`.` : ""}`)
      const outcomes: CampaignPlan.Outcome[] = new Array(plan.parts.length)
      let next = 0
      await Promise.all(
        Array.from({ length: Math.min(CONCURRENCY, plan.parts.length) }, async () => {
          while (next < plan.parts.length && !campaign.stop.signal.aborted) {
            const index = next++
            const part = plan.parts[index]!
            outcomes[index] = await runWorker(sessionID, parent.model, task, part, plan.parts.filter((_, other) => other !== index), campaign, campaign.parts[index]!)
          }
        }),
      )
      const done = plan.parts.map((part, index) => outcomes[index] ?? { part, report: "", merged: "failed" as const, files: [], detail: "stopped before it started" })
      await ctx.session.prompt({ sessionID, text: CampaignPlan.finalPrompt(task, done, plan.check), metadata: { source: "campaign" } })
    }

    await ctx.command.transform((editor) => {
      editor.add({
        name: "campaign",
        description: "split a big task into parts run at once in separate checkouts, then merge and check [stop]",
        execute: async (input) => {
          const text = input.prompt.text.trim()
          const current = running.get(input.sessionID)
          if (text === "") {
            if (!current) throw new Error(`No campaign is running in this conversation.\n\n${USAGE}`)
            throw new Error(`Campaign: ${current.task.slice(0, 200)}\n${current.parts.map((part) => `- ${part.title}: ${part.state}`).join("\n") || "(planning)"}`)
          }
          if (text === "stop") {
            if (!current) throw new Error("No campaign is running in this conversation.")
            current.stop.abort()
            for (const part of current.parts) if (part.sessionID) await ctx.session.interrupt({ sessionID: part.sessionID as never }).catch(() => undefined)
            throw new Error("Stopping the campaign: the workers are interrupted, and what they finished is still merged.")
          }
          if (current) throw new Error("A campaign is already running in this conversation. /campaign shows it; /campaign stop stops it.")
          const task = text.slice(0, MAX_TASK)
          const campaign: Running = { task, parts: [], stop: new AbortController() }
          running.set(input.sessionID, campaign)
          void run(input.sessionID, task, campaign)
            .catch((error) => say(input.sessionID, `The campaign failed: ${messageOf(error)}`))
            .finally(() => running.delete(input.sessionID))
          await say(input.sessionID, "Campaign started: planning the parts. /campaign shows how it is going.")
        },
      })
    })

    return () => {
      for (const campaign of running.values()) campaign.stop.abort()
    }
  },
})

function slug(text: string) {
  return text.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").slice(0, 30) || "part"
}

function sleep(ms: number, signal: AbortSignal) {
  return new Promise<void>((resolve) => {
    const timer = setTimeout(resolve, ms)
    signal.addEventListener("abort", () => {
      clearTimeout(timer)
      resolve()
    })
  })
}

function assistantText(message: { content?: readonly { type: string; text?: string }[] }) {
  return (message.content ?? []).flatMap((part) => (part.type === "text" && part.text ? [part.text] : [])).join("\n")
}

function messageOf(error: unknown) {
  return error instanceof Error ? error.message : String(error)
}

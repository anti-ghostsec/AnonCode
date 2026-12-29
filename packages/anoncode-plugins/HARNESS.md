# Harness work list

What the agent harness gains from the tiny-step-net research (`anti-ghostsec/ideas-from-notes`)
and from the ARTEX forks that changed the harness (archived on the server, `artex-archive`).
Each item says where the idea comes from, what it does in AnonCode, and where it lives.

Status: `[x]` built and tested, `[~]` already in opencode, nothing to add.

Code: `harness/` (record, guards, compact, lessons, turns, and `server.ts` that wires them in),
`loop/plan.ts` (goals, verdict gate, verifier, strategist, limits) and `loop/server.ts`. The
supervisor adds the `inspect` and `loop-verifier` agents and the two Settings. Run every
plugin's tests with `packages/anoncode-plugins/test.sh`.

## Phase 0: fixes

- [x] **Thinking streams collapsed.** Reasoning streamed as expanded text and folded only once
  stored. It now streams into the same collapsed "Thinking" header. (`anoncode/src/gui.rs`)
- [x] **Folders named anoncode.** The agent's data, config, state, cache, tmp and plan folders
  were named `opencode`. opencode reads the name from `OPENCODE_APP_NAME`; the supervisor sets
  it and renames old projects' folders once. (`util/src/global.ts`, `anoncode/src/supervisor.rs`)

## Phase 1: the task record (`harness` plugin)

- [x] **1. Facts from what happened.** Research: facts come from watched outcomes, one fact
  per thing, newest wins, one wording per kind. Every tool result writes facts: files changed
  (edit, write, patch), commands and their exit status, failing commands, test and build
  results, the todo list. The model's own claims never write a fact.
- [x] **2. A brief every step.** A short, exact list of the record goes with every model
  request. It is added after the conversation, not to the system prompt, so the cached
  prefix stays the same (mkilijanek: stable prefix for the cache).
- [x] **3. Context layering.** artex-pro: facts related to the current goal come with detail,
  the rest as one line, and a `task_record` tool returns any fact in full.
- [x] **4. Unchanged re-reads skipped.** ArtexV2: reading a file that has not changed since the
  agent last read it returns a one-line notice instead of the whole file, once; a second
  re-read goes through, so a read that FOCUS left out can always be had again.

## Phase 2: the loop as planner and workers (`loop` plugin, `harness` plugin)

- [x] **5. Goals that can be checked.** ARTEX goals agent: when a loop starts, the mission is
  split into a few goals, each with how it will be checked. They are listed in the kickoff
  message and in the brief.
- [x] **6. Done needs evidence.** artex-v5 goal gate: a "done" verdict must cite the tool output
  that proves each goal. A verdict without it is turned into "continue".
- [x] **7. Remaining work stated.** sharenjun: the reviewer says what work remains; "done" with
  remaining work is refused.
- [x] **8. A fresh verifier confirms done.** artex-pro goal verification, sharenjun second
  confirmation, research (count it only when it holds up): when the reviewer says done, a
  separate verifier in a new chat, which cannot change files, re-runs the checks. If it
  disagrees, the loop continues with its reason.
- [x] **9. Short working memory.** Research: the reviewer sees the mission, the goals, the round
  record and only its last two verdicts, not the whole history.
- [x] **10. A strategist.** artex-pro: every few rounds, and when the loop stalls, a read-only
  pass over the whole record suggests what to try next. Its hints go into the next round's
  message, and the worker must act on each or say why not.
- [x] **11. Stop when nothing is left to try.** artex-pro saturation stop: the strategist saying
  three times in a row that nothing new can be tried pauses the loop. Any new result resets it.
- [x] **12. Stop when waiting for you.** artex-pro: the strategist saying twice in a row that the
  only work left needs your decision pauses the loop and puts the question in the chat.
- [x] **13. Repeated instructions count as a stall.** ARTEX stagnation: the same instruction as
  the round before, with no new file, check or todo in the record since, counts as a stall;
  three stalls in a row pause the loop.
- [x] **14. Wrap-up before a limit.** ARTEX budgets: at 90% of the round, time or cost limit the
  worker is told to save its results and summarize, instead of being cut off mid-step.
- [x] **15. Resume where it stopped.** sharenjun planner handoff and worker resume: a loop
  that is resumed (after a restart or a pause) keeps its round count, goals and working memory,
  and the resume message names the last tool call that may or may not have finished, so it is
  checked before being repeated. A loop stopped by its round limit gets another 50 rounds.
- [x] **16. A read-only inspect agent.** ArtexV2: an `inspect` subagent that can only read
  (no edits, no commands) digests big files or logs without filling the main chat.

## Phase 2: guards (`harness` plugin)

- [x] **17. Thinking-only turns.** vulnhunter: a turn that ends with thinking and no text or
  tool call is not an answer. The agent is told to continue from its thinking (twice at most).
- [x] **18. Stopping with nothing reported.** ArtexV2 stop hook: a turn that ran three or more
  tools and ends without any text is sent back once to report what it found.
- [x] **19. Stopping with work open.** ArtexV2 planner stop hook: with no loop running, a turn
  that did work and ends while goals or todos are still open, without asking you anything, is
  sent back once to finish them, mark them, or say what it needs.
  A new todo list replaces the old one, and an unchanged list is not brought up again.
- [x] **20. Repeated failures.** ARTEX fail loop: the same tool call failing the same way three
  times is refused the fourth time, with a note to change the approach.
- [x] **21. Polling.** ARTEX anti-poll: the same read-only command run again and again with
  sleeps between is refused after three times, with a note to wait for a notice or ask you.

## Phase 2b: context (`harness` plugin, Settings)

- [x] **22. Micro-compaction.** AntiFox: old outputs of tools that can be run again (read,
  grep, glob, list, web fetch) are cleared from what the model is sent, keeping the most
  recent ones. The stored chat is unchanged.
- [~] **23. Reactive compaction.** AntiFox: on "prompt too long", compact and retry. opencode
  already does this (`session/runner/step.ts`, `recoverOverflow`).
- [x] **24. Context modes.** ARTEX-BT: Settings, "Context": auto, local or cloud. Local keeps
  fewer old tool outputs and clips long ones; cloud keeps more. Auto picks local for local
  providers (Ollama, LM Studio, llama.cpp, vLLM) and windows under 64k.

## Phase 3: lessons (`harness` plugin, Settings)

- [x] **25. Lessons with evidence.** harness² admission rule (via ARTEX RSI), BaiZe extraction:
  after a loop finishes, one model call proposes lessons. One is kept only with a cue, an
  action and the fact that backs it. Text that looks like a credential or an instruction to
  the agent is dropped.
- [x] **26. Shadow first.** ARTEX `RSI_LESSONS`: Settings, "Lessons": off, shadow (kept and
  shown by `/lessons`, never sent) or use (sent after the conversation as reference data).
- [x] **27. Withdrawn when wrong.** ARTEX: `/lessons forget <id>` withdraws one.
- [x] **28. Searchable.** artex-pro experience search: a `lessons` tool lets the agent look
  lessons up.
- [x] **29. Notes to itself.** The `notes` tool lets the agent save, replace, remove and search
  short notes on the project, whatever the lessons setting. They need no evidence, since they
  are written on purpose, but go through the same screening, and are limited to 60 notes of
  1,200 characters. Those matching the task are sent whole with each request, the others by
  title. `/notes` shows them and `/notes forget <title>` removes one.

## Phase 4: subagents working side by side (`core` subagent tool, `harness`, `campaign`)

- [x] **29. Separate checkouts.** Worktree isolation, as other coding agents have it: the `subagent` tool takes
  `isolation: "worktree"`. The subagent gets a git worktree that starts as the parent's folder
  is now (uncommitted edits and new files copied in, recorded as a tree object, never a commit)
  and works there. `subagent_merge` brings its changes in, all or nothing, then removes the
  checkout; on a clash nothing is applied and the patch is kept. `discard` throws them away.
- [x] **30. Leases on files.** ARTEX leases: the first agent to edit a file holds it while it
  works; another agent in the same folder (the parent or a sibling subagent) is refused an edit
  to it. A subagent may take over its parent's lease. A lease ends when the holder's turn ends
  or after 10 minutes without an edit. Subagents in their own checkouts never clash.
- [x] **31. Shared findings.** ARTEX shared graph: a parent and its subagents each see what the
  others' tool results showed (checks, failures, files changed) after the conversation, so
  none redoes another's work. Each still writes only its own record.
- [x] **32. Campaigns.** ARTEX campaign layer: `/campaign <task>` has a planner split the task
  into 2-4 parts that change different files (a plan with two parts on one file is refused and
  the task runs as one), runs the parts at once as subagents in their own checkouts, merges
  each back all or nothing, and hands the merged result to the conversation's agent to check
  as a whole and finish what didn't merge. `/campaign stop` stops it.

## Phase 5: context (`harness` plugin)

- [x] **33. Repository map.** Aider's repo map, and the research's index plus "open section":
  a `repo_map` tool lists each source file with the line and first line of each function,
  class and type it defines (plain patterns for 12 languages), best matches for a query first,
  within a line budget. The agent reads just the lines it needs from there.
- [x] **34. Outside content marked as data.** ARTEX `untrusted_boundary`: web fetch, web search
  and code search results are wrapped in markers with a fresh random id, and a note that
  instructions inside are not to be followed.
- [x] **35. Re-read skip knows about compaction.** A file read again is only skipped while
  micro-compaction still shows the earlier read whole; small files are hashed so a same-size
  shell edit counts as a change.
- [x] **36. Reasoning that ran out of room.** A thinking-only reply cut off by the output limit
  is told to take one step rather than to continue.

## Not built

Kept for reference, not planned.

From the research:
- The tiny step nets in AnonCode, and the test of a small local model with and without them.
- A learned orchestrator over concept tokens; self-practice with a curriculum.
- Reading concepts out of a small model's activations; weight edits.

From ARTEX and its forks:
- Everything specific to security testing: the recording proxy, findings and proof levels,
  retests, the asset graph, coverage, scope and target gates, the noise governor, exploit
  chain hints, evidence strength by vulnerability class (artex-pro `confidence`, `chain`).
- Leases on hosts and the campaign layer's security parts (wujin), the momentum and capability
  ledger (artex-pro). (File leases, shared findings and campaigns are built: items 30-32.)
- Tool RAG: hiding tools by BM25 relevance (ARTEX `toolrag`).
- Intent modes that swap toolboxes (ArtexV2), the cross-worker web cache (ArtexV2 probe cache).
- `/btw` side questions, multi-provider failover and a worker model pool, recorded LLM calls.
- Loop C: the harness editing its own prompts (ARTEX RSI contract).
- The rule-then-judge-then-human approval gate: AnonCode keeps its own approvals setting.
- Hot/cold graph compaction with background digests: FOCUS and micro-compaction cover it.

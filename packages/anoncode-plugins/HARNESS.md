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
- Parallel workers on a shared graph, leases on a host, the campaign layer over many tasks
  (wujin), the momentum and capability ledger (artex-pro).
- Tool RAG: hiding tools by BM25 relevance (ARTEX `toolrag`).
- Intent modes that swap toolboxes (ArtexV2), the cross-worker web cache (ArtexV2 probe cache).
- `/btw` side questions, multi-provider failover and a worker model pool, recorded LLM calls.
- Loop C: the harness editing its own prompts (ARTEX RSI contract).
- The rule-then-judge-then-human approval gate: AnonCode keeps its own approvals setting.
- Nonce-framed untrusted tool output (ARTEX `untrusted_boundary`).
- Hot/cold graph compaction with background digests: FOCUS and micro-compaction cover it.

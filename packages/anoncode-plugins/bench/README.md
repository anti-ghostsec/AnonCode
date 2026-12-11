# Plugin bench

Runs the real agent server (no sandbox, no window) with the plugins of a git ref and with
the plugins in this checkout, on the same tasks, and compares them. Runs, results and
transcripts go to `$BENCH_DIR` (default `/tmp/anoncode-bench`), never into the repo.

## Scripted model, no key

```sh
bun scenarios.ts          # all five, or: bun scenarios.ts 2
```

A stand-in model on localhost acts out one known agent mistake per scenario (ending on
thinking only, retrying the same failing build, polling with sleep, re-reading an unchanged
file, claiming "done" in a loop without doing it) and follows whatever the agent tells it.
This checks that each mechanism works in the real agent; it says nothing about how often a
real model makes the mistake.

## The subagent and context features, scripted

```sh
bun features.ts          # all four, or: bun features.ts campaign
```

Checks in the real agent, current plugins only: a subagent in its own checkout and its merge,
a file lease between the parent and a running subagent, a two-part campaign, and the
repository map.

## Real model, through Venice or any OpenAI-compatible endpoint

```sh
BENCH_KEY_FILE=~/keys/venice BENCH_MODEL=deepseek-v4-1-flash BENCH_SUITE=hard bun realbench.ts
```

| variable | default | |
|---|---|---|
| `BENCH_SUITE` | `easy` | `easy` (5 short tasks in `realbench.ts`) or `hard` (`hard.ts`) |
| `BENCH_MODEL` | `deepseek-v4-1-flash` | any Venice model id with tool calls |
| `BENCH_BASE` | `v0.1.3` | the git ref to compare with |
| `BENCH_REPS` | `2` | runs per task and arm |
| `BENCH_CONCURRENCY` | `2` | runs at once |
| `BENCH_API_URL` | Venice | any OpenAI-compatible endpoint, e.g. `http://127.0.0.1:8080/v1` for a local freellmpool |
| `BENCH_KEY_FILE` | | file holding the key for that endpoint (`VENICE_KEY_FILE` also works) |
| `BENCH_MIN_GAP` | `0` | seconds between requests to the endpoint, across all runs; rate-limit answers (429, or 402 "retry after") are waited out, and waiting is not counted as the agent's time |
| `BENCH_TIME_SCALE` | `1` | multiplies every run's time limit, for slow endpoints |
| `BENCH_DUMP` | | file to append each request and reply to, for debugging |
| `BENCH_CORES` | `0-3` | cores the bench and everything it starts may use, at low priority; `all` turns it off |

Each task has a check the agent never sees (a hidden test file, a request to the server it
should have fixed). A local proxy in front of the endpoint records requests and token use. One
JSON line per run goes to `real-<suite>-<model>.jsonl`, and each run's transcript to
`transcripts/`.

The key is read from `BENCH_KEY_FILE` and only sent to `BENCH_API_URL`. A 401 or 402 (bad key,
no credit) stops the bench at once.

Free endpoints through freellmpool: Pollinations' keyless tier refuses prompts over 16,000 characters, too small for
the agent's system prompt and tools. `kilo/kilo-auto/free` works, at about 40 s a reply, so use `BENCH_TIME_SCALE=4`.

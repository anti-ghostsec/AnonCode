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

## Real model, through Venice

```sh
VENICE_KEY_FILE=~/keys/venice BENCH_MODEL=deepseek-v4-1-flash BENCH_SUITE=hard bun realbench.ts
```

| variable | default | |
|---|---|---|
| `BENCH_SUITE` | `easy` | `easy` (5 short tasks in `realbench.ts`) or `hard` (`hard.ts`) |
| `BENCH_MODEL` | `deepseek-v4-1-flash` | any Venice model id with tool calls |
| `BENCH_BASE` | `v0.1.3` | the git ref to compare with |
| `BENCH_REPS` | `2` | runs per task and arm |
| `BENCH_CONCURRENCY` | `4` | runs at once |

Each task has a check the agent never sees (a hidden test file, a request to the server it
should have fixed). A local proxy in front of Venice records requests and token use. One
JSON line per run goes to `real-<suite>-<model>.jsonl`, and each run's transcript to
`transcripts/`.

The key is read from the file in `VENICE_KEY_FILE` and only sent to Venice.

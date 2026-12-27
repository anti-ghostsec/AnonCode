import { expect, test } from "bun:test"
import { Guards } from "./guards"

test("the fourth identical failure is refused, a success clears it", () => {
  let guards = Guards.fresh()
  const input = { command: "make", workdir: "/w" }
  for (let i = 0; i < 3; i++) {
    expect(Guards.refusal(guards, "shell", input)).toBeUndefined()
    guards = Guards.after(guards, "shell", { workdir: "/w", command: "make" }, true, `make: *** No rule (took ${i}ms)`)
  }
  expect(Guards.refusal(guards, "shell", input)).toContain("failed 3 times in a row")
  expect(Guards.refusal(guards, "shell", { command: "make all" })).toBeUndefined()
  guards = Guards.after(guards, "shell", input, false)
  expect(Guards.refusal(guards, "shell", input)).toBeUndefined()
})

test("different errors don't add up", () => {
  let guards = Guards.fresh()
  guards = Guards.after(guards, "read", { path: "a" }, true, "not found")
  guards = Guards.after(guards, "read", { path: "a" }, true, "permission denied")
  guards = Guards.after(guards, "read", { path: "a" }, true, "not found")
  expect(Guards.refusal(guards, "read", { path: "a" })).toBeUndefined()
})

test("polling with sleeps is refused after three", () => {
  let guards = Guards.fresh()
  for (const wait of [5, 10, 30]) {
    const input = { command: `sleep ${wait} && curl -s localhost:3000/health` }
    expect(Guards.refusal(guards, "shell", input)).toBeUndefined()
    guards = Guards.after(guards, "shell", input, false)
  }
  expect(Guards.refusal(guards, "shell", { command: "sleep 60; curl -s localhost:3000/health" })).toContain("Polling")
  guards = Guards.after(guards, "shell", { command: "cat log.txt" }, false)
  expect(Guards.refusal(guards, "shell", { command: "sleep 5 && curl -s localhost:3000/health" })).toBeUndefined()
  expect(Guards.pollingCommand("shell", { command: "ls" })).toBeUndefined()
})

test("an unchanged re-read is skipped once, then goes through", () => {
  let guards = Guards.fresh()
  expect(Guards.skipRead(guards, "/w/a.ts", "1:10")).toBe(false)
  guards = Guards.noteRead(guards, "/w/a.ts", "1:10", false)
  expect(Guards.skipRead(guards, "/w/a.ts", "1:10")).toBe(true)
  guards = Guards.noteRead(guards, "/w/a.ts", "1:10", true)
  expect(Guards.skipRead(guards, "/w/a.ts", "1:10")).toBe(false)
  expect(Guards.skipRead(Guards.noteRead(guards, "/w/a.ts", "1:10", false), "/w/a.ts", "2:12")).toBe(false)
  expect(Guards.skipRead(Guards.forgetRead(Guards.noteRead(guards, "/w/a.ts", "1:10", false), "/w/a.ts"), "/w/a.ts", "1:10")).toBe(false)
})

test("killing by a name the agent runs under is refused, killing your own process is not", () => {
  const kills = (command: string) => Guards.killsAgent("shell", { command })
  for (const command of ["pkill bun", "killall node", "pkill -9 bun", "sleep 1; pkill -f anoncode", "kill -9 -1", "pkill bun && echo done", 'pkill "bun"'])
    expect(kills(command)).toBeTruthy()
  for (const command of ["pkill -f server.js", "kill 4242", "kill %1", "fuser -k 3917/tcp", "pkill -f 'bun server.js'", "echo pkill bunny", "bun run build"])
    expect(kills(command)).toBeUndefined()
  expect(Guards.refusal(Guards.fresh(), "shell", { command: "pkill bun" })).toContain("end the session")
})

test("a cycle of one to three calls going round a fourth time is refused", () => {
  const run = (calls: [string, unknown][]) => calls.reduce((guards, [tool, input]) => Guards.after(guards, tool, input, false), Guards.fresh())
  const edit: [string, unknown] = ["edit", { path: "a.js", oldString: "x", newString: "xx" }]
  const read: [string, unknown] = ["read", { path: "a.js" }]
  const start: [string, unknown] = ["shell", { command: "bun server.js", background: true }]
  expect(Guards.refusal(run([edit, edit, edit]), ...edit)).toContain("already run 3 times")
  expect(Guards.refusal(run([edit, edit]), ...edit)).toBeUndefined()
  expect(Guards.refusal(run([edit, start, edit, start, edit, start]), ...edit)).toContain("same 2 calls")
  expect(Guards.refusal(run([edit, start, read, edit, start, read, edit, start, read]), ...edit)).toContain("same 3 calls")
  // Different steps in between: no cycle.
  expect(Guards.refusal(run([edit, read, edit, start, edit, read]), ...edit)).toBeUndefined()
  expect(Guards.refusal(run([read, read, read]), "read", { path: "b.js" })).toBeUndefined()
})

test("a re-read is not skipped once micro-compaction has cleared or clipped the earlier read", () => {
  const window = { keep: 4, clip: 6_000 }
  let guards = Guards.refetchable(Guards.fresh())
  guards = Guards.noteRead(guards, "/w/a.ts", "1:10", false, 100)
  guards = Guards.refetchable(guards)
  expect(Guards.skipRead(guards, "/w/a.ts", "1:10", window)).toBe(true)
  for (let i = 0; i < 4; i++) guards = Guards.refetchable(guards)
  expect(Guards.skipRead(guards, "/w/a.ts", "1:10", window)).toBe(false)
  let long = Guards.noteRead(Guards.refetchable(Guards.fresh()), "/w/b.ts", "1:10", false, 9_000)
  long = Guards.refetchable(long)
  expect(Guards.skipRead(long, "/w/b.ts", "1:10", window)).toBe(false)
  expect(Guards.skipRead(long, "/w/b.ts", "1:10", { keep: 12, clip: 0 })).toBe(true)
})

test("errors that differ only in exit code are different failures", () => {
  expect(Guards.normalizeError("failed with exit code 1 after 2.3s")).not.toBe(Guards.normalizeError("failed with exit code 2 after 2.3s"))
  expect(Guards.normalizeError("failed with exit code 1 after 2.3s")).toBe(Guards.normalizeError("failed with exit code 1 after 9.1s"))
})

test("a polling loop gets the polling refusal, not the generic cycle one", () => {
  let guards = Guards.fresh()
  const call = { command: "sleep 1 && cat status.txt" }
  for (let i = 0; i < 3; i++) guards = Guards.after(guards, "shell", call, false)
  expect(Guards.refusal(guards, "shell", call)).toContain("Polling does not make it finish sooner")
})

test("checking a download whose progress changes is never refused; the same answer three times is", () => {
  let guards = Guards.fresh()
  const plain = { command: "ls -l ~/Downloads/cartoon.mp4.part" }
  const polled = { command: "sleep 30 && du -h ~/Downloads/cartoon.mp4.part" }
  for (let i = 1; i <= 8; i++) {
    expect(Guards.refusal(guards, "shell", plain)).toBeUndefined()
    guards = Guards.after(guards, "shell", plain, false, "", `-rw-r--r-- 1 agent agent ${i * 1000000} cartoon.mp4.part`)
    expect(Guards.refusal(guards, "shell", polled)).toBeUndefined()
    guards = Guards.after(guards, "shell", polled, false, "", `${i * 10}M\tcartoon.mp4.part`)
  }
  for (let i = 0; i < 3; i++) guards = Guards.after(guards, "shell", polled, false, "", "80M\tcartoon.mp4.part")
  expect(Guards.refusal(guards, "shell", polled)).toContain("same answer each time")
})

test("a token written into a command is refused; reading one from where it is kept is not", () => {
  const leaks = (command: string) => Guards.secretInCommand("shell", { command })
  for (const command of [
    "export GH_TOKEN=gho_" + "a".repeat(36) + "; git push",
    "git clone https://x:ghp_" + "B".repeat(36) + "@github.com/a/b",
    "curl -H 'Authorization: Bearer sk-ant-" + "c".repeat(30) + "'",
    "API_KEY=abcdefghijklmnop123 ./run",
    'MY_PASSWORD="hunter2hunter2" ./login',
  ])
    expect(leaks(command)).toBeTruthy()
  for (const command of [
    "GH_TOKEN=$(gh auth token) gh pr list",
    "echo $GITHUB_TOKEN | wc -c",
    "git push origin main",
    'TOKEN="$OTHER" run',
    "grep -rn API_KEY= src",
  ])
    expect(leaks(command)).toBeUndefined()
  const refused = Guards.refusal(Guards.fresh(), "shell", { command: "export GH_TOKEN=gho_" + "a".repeat(36) })
  expect(refused).toContain("token")
  expect(refused).not.toContain("a".repeat(36))
})

test("a capture of the real screen is refused once, a private display is not", () => {
  const grab = { command: "ffmpeg -y -f x11grab -video_size 1280x720 -i :0 -frames:v 1 shot.png" }
  expect(Guards.screenGrab("shell", grab)).toBe("-f x11grab")
  expect(Guards.screenGrab("shell", { command: "import -window root shot.png" })).toContain("-window root")
  expect(Guards.screenGrab("shell", { command: "python3 -c 'from PIL import ImageGrab; ImageGrab.grab().save(\"a.png\")'" })).toBe("ImageGrab.grab")
  expect(Guards.screenGrab("shell", { command: "xvfb-run -a sh -c 'game & sleep 3; import -window root shot.png'" })).toBeUndefined()
  expect(Guards.screenGrab("shell", { command: "google-chrome --headless=new --screenshot=out.png index.html" })).toBeUndefined()
  expect(Guards.screenGrab("shell", { command: "grep -r maimed notes.txt" })).toBeUndefined()
  const fresh = Guards.fresh()
  expect(Guards.refusal(fresh, "shell", grab)).toStartWith("Refused once:")
  expect(Guards.refusal({ ...fresh, screenWarned: Guards.callSignature("shell", grab) }, "shell", grab)).toBeUndefined()
})

test("looking again and again at running work is refused, though the elapsed time changes each time", () => {
  const look = { command: "ps -o etime -p 3163118 2>/dev/null || echo finished" }
  let guards = Guards.fresh()
  for (const [i, time] of ["08:39", "08:42"].entries()) {
    expect(Guards.refusal(guards, "shell", look, i)).toBeUndefined()
    guards = Guards.after(guards, "shell", look, false, "", `ELAPSED\n${time}`, i)
  }
  expect(Guards.refusal(guards, "shell", look, 10)).toStartWith(Guards.WAITING)
  // Another way of looking doesn't get round it.
  expect(Guards.refusal(guards, "shell", { command: "gh run view 12 --json status" }, 10)).toStartWith(Guards.WAITING)
  // Nor does reading something harmless in between.
  const idle = Guards.after(guards, "shell", { command: "git status && ls -l" }, false, "", "clean", 5)
  expect(Guards.refusal(idle, "shell", look, 10)).toStartWith(Guards.WAITING)
  expect(Guards.refusal(Guards.after(guards, "shell", { command: "cargo build" }, false, "", "ok", 5), "shell", look, 10)).toBeUndefined()
  // Half an hour later, once woken, or after other work, it may look again.
  expect(Guards.refusal(guards, "shell", look, 1 + Guards.CHECK_AGAIN_MS)).toBeUndefined()
  expect(Guards.refusal(Guards.woken(guards), "shell", look, 10)).toBeUndefined()
  expect(Guards.refusal(Guards.after(guards, "edit", { path: "a.ts" }, false, "", "ok", 5), "shell", look, 10)).toBeUndefined()
})

test("a harmless command repeated while background work runs is a wait, not a loop", () => {
  const look = { command: "git ls-remote origin refs/heads/main" }
  let guards = Guards.fresh()
  for (let i = 0; i < Guards.REPEAT_LIMIT; i++) guards = Guards.after(guards, "shell", look, false, "", "abc123", i)
  expect(Guards.refusal(guards, "shell", look, 10, true)).toStartWith(Guards.WAITING)
  expect(Guards.refusal(guards, "shell", look, 10, false)).toStartWith("Refused: this exact shell call")
  const build = { command: "cargo build" }
  for (let i = 0; i < Guards.REPEAT_LIMIT; i++) guards = Guards.after(guards, "shell", build, false, "", "ok", i)
  expect(Guards.refusal(guards, "shell", build, 10, true)).toStartWith("Refused: this exact shell call")
})

test("the same work isn't started again while it runs, however its output is filtered", () => {
  const first = 'cd /tmp/kit && cargo test --test standing --test clothes 2>&1 | grep -E "^test |test result|scold|DISOBEYED"'
  const running = [{ command: first }]
  const shell = (command: string, workdir?: string) => Guards.duplicate("shell", { command, workdir }, running)
  expect(shell('cd /tmp/kit && cargo test --test standing --test clothes 2>&1 | grep -E "^test |^error" | tail -40')).toStartWith(Guards.WAITING)
  expect(shell("cd /tmp/kit && cargo test --test standing --test clothes > out.txt 2>&1; tail -5 out.txt")).toStartWith(Guards.WAITING)
  // Other tests, another folder, or only looking are not the same work.
  expect(shell("cd /tmp/kit && cargo test --test fuzz 2>&1 | tail")).toBeUndefined()
  expect(shell("cd /tmp/other && cargo test --test standing --test clothes 2>&1 | tail")).toBeUndefined()
  expect(shell("cargo test --test standing --test clothes", "/tmp/other")).toBeUndefined()
  expect(shell("cd /tmp/kit && ls")).toBeUndefined()
  expect(Guards.duplicate("shell", { command: first }, [])).toBeUndefined()
  const told = Guards.duplicate("shell", { command: first }, [{ command: first, pid: 4321, since: 0 }], 11 * 60_000)
  expect(told).toContain("11 min ago")
  expect(told).toContain("kill -- -4321")
})

test("only commands that do nothing but look count as a look", () => {
  const check = (command: string) => Guards.statusCheck("shell", { command })
  for (const command of [
    "gh run list --limit 1",
    "sleep 20 && gh run view 123 --json status,conclusion -q '.status | ascii_downcase'",
    "gh pr checks 4 2>&1 | tail -5",
    "gh api repos/o/r/actions/runs/123 --jq .status",
    "kill -0 991 && echo running || echo done",
    "pgrep -f clothes; date",
    'git -C /tmp/kit ls-remote origin refs/heads/main 2>&1 | head -1; pgrep -f "git push origin main" >/dev/null && echo "push still running" || echo "push gone"',
    "tail -5 /data/shell/sh_2b6e67434001.out",
  ])
    expect([command, check(command)]).toEqual([command, true])
  for (const command of [
    "gh run watch 123 --exit-status",
    "gh pr checks 4 --watch",
    "gh run view 123 --log-failed",
    "until ! kill -0 991; do sleep 5; done",
    "git push && gh run list --limit 1",
    "cargo test; pgrep cargo",
    "ps aux | grep server",
    "tail -5 notes.txt",
    "git ls-remote origin refs/heads/main",
  ])
    expect([command, check(command)]).toEqual([command, false])
})

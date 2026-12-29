# AnonCode in detail

## What is sealed, and how

| | |
| --- | --- |
| Login | Your passphrase opens AnonCode's own vault, which holds the shared settings (provider keys, default model) and a random secret for each project. Each project's vault is locked to its secret, so projects stay separate vaults but need no passphrase of their own. |
| Key | Argon2id (192 MiB, 3 passes) over the passphrase, and a random salt. A project's vault, locked to a random 256-bit secret, uses the lowest cost, since its secret can't be guessed. The cost stored in a vault is checked against a minimum and a maximum before anything is derived. Vaults from the first AnonCode (scrypt) still open. |
| Encryption | AES-256-GCM, a fresh random nonce per record, tampering detected on open. Each record is bound to its name, so a record copied over another fails to open, and each file is checked against the hash in its project's sealed manifest, so an older copy put back is caught. |
| Key at rest | Never written. Only the cost, the salt and a sealed check value are on disk. The key is wiped from memory on lock. |
| Project files | One sealed record per file, listed by a sealed manifest. Record names are a keyed hash of the path, so a name can't be matched against a guessed path. |
| Chats, keys, settings | The agent's database is sealed with the project. While unlocked it exists only in memory (`$XDG_RUNTIME_DIR`, or `/dev/shm`), never on disk; a memory folder is used only if it is owned by you and closed to everyone else. |
| Build caches | With "keep build caches" on, cargo's registry, the npm, bun, pip and Go caches and downloaded tools are kept per project under `run/cache` while it is unlocked and sealed into its vault when it locks, like the working copy. Off, they live in memory with the agent's data and are thrown away on lock. `get-tool` (packages/anoncode/tools) lets the agent fetch a missing Debian or Ubuntu package without root: apt checks it, it is unpacked into this cache, and nothing is installed on your system. |
| Unsent messages | What is in the message box, and the files attached to it, is sealed in the app's vault about a second after it changes. It comes back when the project is opened again after a lock, a restart or a crash. A message that could not be sent goes back in the box. |
| Project list | Names and creation times are sealed in AnonCode's vault, not kept in a plaintext list. |
| Working copy | Tools need real files, so while a project is unlocked its files are plaintext under `.anoncode/projects/<id>/run/work`. Locking seals what changed and wipes it. |
| A stuck turn | Stop asks the agent to end its turn. Clicking Stop again while it keeps working force-stops it: the project's agent server is killed and started again, and the new server closes that chat's turn as stopped before anything else. A turn that a restart cut off (lock, crash, reopen) is resumed once; if a restart cuts it off again it is closed with a notice instead. An image the resizer can't finish with in 30 seconds is treated as unreadable, so the step goes on without it. |
| After a crash | The leftover working copy is sealed at the next unlock before anything else, but only if a sealed marker says AnonCode wrote it out and its folder is still closed to everyone else. Otherwise it is thrown away. |
| The agent | Runs in a bubblewrap sandbox with an empty environment, so no API key or setting from your shell reaches it. It sees the system folders and a few toolchains read-only (`~/.local/bin`, `~/.cargo/bin`, `~/.rustup`, `~/.bun/bin`, not `~/.cargo` as a whole, which holds registry credentials), the project at `/work`, its own data at `/home/agent`, its build caches at `/cache`, your own Downloads folder at `/home/agent/Downloads` (so `~/Downloads` is yours; Settings can turn this off, and files from before it was shared move to `~/Downloads-earlier`), and nothing else of your disk. Each request tells it where your Downloads folder is, so it saves there without looking. Its user and machine are called `agent` and `anoncode`. Its environment, the server's password included, reaches bubblewrap through a pipe and never sits on a command line, which other programs can read. The sandbox dies with the app, even when the app is killed. Without bubblewrap AnonCode refuses to start an agent unless the sandbox is turned off in Settings. With the sandbox off the agent works as you, in your own home folder, with your PATH, SSH agent, desktop session, git settings and GitHub login (`gh`), so git and gh work as they do in your terminal; its own data still stays in the project. Either way git never stops to ask for a username or password (`GIT_TERMINAL_PROMPT=0`), and an HTTPS transfer that moves less than 1 KB/s for a minute gives up. A foreground command with no timeout of its own is moved to the background after two minutes, and any foreground command that prints nothing for a minute is moved too; the agent is told it is still running, what it printed and how to stop it. A command with a login token or key written into it is refused. |
| Network | Nothing goes to opencode's servers: its hosted models, web search, sharing, model-list download and updater are off. The agent may not fetch web pages unless Settings allows it. Requests to a model provider carry a plain user agent and none of the headers naming opencode. With "Show credits left" on (the default), the window itself asks Venice, DeepSeek or OpenRouter, whichever the chat uses, what is left on your key; nothing but the key goes along, and only to that provider. |
| Recovery | None. A lost passphrase means everything is gone. |

Everything AnonCode stores is under `.anoncode/` in this folder. Vaults made by the first
AnonCode (same scrypt and AES-256-GCM format) still open, and a project that has its own
passphrase is asked for it once, after which it opens with the others.

**What it does not protect.** How many files and projects there are, roughly how big each is
and when each last changed are visible on disk. While a project is unlocked, anything running as
you can read its working copy. The sandbox keeps the network, because the model provider needs
it, so the agent's shell commands can reach the internet too. Rolling the whole folder back to
an older copy is not detected. A power cut loses chat history since the last lock or "Save to
vault".

## FOCUS

When a chat outgrows 60% of the model's context window (the share is in Settings), whole spans
of it (an assistant message with its tool results) are left out of what the model is sent.
What stays is sent word for word; nothing is summarised. The stored chat is never changed.
From "Training-Free Decision-Preserving Context Compression" (arXiv:2609.37590):

1. The chat's model drafts plans for the next steps (3 by default), each step citing the parts
   of the chat it needs. How often a part is cited is its score; parts cited by at least 30%
   of the plans stay.
2. A defensive pass keeps your messages, errors, the system parts and the most recent spans.
3. The model reviews what is about to be left out and rescues anything whose loss would make
   the agent repeat a mistake or lose state it still needs.
4. If that is still over the budget, spans go until it fits: unscored ones first, then older
   reviewer-loop messages (each restates the mission), then older messages of yours, errors
   and rescues. Your first message, your latest one, the system parts and the recent spans
   always stay.

With "a quick offline guess" in Settings, step 1 scores by word overlap with your request,
recency and errors, and step 3 is skipped: no extra model calls. If a model call fails, the
guess is used for that compression. `/focus` shows what was left out, `/focus off` sends
everything again.

## Harness

The `harness` plugin keeps long runs on track. What it adds exists only in the request the
model is sent; the stored chat is unchanged. The full list, with where each idea comes from,
is in [HARNESS.md](../packages/anoncode-plugins/HARNESS.md).

- **Task record.** Every tool result writes short facts: files changed, commands and their exit
  status, test and build results, failures, the todo list. Nothing the model says writes one.
  A brief of the record goes after the conversation with each request (so the cached prefix
  stays the same), with detail only for what matters to the current goal. `/record` shows it;
  the `task_record` tool looks facts up.
- **Guards.** The same tool call failing the same way three times is refused the fourth time
  (a shell command's non-zero exit counts as failing). A command polled with sleeps is refused
  after three. A cycle of one to three calls that comes out the same each time (the same edit
  made again and again, edit-then-run with the same edit) is refused the fourth time round.
  A shell command with a login token or key written into it (`gho_…`, `ghp_…`, `sk-…`, `…TOKEN=` set to
  a literal) is refused, since commands show in the chat and the process list.
- **Looking at running work.** `ps -p`, `pgrep`, `kill -0`, `gh run view`, `gh pr checks` and the like, or
  reading a background command's output file, are let through twice each time the chat is woken, however
  the answer changes (an elapsed time always does). More are refused for 30 minutes, or until the work
  ends or the agent does something that isn't just reading, and a chat that keeps trying is paused. A
  loop on a paused chat carries on when it is woken. Commands that block until the end (`gh run watch`)
  are allowed.
- **Watching outside work.** A process (by PID) or GitHub run the agent has looked at, and that it then
  waits for, is watched by the harness itself: a process every 5 seconds, a run every minute with
  `gh run view`. That takes no model calls, and the chat is woken when it ends.
- **Screen captures.** A command that captures the person's real screen (`ffmpeg -f x11grab`,
  `import -window root`, scrot, grim, ImageGrab and the like) is refused once with the headless ways to
  make the picture instead. Inside `xvfb-run` or `Xvfb` it is allowed, and the same command run again
  goes through, for when the person asked for their own screen.
- **Spending limit.** Before each request to the model the server adds up what the chat has cost, with
  its helper agents and reviewers. At the limit in Settings the request waits and you are asked: spend as
  much again, no limit for this chat, or stop. It goes by listed prices, so a model without any isn't limited.
- **Heavy commands.** The agent's commands run at a lower priority than your own programs, so a test that
  uses every core leaves the desktop usable. A command whose work the chat already has running in the
  background (the same tests in the same folder, however the output is filtered) isn't started again.
- **Wake-up watch.** When a chat goes idle the harness notes what of its own is still running in the
  background and whether its last reply promises to carry on later. It sends one "Wake-up check" when
  that work has ended but the chat wasn't woken within 45 seconds (a wake-up can be lost, for example
  across a restart), when the reply promised to carry on but nothing of its own is running (after 20
  seconds; if the chat answers with the same promise, the next one comes after 30 minutes), and after 30 minutes of waiting on work that is still running. Anything that starts the
  chat again ends the watch. Separately, the shell tool reports a background command that has printed
  nothing for 20 minutes, again at 60, and stops it at 120; new output starts the count over.
  A command that listens on a TCP port is a server, not stuck, and is left alone.
  A message from the person that the agent hasn't read after 2 seconds moves the running command to the
  background, so it is read then; messages the harness, a loop or a campaign write don't. With `wake_on`
  the agent is told once when a background command prints one of the texts it gave.
  Killing processes by a name the agent runs under (`pkill bun`, `killall node`) is refused,
  since it would end the session. A file read again unchanged is answered with a one-line
  notice once. Three refused calls in a row stop the turn; a loop then pauses with that reason.
- **Long files.** A read the read tool cut short says how many lines the file has and to search
  it rather than page through.
- **Stop checks.** With no reviewer loop running, a turn that ends after thinking with nothing
  said, ends silent after running tools, stops with goals or todos open, or says it can't reach
  the files without having tried a tool is sent back once.
- **Bench.** `packages/anoncode-plugins/bench` runs the real agent with these plugins and with
  an earlier release's, on the same tasks, with a scripted model or a real one (see its README).
- **Context**, in Settings: old outputs of tools that can simply be run again (read, grep,
  glob, web fetch) are cleared from what is sent. "local" keeps the last 4 and clips long
  ones, "cloud" keeps 12; "auto" picks local for providers on this machine or small windows.
- **Lessons**, in Settings: when a reviewer loop finishes, lessons backed by a fact in the
  record are kept, with anything that looks like a credential or an instruction dropped.
  "keep, don't send" (the default) only shows them in `/lessons`; "keep and send" sends the
  matching ones as reference notes and gives the agent a `lessons` tool. `/lessons forget
  <id>` withdraws one.
- **Notes.** The agent has a `notes` tool to write itself short notes on the project, kept
  across chats and sealed with the rest of its data. Notes matching the task are sent with
  each request as reference. `/notes` shows them, `/notes forget <title>` removes one, and
  anything that looks like a credential is refused.
- **inspect agent.** A read-only subagent for going through big files or logs without filling
  the chat.
- **Subagents side by side.** A subagent started with `isolation: "worktree"` works in its own
  git checkout, a copy of the folder as it is (uncommitted edits included); `subagent_merge`
  brings its changes in all at once or not at all. Subagents sharing the folder hold leases on
  the files they edit, so another agent can't clobber them meanwhile. A parent and its
  subagents see each other's findings (checks, failures, files changed).
- **Campaigns.** `/campaign <task>` splits a big task into parts that change different files,
  runs them at once in separate checkouts, merges them, and has the agent check the whole.
- **Repository map.** The `repo_map` tool lists the project's files with what each defines
  and where, so the agent goes straight to the lines it needs.
- **Outside content.** Web fetch and search results are marked as data, not instructions.

The reviewer loop also gained checkable goals, a verifier that must confirm "done", a
strategist and a wrap-up before limits: see the [loop README](../packages/anoncode-plugins/loop/README.md).

## Instructions, writing and your own plugins

**Instructions.** Settings has "Instructions for every chat". It starts as AnonCode's default: git rules (no AI credit in commits, the configured identity, commit and push only when asked, no secrets), following each project's own guidelines, how to work, thinking ahead (checking space, memory and time before big steps, including temp folders a download or build passes through), trying the simplest way first (checking the person's own guess first, then a search, a tool made for the job, or a few-second step the person can take, such as a reverse image search, before brute force like downloading clips to compare), and privacy (what a connection or upload exposes; checking a VPN is up before connecting, if the machine has one). Its few hard rules each carry a one-line reason, and the risky cases come with a worked example: in earlier prompt tests, both held better than bare rules. "Back to AnonCode's default" restores it. `/prompt <text>` adds instructions for the current chat only; `/prompt clear` removes them. The `prompts` plugin puts both into the system prompt of every request.

**Writing.** The `writing` plugin adds a short set of rules to every request: no chatbot openers or closers, no staged run-ups, no stock AI words, lead with the answer. When your message asks for text to sound more human or less like AI, it also adds the full guide (from the MIT-licensed humanizer skill; its licence is in the plugin's folder). `/humanize <text>` asks for that rewrite directly.

**Machine.** The `machine` plugin adds a short note to every request with what was measured just then: free space in the temp folder, the project, home and Downloads (folders on one disk are listed together, and a temp folder held in RAM, as the sandbox's is, says so), available memory, cores, and whether a VPN or Tor is up. If a VPN that was up earlier in the project is down, the first command in a chat that would go online (git push or clone, curl, gh, ssh, package installs and so on) is stopped once with the reason, so the agent asks you; told to go ahead, it runs it again.

**Plugins window.** The Plugins button lists AnonCode's own plugins and yours, each with an on/off switch. Your plugins live in the plugins folder inside AnonCode's data folder, and the window opens it for you. From the window you can:

- create one from a template (a system-prompt line and a `/NAME` command to start from)
- import a folder or a `.anoncode-plugin.tar.gz` (drop it on the window)
- export one to Downloads to share it
- remove one

A plugin runs inside the agent with the agent's access, so import only plugins you trust. Changes take effect when a project is reopened.

**Web search.** "Searching the web" in Settings is Off, Ask each time or Allowed. It uses Exa's public search, which needs no key. The other providers stay off.

## A window another program controls

`anoncode --controlled-by NAME` opens a window that another program on this computer drives, such as a voice assistant. You can watch it and use it too. It runs with that program's own AnonCode folder (`ANONCODE_HOME`), encrypted the same way as yours, and the program keeps the passphrase, not you.

- **Starting it:** the program writes two lines to the window's stdin: the folder's passphrase (set on first run), then a control token for this launch. Neither goes in the environment or on the command line, where other programs could read it.
- **The agent servers:** every project's agent server in that window takes the token as its password (user `opencode`). Phones paired with `anoncode pair` keep their own tokens.
- **Finding it:** once unlocked, the window writes `$XDG_RUNTIME_DIR/app-control/anoncode-<pid>.json` (private to you, no secrets inside). It lists the control socket (`unix:` and a path in that same private folder) and, for each open project, its id, name, agent server address and folder. The window's class (WM_CLASS) is `anoncode-` plus the program's name, so the program can find its window without reading titles.
- **Control:** `POST /open {"project": NAME}` opens a project, and `"create": true` also makes it. The answer gives the project's server address and folder. An unknown name without `create` is refused, so a misheard name makes nothing. `GET /projects` lists the open ones. `POST /force-stop {"project": NAME or ID, "session": CHAT_ID}` does what a second click on Stop does, for a chat the agent API's interrupt didn't stop; the project's server address changes, so read it again from `GET /projects`. A chat the project's server says it doesn't have gets 404 and nothing restarts. A server that doesn't answer within 5 seconds counts as stuck and is restarted. Both are HTTP on the socket and need the token as a bearer token. Nothing of the control traffic is logged.
- **Clear and safe:** the window's title and a coloured banner say who controls it. It doesn't lock itself while controlled.
- **When the program quits:** the banner says so, and the file and socket go. The window then belongs to you. Closing it stops its agent servers.
- **If the window is killed:** its agent servers die with it, whether it was closed, sent a signal or crashed. A killed window can't take its file and socket away, so the next controlled window removes any whose process is gone. A program reading the folder should still check that the pid is alive.

## What's missing

- A diff view, a terminal and renaming chats.
- Linux only so far.


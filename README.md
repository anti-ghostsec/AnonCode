# AnonCode

A private AI coding agent with a native Linux window. Every project is its own encrypted vault, and one passphrase opens them all: files, chats, settings and API keys.

AnonCode is early. It works against real models, but parts of the window have only been tested by script.

## How it's built

- **The agent** is [opencode](https://github.com/anomalyco/opencode), with its web app and cloud parts removed ([its readme](README.opencode.md)). Its one change: its folders are named `anoncode` (`OPENCODE_APP_NAME`)
- **The app** (`packages/anoncode`) is a Rust window and the vault under it, with no browser inside
- **Plugins** add a reviewer loop, FOCUS context compression, a harness that keeps long runs on track, and strip identifying headers from model requests

## What it does

- Projects as tabs; locking one seals it and stops its agent
- AES-256-GCM vaults with an Argon2id key, wiped from memory on lock
- The agent runs in a bubblewrap sandbox and sees only its project and your Downloads folder
- Questions from the agent show their options to click, with a box for your own answer
- After each turn a suggested next message waits grey in the message box; Tab, Down or Right puts it in. Typing always lands in the message box when no other field is selected
- Running commands show their output as it comes and how long they have run, with a stop button on each; ones moved to the background are listed at the top of the chat
- Write while a command is running and the command moves to the background, so the agent reads your message within seconds
- Above the chat: credits left at the provider (Venice, DeepSeek, OpenRouter) and what this chat has cost, helper agents included
- A spending limit per chat ($1 unless you change it): at the limit the chat stops spending and asks whether to go on
- A Tasks list shows running and ended commands, how each ended, and its output
- The agent can ask to be woken when a background command prints something, such as a server's ready line or an error
- A command that runs long or prints nothing for a minute is moved to the background and the agent is told, so a stuck command can't hold up the chat
- The agent's commands run at a lower priority than your own programs, and it can't start the same tests or build again while they still run, so heavy work doesn't freeze the computer
- An agent waiting on a test or build can't burn credits checking on it over and over: after two looks it has to wait. AnonCode watches the command, process or GitHub run itself, without using the model, and wakes the agent when it ends
- Each step shows in plain words ("Read gui.rs", "Ran cargo test"), and the window asks for attention in the taskbar when a chat finishes or asks something while you're elsewhere (can be turned off)
- Screenshots and renders the agent looks at show in the chat as pictures; click one to expand it, then zoom with the wheel and drag to move around. The agent renders headless first (the project's own render-to-file, headless Chrome, a private virtual display) and is stopped once before capturing your real screen
- A chat that ends its turn to wait for something is watched: if the wake-up never comes, or it promised to carry on with nothing running, it gets a wake-up check, and the window shows what it is waiting for with a button to wake it now. A background command that prints nothing for 20 minutes is reported to the agent, again at an hour, and stopped at two
- Misspelled words in the message box are underlined; right-click one to pick the spelling you meant
- Nothing goes to opencode's servers, and web access is off unless you allow it
- **Loop…** has a reviewer check each turn against your request and keep the agent going
- FOCUS leaves old parts of a long chat out of what the model sees, without summarising
- The harness keeps a record of what tools really did, stops repeated failures, and makes the loop prove "done" before it stops
- Your own instructions for every chat (Settings) and for one chat (`/prompt`), starting from AnonCode's default rules
- A writing plugin keeps replies free of chatbot filler, and uses a full rewrite guide when you ask for text to sound human
- Every request tells the agent the free space, memory, cores and VPN state of the machine, so it can see a download won't fit before starting it; with a VPN down that was up, it asks before going online
- Type `/` in the message box for a menu of the commands the agent has, with what each does: arrows to move, Tab or Enter to fill one in, Escape to close it
- Send while the agent works and it reads your message after its current step; **Send now** (or Ctrl+Enter) stops the step and has it read the message at once
- **Stop** ends the agent's turn. If it is stuck and keeps going, click Stop again to force it: the project's agent restarts and that turn is closed for good. A turn cut off by a restart (a lock, a crash) is picked up again once at most, so a turn that hangs can't trap a chat
- Another program (a voice assistant, say) can open and drive its own AnonCode window with `--controlled-by`, encrypted like yours, which you can watch
- Starting AnonCode puts an `anoncode` command in `~/.local/bin` and a menu entry in `~/.local/share/applications` that start the copy you ran, and moves them along when you run a newer one. Files there that AnonCode didn't write are left alone; `ANONCODE_NO_LAUNCHER=1` turns it off
- **Plugins** lists every plugin with an on/off switch, and imports, exports, creates and removes your own

A lost passphrase can't be recovered. [docs/DETAILS.md](docs/DETAILS.md) explains what is sealed, how FOCUS and the harness work and what isn't protected.

## Run

Download a release from [Releases](https://github.com/anti-ghostsec/AnonCode/releases), unpack it and run `./anoncode`. You only need bubblewrap (`apt install bubblewrap`).

From source you also need [Rust](https://rustup.rs) and [Bun](https://bun.sh) 1.4:

```sh
./anoncode
```

Add a model provider's API key in Settings and you're ready.

## Development

```sh
cd packages/anoncode
cargo test --release --no-default-features
cargo build --release
../anoncode-plugins/test.sh   # the plugins
```

## License

MIT, as is opencode.

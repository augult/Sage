# Sage

A coding agent harness for cheap reasoning models: a terminal CLI and a desktop app, written in
Rust.

[Website](https://sageharness.vercel.app) · [Download](https://github.com/augult/Sage/releases/latest) ·
[How it works](docs/DESIGN.md) · [Benchmarks](docs/BENCHMARKS.md)

Before each command, the model says what it expects to happen, and Sage checks it mechanically. A
step that went as expected costs one line; only a surprise is shown in full, with the source lines
it points at. The model's attention goes where reality differed, and nowhere else.

- **A reply is a script.** The tool calls in one reply run in order and stop at the first surprise,
  so the model can edit, check and finish in one round of thinking.
- **Tests watch themselves.** The first test command the model runs is re-run after every edit, and
  the model hears about it only when the result changes.
- **Done means checked.** `finish` is accepted only once a check has passed since the last change.
- **The cache keeps hitting.** History is append-only, so the provider's prompt cache stays warm,
  and old output is trimmed only when that costs less than keeping it.

All of it serves one aim: the same work for less. Sage is built for cheap reasoning models and low
bills, with fewer requests, fewer tokens and less waiting than a conventional agent loop.

## Results

30 tasks, judged by tests the agent never saw: the 7 `hard` tasks built into `sage bench` and 23
Python and Rust exercises from the Exercism polyglot set, every task run twice per harness. Same
model, same tasks.

| Model | Harness | Solved | Cost at list price | Median time per run |
|---|---|---|---|---|
| DeepSeek V4.1 Flash | **Sage** | **45/60** | **$0.207** | **55 s** |
| | OpenCode 1.19.5 | 40/60 | $0.274 | 86 s |
| GPT-6 Luna | **Sage** | **30/60** | **$0.137** | **41 s** |
| | OpenCode 1.19.5 | 24/60 | $0.174 | 61 s |

Sage solved more with both models, for 21 to 24% less money and about a third less time. These
were run by me on 22 November 2026; gaps of two or three runs are within chance, and on your own
code the results can differ, in either direction, so the best test is your own work. Per-run data
is in [`docs/results/`](docs/results/), and the method in [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md).

## Install

From the [latest release](https://github.com/augult/Sage/releases/latest), or the
[website](https://sageharness.vercel.app), which picks the file for your system:

| System | File | What it is |
|---|---|---|
| Linux (x64, glibc 2.35+ and OpenSSL 3) | `sage-<version>-x86_64-linux.tar.gz` | the CLI |
| macOS (Apple silicon) | `sage-<version>-aarch64-macos.tar.gz` | the CLI |
| Windows (x64) | `sage-<version>-x86_64-windows.zip` | the CLI |
| Windows (x64) | `Sage_<version>_x64-setup.exe` | the desktop app |

Unpack the CLI and put `sage` on your `PATH`. Nothing is code-signed: on macOS, run
`xattr -d com.apple.quarantine sage` once; Windows may warn about an unknown publisher. The
standalone `Sage_<version>_x64.exe` runs the desktop app without installing it and needs the
Microsoft Edge WebView2 Runtime.

**From source**, on any platform: install Rust (`rust-toolchain.toml` pins the version; on Debian or
Ubuntu, `scripts/setup-dev.sh` also installs what the desktop app needs), then

```sh
cargo build --release                                  # the CLI: target/release/sage
cargo run -p sage-desktop --target-dir target/desktop  # the desktop app
```

## Start

In a project folder, run `sage`, add a key for a provider and say what you want:

```text
$ cd your-project
$ sage
› /connect openrouter        the key is asked for next, hidden, and kept in ~/.sage
› fix the failing tests
```

| Command | |
|---|---|
| `/connect` | Pick a provider and store its API key. `/connect <url> <model>` adds any OpenAI-compatible endpoint, such as Ollama or LM Studio, or changes its address. |
| `/model`, `/provider`, `/effort` | Switch what runs, and how hard it thinks. `/model` and `/provider` alone open a list to pick from; type to search it. `auto`, the default, is the recommended effort: it starts low and rises by itself when the task needs it. |
| `/update` | Check the latest stable official release. On recognized Windows portable CLI installs, `/update install v<version>` verifies and stages the exact release, and `/update cancel` discards it. Quit Sage normally to apply a staged update. Custom builds (including versioned <code>installed/&lt;hash&gt;</code> folders) use the official download page; Sage never overwrites these in place. |
| `/permissions ask`, `/permissions auto` | Change the permission mode immediately, even during a reply, and save it for all chat folders. Auto continues ordinary waiting steps; steps that require approval in Auto still wait. Use `--ask` to ask for this launch only. |
| `/progress [on\|off]` | Toggle midway messages or explicitly enable or disable them. Updates fold into activity after the answer. |
| Click a reply’s tool count | Expand a reply’s tool list while Sage works or after it finishes. Click a tool to see its input and status. Its output appears when the step ends. Closed lists and cards stay closed as updates arrive. |
| `/tools compact` | Start collapsed. Each result previews five output lines, and a failed one those that end on its error. Click Show more for the rest. |
| `/tools full` | Open the lists and result cards automatically. Both modes also update earlier replies and are saved per Sage profile. Use /tools to see the current mode. |
| `/thinking [on\|off]` | Show the model's thinking with every reply: `Thinking` while it thinks, then `Thought for 6 seconds` above its tools. Click either to read it. Earlier replies get it too, and the choice is saved. Some providers do not share the thinking; their replies show nothing. |
| Wheel / PgUp / PgDn | Scroll the conversation. Ctrl+End jumps to the latest message. Hold Shift while dragging to select text in Windows Terminal. |
| F2 / Shift+F2 | Open or close the focused disclosure / focus the next visible one, shown in green. With a pending approval, F2 or Ctrl+O shows all of a long request but never approves it. |
| `/reply [number]` | Reread a complete answer, including after resizing the terminal. |
| `/copy [number]` | Copy the original question as plain text, without the gray box or screen wrapping. Requires a terminal that allows OSC 52 clipboard writes. |
| `/goal <condition>` | Keep working until a separate check agrees the condition holds. |
| `/` | Open the command list. Type to filter, use Up/Down to browse, and press Enter to pick one. |
| `/sessions`, `/resume <id>` | Browse recent sessions, with how each one ended. Type to search titles and folders, use Up/Down to browse, Enter to open, and Esc to close. Sessions survive restarts; `sage -c` continues the last one in a folder. |
| `/rename <title>` | Set a title explicitly. New terminal sessions get a short local title from the first meaningful message, without a model request. |
| `/skills <name>` | Switch on a skill: `ui`, `security`, `cleanup`, `debug`, `tests` or `performance`. A project's `.sage/skills` and `AGENTS.md` add their own. |
| `/stats` or Ctrl+B | Show or hide the panel with the session's tokens, cost, time and checks. It updates while Sage works, and Sage remembers whether it was open. It needs a window of 102 columns or more. |
| `/init`, `/diff`, `/cost`, `/status` | Write an `AGENTS.md`; see what changed, what it cost and what is set. |

`@file` attaches a file; the list also finds files in folders further down. A line under your message says which files went along and which were not found. Use `@"file with spaces"` for a path with spaces. Tab fills in the chosen entry, for commands too;
Enter accepts an attachment suggestion. `!command` runs one yourself and Ctrl-C stops a run.
Ctrl+A selects the whole draft; Backspace removes the selection. A bracketed terminal paste
keeps all text in the draft until you press Enter. In native Windows terminals, use **Alt+V**
to paste directly into Sage: the terminal's own paste shortcut may send unmarked keystrokes
instead. Multiline drafts are messages, not slash commands or shell commands.
While Sage works, keep typing. **Enter** applies `/permissions ask` or `/permissions auto` and runs
lookups like `/status` immediately. It queues follow-ups and settings such as `/effort high` for after the reply. Shell commands,
sign-in, and session-changing commands stay in the draft until you press Enter when idle.
**F3** stops the
current run and sends the draft as soon as the session is idle. Queued messages stand above the input. Steering doesn't inject text into
an in-flight model request. **Ctrl+C** stops the run and pauses the queue without clearing your
draft, and **F7** resumes that queue once idle. Use **F5** to allow or **F6** to deny a displayed
approval; typing and Enter never approve it. The request shows what would run; **Ctrl+O** (or **F2**)
opens a long one in full, and **PgUp/PgDn** page through it.
What you deny stays in the tool list. Afterward the decision stays in Activity, not in a second command transcript. Jobs explicitly started in the background
keep their usual lifecycle; stopping the turn does not kill those jobs.
`/help` lists every command and key. Local commands such as `/cd` keep their result with the command; model and shell output remain separate. Completed reasoning appears as one “Thought for…” heading, with the tool list inside it when available.

> [!WARNING]
> Sage edits files and runs shell commands without asking, unless you set `/permissions ask` (or
> start it with `--ask`). It stops before commands that would wipe a home or root directory, but
> that is a tripwire, not a sandbox: use it in a git repository you can reset, or in a container.
> The commands it runs do not see the provider API keys in your environment (`OPENAI_API_KEY`,
> `DEEPSEEK_API_KEY` and the rest), and any key Sage knows of is replaced by `[redacted]` in
> whatever goes to the model or into a session's files, however a command came by it.

## Scripts and CI

```sh
sage run -C path/to/project "Fix the failing tests"     # unattended; only a completed task exits 0
sage run --goal "the tests pass and the README names every flag"
sage key deepseek          # store a key (read from stdin), or export DEEPSEEK_API_KEY
sage sessions              # sage show <id> replays one; sage resume <id> "…" continues it
```

A run that hands control back (`yielded`) exits 2. Use `--json` to inspect its status and the separate
`verified` flag when a script requires a checked result.

`--json` prints the result as JSON and `--events` streams every event. `sage --help` lists every
command and option.

## Providers

OpenAI, Anthropic, Google, DeepSeek, OpenRouter, Moonshot, xAI, Groq and Together are
built in, and any OpenAI-compatible endpoint can be added. Only DeepSeek V4.1 Flash, GLM-5.3 and GPT-6
Luna have been tested end to end; the others follow their vendors' documentation.

## Desktop app

The same engine in a window: sessions in a sidebar, every step and its output open to inspection,
the diff and Git, skills and settings. Windows builds are released; it builds on Linux and macOS
from source.

## Status

Sage is shared as it is. It works for me and may for you, but there is no support: issues and pull
requests are open to collaborators only, and updates may or may not come. If you want something
changed, fork it; that is what the license is for.

## License

[MIT](LICENSE): use it, change it, fork it, sell it.

## Inside

| Path | |
|---|---|
| `crates/sage-core` | The engine, with no UI dependencies. |
| `crates/sage-cli` | The `sage` binary; `bench/` holds the benchmark tasks. |
| `desktop/` | The Tauri shell and the front end (static, no bundler). |
| `docs/DESIGN.md` | How each mechanism works; modes, goals, sessions, providers, releases. |
| `docs/BENCHMARKS.md` | The benchmark results and how to run them; per-run data in `docs/results/`. |
| `docs/DESKTOP_UI_BRIEF.md` | The desktop app's specification. |

`cargo test --workspace` runs the tests.

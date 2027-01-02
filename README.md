<p align="center"><img src="docs/mote.png" alt="Mote, agentMon's mascot: a felted wool bee with round glasses and a scarf" width="190"></p>

<h1 align="center">agentMon</h1>

A small Windows desktop widget that shows what every AI agent on your PC is doing, in a hive theme: each open Claude
Code session is a honeycomb cell it builds while it works, with a bee buzzing in it, and every sub-agent is a worker
bee helping out. It also keeps heavy builds from piling up on the machine (the build gate).

<img src="docs/widget.png" alt="agentMon: the hive, working sessions and the orchestration queue" width="400">

All native Rust and lean: the data is read natively and pushed into a small WebView2 page; the hive is one canvas
drawn only as often as the motion needs (30 frames a second while you use it or bees work, 15 when calm, none
when it is minimized, covered by other windows or scrolled out of view). With sessions working and the widget
focused it uses about 10 to 13% of one CPU core.

## Use it

- Start **agentMon** from the Start menu (or run `%LOCALAPPDATA%\agentMon\agentMon.exe`).
- Drag the top strip to move it. Drag the bottom-right corner to resize it. It remembers where you left it.
- **Right-click anywhere** for the menu: Always on top, window size (Compact, Tall, Wide, Full dashboard), resize by
  dragging, theme, Refresh now, Check for updates, About, Minimize, Close.
- Click a session (its row or its cell) to bring its window to the front.
- Scroll with the mouse wheel; the rail at the bottom (or left, when wide) switches pages.
- It updates itself from this repo's stable releases (checked after start and every 6 hours). The build gate's
  `agentmon-run.exe` is built into the widget and put next to it on start, so every update brings both.

What it shows:

- **Hive**: sessions that need your answer, sessions working (including builds or tests running in the background),
  sessions ready for your reply, the build queue, other agents and background jobs, things to look at (failing CI,
  something that looks stuck, a job waiting on you, branches behind), and your projects.
- **Time**: how long each turn and task has run, and while it is under its usual time, about how long is left
  ("about 3 min left"). Long work is never flagged for being long; only missing signs of life count as stuck (a
  build using no CPU for minutes, a busy session writing nothing for 10 minutes with nothing running).
- **Sessions**: every open Claude Code window, its sub-agents, what it is running, your last message and Claude's
  last reply.
- **Projects**: pick one for its sessions, git and worktrees, PRs and CI, and where you left off.
- **PRs**: open pull requests and each repo's latest CI run, checked every 10 minutes through `gh`: one query for
  every repo's PRs, and a CI check per repo that GitHub does not count against your limit when nothing changed.
- **Queue**: the orchestration queue of the build gate (below): CPU, memory, GPU, video memory (VRAM) and slot
  gauges, what runs now, what waits and when it should start. GPU load and VRAM come from the same Windows
  counters Task Manager uses. **Recent pictures** shows the newest renders and drawings from research and Blender
  jobs; click one to see it large. They stay on this PC.

The agents it sees: Claude Code sessions and their sub-agents, Claude runs without a window (headless, SDK),
background jobs, and other agent tools (Codex, Gemini CLI, Cursor Agent, OpenCode, Aider, Copilot CLI, Goose, Amp,
Qwen Code, Crush, Cline).

It only reads (plus the build gate below), and nothing is sent anywhere unless you turn on the web dashboard in the
right-click menu. That one sends sessions, the queue and open questions to a private site, with paths shortened and
passwords and keys left out as far as they can be recognized. What it reads:

- Claude Code's files in `%USERPROFILE%\.claude` (open sessions, sub-agents, jobs, titles, last prompt and reply).
- The processes on the machine (to see the work under each session and other agent tools).
- `git` in each project, and `gh` for pull requests and CI (if `gh` is installed and signed in).
- [Kitten Assistant](https://github.com/Hailey-Ross/hails.Kitten-Assistant), if installed: each session's status
  line, mood and progress bar (`status --json`).

## The build gate

Run heavy commands through `agentmon-run` so they take turns instead of fighting over the machine:

```powershell
agentmon-run --session "my-project build" -- cargo build --release
```

It waits its turn (first come, first served; one heavy job at a time by default), then runs the command with your
console and exits with its exit code. An entry that waits only because a running job holds one of its locks lets later
entries start first, unless it shares a lock with them, so one busy repo does not hold up the whole
line. Starts are at least 10 s apart (`"rampSecs"`). `--wait-max <minutes>` gives up after a while.

Taking turns for a whole series of steps, so nothing slips in between them:

```powershell
agentmon-run hold --session tests --for 45m              # wait for a slot, then keep it
agentmon-run --session tests -- cargo test -p skate-core # starts at once, inside the held slot
agentmon-run --session tests -- cargo test -p skate-game # so does this; no one took the slot in between
agentmon-run release --session tests                     # give it back (or it ends after 45 min / when the session closes)

agentmon-run batch -- "cargo test -p a" "cargo test -p b"   # one slot, commands back to back (--keep-going)
agentmon-run --exclusive -- my-perf-test.exe               # stops everything: waits for a clear machine, keeps it clear
agentmon-run --game-test -- mygame.exe --quick-check       # a quick game launch: one compile or unit test may run beside it
agentmon-run exclusive-now --session me                    # that game test compiles shaders after all: stop everything
agentmon-run --takes 5m -- new-script.cmd                  # how long you expect it to take, until there are past runs
agentmon-run --lock device -- flash-and-test.cmd             # never alongside another job that locks `device`
agentmon-run --after-game -- cargo build --release         # not while you play; first in line once the game ends
agentmon-run status                                        # the queue, with estimated start and end times
agentmon-run status --json                                 # the same for scripts and agents
agentmon-run guide                                         # how agents use the gate (the current rules)
agentmon-run checkin --session me                          # check in: shows on the Queue page, prints what to know now
```

**Sharing the machine.** When two jobs run at once (two slots, `"maxSlots": 2`), both drop to Low priority, along with
everything they start, so neither slows the PC down; when one ends, the other gets its own priority back. A second job
starts whenever a slot is free and memory allows, whatever the CPU load.

**Memory**: the gate remembers the most memory each command used. Before it starts another job, it sets aside what that job
and the running ones may still need (5 GB for one it has not seen), and `minFreeGb` must stay free on top. `gate.log` notes
the free memory at each start and whenever it runs low. A waiting job whose shell gets ended keeps its place for 15 minutes:
the same command queued again by the same agent goes back to it.

`"shortSlots": 1` (with two or more slots) adds a place only for jobs known to take 3 minutes or less. When every slot
is taken, such a job goes past longer ones that wait for a slot. Longer jobs never get more than `maxSlots` places.

**Exclusive runs and game tests.** There are two kinds of tests that need the machine. `--exclusive` stops everything: it
waits until nothing else runs, and nothing starts beside it. Use it only for compiling shaders and for measurements
(timing, benchmarks), never just to be safe. So that it does not leave slots empty, each exclusive run first lets up to
two short jobs queued behind it start (usually 3 minutes or less, from past runs; never one that shares a lock with it),
past any longer ones, then takes the machine once they are done. Longer jobs, and ones never run before, stay behind it. Jobs
whose usual run time (from past runs) ends before the running ones, with a quarter to spare, also go first and do not count.

`--game-test` is for a quick launch of a game whose shaders are already made (one command or a batch). At most one other
job runs beside it, before or after it starts: a plain compile or unit test (`cargo build` / `check` / `clippy` / `test`,
`go build` / `vet` / `test`, Gradle assemble, compile and unit test tasks, `tsc`, `msbuild`, `cmake --build`, `ninja`),
or a job whose agent added `--beside-game` because it opens no window or browser and uses no GPU or sound. Scripts, a
project's own build tools, batches without that flag, holds and builds started outside the gate do not go beside a game.
The shortest waiting job goes first, then those of unknown length in line order. While a game test waits for its turn, one
such job behind it may start already, as long as the test still gets its memory; it does not make the test wait longer. The two
need 16 GB free on top of `minFreeGb`: when the test starts beside a job, and when a job starts beside it in its first 2
minutes, while the game may still be loading. A test on its own needs no more than any job. While it
waits, short jobs go ahead of it like they do for an exclusive run. With one slot (`"maxSlots": 1`) nothing runs beside
it. If the game starts compiling shaders after all, `agentmon-run exclusive-now` (from inside the test, or with its
`--session` name) makes it count as exclusive until it ends; a job already beside it stays.

Beside either kind only the other jobs drop to Low priority; the test keeps its own. A game that a gate job started does
not turn on game mode (below), also when a launcher started it and closed; a game you start does, and then every job
drops, the test too.

`--takes 5m` (or `90s`, at most 4 hours) says how long a command should take. It counts only until the command has past
runs, and a job that took more than twice as long (and over a minute more) says so in its output and the gate log.

A hold belongs to the Claude Code session that took it (or the terminal, outside Claude Code) and to its
`--session` name: only commands from that session with the same name run inside it, so two agents of one session
(sub-agents share its process) still take turns. A hold without a name covers everything the session runs.
Jobs that cannot collide run side by side. Every entry locks what it could collide on, on its own: a cargo build the
folder it builds into (`--target-dir`, `CARGO_TARGET_DIR` or its workspace's `target`), an MSBuild or dotnet build its
project folder, and anything else (a script, a hold) its git repo plus that repo's cargo output folder. So two agents
building into different folders, say in two worktrees, run at once, while two builds into one folder take turns. A
waiting entry says which job and which folder it waits for. `--lock NAME` adds a lock any two jobs can share (a
device, a port, a test database); `--lock none` drops the automatic one for a job that is safe beside anything.

Builds started any other way still count. While the widget runs, a build tool started outside the gate while the
machine is full (cargo, rustc, MSBuild, CMake, Ninja, cl, link) is paused until a slot frees up, and resumed after 20
minutes at most, when the widget closes, or on its next start. Games are never paused.

Quick cargo commands (`cargo metadata`, `cargo update`, `cargo tree`) need no slot and are never paused: a cargo counts
as a build only once it compiles, or a program it started has run for 2 seconds.

**Game mode.** While you play a game, every job the gate let run (and every build started outside it that is still
running) drops to Low priority, along with everything it starts, so the game keeps the machine. When the game
closes, each job gets back the priority it had. A game is any program running from a game library folder: Steam's
`steamapps\common`, Epic Games, Xbox, GOG, Riot, EA and Ubisoft. Their launchers, Steam itself and Unreal Engine
do not count. Add other games to `"play"` in `gate.json` (below): an exe name, or a full exe path when the same exe
also runs from other folders that are not you playing. The Queue page shows a **game mode** tag while it is on, and
`gate.log` records when it starts and ends. It needs the widget running.

Work that should not run while you play at all can wait for the game to end: `agentmon-run --after-game -- <command>`
(also for `batch` and `hold`). During a game such an entry keeps its place in line without holding it up, so
entries behind it can still run (at Low priority). When the game ends it is ahead of everything queued after it and
takes the next free slot. With no game running it is an ordinary entry. The Queue page tags it **after the game**.

![The orchestration queue with Stop and Cancel buttons](docs/queue.png)

You can take anything out of the queue yourself, so agents don't have to: on the Queue page (or the Orchestration
queue card on the Hive page) each entry has a button. **Cancel** takes a waiting entry out of line, **Stop** ends a
running command or batch (or a build started outside the gate) with everything under it, and **Release** frees a
held slot. Click it twice (the first click asks "Sure?"). The agent's `agentmon-run` then prints that you canceled it
and exits with code **4**, so the agent knows not to just start it again. Only your click does that: the widget
marks the entry as canceled by you, and an entry that disappears any other way is put back in its place, so an
agent never gets exit 4 by mistake.

You can also change the order of the line: **Next**, **↑** and **↓** on a waiting entry move it to the front, up or
down. It keeps that place until it starts, and new entries join at the end. Only you can do this; agents have no
command for it.

**Estimates.** The gate remembers how long each command took the last five times it succeeded. `status` shows when each
entry should start and end, and a waiting entry prints its estimated start, from those runs; for a command it has never
seen, `--takes` counts, or else the longest recent run of the same script or the same build tool in that repo. Without any of these there is no estimate (and neither does anything waiting behind it). When an exclusive run or a game test is next in line, every waiting
entry says so, so agents know only a few short jobs start until it is done. The gate log marks exclusive and game test starts. A running
job with no past runs counts as ending in 15 minutes once it has run 15, so it cannot hold short jobs up for good.

**Stalled jobs.** While a job runs, `agentmon-run` adds up the CPU its processes use (leaving out gate commands waiting inside it). When they use almost none for 10
minutes (a script waiting forever on a browser or a server), the job is marked **stalled** on the Queue page, in
status and in the gate log, and the agent sees a warning in the job's output. It is only a warning: stop the job
with **Stop** if it is hung.

**Gate commands inside a gate job.** A script that runs inside a gate job may call `agentmon-run` again. That inner command runs at once in its parent's slot instead of waiting in line behind it, which would never end (an exclusive job waiting on itself). The gate log notes it.

Exit codes: the command's own; 2 bad arguments; 3 gave up (`--wait-max`); 4 canceled from the widget.
`%LOCALAPPDATA%\agentMon\gate.log` records when each entry starts (how long it waited, and for what), when it finishes (exit
code and run time), every entry that leaves the queue another way and why (released, canceled by you, or put back),
when game mode starts and ends, and which program wrote the line.

Settings (optional) go in `%LOCALAPPDATA%\agentMon\gate.json`, for example
`{ "maxSlots": 1, "maxCpu": 70, "minFreeGb": 8, "pauseOutsiders": true, "games": ["mygame*"], "play": ["mygame.exe", "D:\\Games\\Port\\port.exe"] }`.
`"maxSlots": "auto"` lets several jobs run at once on a big machine (about one per 8 cores and 16 GB, 1 to 4, while
`minFreeGb` is free; `maxCpu` only decides when a build started outside the gate is paused). `"games"` are heavy apps that agents run (a game build under
test): they take a slot like a build and are never paused. `"play"` are games you play, for game mode.

## Crash reports and usage counts

Nothing is sent unless you say so, and builds you make yourself never send anything.

- **Crash reports:** if agentMon or `agentmon-run` crashes, the widget shows the report on its next start, exactly as
  it would be sent, and asks: Send, Always send, or Don't send. The report holds the error, where it happened, the
  last lines of the gate log and the app version. Tokens, keys and passwords are taken out first. Turn "Always send
  crash reports" off again in the right-click menu.
- **Usage counts:** off until you turn on "Share usage counts" in the right-click menu. Then, once a week, agentMon
  sends how often a few things happened: widget starts and updates, page opens, gate jobs, holds, batches,
  check-ins, failed and canceled jobs, and minutes spent waiting, sharing slots and in game mode. Numbers only.
  Turning it off drops what was counted.
- Reports go to `submit.hails.app`, signed with a key this install makes the first time (kept encrypted for your
  Windows account in `%LOCALAPPDATA%\agentMon`). They are kept for 90 days.

## Install

Needs Windows 10 or 11 with the Microsoft Edge WebView2 Runtime (part of Windows 11), Rust (stable, MSVC) and the
Windows SDK (for `rc.exe`, which embeds the icon).

```powershell
git clone https://github.com/Hailey-Ross/hails.agentMon
cd hails.agentMon
powershell -NoProfile -ExecutionPolicy Bypass -File tools\rebuild-install.ps1
```

The script builds at low priority (through the build gate once it is installed), copies `agentMon.exe` and
`agentmon-run.exe` to `%LOCALAPPDATA%\agentMon`, puts that folder on your PATH, adds a Start menu shortcut, and
restarts the widget if it was open. Run it again after pulling changes. Build output goes to `.\target` (or
`-TargetDir <folder>`). It builds `agentmon-run` first and then the widget with `AGENTMON_EMBED_RUN=1`, which puts
the gate tool inside the widget (a plain `cargo build` leaves it out).

## How it is built

- `src/main.rs`: the window (tao) and WebView2 page (wry), title strip and right-click actions, window position
  memory, one instance at a time, a lean WebView2 (one renderer, no background services, low memory while minimized).
- `src/live.rs`: every second, natively: open sessions, their sub-agents and work, other agents, jobs, the kitten.
- `src/scan.rs`: every minute: projects, recent sessions, git (only re-read when something may have changed), PRs.
- `src/gate.rs`, `src/bin/agentmon-run.rs`: the build gate.
- `src/gpu.rs`: GPU load and video memory for the queue gauges (Windows performance counters, no extra library).
- `src/focus.rs`: bring a session's window to the front. `src/update.rs`: self-update from releases.
- `src/crash.rs`, `src/report.rs`: crash files, and crash reports and usage counts with your consent.
- `build.rs`: draws the app icon in code (tiny-skia) at every Windows size and embeds it in the exe.
- `index.html`, `board.js`, `board.css`, `fonts/`: the hive UI, built into the exe.

Fonts: Bricolage Grotesque, Figtree and JetBrains Mono under the SIL Open Font License (`fonts/OFL-*.txt`).

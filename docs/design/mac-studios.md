# Hidden Studios on macOS

Status: design only (12-06), nothing built. The Mac spike (M1 to M5, section 12) hasn't answered yet; what depends on it says so.

Goal: `gate studio up`/`down` and `gate test` work on a Mac as they do on Windows, so agents there can build and test whole cards. Three rules come before any feature:

1. **Nothing on screen.** No window shows and no focus moves while the person uses the Mac.
2. **Nothing left behind.** No copy Studio outlives its serve, however the serve dies.
3. **Never the person's Studio.** Gate never signals, hides or closes a Studio it can't prove it started.

Windows behaviour doesn't change.

How to read the claims: **[R]** read in this repo (file:line at 4197c81) or in the libc 0.2.191 source; **[S]** from the research notes for this design (Apple, XNU or Roblox pages), not read again; **[I]** inferred. Nothing here was run on a Mac.

## 1. What Windows gives for free

| Windows mechanism | What it guarantees | On macOS |
|---|---|---|
| job object, kill-on-close | every death of serve kills every copy, in the kernel; serve itself has no signal handler | nothing like it [S]: a holder process (section 3) |
| hidden desktop | windows can never reach the screen; "has a window here" proves a Studio is the person's (studios.rs:1091-1095 [R]) | nothing like it: hiding is a per-app state that the app may undo [S] (section 5) |
| process handle | immune to pid reuse | pid plus start time (section 4) |
| per-process memory cap | the kernel refuses the commit | poll and kill (section 6) |
| hard CPU cap | 12% of the machine | none without root [S]: lower priority only |
| handle left inside the Studio | handover to the next serve | the holder simply lives on (section 3.3) |

Two facts make the work smaller than it looks:

- **`gate test` doesn't use `--task RunScript`.** It calls `Studios::up` like any copy; `run_script_args` (runner.rs:104) has no caller outside unit tests [R]. M3 blocks nothing.
- **The plugin and the protocol don't change.** No protocol bump, no `GateMinGate` change.

And one makes it more dangerous: the non-Windows stub of `has_window_on_this_desktop` returns `false` (runner.rs:1289), which the sweep reads as "not on the person's screen, kill it" (studios.rs:1094-1095) [R]. It is harmless today only because the process list errors first. **The process list must not be filled in on macOS before the sweep is replaced** (section 7).

## 2. Approach: the holder is the job object

Every Mac Studio has one **holder**: `gate __hold`, a hidden subcommand of the same binary. It owns everything the Windows job owns: the spawn, the tie to serve's life, the set of descendants, the memory cap, the exit code and time, and the watch that keeps Studio hidden. The Mac `StudioJob` in serve is a thin client of it.

```
gate serve --socket pair-- gate __hold (own session) --parent of-- RobloxStudio (own process group)
                              |
                              +-- ~/.gate/studios/<key>.json, <key>.lock held while the holder lives
```

**Why a process and not threads in serve:** only something outside serve can act after a SIGKILL of serve. It also makes handover simple, and gives the AppKit calls the main run loop they need [S].

**Cheap under the Studios lock.** `tick`, `list` and `stop` call `StudioJob` while holding a lock the plugin heartbeat needs (studios.rs [R]). A reader thread per job keeps the holder's last report in memory, so `is_alive`, `processes`, `exit_code` and `exit_time` only read it, and `memory` is one system call per pid. Only `launch`, `kill`, `wait`, `hand_off` and `take_back` wait for an answer, each with a limit.

**Launch route** (M1 picks):

- **A, exec (preferred):** the holder spawns `RobloxStudio.app/Contents/MacOS/RobloxStudio` itself, with the file as an argument and Studio's Mac-only `--background` flag [S: https://create.roblox.com/docs/studio/cli.md]. The holder is the parent: pid at once, real exit code, its own process group, and gate's launch can't be routed into the person's Studio by LaunchServices.
- **B, NSWorkspace:** new instance, `activates = false`, `hides = true`, the same arguments. It hides at launch, but launchd is the parent [I]: no process group, and children are harder to find. Only if A shows a window and B doesn't.

**Rejected:**

| Alternative | Why not |
|---|---|
| signal handlers in serve | can't see SIGKILL; the socket covers every death, so handlers would only add a second path to get wrong |
| `open -n -g -j` from the shell | gives no pid [I]; B is the same thing with one |
| AppleScript or Accessibility to hide | needs a privacy grant, so a prompt [S] |
| a launchd agent as a permanent reaper | leaves something installed on the Mac; section 3.4 covers most of what it would |
| a virtual display | private API, and a window there still takes focus [I] |
| run only while the person is away | they come back mid-run: either a window shows or the agent's work is killed |
| one holder for all Studios | one crash or hang loses every copy |

## 3. Process lifetime

### 3.1 Starting

1. Serve makes a socket pair and spawns the holder with one end as its stdin. Every other fd is close-on-exec. The holder calls `setsid`, so a terminal's Ctrl-C or hang-up reaches neither it nor Studio.
2. The holder checks that its gate version is serve's (after a binary swap, an old serve would start a new holder) and that it runs in a logged-in desktop session, not bare SSH. Otherwise it answers with an error and exits.
3. It creates the record (section 4) and takes its lock.
4. It spawns Studio **suspended**, in its own process group, with every other fd closed: `POSIX_SPAWN_START_SUSPENDED`, `POSIX_SPAWN_SETPGROUP`, `POSIX_SPAWN_CLOEXEC_DEFAULT`, all in libc [R]. It writes pid and start time to the record, syncs it, sets the priority, then sends SIGCONT. This is the Windows order (suspended, into the job, resumed). That Studio tolerates a suspended start is [I].
5. It answers `started {pid, created}`. Serve waits 5 s at most; past that it closes the socket, so the holder kills what it has, and reports a failed launch.

The last fd rule matters most: if Studio inherited the holder's end or serve's, end-of-file would never arrive.

Route B replaces step 4: NSWorkspace gives the pid after Studio has started, so there is a moment with no pid in the record. A holder killed in that moment leaves a Studio gate can't prove is its own, and gate then only reports it.

### 3.2 Dying

The rule, in the holder: **end-of-file on the socket means kill the tree, then exit**, unless the Studio was handed over. The kernel closes a dead process's sockets, so this needs no cooperation from serve.

| What dies | What ends the Studios |
|---|---|
| `gate serve stop` | `stop_all`, as today |
| Ctrl-C, closed terminal, SIGTERM, panic, crash, **kill -9 of serve** | end-of-file in each holder |
| the holder, by SIGTERM (logout, `pkill gate`) | its handler kills the tree first |
| **kill -9 of the holder** | serve sees end-of-file and kills the tree by proven identity |
| **kill -9 of both at once** | the next sweep (3.4) |
| Studio itself | the holder reports code and time, kills what is left of the tree, and exits |

As on Windows, an unclean death leaves the registry and test places for the next serve start to tidy.

**The kill** is SIGKILL only: the settings guard relies on a killed Studio writing nothing (studios.rs:764-766 [R]), and a polite quit could show a save dialog. The holder kills the group's members and every remembered descendant, each after its identity check, and repeats until a pass finds none. It kills the tree even when Studio itself is already dead. If the holder doesn't confirm within 2 s, serve kills by proven identity itself.

**Descendants.** macOS can't follow forks for us [S]. Every 500 ms the holder lists the group and walks parent pids, and remembers each child's pid and start time, so a child reparented to launchd stays in the set. A child born and reparented between two passes, and outside the group, is missed: M4 says whether Studio makes any.

### 3.3 Handover between serves

The `Handoff` struct stays as it is, so the Windows code and its JSON don't change: on a Mac `created` holds the start time in microseconds and `job_handle` is 0. The holder is found from pid and `created`, through the record.

- **`hand_off`**: the holder opens a named socket (mode 0600), writes its path and a random token to the record, starts a **10 minute** deadline, and from then on ignores end-of-file.
- **`take_back`** cancels exactly that.
- **`adopt`**: connect, send the token. The holder refuses a second adopter, closes the named socket, and is tied to the new serve. The holder never stopped being Studio's parent, so children, hiding and the exit code all survive adoption.
- **Nobody comes**: at the deadline the holder kills the Studio. Windows keeps a handed-over Studio until the next serve; on a Mac that would break rule 2.

A Unix socket path holds at most 104 bytes [R: `sun_path` in libc], and a test home under `/private/var/folders` can pass that. So sockets are `gate-<8 hex>.sock` in the per-user temp folder, never under `~/.gate`.

A new serve may meet an older gate's holder. Messages carry a wire version; a holder whose version the serve doesn't know is refused, and its Studio ends at the deadline.

### 3.4 The gap that stays

`kill -9` of serve **and** a holder together (`pkill -9 gate` does it) leaves that Studio running until a sweep. Windows has no such gap. To keep it short, the sweep also runs at the start of every `gate studio`, `gate copy` and `gate test` command when no serve holds `copies-serve.lock`. A Studio whose holder lives is never swept, so this is safe during a handover.

## 4. Identity: the record

One file per Studio, `~/.gate/studios/<key>.json` (random key), written by the holder and readable without a serve:

```json
{"v": 1, "copy": "shelf", "file": "/Users/x/.gate/copies/shelf/gate-shelf.rbxl",
 "exe": "/Applications/RobloxStudio.app/Contents/MacOS/RobloxStudio",
 "pid": 4711, "created": 1796500000123456, "children": [{"pid": 4720, "created": 1796500031000001}],
 "holder": 4710, "handover": null}
```

The holder keeps an exclusive lock on `<key>.lock` (a separate file, since the record is replaced by rename) for its whole life, and deletes both once the tree is dead. **Lock taken: a holder owns this Studio. Lock free: the holder died.** The kernel decides, so it can't be stale.

**Proof.** Gate may signal a pid only if a record names it (as main or child) and, read right before the signal, its user is ours, its start time equals the record's to the microsecond (`proc_pidinfo` [S]), and, for the main process, its executable path equals the record's. Any read that fails means no signal.

**Pid reuse.** On route A the main pid can't be reused while the holder lives: the holder is the parent and reaps Studio only after the whole tree is dead, so the pid stays taken by the zombie [I]. Everywhere else the start time decides. What remains is the instant between check and signal. A zombie counts as dead.

A matching command line is **never** proof: the person may have opened the copy file themselves. Nor is being hidden: the person may have pressed Cmd-H.

## 5. Hiding and focus

**Starting hidden.** Route A with `--background`, then `NSRunningApplication.hide()` as soon as the app registers. `--background` promises no focus theft, not an invisible window [S], so M1 must look for a flash.

**Staying hidden.** The holder looks every 100 ms while booting and every 500 ms after. It asks two things: does any tracked pid own an on-screen window (`CGWindowListCopyWindowInfo`, on-screen only; owner pids need no privacy grant [I]), and is one of them the frontmost app. The holder turns its main run loop between looks, since AppKit's values only refresh then [S]. It never creates an `NSApplication`, so it has no Dock icon itself [I].

**If a Studio shows anyway**, a pure state machine (`hide::step`) fed those two answers decides:

| Seen | The holder |
|---|---|
| on screen or frontmost | calls `hide()` at once, and again at every look; serve logs a warning and counts it as `shown` in `gate copy list` |
| still on screen after 2 s of hiding | kills it: "its window wouldn't stay hidden" |
| shown 3 separate times in 60 s | kills it, same reason |

A Studio killed for showing isn't booted again by itself. After the **second** such kill in one serve, `studio up` and `gate test` refuse until serve restarts (409, no `retry`): "gate can't keep Studio hidden on this Mac". Watching detects a window; it can't prevent a flash shorter than one look.

**The routing danger.** macOS may hand a double-clicked `.rbxl` or an "Edit in Studio" link to a running instance, perhaps gate's hidden one [I]. The person would then work in a Studio that gate hides and kills. The table above isn't safe in that case, so if M1 sees it, real Studios stay refused (section 12).

**A hidden Studio may still have a Dock icon and a Cmd-Tab entry** [I, M1]. Clicking one shows the copy and the holder hides it again. Whether the icons are acceptable is Stephen's call.

**Until M1 and M2 pass, real Studios are refused.** On macOS `launch` accepts only an executable that isn't inside an `.app` (the fake). A real one gets `MAC_UNPROVEN`: "hidden Studios on macOS aren't proven yet: gate starts none on this Mac, so no window can show. Run this on the Windows PC." Lifting that is phase 3's first commit, so everything else can merge before it.

## 6. Memory and CPU

**Per process:** `proc_pid_rusage` gives the physical footprint, used for both `working_set_bytes` and `private_bytes`; resident size probably leaves out compressed memory [I].

**Free RAM** (`free_ram_mb`): `(free - speculative + file-backed + purgeable) * page size` from `host_statistics64`, which is about what the system can give without compressing or swapping an app [I]. Not `kern.memorystatus_level` and not "active + inactive": both count memory apps are using [S], so admission would be far too generous. The page size is read, never assumed.

**Pressure:** a second check, on starting only. When `kern.memorystatus_vm_pressure_level` isn't normal, `up` answers 409 `retry`, `waitingFor: memory`. It stops nothing that runs.

**The cap:** the holder checks each process's footprint every 500 ms and kills one over `processMemoryCapMb`. It can overshoot by one look. Serve's watchdog (`runner::watchdog`, its floors and what it stops first) works unchanged.

**Why it died:** a Studio its holder killed (cap, shown) must not read as "exited by itself", which would also let the settings guard blame it for writes. `runner::ended_why(&job) -> Option<String>` gives the reason to `Studios::reap` and `stop`; on Windows it is always `None`.

**Default budget.** Today's defaults want 12.5 GB free for a first Studio (4608 MB + 8192 MB, `Budget::default` in runner.rs [R]), so a 16 GB Mac would almost never start one. On macOS `Config::load` starts from the Mac's RAM instead: headroom = RAM / 8, kept between 2 and 8 GB; soft floor 3/4 and hard floor 1/2 of that; the rest as on Windows until M4 has numbers. A 16 GB Mac then needs 6.5 GB free. `~/.gate/budget.json` still overrides.

**CPU:** nice 5 on Studio before it runs; children inherit it. `set_cpu_cap` returns `Ok` and does nothing (an `Err` would print at each connect, studios.rs `copy_began` [R]); `cpuCapPercent` reads null. macOS's background mode (`PRIO_DARWIN_BG`) is closer to a cap but also marks the process's network traffic as background [S], so it stays off unless M2 tries it and the plugin keeps up.

## 7. The orphan sweep

On macOS `Studios::sweep` walks the **records**, not command lines, so it works even if Studio's arguments name no file (M4):

| The record | The sweep |
|---|---|
| lock taken | a live holder: skip |
| lock free, pid proven (section 4) | kill it and its proven children; `killed: true` |
| lock free, no such process any more | delete the record |
| lock free, no pid in it (the holder died while starting) | delete the record, kill nothing |

Then every other running Studio whose command line names a `gate-*.rbxl` is **reported, never killed**: `killed: false`, with "gate has no record of starting it; close it by hand".

The order at serve start stays adopt, reset, sweep, remove stale tests (main.rs `start_studios` [R]). Windows keeps its sweep: the two are separate `cfg` bodies of one function.

## 8. Settings, logs, files

**Settings guard:** off on macOS until M5, as it is today (its folder is Windows-only: `Config::load` in studios.rs [R]). The exposure is small: gate always kills, and a killed Studio writes nothing on Windows. If M5 finds XML files as on Windows, set the folder and, off Windows only, re-read a file until its size, time and bytes agree twice: a read during a write can succeed on macOS with half a file [I], and a torn snapshot must never be put back. A preferences **plist is never restored by its bytes**: macOS caches those in a daemon [I].

**Logs:** `Config::logs` gets the Mac folder from M5 (probably `~/Library/Logs/Roblox` [S]). Until then a boot timeout shows no log tail.

**`copies::studio_has_file`** today counts *any* real Studio off Windows as holding the file (copies.rs:585-596 [R]). With copies running on the Mac, one leftover lock would block `gate copy rm` of its copy. On macOS the answer becomes, in order:

1. A record for this very file with a live, proven process: in use.
2. A Studio whose command line names the file: in use.
3. A Studio with no record whose command line names no place at all (opened from Finder): in use, as today, since it may hold it.
4. Otherwise, gate's own Studios on other copies included: not in use.

A process list that can't be read means in use. It reads arguments with `KERN_PROCARGS2` instead of running `ps` twice, and records are files, so it works in the CLI with no serve.

**The lock file.** `remove` looks at processes only when `<file>.lock` exists, and `up` refuses whenever it exists (copies.rs:388, studios.rs:645 [R]). Whether Mac Studio makes that file is unknown (M5). Separately, a lock left by a crash makes `up` refuse wrongly, **on Windows too** [I, from the code]: only `stop`, `remove` and the test cleanup delete it. On macOS `up` asks `studio_has_file` as well. The Windows half is Stephen's decision, not part of this work.

**`wait_exit`:** off Windows it returns `true` at once (runner.rs:1270 [R]), so `gate serve stop` on a Mac waits only for the port. It gets a real wait.

## 9. `gate test`

No code of its own. The run makes its place, calls `Studios::up`, pushes over HTTP, and the plugin runs Jest in run mode and posts the result; `Studios::down` kills the Studio. It works once a hidden Studio boots, its plugin connects, and run mode works while hidden (M2). If run mode doesn't, M3's RunScript would be a different runner (project in the file before launch, results from an output file) and needs its own design.

Timings to watch: the 45 s boot and 30 s stuck limits depend on the plugin's `task.wait` loops, which App Nap could slow [I, M2].

Multiplayer tests start more Studios. If macOS starts those through launchd (M4) they are in no group or tree of gate's, so gate could neither hide nor kill them. Then the skill rules multiplayer tests out in Mac copies; gate doesn't guess at pids.

## 10. Module layout

**`mod win` in `runner.rs` isn't moved or edited**, and the pure logic stays where it is. New code goes beside it.

| Where | What |
|---|---|
| `mac/` (new workspace member, crate `gate-mac`) | the whole Mac layer; depends on `libc`, `serde`, `serde_json` and, on macOS, `objc2-app-kit` and `objc2-core-graphics` (both already in Cargo.lock [R]) |
| `mac/src/{record,hide,wire,tree,mem}.rs` | pure, compiled on **every** OS: proof rules, hide state machine, holder states and messages, descendant set, free-RAM sum and argument parsing |
| `mac/src/{sys,hold,job}.rs` | `cfg(target_os = "macos")`: system calls, the holder, the client |
| `src/runner/mac.rs` (new) | glue only: `launch`, `adopt`, `StudioJob` and the free functions, in gate's types |
| `src/runner.rs` | `mod mac` on macOS; the stub and the test `off_windows_every_call_says_windows` narrow to neither Windows nor macOS. New small functions whose Windows body is today's behaviour: `studio_exe()` (Mac: newest of `/Applications` and `~/Applications/RobloxStudio.app`), `STUDIO_PROCESS` (Mac: `RobloxStudio`, M4), `ended_why()`, `memory_pressure()`, `Budget::for_mac()` |
| `src/studios.rs` | calls those; the Mac sweep body; the Mac half of `up`'s lock check; the "hidden desktop" wording per OS |
| `src/copies.rs` | the Mac `studio_has_file`; `unix_processes` stays for Linux |
| `src/main.rs` | the hidden `__hold` subcommand (macOS only); the report line for a Studio with no record; the sweep of 3.4 |
| `Cargo.toml` | the member, and `gate-mac` as a macOS-only dependency, so the Windows binary links nothing new |

`NEEDS_WINDOWS` stays, for Linux. `LaunchOptions.desktop` and the `desktop` JSON key stay, as a label without meaning on a Mac.

**Which binary is the holder:** `current_exe()`. A test that uses the library runs in its own binary, so `runner::set_holder_exe` (hidden from docs, macOS only) lets it name `CARGO_BIN_EXE_gate`.

## 11. Tests and checks

**What the PC can check.** `cargo check --target aarch64-apple-darwin` on gate itself probably fails on Windows: `ring` and `zstd-sys` (in Cargo.lock [R]) compile C for the target [I]. That is why the Mac layer is its own crate: `gate-mac` has no such dependency, and the PC's stable toolchain already has the Mac target's std [R]. So `cargo check -p gate-mac --target aarch64-apple-darwin` should type-check everything but the glue. **Unproven; phase 1 tries it first.** If it fails, the pure modules still build and test on the PC and the rest is checked on the Mac.

**PC, pure (`cargo test -p gate-mac`; the last one `cargo test --lib`)**

- `record::tests::a_kill_needs_pid_start_time_user_and_exe`: each one wrong or unreadable refuses.
- `record::tests::a_record_without_a_pid_authorizes_nothing`
- `record::tests::a_held_record_is_never_an_orphan`
- `wire::tests::losing_serve_kills_unless_handed_over`
- `wire::tests::a_handover_nobody_takes_ends_at_its_deadline`
- `wire::tests::a_second_adopter_or_wrong_token_is_refused`
- `wire::tests::take_back_ties_it_to_serve_again`
- `hide::tests::a_shown_studio_is_hidden_at_once`
- `hide::tests::one_that_stays_on_screen_is_killed`
- `hide::tests::three_shows_in_a_minute_kill_it_and_two_do_not`
- `tree::tests::a_reparented_child_stays_and_a_reused_pid_goes`
- `mem::tests::free_ram_leaves_out_what_apps_use`
- `mem::tests::arguments_parse_from_procargs2`: spaces in paths, a truncated buffer.
- `runner::tests::mac_budget_follows_ram_and_keeps_the_floor_order`: 8, 16, 32 and 64 GB.

**Mac, with the fake Studio** (`tests/mac_studios.rs`, new; own home and port, 127.0.0.1 only, no window)

- `killing_serve_kills_every_copy_studio` (SIGKILL; the grandchild too)
- `ctrl_c_hangup_and_terminate_kill_every_copy_studio`
- `killing_the_holder_kills_its_studio`
- `killing_both_leaves_it_to_the_next_sweep`
- `a_copy_command_sweeps_when_no_serve_runs`
- `the_sweep_never_kills_a_studio_it_has_no_record_of` (the fake, started by hand on a copy file)
- `a_record_with_another_start_time_kills_nothing`
- `a_handed_over_studio_dies_when_no_serve_comes`
- `studio_inherits_nothing_from_serve` (its open fds)
- `the_memory_cap_stops_a_runaway_studio`
- `a_studio_that_keeps_showing_is_stopped_and_the_next_start_refused`
- `copy_rm_ignores_gates_studios_on_other_copies`
- `a_real_studio_is_refused_until_proven` (a made-up `.app` folder; nothing is spawned; goes in phase 3)

The fake has no window and never registers as an app [I], so the showing test uses `GATE_FAKE_SCREEN`, a file the holder reads instead of asking the window server. It is ignored when the executable is inside an `.app`. Only phase 3 proves real hiding.

**Mac, existing tests opened up**

- `tests/studios.rs`: all 13, without their CPU-cap asserts; the stray in `serve_starts_lists_stops_and_takes_copy_studios_down_with_it` must be left alone on a Mac.
- `tests/runner.rs`: `wait_and_exit_code`, `under_the_cap_memory_is_committed_and_reported`, `kill_process_only_touches_its_own_job`, `orphan_sweep_reads_command_lines_and_skips_held_pids`, `free_ram_is_plausible`, `a_handed_off_job_outlives_its_holder_and_is_adopted_whole`. The desktop, priority, CPU-cap and commit-cap tests stay Windows-only.
- The Windows-only tests in `tests/testrun.rs` and `tests/protocol5.rs`, after a fix: both look for `gate-fake-studio.exe`, and `fakes_for` (testrun.rs) turns `/` to `\` on one side only, so on a Mac their "Studio is gone" checks would **pass while checking nothing** [R].
- Shared helpers: the fake's name from `EXE_SUFFIX`; `Watch` on kqueue; canonical temp folders (`/var` is `/private/var` [I]).

**PC, Windows unchanged:** `git diff main -- src/runner.rs` shows no line inside `mod win`; `cargo clippy --all-targets`; and by name, through `hearth run --`: `serve_starts_lists_stops_and_takes_copy_studios_down_with_it`, `a_handover_lets_the_next_serve_adopt_copy_studios`, `copies_closing_never_change_the_persons_studio_settings`, `a_boot_timeout_retries_the_boot_once` (`--test studios`), `a_handed_off_job_outlives_its_holder_and_is_adopted_whole` (`--test runner`), `a_passing_run_builds_the_test_place_and_cleans_up` (`--test testrun`).

## 12. What each spike answer changes

| | Answer | Then |
|---|---|---|
| **M1** hidden second Studio | exec with `--background` never shows or takes focus | route A, as designed |
| | exec shows a window, NSWorkspace doesn't | route B: the holder isn't the parent, so death comes by kqueue, the exit code may be unknown (already printed as `?`), pid safety is the start time alone, and descendants come from parent pids only |
| | a brief flash at launch, no focus change | counts as showing: real Studios stay refused; Stephen decides |
| | hidden, but with a Dock icon or Cmd-Tab entry | build on; **Stephen's yes** before phase 3 ships |
| | hiding needs a privacy grant or prompts | **Stephen's yes**; unsigned releases may ask again at each upgrade [I] |
| | the person's double-click can land in gate's Studio, or gate's launch in theirs | real Studios stay refused: rule 3 can't be met |
| | **can't be hidden, or takes focus** | refused: see below |
| **M2** plugin while hidden | connects and stays under the limits | nothing |
| | slow (App Nap) | try the per-process argument `-NSAppSleepDisabled YES`; else Mac defaults for `bootTimeoutSecs` and `stuckAfterSecs`. `defaults write` changes the person's own Studio too: **Stephen's yes** |
| | run mode doesn't work hidden | copies work; `gate test` refuses on a Mac; M3 becomes a design question |
| | a first-run prompt (HTTP, sign-in, Documents access) | the person answers it once in their own Studio; the boot-timeout text says so. If macOS blames the terminal for it (route A), that favours B |
| | SIGKILL makes the person's next Studio show a recovery prompt | gate can't prevent it: **Stephen's yes** |
| **M3** RunScript | any | nothing, unless run mode fails hidden |
| **M4** processes | name and arguments as expected | fills in `STUDIO_PROCESS` and the budget numbers |
| | arguments name no file | sweep and lifetime unaffected (records). `adopt_handover`'s command-line check (studios.rs:552-560) is skipped on macOS, since the holder's token proves more. `studio_has_file` can't see which file the person's Studio holds, so rule 3 counts each of them |
| | Studio re-execs or an updater replaces it | same pid: nothing. New pid: refuse to start while an update is pending; a 2020 report has a second start during an update breaking the first [S] |
| | multiplayer Studios come from launchd | none in Mac copies (section 9) |
| | a footprint that won't fit the Mac | the budget refuses, with numbers; no code change |
| **M5** files | XML settings as on Windows | guard on, with the torn-read rule |
| | a plist | unguarded, and docs/agents.md says so |
| | no `<file>.lock` | `up` and `remove` on macOS call `studio_has_file` without it, leaving out rule 3 (else any Finder-opened Studio would block every `copy rm`). A copy file the person opened from Finder can then go unnoticed: documented, **Stephen's yes** |
| | log folder | `Config::logs` |

**If M1 says a Studio can't be hidden,** gate keeps refusing real Studios on the Mac with a message that says why, and the skill keeps sending Studio cards to the PC. It doesn't minimize, move windows off-screen or wait for an idle person: each shows something sooner or later. Phases 0 to 2 can still merge: they are safe with refusal on, and fix `wait_exit` and `copy rm`. The next thing to try is a **second macOS account, signed in by fast user switching**: its windows belong to another login session, the closest thing macOS has to a hidden desktop [I]. Serve would stay with the person and a small launcher would run there. It needs a second account, a Roblox sign-in in it, and shared access to the copy files, so it is Stephen's decision and its own spike.

**Extra questions for the spike:** can a plain command-line process hide another app with no prompt; does Studio survive a suspended start; is anything drawn between launch and hidden; does Studio make `<file>.lock` and keep it after SIGKILL; what does a double-click on a `.rbxl` do while a hidden Studio runs; how much RAM has the Mac, and how much is normally free.

## 13. Docs, skill, release

- **With the code:** CLAUDE.md "Copy Studios", docs/agents.md (the record folder, `shown`, null `cpuCapPercent`, the sweep's report), place-copies.md where it says the Mac has no Studio.
- **Only after the live run (phase 3):** README's Windows-only notes, docs/agents.md's "Hidden Studios need Windows", and last of all skill/SKILL.md:362 ("a Mac has none" [R]). That line is what keeps leads from sending cards to the Mac.
- **Release:** gate 1.2.0, protocol unchanged. `scripts/release-mac.sh` needs no change: the holder is inside `gate`. Install notes: hand over first (`gate serve stop --handover`), and replace the binary by rename, since macOS may kill a running program whose file is overwritten [I].

## 14. Phases

| | Who | Files | Done when |
|---|---|---|---|
| **0. Seams** | PC | `src/runner.rs`, `src/studios.rs`, `src/copies.rs` (call the new small functions); the test helper fixes of section 11 | "Windows unchanged" (section 11) passes; macOS still refuses |
| **1. Mac layer, pure and typed** | PC | `mac/`, `Cargo.toml` | the PC tests pass; the cross-check was tried and its result written into section 11 |
| **2. Supervision with the fake** | Mac; the PC re-checks Windows | `src/runner/mac.rs`, `src/runner.rs`, `src/studios.rs`, `src/copies.rs`, `src/main.rs`, `Cargo.toml`, `tests/` | on the Mac, `tests/mac_studios.rs` and the opened tests pass; on the PC, "Windows unchanged". Real Studios still refused |
| **3. Real Studio** | Mac, after M1, M2, M4 and the yeses in section 12 | lift `MAC_UNPROVEN`; route, names, budget, guard and logs from the answers | live, at a moment Stephen agrees to: up, push, Play, `gate test`, down; `kill -9` of serve; a handover; his own Studio open throughout and untouched; no window or focus change seen |
| **4. Docs and release** | the PC writes and tags, the Mac builds its zips | section 13 | 1.2.0 out; SKILL.md:362 changed |

Phases 0 and 1 touch different files and run in parallel with each other and with the spike. Phase 2 needs both, not the spike. In phase 2 the new sweep is committed before, or with, the process list (section 1).

## 15. Not in this design

- Linux: still `NEEDS_WINDOWS`.
- Keeping the Mac awake while agents work.
- The stale-lock refusal in `up` on Windows (section 8).
- Studio MCP's `screen_capture` of a hidden Mac copy: unknown, and gate doesn't need it.

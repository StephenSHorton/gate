# Hidden Studios on macOS

Status (12-08): phases 0 to 2 are built and tested with the fake Studio (section 17). Phase 3 ran real Studios through gate on a Mac (section 21). Since phase 4, real Studios start only from gate's own copy of the app (section 20); every other Studio is refused. The spikes' answers (section 0) win wherever the text below says something else is unknown or preferred.

Goal: `gate studio up`/`down` and `gate test` work on a Mac as they do on Windows, so agents there can build and test whole cards. Three rules come before any feature:

1. **Nothing on screen.** No window shows and no focus moves while the person uses the Mac.
2. **Nothing left behind.** No copy Studio outlives its serve, however the serve dies.
3. **Never the person's Studio.** Gate never signals, hides or closes a Studio it can't prove it started.

Windows behaviour doesn't change.

How to read the claims: **[R]** read in this repo (file:line at 4197c81) or in the libc 0.2.191 source; **[S]** from the research notes for this design (Apple, XNU or Roblox pages), not read again; **[W]** read for the review of this design, with its URL; **[I]** inferred. Nothing here was run on a Mac.

## 0. First spike result (12-06)

Run by Macbook Studio Lead: macOS 27.2, M5 Max, 128 GB, Studio 0.749.0.7491426. One or two launches per case, windows sampled about every 0.2 s.

- **M1, launch:** running the bundle's binary directly **took focus** (without `--background`, which wasn't tried). `open -n -g -j` with the file in `--args` never moved focus in any run, but `-j` doesn't hide the window, and Studio re-shows itself while it loads. With a loop that hides it by pid (checked every 10 ms for 20 s), a copy showed no full-size window (1 run) and a RunScript launch flashed for about 1.5 s (1 run). `hide()` returns false even when it worked: read `isHidden`.
  - So **route B (LaunchServices) is the default** until round 2 shows that exec with `--background` keeps focus. The parent is then pid 1. The boot-time look of section 5 is every 10 ms, and its kill rules (2 s on screen, 3 shows in 60 s) apply only after boot settles, or every launch would be killed.
- **M2, hidden:** Heartbeat held 120/s for about 2.5 minutes; the Gate plugin loaded; Studio MCP lists the copy; no sign-in or prompt seen (one brief unidentified 603x162 window). Not tested: Play, the plugin talking to a serve, longer runs.
- **M3:** RunScript with our flags works and quits by itself in about 4 s.
- **M4:** process `RobloxStudio`, arguments visible to `ps`. Each Studio has a `RobloxCrashHandler --studioPid <pid>` with parent 1 in another group; it was gone within 4 s of `kill -9`, with no dump. A hidden Studio used 3.4 GB on a nearly empty place. The person's own Studio starts further Studios with `-parentPid`.
- **M5:** `kill -9` rewrote no file. **Startup** rewrites `com.roblox.RobloxStudio.plist` and `ClientSettings/*`, among others. A polite quit brought the window and a dialog back and never exited: SIGKILL only. The saved panel layout in the plist changed during the spike, cause unproven. Logs: `~/Library/Logs/Roblox`. Settings: `~/Library/Roblox`.

### Second spike (12-06): wins over the first

- **Launch: route A.** The bundle's binary with `--background --task EditFile --localPlaceFile <file>` never took focus. `--background <file>` ignores the file and opens no place. Now the default (`route.rs`).
- **The window shows at launch on every route** (every run that opened a file): several times, up to 2 s at a time, the last one 6.7 s after launch, always **behind** the front app's window. Whether that is acceptable is **Stephen's yes, not given yet**. macOS full screen: untested.
- **Works while hidden:** the plugin connects, a push applies, and the session held for 15 minutes with a steady Heartbeat (about 92/s); Play (no further Studio processes, no window); `screen_capture`. Memory 3.9 GB, peak 4.5 GB. Multiplayer tests: not tried.
- **Studio's environment is readable** (`ps -E`), so the key search of 3.1 works. `<file>.lock` is made, and stays after SIGKILL.
- **Settings:** launches ended by SIGKILL changed no `LayoutSettings` key. They add the copy to the person's Recent Files and change `StartNumAfterUpdate`, `gamepadKeyboardMapping` and `File_Sync_Persistence_Record_V1:*`. The first spike's layout change is suspected of its self-quits and polite quits: on a Mac gate only ever ends Studio by SIGKILL, and never uses RunScript with `--quitAfterExecution`.
- **Auto-recovery:** after about 15 minutes Studio writes `~/Library/Application Support/Roblox/RobloxStudio/AutoSaves/<copy file's stem>_AutoRecovery_<n>.rbxl`, which outlives SIGKILL and may make the person's Studio offer a recovery. Built for Windows too (`src/recovery.rs`, fakes only; not run on a Mac yet): when a copy's Studio ends under serve, or the copy is removed, gate moves exactly that copy's to `~/.gate/recovery-moved/<time>/`, by the whole file name and the copy's mark inside, and never while any Studio names a copy file of that id, a Studio's arguments can't be read, or `gate_mac::file_lock::clear` leaves the copy's lock. A Studio that a holder or a sweep ended while no serve ran leaves them until the copy's next stop or removal, or `gate doctor --fix`. See "Auto-recovery files" in `place-copies.md`.
- **Sound:** a real game playing in a hidden copy would probably be heard. Unsolved; phase 3 needs an answer.
- **A hidden Studio is a regular app:** expect a Dock icon and a Cmd-Tab entry.
- **Routing** (section 5, where the person's next open lands): untested, since the person's Studios were open.

## 1. What Windows gives for free

| Windows mechanism | What it guarantees | On macOS |
|---|---|---|
| job object, kill-on-close | every death of serve kills every copy, in the kernel; serve itself has no signal handler | nothing like it [S]: a holder process (section 3) |
| hidden desktop | windows can never reach the screen; "has a window here" proves a Studio is the person's (studios.rs:1091-1095 [R]) | nothing like it: hiding is a per-app state that the app may undo [S] (section 5) |
| process handle | immune to pid reuse | pid plus start time (section 4) |
| per-process memory cap | the kernel refuses the commit | poll and kill (section 6) |
| CPU weight (hard cap opt-in) | lowest share while the CPU is busy | none without root [S]: lower priority only |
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

**Cheap under the Studios lock.** `tick`, `list` and `stop` call `StudioJob` while holding a lock the plugin heartbeat needs (studios.rs [R]). A reader thread per job keeps the holder's last report in memory, so `processes` only reads it and `memory` is one system call per pid. `is_alive` is a live check in serve, as on Windows: one read of the pid's start time and state, so a Studio is never called alive after it died. `exit_code` and `exit_time` of a dead Studio wait up to 1 s, once per job, for the holder's report (the real exit time matters: the settings guard judges writes by it); past that they are unknown, which callers already handle. The holder watches Studio with kqueue, so that report is normally immediate. `launch`, `kill`, `kill_process`, `wait`, `hand_off` and `take_back` wait for an answer, each with a limit; `stop` already waits under this lock today (up to 10 s, studios.rs [R]).

`kill_process` asks the holder, which walks the tree afresh before it decides whether the pid is one of its own, so a child born since the last look is not refused.

**Exit codes.** A normal exit gives its code. A Studio gate killed gives 1, as on Windows. Any other signal gives 128 + the signal.

**Launch route** (M1 picks):

- **A, exec (preferred):** the holder spawns `RobloxStudio.app/Contents/MacOS/RobloxStudio` itself, with the file as an argument and Studio's Mac-only `--background` flag [S: https://create.roblox.com/docs/studio/cli.md]. The holder is the parent: pid at once, real exit code, its own process group, and gate's launch can't be routed into the person's Studio by LaunchServices.
- **B, NSWorkspace:** new instance, `activates = false`, `hides = true`, the same arguments. It hides at launch, but launchd is the parent [I]: no process group, and children are harder to find. Only if A shows a window and B doesn't.

**Rejected:**

| Alternative | Why not |
|---|---|
| signal handlers in serve | can't see SIGKILL; the holder's two ties (3.2) cover every death, so handlers would only add another path to get wrong |
| `open -n -g -j` from the shell | gives no pid [I]; B is the same thing with one |
| AppleScript or Accessibility to hide | needs a privacy grant, so a prompt [S] |
| a launchd agent as a permanent reaper | leaves something installed on the Mac; section 3.4 covers most of what it would |
| a virtual display | private API, and a window there still takes focus [I] |
| run only while the person is away | they come back mid-run: either a window shows or the agent's work is killed |
| one holder for all Studios | one crash or hang loses every copy |

## 3. Process lifetime

### 3.1 Starting

1. Serve makes a random 128-bit key and a socket pair, and spawns the holder with one end as its stdin. It tells it the key, the record folder and copy (section 10), and serve's own pid and start time. The holder calls `setsid`, so a terminal's Ctrl-C or hang-up reaches neither it nor Studio.
2. The holder checks that its gate version is serve's (after a binary swap, an old serve would start a new holder) and that it runs in a logged-in desktop session, not bare SSH. Otherwise it answers with an error and exits. It starts the guard thread (3.2).
3. It creates `<key>.lock` and locks it, checks that the open file and the path are still the same inode (else it fails the launch), and only then writes the record (section 4).
4. It spawns Studio **suspended**, in its own process group: `POSIX_SPAWN_START_SUSPENDED`, `POSIX_SPAWN_SETPGROUP`, `POSIX_SPAWN_CLOEXEC_DEFAULT`, all in libc [R]. Explicit file actions open `/dev/null` as 0, 1 and 2; everything else is closed, the record lock included. `GATE_STUDIO_KEY=<key>` is in its environment. The holder writes pid and start time to the record, syncs it, sets the priority, then sends SIGCONT. This is the Windows order (suspended, into the job, resumed). That Studio tolerates a suspended start is [I].
5. It answers `started {pid, created}`. Serve waits 5 s at most; past that it closes the socket, so the holder kills what it has, and reports a failed launch.

Why the fd rules: Studio writes verbose logs to stdout when launched from a command line [W: https://create.roblox.com/docs/studio/cli.md], and with 0 to 2 closed, the next files it opened could get those numbers and receive that text [I]. If Studio inherited the record lock, "lock taken" would outlive the holder.

**A holder killed between the spawn and the pid's write** leaves a suspended Studio and a record without a pid. The sweep then looks for a process of ours whose environment holds the key and that started after the record was made (section 7); when serve lives, it runs that for this one record at once. Route B has the same moment, since NSWorkspace gives the pid only after Studio started, and the same answer. macOS shows another process's environment unless that program is code-signing "restricted" [W: `sysctl_procargsx`, https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_sysctl.c]. Whether Studio is restricted is M4; if so, the gap stays (3.4). The fake can't answer that.

### 3.2 Dying

The rule, in the holder: **serve gone means kill the tree, then exit**, unless the Studio was handed over. Two independent ties say serve is gone, and either one is enough:

- **end-of-file on the socket**, which the kernel gives whatever killed serve;
- **serve's exit**, by kqueue (`EVFILT_PROC`, `NOTE_EXIT`) on its pid. After registering, the holder checks that the pid still has serve's start time, so a serve that died first is seen too.

Two, because end-of-file alone can be held back. macOS has no atomic close-on-exec for a socket pair: Rust makes the pair, then sets the flag [W: `new_pair`, https://github.com/rust-lang/rust/blob/stable/library/std/src/sys/net/connection/socket/unix.rs]. A git started from another thread in that instant (server.rs:773, mirror.rs:23 [R]) inherits an end, and one that outlives serve keeps it open [I]. For the same reason serve watches each holder's exit by kqueue as well as by end-of-file.

**The guard thread.** Both ties, the deadline, SIGTERM, the tree walk, the memory cap and the kill run on a thread of the holder that never calls AppKit or CoreGraphics, so a hung window-server call can't delay them. The main thread only hides. If it hasn't finished a look for 10 s of awake time (a clock that stops in sleep), the guard thread kills the Studio: "gate couldn't watch its window".

| What dies | What ends the Studios |
|---|---|
| `gate serve stop` | `stop_all`, as today |
| Ctrl-C, closed terminal, SIGTERM, panic, crash, **kill -9 of serve** | either tie, in each holder |
| the holder, by SIGTERM (`pkill gate`) | its handler kills the tree first |
| **kill -9 of the holder** | serve sees it and kills the tree by proof (or by the key, 3.1) |
| **kill -9 of both at once** | the next sweep (3.4) |
| Studio itself | the holder reports code and time, kills what is left of the tree, and exits |
| **logout, restart, shutdown** | the holder, on the will-power-off notice (below); **unproven** |

As on Windows, an unclean death leaves the registry and test places for the next serve start to tidy.

**Logout is not a SIGTERM.** loginwindow asks apps to quit, an app may answer with a save dialog, and one that doesn't reply for 45 s aborts the logout. Background processes get a quit event and then SIGKILL [W, dated 2016: https://developer.apple.com/library/archive/documentation/MacOSX/Conceptual/BPSystemStartup/Chapters/Lifecycle.html]. So a hidden Studio with unsaved changes could block the person's logout, or close cleanly and write settings, or be reopened visibly at the next login [I]. The holder therefore observes `NSWorkspace.willPowerOffNotification`, posted when the user requests a logout or power-off [W: https://developer.apple.com/documentation/appkit/nsworkspace/willpoweroffnotification], and has the guard thread SIGKILL the tree at once. A cancelled logout costs the running copies. Whether the notice reaches a process with no `NSApplication`, and before Studio is asked to quit, is a spike question; real Studios stay refused until it is answered.

**The kill** is SIGKILL only: the settings guard relies on a killed Studio writing nothing (studios.rs:764-766 [R]), and a polite quit could show a save dialog. On route A the holder kills its own child **unconditionally, with no proof**: it is the parent and hasn't reaped it, so neither the pid nor the process group's number can be reused [I]. So it signals the pid, but never the group (section 19). Descendants, and everything on route B, need the proof of section 4. It repeats until a pass finds none, also when Studio itself is already dead. If the holder doesn't confirm within 2 s, serve kills by proof itself.

**Descendants.** macOS can't follow forks for us [S]. Every 500 ms the guard thread walks parent pids and remembers each child's pid and start time, so a child reparented to launchd stays in the set. One born and reparented between two passes is missed. Another Studio, and all below it, never counts (section 19).

### 3.3 Handover between serves

The `Handoff` struct stays as it is, so the Windows code and its JSON don't change: on a Mac `created` holds the start time in microseconds and `job_handle` is 0. The holder is found from pid and `created`, through the record.

- **`hand_off`**: the holder opens a named socket (mode 0600), writes its path and a random token to the record, starts a **10 minute** deadline, and drops both ties to serve.
- **`take_back`** cancels exactly that.
- **`adopt`**: connect, send the token. The holder refuses a second adopter, closes the named socket, and is tied to the new serve both ways (its pid is watched from then on). Its answer carries a fresh tree walk. The holder never stopped being Studio's parent, so children, hiding and the exit code all survive adoption.
- **Refused** (copy removed, unknown wire version, command-line mismatch): the sweep that follows adoption ends it at once (section 7), as on Windows.
- **Nobody comes**: at the deadline the holder kills the Studio. Windows keeps a handed-over Studio until the next serve; on a Mac that would break rule 2.

A Unix socket path holds at most 104 bytes [R: `sun_path` in libc], and a test home under `/private/var/folders` can pass that. So sockets are `gate-<8 hex>.sock` in the per-user temp folder, never under `~/.gate`.

A new serve may meet an older gate's holder. Messages carry a wire version; a holder whose version the serve doesn't know is refused.

### 3.4 The gaps that stay

Windows has none of these. Each leaves a Studio running until a sweep, or longer where it says so:

- **`kill -9` of serve and a holder together** (`pkill -9 gate` does it): until any sweep.
- **A stopped or wholly hung holder whose serve also dies**: until the next serve starts, since only that one may kill a live holder (section 7).
- **A holder killed before the pid is written**, if Studio's environment can't be read (3.1): a stopped Studio until someone kills it by hand. Gate reports it if it can see its command line.

To keep the first short, a sweep also runs at the start of every `gate studio`, `gate copy` and `gate test` command. It touches only records whose lock is free, which is right whether or not a serve runs. It **never tries `copies-serve.lock`**: that lock is taken with one try (studios.rs:164-188) and a serve that misses it runs without copies for good (main.rs:2681-2686 [R]), so a probe could cost a starting serve its copies. Sweeps take turns on their own `studios-sweep.lock`; a CLI command that finds it taken skips its sweep.

## 4. Identity: the record

One file per Studio, `~/.gate/studios/<key>.json`, written by the holder and readable without a serve:

```json
{"v": 1, "key": "9f3c...", "copy": "shelf", "file": "/Users/x/.gate/copies/shelf/gate-shelf.rbxl",
 "at": 1796500000100000,
 "pid": 4711, "created": 1796500000123456, "children": [{"pid": 4720, "created": 1796500031000001}],
 "holder": {"pid": 4710, "created": 1796500000090000}, "handover": null}
```

The holder keeps an exclusive lock on `<key>.lock` (a separate file, since the record is replaced by rename) for its whole life. **Lock taken: a holder lives** (perhaps hung). **Lock free: the holder died.** The kernel decides, so it can't be stale.

The order that keeps this true: the lock is made and taken **before** the record is written (3.1). Anyone else judges or deletes a record only while holding its lock, re-reads the record after taking it, and unlinks the record first, the lock file second. The holder does the same once the tree is dead.

**Proof.** Gate may signal a pid only if a record names it (main, child or holder) and, read right before the signal, its user is ours and its start time equals the record's to the microsecond (`proc_pidinfo` [S]). A read that fails means no signal, and the record stays. Two cases need no such proof: the holder's own un-reaped child (3.2), and a process whose environment holds a record's key (3.1).

The executable path is deliberately **not** part of it. macOS rebuilds the path from the live file and looks it up again, returning an error when that fails [W: `proc_pidpathinfo_internal`, https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/proc_info.c]. A Studio update that replaced the app while copies ran could then make gate unable to kill its own Studio [I], and after a start-time match the path adds almost nothing.

**Pid reuse.** On route A the main pid can't be reused while the holder lives: it reaps Studio only after the whole tree is dead, so the pid stays taken by the zombie [I]. Everywhere else the start time decides. What remains is the instant between check and signal. A zombie counts as dead.

A matching command line is **never** proof: the person may have opened the copy file themselves. Nor is being hidden: the person may have pressed Cmd-H.

## 5. Hiding and focus

**Starting hidden.** Route A with `--background`, then `NSRunningApplication.hide()` as soon as the app registers. `--background` promises no focus theft, not an invisible window [S], so M1 must look for a flash.

**Staying hidden.** The holder looks every 100 ms while booting and every 500 ms after. It asks three things: does any tracked pid own an on-screen window (`CGWindowListCopyWindowInfo`, on-screen only; owner pids need no privacy grant [I]); is one of them the frontmost app; and does any say `isHidden` is false. The third catches a Studio that unhid itself on another Space or behind a full-screen app, where the on-screen list probably leaves it out [I]. The holder turns its main run loop between looks, since AppKit's values only refresh then [S]. It never creates an `NSApplication`, so it has no Dock icon itself [I].

**If a Studio shows anyway**, a pure state machine (`hide::step`) fed those answers decides:

| Seen | The holder |
|---|---|
| not hidden, but neither on screen nor frontmost | calls `hide()` at every look; doesn't count as shown |
| on screen or frontmost | calls `hide()` at once, and again at every look; serve logs a warning, which says whether Studio was still starting, and counts it as `shown` (and `shownStarting`) in `gate copy list` |
| still on screen after 2 s of hiding | kills it: "its window wouldn't stay hidden" |
| shown 3 separate times in 60 s | kills it, same reason |

A Studio killed for showing isn't booted again by itself. After the **second** such kill in one serve, `studio up` and `gate test` refuse until serve restarts (409, no `retry`): "gate can't keep Studio hidden on this Mac". Watching detects a window; it can't prevent a flash shorter than one look.

**The routing danger.** By default macOS opens the already running app instead of a new instance [W: https://developer.apple.com/documentation/appkit/nsworkspace/openconfiguration/createsnewapplicationinstance]. So with only gate's hidden Studio running, the person's ordinary ways in (Dock icon, Spotlight, Finder on the app, a double-clicked `.rbxl`, an "Edit in Studio" link) may all land in gate's copy, which gate hides and, on the third try, kills: **the person couldn't open Studio while copies run**. That an exec-started Studio counts as the running instance is [I]. M1 tests each way; if any one lands in gate's Studio, real Studios stay refused (section 12).

A way out to try in the spike only: when gate's Studio is activated, the holder hides it and opens a new instance for the person (`createsNewApplicationInstance`). It can't tell a Dock click from a Cmd-Tab, can't forward the file or link, and is gate opening a window, so it needs Stephen's yes.

**A hidden Studio may still have a Dock icon and a Cmd-Tab entry** [I, M1]. Clicking one shows the copy and the holder hides it again. Whether the icons are acceptable is Stephen's call.

**Real Studios start only from gate's own copy of the app** (phase 4, section 21). `route::check` accepts a program in `<home>/studio-apps/<version>/<app>` with `copy.json` beside it, and a program that is neither in an app nor named like Studio (the fake). Anything else gets `NOT_A_COPY`. Until phase 4 every real Studio got `MAC_UNPROVEN`.

**Boot grace** (as built, from section 0): while booting, a look every 10 ms and no kill. Boot has settled after 20 s with the last 5 s hidden; at 60 s it counts as settled anyway, so one that never stops showing is still killed. Shows during boot are reported but don't count towards the three. Two shows are separate only with 1 s hidden between them, so a window that flickers while being hidden is one show.

## 6. Memory and CPU

**Per process:** `proc_pid_rusage` gives the physical footprint, used for both `working_set_bytes` and `private_bytes`; resident size probably leaves out compressed memory [I].

**Free RAM** (`free_ram_mb`): `(free - speculative + file-backed + purgeable) * page size` from `host_statistics64`, which is about what the system can give without compressing or swapping an app [I]. Not `kern.memorystatus_level` and not "active + inactive": both count memory apps are using [S], so admission would be far too generous. The page size is read, never assumed.

**Pressure:** a second check, on starting only. When `kern.memorystatus_vm_pressure_level` isn't normal, `up` answers 409 `retry`, `waitingFor: memory`. It stops nothing that runs. It is a field of `Config` beside `free_ram`: `Config::new` always says normal (so in-process tests don't depend on the Mac), `Config::load` sets the real one. Like the RAM check, it is off when `minFreeAfterLaunchMb` and `launchEstimateMb` are both 0.

**The cap:** the holder checks each process's footprint every 500 ms and kills one over `processMemoryCapMb`. It can overshoot by one look. Serve's watchdog (`runner::watchdog`, its floors and what it stops first) works unchanged.

**Why it died:** a Studio its holder killed (cap, shown, logout, unwatched window) must not read as "exited by itself", which would also let the settings guard blame it for writes. `runner::ended_why(&job) -> Option<String>` gives the reason to `Studios::reap` and `stop`; the holder sends it before the signal; on Windows it is always `None`.

**Default budget.** Today's defaults want 12.5 GB free for a first Studio (4608 MB + 8192 MB, `Budget::default` in runner.rs [R]), so a 16 GB Mac would almost never start one. On macOS `Config::load` starts from the Mac's RAM instead: headroom = RAM / 8, kept between 2 and 8 GB; soft floor 3/4 and hard floor 1/2 of that; the rest as on Windows until M4 has numbers. A 16 GB Mac then needs 6.5 GB free. `~/.gate/budget.json` still overrides.

**CPU:** nice 5 on Studio before it runs; children inherit it. `set_cpu_cap`, `set_cpu_weight` and `set_cpu_limit` return `Ok` and do nothing (an `Err` would print at each connect, studios.rs `copy_began` [R]); `cpuCapPercent` and `cpuWeight` read null. macOS's background mode (`PRIO_DARWIN_BG`) is closer to a cap but also marks the process's network traffic as background [S], so it stays off unless M2 tries it and the plugin keeps up.

## 7. The orphan sweep

On macOS `Studios::sweep` walks the **records**, not command lines, so it works even if Studio's arguments name no file (M4). Two sweeps, one rule for what is dead:

| The record's lock | CLI sweep (3.4) | Serve start |
|---|---|---|
| free | judge it, holding the lock | the same |
| taken, a holder this serve adopted | skip | skip |
| taken, any other holder | skip | a leftover: wait 3 s for the lock, then SIGKILL the **proven** holder (pid, user, start time), take the lock and judge it. Not provable, or the lock stays taken: keep and report |

Serve may do that because it owns `copies-serve.lock` and has finished adopting, so no other serve can own a holder of this home. That covers hung and stopped holders and refused adoptions.

**Judging** takes the main process and each child separately, main dead or not:

| The process | The sweep |
|---|---|
| proven (section 4) | kill it; `killed: true` |
| gone, or the pid has another start time | drop it from the record |
| can't be read | keep it and report it: the next sweep tries again |

A record with no pid is judged by its key instead: kill a process of ours whose environment holds it and that started after the record's `at`. If processes can't be listed, keep the record. On route B it is also kept for a minute after `at` while nothing is found, since macOS may still be opening the app (`record::may_appear`); a running serve looks every 500 ms meanwhile. The record is deleted only when nothing in it is left.

Then every other running Studio whose command line names a `gate-*.rbxl` is **reported, never killed**: `killed: false`, with "gate has no record of starting it; close it by hand".

The order at serve start stays adopt, reset, sweep, remove stale tests (main.rs `start_studios` [R]). On Windows a pass that clears stale copy locks (section 8a) now runs between the sweep and the test removal. Windows keeps its sweep: the two are separate `cfg` bodies of one function.

## 8. Settings, logs, files

**Settings guard:** off on macOS until M5, as it is today (its folder is Windows-only: `Config::load` in studios.rs [R]). That isn't safe by itself: "a killed Studio writes nothing" was checked for Windows's XML files (settings_guard.rs:20-22 [R]), while macOS preferences go to a daemon as they are set, so a kill may not undo them [I]. So **M5 is a condition of real Studios**: compare Studio's preference domain and settings files before and after a hidden run ended by SIGKILL, with the person's Studio open and then closed. If anything the person set changes, real Studios stay refused until it is guarded per key or Stephen says yes. Worth trying in the spike: `CFFIXED_USER_HOME` for the copy's Studio, if sign-in and the plugin survive it. If M5 finds XML files as on Windows, set the folder and, off Windows only, re-read a file until its size, time and bytes agree twice: a read during a write can succeed on macOS with half a file [I], and a torn snapshot must never be put back. A preferences **plist is never restored by its bytes**: macOS caches those in a daemon [I].

**Logs:** `Config::logs` gets the Mac folder from M5 (probably `~/Library/Logs/Roblox` [S]). Until then a boot timeout shows no log tail.

**`copies::studio_has_file`** today counts *any* real Studio off Windows as holding the file (copies.rs:585-596 [R]). With copies running on the Mac, one leftover lock would block `gate copy rm` of its copy. On macOS the answer becomes, in order:

1. A record for this very file with a live, proven process: in use.
2. A Studio whose command line names the file: in use.
3. A Studio with no record whose command line names no place at all (opened from Finder): in use, as today, since it may hold it.
4. Otherwise, gate's own Studios on other copies included: not in use.

A process list that can't be read means in use, and so does a Studio whose arguments can't. Any that starts or ends shows none for a moment, another copy's too, so `sys::list_named` asks again (0.2 s at most) and leaves out one that has ended. It reads arguments with `KERN_PROCARGS2` instead of running `ps` twice, and records are files, so it works in the CLI with no serve.

**The lock file.** `remove` looks at processes only when `<file>.lock` exists, and `up` refuses whenever it exists (copies.rs:388, studios.rs:645 [R]). Whether Mac Studio makes that file is unknown (M5). Separately, a lock left by a crash makes `up` refuse wrongly, **on Windows too** [I, from the code]: only `stop`, `remove` and the test cleanup delete it. On macOS see section 18. On Windows gate now checks the lock's own pid (section 8a).

**`wait_exit`:** off Windows it returns `true` at once (runner.rs:1270 [R]), so `gate serve stop` on a Mac waits only for the port. It gets a real wait.

### 8a. A stale lock on Windows

A Windows Studio lock reads `<pid>\n<program>\n<computer>\n<guid>\n`. The GUID is the same in every lock, so gate doesn't use it. `copies::lock_state` gives `Held`, `Stale` or `Unsure`:

1. A Studio whose command line names the file: held.
2. A lock gate can't read (empty, not a number, over 4 KB, not a plain file), or one from another computer: unsure.
3. Otherwise the pid decides. No such process, or one that has exited: stale. A running Studio (same program name as `studio_has_file` uses) that started before the lock was written, give or take 2 s: held. Another program, or a Studio that started later: the pid was reused, so stale. A process gate can't open or read: unsure.

`up` deletes a stale lock and refuses on held and unsure, naming the reason. `copy rm` refuses only on held, and deletes an unsure lock as before. Serve start, after the handover and the orphan sweep, clears the stale locks of registered copies it doesn't hold. That cleans up after a serve that was killed hard, whose Studios died with its job. Not checked: whether a later Studio that opens the file through File > Open writes over an old lock.

## 9. `gate test`

No code of its own. The run makes its place, calls `Studios::up`, pushes over HTTP, and the plugin runs Jest in run mode and posts the result; `Studios::down` kills the Studio. It works once a hidden Studio boots, its plugin connects, and run mode works while hidden (M2). If run mode doesn't, M3's RunScript would be a different runner (project in the file before launch, results from an output file) and needs its own design.

Timings to watch: the 45 s boot and 30 s stuck limits depend on the plugin's `task.wait` loops, which App Nap could slow [I, M2].

**Multiplayer tests** start more Studios, and Studio starts those itself. On a Mac gate doesn't end, hide, count or cap them (section 19): it warns once that another Studio runs under the copy. Cleaning up after a multiplayer test is given up for now; close its Studios by hand.

## 10. Module layout

**`mod win` in `runner.rs` isn't moved or edited**, and the pure logic stays where it is. New code goes beside it.

| Where | What |
|---|---|
| `mac/` (new workspace member, crate `gate-mac`) | the whole Mac layer; depends on `libc`, `serde`, `serde_json` and, on macOS, `objc2-app-kit` and `objc2-core-graphics` (both already in Cargo.lock [R]) |
| `mac/src/{record,hide,wire,tree,mem,route}.rs` | pure, compiled on **every** OS: proof rules, hide state machine, holder states and messages, descendant set, free-RAM sum and argument parsing, the launch routes and the refusal of real Studios |
| `mac/src/{sys,hold,job,screen,launch,sweep}.rs` | `cfg(target_os = "macos")`: system calls, the holder, the client, AppKit and CoreGraphics, the one seam that starts a Studio by either route, the record sweep |
| `src/runner/mac.rs` (new) | glue only: `launch`, `adopt`, `StudioJob` and the free functions, in gate's types |
| `src/runner.rs` | `mod mac` on macOS; the stub and the test `off_windows_every_call_says_windows` narrow to neither Windows nor macOS. Plumbing (below). New small functions whose Windows body is today's behaviour: `studio_exe()` (Mac: newest of `/Applications` and `~/Applications/RobloxStudio.app`), `STUDIO_PROCESS` (Mac: `RobloxStudio`, M4), `ended_why()`, `Budget::for_mac()` |
| `src/studios.rs` | calls those; `Config`'s pressure check; the Mac sweep body; the Mac half of `up`'s lock check; the "hidden desktop" wording per OS |
| `src/copies.rs` | the Mac `studio_has_file`; `unix_processes` stays for Linux |
| `src/main.rs` | the hidden `__hold` subcommand (macOS only); the report line for a Studio with no record; the sweep of 3.4 |
| `Cargo.toml` | the member, and `gate-mac` as a macOS-only dependency, so the Windows binary links nothing new |

**Plumbing: where the record goes.** Nothing in today's runner API says which gate home or copy a Studio is for; only `Studios` knows (`self.copies.home`), and in-process tests use a temporary home without changing `HOME` (tests/studios.rs:306 [R]). So, in phase 0:

- `LaunchOptions` gains `record_dir: Option<PathBuf>` and `copy: Option<String>` (its only struct literal is in `LaunchOptions::new`, runner.rs:189 [R]). `Studios::launch` sets them; Windows ignores them.
- `runner::adopt(&Handoff)` stays. A new `runner::adopt_in(&Handoff, record_dir)` is what `Studios` calls; on Windows it calls `adopt`.
- `studio_has_file` takes the home, from `Copies::remove`, its one caller.
- On macOS a launch without a `record_dir` is **refused**. Nothing falls back to `$HOME`, so a test can't write into the person's real `~/.gate`.

`list_processes_named` ignores case on macOS, as on Windows. It takes the name from the process's arguments when its path can't be read. Nothing in `src` calls `kill_pid` on macOS.

`NEEDS_WINDOWS` stays, for Linux. `LaunchOptions.desktop` and the `desktop` JSON key stay, as a label without meaning on a Mac.

**Which binary is the holder:** `current_exe()`. A test that uses the library runs in its own binary, so `runner::set_holder_exe` (hidden from docs, macOS only) lets it name `CARGO_BIN_EXE_gate`.

## 11. Tests and checks

**What the PC can check.** `cargo check --target aarch64-apple-darwin` on gate itself fails on Windows (tried 12-06): a dependency compiles C for the target, and the PC has no `cc`. That is why the Mac layer is its own crate: `gate-mac` has no such dependency, and the PC's stable toolchain already has the Mac target's std [R]. So `cargo check -p gate-mac --target aarch64-apple-darwin` should type-check everything but the glue. **Tried first in phase 1 (12-06), and it works**: rustc 1.97.1 on the PC, with the crate's real dependencies (`libc`, `objc2`, `block2`, `objc2-foundation`, `objc2-app-kit`, `objc2-core-foundation`, `objc2-core-graphics`, all already in Cargo.lock). `cargo clippy -p gate-mac --all-targets --target aarch64-apple-darwin` works the same way; both must keep passing. They check types only: nothing is linked or run, so a symbol macOS doesn't have shows only on the Mac.

**PC, pure (`cargo test -p gate-mac`; the last one `cargo test --lib`)**

- `record::tests::a_kill_needs_pid_start_time_and_user`: each one wrong or unreadable refuses; the executable path plays no part.
- `record::tests::a_dead_main_with_a_living_child_still_kills_the_child`
- `record::tests::an_unreadable_process_keeps_the_record`
- `record::tests::a_record_without_a_pid_authorizes_only_its_key`
- `record::tests::only_the_owning_serve_may_end_a_live_holder`
- `wire::tests::losing_serve_kills_unless_handed_over`: end-of-file alone, exit alone, both.
- `wire::tests::a_handover_nobody_takes_ends_at_its_deadline`
- `wire::tests::a_second_adopter_or_wrong_token_is_refused`
- `wire::tests::take_back_ties_it_to_serve_again`
- `hide::tests::a_shown_studio_is_hidden_at_once`
- `hide::tests::unhidden_off_screen_is_hidden_and_not_counted`
- `hide::tests::one_that_stays_on_screen_is_killed`
- `hide::tests::three_shows_in_a_minute_kill_it_and_two_do_not`
- `tree::tests::a_reparented_child_stays_and_a_reused_pid_goes`
- Boot grace: `hide::tests::while_booting_showing_is_hidden_and_never_killed`, `boot_settles_once_it_has_been_quiet`, `the_kill_rules_start_fresh_when_boot_ends`, `it_looks_fast_for_a_while_after_showing`.
- Route B: `route::tests::launch_services_is_the_default_and_its_rules_follow`, `route::tests::a_studio_that_was_already_running_is_not_ours`, `tree::tests::opened_by_launchd_only_parent_pids_count`, `wire::tests::opened_by_launchd_the_exit_code_is_known_only_for_gates_own_kill`. LaunchServices can't open the fake, so on the Mac route B's rules are tried with it by asking for `Route::Open`: a shell starts it and ends, which leaves launchd as its parent.
- `route::tests::a_real_studio_runs_only_from_gates_copy` (was `a_real_studio_is_refused` until phase 4)
- `mem::tests::free_ram_leaves_out_what_apps_use`
- `mem::tests::arguments_parse_from_procargs2`: spaces in paths, a truncated buffer.
- `runner::tests::mac_budget_follows_ram_and_keeps_the_floor_order`: 8, 16, 32 and 64 GB.

**Mac, with the fake Studio** (`tests/mac_studios.rs`, new; own home and port, 127.0.0.1 only, no window)

- `killing_serve_kills_every_copy_studio` (SIGKILL; the grandchild too)
- `ctrl_c_hangup_and_terminate_kill_every_copy_studio`
- `killing_the_holder_kills_its_studio`
- `killing_both_leaves_it_to_the_next_sweep`
- `a_child_holding_serves_socket_does_not_keep_the_studio_alive`
- `the_next_serve_ends_a_stopped_holder` (SIGSTOP, then SIGKILL of serve)
- `a_holder_killed_before_the_pid_is_written_leaves_nothing` (a test hook stops it there)
- `a_moved_studio_can_still_be_killed` (renames a copy of the fake while it runs)
- `a_copy_command_sweeps_a_dead_holders_studio` (and never takes `copies-serve.lock`)
- `the_sweep_never_kills_a_studio_it_has_no_record_of` (the fake, started by hand on a copy file)
- `a_record_with_another_start_time_kills_nothing`
- `a_handed_over_studio_dies_when_no_serve_comes`
- `studio_inherits_nothing_from_serve` (its open fds: 0 to 2 are `/dev/null`, no others of gate's)
- `a_launch_without_a_record_folder_is_refused`
- `the_memory_cap_stops_a_runaway_studio`
- `a_studio_that_keeps_showing_is_stopped_and_the_next_start_refused`
- `copy_rm_ignores_gates_studios_on_other_copies`
- `a_studio_outside_gates_copy_is_refused` (a made-up `.app` folder and a program named `RobloxStudio`; nothing is spawned or copied; was `a_real_studio_is_refused_until_proven` until phase 4)

The fake has no window and never registers as an app [I], so the showing test uses `GATE_FAKE_SCREEN`, a file the holder reads instead of asking the window server. It is ignored when the executable is inside an `.app`. Only phase 3 proves real hiding.

**Mac, existing tests opened up**

- `tests/studios.rs`: all 13, without their CPU-cap asserts and with a test-side kill in place of `runner::kill_pid`; the stray in `serve_starts_lists_stops_and_takes_copy_studios_down_with_it` must be left alone on a Mac.
- `tests/runner.rs`, which needs its file-wide `cfg(windows)` split and a temporary `record_dir` in `launch_fake`:
  - `wait_and_exit_code`, `free_ram_is_plausible`: as they are.
  - `under_the_cap_memory_is_committed_and_reported`: as it is (`Some(1)` is gate's own kill, section 2).
  - `kill_process_only_touches_its_own_job`: as it is, with the fresh walk of section 2.
  - `orphan_sweep_reads_command_lines_and_skips_held_pids`: the name from `EXE_SUFFIX` in both cases, a `/nowhere/` path.
  - `a_handed_off_job_outlives_its_holder_and_is_adopted_whole`: `adopt_in`; without the CPU-cap and priority-class asserts.
  - The desktop, CPU-cap and commit-cap tests stay Windows-only.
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
| | any of the person's ways into Studio (section 5) lands in gate's, or gate's launch in theirs | real Studios stay refused: rule 3 can't be met. The way out in section 5 needs **Stephen's yes** |
| | at logout the notice comes too late or not at all | real Studios stay refused, unless a hidden Studio quits with no dialog, changes no settings and isn't reopened at login |
| | multiplayer Studios show, or leave the tree | section 9; **Stephen's yes** |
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
| | multiplayer Studios come from launchd | gate can't enforce anything: **Stephen's explicit yes** (section 9) |
| | Studio's environment can't be read | the third gap of 3.4 stays |
| | a footprint that won't fit the Mac | the budget refuses, with numbers; no code change |
| **M5** files | a killed hidden Studio changes nothing the person set | the settings condition is met |
| | it changes something | refused until guarded per key, or **Stephen's yes** |
| | XML settings as on Windows | guard on, with the torn-read rule |
| | a plist | never restored by its bytes; the two rows above decide |
| | no `<file>.lock` | `up` and `remove` on macOS call `studio_has_file` without it, leaving out rule 3 (else any Finder-opened Studio would block every `copy rm`). A copy file the person opened from Finder can then go unnoticed: documented, **Stephen's yes** |
| | log folder | `Config::logs` |

**If M1 says a Studio can't be hidden,** gate keeps refusing real Studios on the Mac with a message that says why, and the skill keeps sending Studio cards to the PC. It doesn't minimize, move windows off-screen or wait for an idle person: each shows something sooner or later. Phases 0 to 2 can still merge: they are safe with refusal on, and fix `wait_exit` and `copy rm`. The next thing to try is a **second macOS account, signed in by fast user switching**: its windows belong to another login session, the closest thing macOS has to a hidden desktop [I]. Serve would stay with the person and a small launcher would run there. It needs a second account, a Roblox sign-in in it, and shared access to the copy files, so it is Stephen's decision and its own spike.

**Extra questions for the spike:**

- **Routing,** with only a hidden copy running: the pinned Dock icon, Spotlight, Finder on RobloxStudio.app, a place opened from the start page, a double-clicked `.rbxl`, a `roblox-studio:` link. Which Studio gets each?
- **Logout:** does `willPowerOffNotification` reach a process with no `NSApplication`, and before Studio is asked to quit; what does a hidden Studio with unsaved changes do; is it reopened at the next login? Needs a logout Stephen agrees to.
- **Multiplayer:** a local server with 2 clients from a hidden Studio: windows, focus, parent pids. Does ordinary Play start processes?
- **Spaces:** does a Studio that unhides while the person is in a full-screen app appear in the on-screen list?
- **Environment:** does `KERN_PROCARGS2` show a running Studio's?
- **Settings:** the comparison of section 8.
- **The rest:** can a plain command-line process hide another app with no prompt; does Studio survive a suspended start; is anything drawn between launch and hidden; does Studio make `<file>.lock` and keep it after SIGKILL; how much RAM has the Mac, and how much is normally free.

## 13. Docs, skill, release

- **With the code:** CLAUDE.md "Copy Studios", docs/agents.md (the record folder, `shown`, null `cpuCapPercent` and `cpuWeight`, the sweep's report), place-copies.md where it says the Mac has no Studio.
- **Only after the live run (phase 3):** README's Windows-only notes, docs/agents.md's "Hidden Studios need Windows", and last of all skill/SKILL.md:362 ("a Mac has none" [R]). That line is what keeps leads from sending cards to the Mac.
- **Release:** gate 1.3.0, protocol unchanged. `scripts/release-mac.sh` needs no change: the holder is inside `gate`. Install notes: hand over first (`gate serve stop --handover`), and replace the binary by rename, since macOS may kill a running program whose file is overwritten [I].

## 14. Phases

| | Who | Files | Done when |
|---|---|---|---|
| **0. Seams** | PC | `src/runner.rs`, `src/studios.rs`, `src/copies.rs` (the new small functions, the plumbing of section 10, the pressure check); the test helper fixes of section 11 | "Windows unchanged" (section 11) passes; macOS still refuses |
| **1. Mac layer, pure and typed** | PC | `mac/`, `Cargo.toml` | the PC tests pass; the cross-check was tried and its result written into section 11 |
| **2. Supervision with the fake** | Mac; the PC re-checks Windows | `src/runner/mac.rs`, `src/runner.rs`, `src/studios.rs`, `src/copies.rs`, `src/main.rs`, `Cargo.toml`, `tests/` | on the Mac, `tests/mac_studios.rs` and the opened tests pass; on the PC, "Windows unchanged". Real Studios still refused |
| **3. Real Studio** | Mac, after the conditions below | lift `MAC_UNPROVEN`; route, names, budget, guard and logs from the answers | live, at a moment Stephen agrees to: up, push, Play, `gate test`, down; `kill -9` of serve; a handover; his own Studio open throughout and untouched; no window or focus change seen |
| **4. Docs and release** | the PC writes and tags, the Mac builds its zips | section 13 | 1.3.0 out; SKILL.md:362 changed |

Phases 0 and 1 touch different files and run in parallel with each other and with the spike. Phase 2 needs both, not the spike. In phase 2 the new sweep is committed before, or with, the process list (section 1).

**Conditions for phase 3**, all of them: M1 (hidden, no focus, routing), M2 (plugin works hidden), M4 (processes), M5 (the person's settings survive a killed copy), the logout answer, the multiplayer answer, and every yes of Stephen's that those answers call for.

## 15. Not in this design

- Linux: still `NEEDS_WINDOWS`.
- Keeping the Mac awake while agents work.
- Studio MCP's `screen_capture` of a hidden Mac copy: unknown, and gate doesn't need it.

## 16. Phases 0 and 1 built

Branch `mac-studio`. On Windows, clippy of the workspace, the 33 `gate-mac` tests and the six "Windows unchanged" tests pass; `gate-mac` type-checks for macOS. Nothing has been compiled whole, linked or run on a Mac: `src/runner.rs`, `tests/common` and the opened test files there least of all. On macOS gate depends on `gate-mac` but calls none of it: the stub in `runner.rs` still answers everything with `NEEDS_WINDOWS`.

### What phase 2 must do, on a Mac

Rules: no real Studio, no window, no focus change; tests keep their own home and port, on 127.0.0.1; `mod win` isn't edited; real Studios stay refused (`route::check`, already in `job::launch` and in the holder). Work in a logged-in desktop session, not over SSH: the holder refuses to start without one, for the fake too.

In this order, each a commit that builds:

1. **Build as it is.** `cargo build -p gate-mac`, `cargo test -p gate-mac --lib`, `cargo clippy --all-targets`. First chance for a symbol that doesn't link. `cargo build --example gate-fake-studio` before any `--test` run.
2. **`gate __hold`** (`src/main.rs`): a hidden subcommand, macOS only, handled before anything else starts a thread or prints: `std::process::exit(gate_mac::hold::run(env!("CARGO_PKG_VERSION")))`. Everything it needs comes over stdin.
3. **`src/runner/mac.rs`**, with the table below; `#[cfg(target_os = "macos")] mod mac` and its `pub use` in `runner.rs`; the stub, its `pub use` and the test `off_windows_every_call_says_windows` narrow to neither Windows nor macOS. `list_processes_named` and `pids_named` **keep returning an error** here. That test's message check has a Mac twin: a launch with no `record_dir` is refused.
4. **The sweep** (`Studios::sweep`, a macOS body): `gate_mac::sweep::sweep(&record_dir(home), Sweeper::Serve, &keys)`, `keys` = `StudioJob::key()` of every held job. Each `Swept` becomes `{pid, file, gateCopy: true, onScreen: false, killed, note}`; then every Studio from `sys::list_named` naming a `gate-*.rbxl` that is neither held nor just killed is added with `killed: false` and "gate has no record of starting it; close it by hand". It never calls `kill_pid` or `has_window_on_this_desktop`. `start_studios` (`main.rs`) prints `note`. The sweep of 3.4: `Sweeper::Cli`, no keys, at the start of `gate studio`, `gate copy` and `gate test`.
5. **Then the process list** (with 4 or after it, never before: section 1). `adopt_handover` needs it: while it errors, every copy is refused as "isn't a Studio on ... any more".
6. **The small ones:** the per-OS bodies in `runner.rs` (below); `copies::studio_has_file` (section 8's four rules; records through `gate_mac::record::all`, `sys::list_named`, whose arguments are empty when they can't be read: in use); `up`'s lock check asks it too; "hidden desktop" wording per OS (`studios.rs`: the two boot-timeout texts and the stuck one; `main.rs`: `StudioCmd::Up`); `shown` in `gate copy list` and a warning event when it rises; two kills for showing refuse further starts until serve restarts (a job was killed for showing when its `ended_why` equals `wire::Why::Shown.text()`).
7. **Tests** (below), then section 13's "with the code" docs, then the PC re-runs "Windows unchanged".

### The glue, call by call

`StudioJob` on macOS is `{ job: gate_mac::job::Job, desktop: String }`; dropping it ends the Studio, so it needs no `Drop` of its own. `MB` is 1024 * 1024.

| `runner` | from `gate_mac` |
|---|---|
| `launch(&opts)` | `job::launch(&Launch {...})`: `exe`, `cwd`, `record_dir`, `copy`, `file` straight from `opts`; `args` each by `OsString::into_string` (an error, not a lossy one); `memory_cap_mb` = `process_memory_cap_mb`; `route: None`; `version` = gate's `CARGO_PKG_VERSION`; `holder` = `set_holder_exe`'s path, else `current_exe()`. `cpu_cap_percent` is ignored |
| `adopt_in(h, dir)` | `job::adopt(dir, Id { pid: h.pid, created: h.created })`, `desktop` from `h` |
| `adopt(h)` | an error: a Mac Studio can only be found through its record folder |
| `pid`, `is_alive`, `exit_code`, `exit_time`, `wait`, `kill`, `kill_process` | the same names, the same types. Route B: `exit_code` and `wait` are `None` for a Studio that ended by itself |
| `processes`, `cpu_time` | the same, in `Ok`. `processes` is as of the holder's last look, up to 500 ms old; `cpu_time` leaves out processes that ended |
| `memory` | each `(pid, bytes)` as `ProcessMemory` with both numbers = `bytes`, in `Ok` |
| `process_memory(pid)` | `sys::footprint(pid)`, the same way |
| `set_cpu_cap`, `set_cpu_weight`, `set_cpu_limit`, `cpu_cap_percent`, `cpu_weight` | `Ok(())`, `Ok(None)` |
| `hand_off` | `job.hand_off()`, then `Handoff { pid, created: job.created(), job_handle: 0, desktop }` |
| `take_back(&Handoff)` | `job.take_back()` |
| `ended_why(&job)` | `job.ended_why()` |
| `free_ram_mb`, `total_ram_mb` | `sys::free_ram_bytes()` and `sys::total_ram_bytes()` / `MB` |
| `memory_pressure` | `!sys::pressure_normal()` |
| `wait_exit(pid, t)` | `sys::wait_exit(pid, t)` |
| `pids_named` | `sys::pids_named` |
| `list_processes_named` | `sys::list_named`; the arguments joined with spaces, unquoted (`gate_place_file` and `names_file_under` only search the text); leave out those with none |
| `priority_class`, `current_desktop_name`, `kill_pid` | an error (nothing in `src` calls them on macOS) |
| `has_window_on_this_desktop` | `true`, so that nothing that asks ever kills |

### Tests

- **Hooks**, all ignored for a program inside an `.app`: `GATE_FAKE_SCREEN` (a file of the words `screen`, `front`, `unhidden`), `GATE_HOLD_STOP` (the holder stops right before the pid is written), `GATE_HOLD_ROUTE` (`exec` or `open`: the fake by route A, its default, or by route B's rules, a shell that exits so that launchd is the parent). `GATE_HOLD_HANDOVER_SECS` shortens the 10 minutes. Set them on the serve that the test starts; the holder inherits them.
- **Both routes:** `tests/mac_studios.rs` (section 11, to be written) runs each supervision test under `exec` and `open`. Under `open` the fake inherits ignored TERM, HUP, INT and QUIT, so a test ends it with SIGKILL, and its own exit code is unknown.
- **Open the existing tests** one at a time: `#[cfg(windows)]` becomes `#[cfg(any(windows, target_os = "macos"))]`, for the lists in section 11. To change there, on macOS only: every `cpuCapPercent` and CPU-cap assert (null there); `priority_class`; `serve_starts_lists_stops_...` (its stray in `copies/old` is left alone and reported, not killed); `studio_up_wait_says_it_waits_for_memory` (`hardFloorMb` is 4096 only from 64 GB up). In-process tests (`tests/runner.rs`, part of `tests/studios.rs`) call `runner::set_holder_exe(env!("CARGO_BIN_EXE_gate"))` first.
- **The boot grace delays a kill for showing** by 20 to 60 s of real time; `a_studio_that_keeps_showing_...` waits that out (write the fake screen only after 20 s; before that a show is never a kill).
- **Put the answer into this document** where the crate's authors couldn't know: suspended spawn and SIGCONT; `waitid` with `WNOWAIT` (`CLD_EXITED` is written out as 1 in `hold.rs`); zombies reading as gone; kqueue seeing an ignored SIGTERM; `other_user` for other users' pids; the two `sysctl` names; `host_statistics64`'s numbers against Activity Monitor; what 10 ms looks cost in CPU.

**Done when** section 14's phase 2 row holds. Not part of it: lifting `MAC_UNPROVEN`, section 9's kill of extra Studios, and route B through NSWorkspace, which can't be reached while `.app` paths are refused.

## 17. Phase 2 built (12-06, on a Mac)

Branch `mac-studio-phase2`; macOS 27.2, Apple silicon. gate on a Mac now uses `gate-mac`, for the fake Studio only.

**What differs from the design**

- A serve that can't get `studios-sweep.lock` within 10 s sweeps anyway: it sweeps only once, and each record has its own lock. Only a command skips.
- The refusal after two kills for showing comes before the RAM and slot checks, so it never says `retry`.
- `a_real_studio_is_refused_until_proven` is written already (a made-up `.app`, a program named `RobloxStudio`, and a link to each). Phase 4 turned it into `a_studio_outside_gates_copy_is_refused`.
- `a_child_holding_serves_socket_...` talks to a holder directly, with a `sleep` standing for serve and the test keeping the socket open.

**What the crate's authors couldn't know**

- A suspended spawn and SIGCONT work, as does `waitid` with `WNOWAIT` (exit codes 0 and 1 come through). A zombie reads as gone.
- kqueue sees a SIGTERM that the holder ignores. The test ends a holder that way.
- Another user's pid (launchd) reads as that user with no start time, so it is never proven ours. No pid of 546 was unreadable.
- Both `sysctl` names answer. Free RAM read 55,821 MB of 131,072 with pressure normal; it wasn't compared with Activity Monitor.
- Listing this user's processes takes 0.6 ms, by name 1 to 2 ms, with their environments 4.5 ms.
- A holder uses about 1% of one core while it looks every 10 ms, 0.4% after that, and 14 MB. That is with a fake that has no window.
- The first holder run moved no focus and left no entry in the list of running apps.
- **macOS kills a program it hasn't seen before if its file is moved or deleted right after the start** (SIGKILL). Running it once first, or waiting 2 s, avoids it.

**Not proven**: everything about a real Studio. Besides section 14's conditions: logout, and a full handover between two gate versions.

## 18. Leftovers of phase 2 (12-07)

**Windows that show.** The warning and `gate copy list` tell shows while Studio starts (the holder's boot grace, 20 to 60 s) from later ones. Both are still warnings, and hiding is unchanged: whether a flash at startup is acceptable is Stephen's decision.

**The lock left behind.** Studio makes `<file>.lock` and doesn't remove it when killed (seen with a real Studio, section 0), and gate always kills. Serve's `stop` removed it, but nothing did when the Studio ended without it: serve killed, a handover nobody took, or the holder dead too. Now whoever sees the Studio dead removes it (`gate_mac::file_lock`): its holder, a sweep or serve. `studio up` removes one left over, as from a power cut.

It stays if anything may hold it: another record's living Studio on the file, a command line naming the file, or a process with the lock or the file open (`proc_listpidspath`, about 50 ms each). On macOS that now also goes for `stop`, which removed it unasked.

**A real Studio** keeps `<file>.lock` open and not the place file (R2, 12-07), so the open lock is what shows that the file is in use. While a Studio that names no place runs, `up` still refuses a leftover lock (`studio_has_file`).

## 19. The person's Studio under a hidden one (12-07)

**What R2 found** (real Studio, one run each): with a hidden copy running and no other Studio, `open -g second.rbxl` went to the copy, which started a Studio for that file as its own child (`-parentPid <copy>`), and the copy came out of hiding. `open -g -a RobloxStudio` started nothing. So a Studio under a copy may be the person's, with unsaved work.

**The rule:** only with proof is a Studio child gate's, and for now none has it. `tree.rs` leaves every other Studio, and everything below it, out of the tree: no kill, no cap, no memory count, no hiding. Gate warns once per copy and serve.

- **What is a Studio:** the program's name starts with `RobloxStudio`, or is the copy's own program's (the fake). One just forked still has its parent's, and one that can't be read is unknown: neither is gate's until a later look says otherwise. It is asked again right before a child is killed or hidden.
- **The process group is no proof:** in R2 we took the person's Studio to share the copy's group, but in the 12-08 test (one run) it had its own. Either way it is neither listed nor signalled any more.
- **Nor is `GATE_STUDIO_KEY`,** inherited too. A record without a pid now means only a Studio that has the key, names the record's file, has no Studio for a parent and wasn't given `-parentPid`. Two such: gate kills neither.
- **Old records** (no `exe`) lose their children, and only those that still hang under the living Studio come back. Old holders (wire version 1) aren't adopted: the sweep ends the holder and then judges by these rules.

**The price:** multiplayer tests aren't cleaned up, and a helper whose Studio dies within half a second of starting it is left running.

**Answered 12-08** (section 20): the person's Studio outlives the copy, and an unmodified copy of the app at another path keeps their opens away. Real Studios stay refused.

## 20. gate's own copy of the Studio app (12-08)

**Test 1, the person's Studio when the copy dies** (real Studio, one run, main 0f35d6f, no gate):
- With a hidden copy running (`--background --task EditFile --localPlaceFile`), `open -g second.rbxl` landed as its child (`-parentPid <copy> -parentSessionGuid …`).
- The child had **its own process group**, not the copy's.
- An unsaved edit was made in it through Studio MCP, then the copy was killed with SIGKILL, as `finish` does.
- The child **lived**: it was reparented to launchd, Studio MCP still answered with the edit in place, a new edit worked, and there was no quit within 70 s.
- So killing a copy costs the person nothing. Only gate killing the child would, and section 19 stops that.
- The killed copy's `<file>.lock` stays after the SIGKILL (`file_lock.rs`).

**Test 2, an unmodified copy of the app** (real Studio, one run, no other Studio open):
- `/Applications/RobloxStudio.app` was copied with `ditto` (`codesign -v` passes).
- A hidden Studio launched from the copy's program **registered the copy** with Launch Services. The default app and the app list for `.rbxl`, `.rbxlx` and `com.roblox.robloxstudio-document` stayed `/Applications` only.
- `open -g second.rbxl` (the default app, as a double-click) started a new `/Applications` Studio: no `-parentPid`, parent launchd. The copy got nothing.
- `lsregister -u` and deleting the copy left the defaults as before.
- Not tried: with the person's Studio already running, or `open -a <copy>`.

**What gate does** (`app_copy.rs`, first built with fakes only while real Studios were refused; since phase 4 a bundle that isn't Studio is refused before anything is copied, and `route::check` lets a Studio run only from a copy, section 21):
- **One copy per Studio version:** `~/.gate/studio-apps/<CFBundleShortVersionString>/RobloxStudio.app`. It is made with `ditto` into `.new-<version>`, checked with `codesign -v`, its version is read again (Studio may update mid-copy), and then it is renamed into place, all under `studio-apps/lock`.
- **gate's notes** (`copy.json`: version, source, guard, the defaults before) sit beside the copy, never in it. Nothing inside a copy is changed.
- **The guard:**
  - (Since section 22: before every launch, and only a copy that became the default is refused.) Before every launch from a copy not yet checked, gate asks who opens `.rbxl`, `.rbxlx` (empty probe files in `studio-apps/probe`: macOS answers only for a file that exists) and `com.roblox.robloxstudio-document`. The first answer is kept as the baseline. A copy that is already one of their apps (registered late by an earlier launch) is refused right there, before anything starts.
  - After the launch, gate waits up to 30 s for the copy to be registered (since gate#17: an app running from the copy has checked in, by `lsappinfo` and path, then a 1 s settle; Launch Services' by-id lookup answers only `/Applications`, and the copy and the original share a bundle id), then reads the handlers again.
  - **The copy is a default or among the apps** for one of them: it is unregistered (`lsregister -u`), the Studio started from it is killed, its app is deleted, and `copy.json` keeps `refused` with the reason. Every later launch of that version is refused with it, until the folder is deleted.
  - If the defaults still differ from before after unregistering, the error says so. gate never writes handler settings.
  - A check that finds the copy already refused by another launch fails too, so that Studio is killed. A refusal is never undone.
  - **Not registered within 30 s:** the copy stays unchecked and is checked at the next launch.
  - **Registered and clean:** `clean`, and the copy isn't checked again.
- **Old versions:**
  - Removed at the next launch once no living process runs a program inside them, no record names them (unreadable = in use), and it is more than 10 minutes since a launch was handed them (`handed` in `copy.json`: until its holder writes the record, nothing else shows a copy in use).
  - Unregistered first if Launch Services has them.
  - Half-made `.new-*` folders are removed too.
- **The tree fix stays the safety net:** any other Studio under a copy is still left alone (section 19).
- **Open for phase 3:**
  - Whether Studio's own updater touches a copy it was started from.
  - The guard's 30 s wait on a copy's first launch.
  - Whether the startup flash can be prevented.

**Tests:**
- `app_copy::tests` (fakes): a copy made once and reused; a new copy on a version change, the old one removed only once unused; one never registered deleted without `lsregister`; refused for good when it takes `.rbxl`; a launch whose copy another launch refused fails too; a copy that took `.rbxl` since its last launch refused before the next one; the error when the defaults don't come back; an unregistered copy checked at the next launch; a bad signature or a mid-copy update leaving nothing.
- `app_copy::real::tests` (Mac):
  - Launch Services is only read.
  - A fake bundle (a folder not named `.app` holding a copy of `sleep`, signed ad hoc, under a unique bundle id, so never registered) goes through real `ditto`, `codesign` and reuse, and is replaced while a process runs from the old copy.
- `tests/mac_studios.rs` `a_studio_outside_gates_copy_is_refused` checks that nothing is copied.
- No test runs `lsregister`, opens a bundle or touches `/Applications`.

## 21. Phase 3: real Studios through gate (12-08), and phase 4

Each run below took place while Stephen was away from the Mac (no input for 10+ minutes) and his Studio was closed. A watcher stood ready to end the branch gate and every test Studio if input returned; it never fired. Places were throwaway files and local copies of the blank test template (no download, no keychain). The branch lifted `MAC_UNPROVEN` and moved gate's home to a scratch folder; `HOME` stayed, so Studio kept Stephen's sign-in.

**1. The startup flash can't be prevented** with launch options that leave drawing alone (window samples every 5 ms, 3 runs each):
- Direct start: 0.28, 0.19, 0.18 s on screen in short bursts, behind the front app; focus never moved.
- Route B with `hides = true`, `activates = false`: 0.18, 0.12, 0.27 s. Studio registers as not hidden either way.
- `QT_QPA_PLATFORM=offscreen` showed nothing but crashed Studio 5.6 s in, during sign-in. Dropped, as is anything else that changes how Studio draws or signs in.

**The crash dialog is a known cost.** A crashed hidden Studio makes macOS show its "RobloxStudio quit unexpectedly" dialog (UserNotificationCenter, not Studio), which gate can't hide or close. The same happens to the person's own Studio when it crashes; gate's kills (SIGKILL) show none. Since phase 4 the warning for a copy whose Studio exited by itself with a crash signal, or an unknown code, says the dialog is that copy's (`runner::crash_note`). Turning the dialog off is a system setting (`com.apple.CrashReporter DialogType`), Stephen's to decide; gate doesn't touch it.

**2. `studio up`, a push, `studio down`, `gate test`:**
- The copy is made under gate's home and Studio runs from it. The plugin connected and the copy went `up`; a push applied in 0.3 s. The window showed once while starting, never after.
- `studio down` left no Studio, lock or record, and no crash dialog.
- `gate test` (one Luau spec, Jest mapped from a local `node_modules`) passed in 4.8 s: boot 2.5 s, push of 512 ops 0.7 s, run 1.1 s. The test place was deleted.
- **A bug it found** (fixed in gate#17): Launch Services' by-id lookup answers only the preferred copy, `/Applications`, so the guard never saw gate's copy registered. Every launch waited 30 s and no copy became `clean`. A copy now counts as registered once an app running from it has checked in (`lsappinfo`). After the fix, `studio up` took 1.6 s and the copy went `clean`.

**3. With the person's Studio already running** (an `/Applications` Studio opened on a throwaway file): with a copy `up`, a file opened the default way went to the person's Studio, which started it as its own child. gate's copy got nothing.

**4. `open -a <gate's copy> file`:** the running copy took the file and started a Studio for it as its child, as R2 found for `/Applications`. gate warned once ("its Studio started another one"), never touched it, and `studio down` stopped only the copy. The copy came out of hiding once more (`shown` 2) and was hidden again. Only someone who picks gate's copy by hand reaches it; section 19 covers that.

**5. The updater:** after seven Studios ran from it, the copy passed `codesign -v --deep --strict`, and a content hash over all its files equalled `/Applications/RobloxStudio.app`'s. No Studio update was available, so a real version change wasn't seen.

**After every run** the apps for `.rbxl`, `.rbxlx` and `com.roblox.robloxstudio-document` matched the baseline, and the copies were unregistered and deleted at the end. Studio's own recent-files list keeps the scratch places' names: Studio writes it, and gate doesn't edit Studio's settings.

**Phase 4 (main):**
- `route::check` lets a real Studio run only from gate's copy (`is_gate_copy`). Before copying, the glue refuses a bundle that isn't Studio (`app_copy::check_studio`, bundle id `com.Roblox.RobloxStudio`) and an exe that already is in a copy.
- The crash note above.
- `docs/agents.md`, `README.md` and the skill say hidden Studios run on a Mac, with the flash and the crash dialog as one line each.

**Still untested:**
- A Studio update while a copy exists (the new copy, the old one's removal, the updater and a running copy).
- Multiplayer tests from a copy: their extra Studios are other Studios under it, left alone, so not cleaned up (section 19).
- Logout, restart or shutdown with copies running.
- A handover (`gate serve stop --handover`) across a Studio version change.

## 22. A copy in a real home is listed for place files (12-08)

The first `studio up` in a real `~/.gate` (gate 1.3.0) was refused: the copy had become "an app for .rbxl, .rbxlx". This replaces what section 20 says about a copy that is merely listed.

| Copy in | In Launch Services | Listed for `.rbxl`, `.rbxlx` | Default |
|---|---|---|---|
| a folder in the home (`~/.gate...`) | yes, once Studio checks in | yes, within a second of that | `/Applications` before, during and after |
| `/private/tmp` (every run of phases 3 and 4) | yes | never | `/Applications` |

- **Listed is harmless.** With the copy running and listed, `open -g` on a place file started a Studio from `/Applications`. So gate refuses a copy only when it becomes the **default**. A listed one gets one line in serve's log. `copy.json` keeps the answers before and after.
- **A process can go on getting its old answer.** The probe's own process never saw the copy listed, while a new process did at once. The guard asked in serve's process, so it could have missed a real takeover. gate now asks in a new process (`gate __handlers`), before every launch as well as after a copy's first.
- **The crash:** the refusal deleted the app while its Studio ran, and Studio died of SIGTRAP. Now the copy is only unregistered at once (harmless to a running Studio), its Studio is ended before anything is deleted, and an app a Studio still runs from is never deleted: the next launch that finds it unused does that.
- **The entry left in `lsregister -dump`:** stale, its folder gone. In the probe `-u` worked on a running Studio and the entry stayed away for 14 s, so what brought it back at 13:03 isn't known; the crash is the likely cause. gate now reads the dump after `-u` and says so if the copy is still there. `-u` fails with -10814 on a bundle that isn't registered; that counts as done.
- **1.3.0's refusals** (no `after` in `copy.json`) are no verdict: once nothing runs from the copy, the next launch makes it again.
- **The check fails closed:** a copy found taken is unregistered before anything that can fail, and if the check itself fails after a launch, the Studio is ended and the copy unregistered.

**A kill can sign the person out, so kills wait.** At 13:03:38 a hidden Studio renewed its sign-in and saved the new refresh token; it crashed 1.4 s later. The next Studio to renew got `invalid_grant: Token has been revoked` and deleted the sign-in, the person's own Studio included. Studio keeps its tokens as cookies, and macOS writes those late: in a throwaway program a cookie set 2 s or less before a SIGKILL was lost every time (11 runs), 3 s or more before it was kept (3 runs). That Studio's own token was lost this way fits, but isn't proven.

- Before a kill gate chooses (`studio down`, the end of `gate test`, memory, a refused copy, a window that won't hide, serve or its holder ending, a sweep), a Studio gets 5 s since its log last says it saved a refresh token, and 10 s since it started (`mac/src/sign_in.rs`). Never more than 15 s in all, so that a token saved near the end of the 10 s gets its 5. The log is the one that process has open; without it only the 10 s since the start count.
- A start that hasn't run yet, and a logout, don't wait.
- **Known costs:** a stop can take up to 15 s longer. A crash, a force quit, a logout, or a power cut right after a renewal can still sign the person out, and so can a kill in the moment between Roblox renewing a token and Studio logging that it saved it. If the holder dies, nothing hides the Studio's window while it waits.

## 23. Studios start one at a time (12-08)

At 15:57:38 two cards started hidden Studios in the same second (gate 1.3.1). The first renewed the saved sign-in and saved the new token at 39.85. The second's request, made with the old token, got `invalid_grant: Token has been revoked` at 40.08, and it deleted the sign-in every Studio on the Mac shares. The automatic boot retry then found no sign-in and met the login dialog.

- **Studio renews only as it starts**, if the token has run out. In the logs kept, the only saves were in the first 2 s, but for one when the person signed in; two Studios that ran 36 and 8 hours, overlapping, never saved again. So taking turns to start is enough; running together is safe.
- **The rule** (`sign_in::starting`): no Studio starts while another one on the Mac, gate's or the person's, may be signing in. That is until its log says `Authenticated : YES` or shows the login dialog, at most 30 s from its start, and 5 s after it saves a token. `studio up` then answers 409 `waitingFor: "sign-in"`; the command and `gate test` wait for that without `--wait`, up to 2 minutes. A boot retry waits too.
- **A booting Studio at the login dialog** is stopped at the next watchdog pass, saying Studio is signed out, and isn't retried. (Windows since 12-13 does the same and also remembers it, see "Signed out" in [place-copies.md](place-copies.md). Not on the Mac yet: that memory, and the newer sign-in page's `[FLog::QuickSignInUtil]` lines, which Studio 0.750 logs on the PC instead of `LoginDialog`.)
- **Known costs:** gate can't hold back a person who opens Studio while a hidden one signs in, nor Studio's own multiplayer tests. Two gate serves with different homes can pick the same instant. A first start of a Studio slower than 30 s to sign in no longer holds up the next.
- **Windows** has the same rule since 1.13.3, read from the logs of all Studios that started lately: "Starts and the sign-in" in [place-copies.md](place-copies.md).

## 24. A spec that doesn't yield (12-08)

`gate test` runs Jest inside the Gate plugin. A spec that ran over 10 s without yielding made Studio show its own box, "user_Gate.lua is not responding". A hidden Studio's box can't be hidden. Section 5's boot grace covered it for up to 45 s, then the Studio was stopped as one that won't stay hidden; two of those refused every start until serve was restarted.

- **The box:** while a Studio shows, its holder reads that Studio's log once a second. With the box open it is stopped at once, saying that a script didn't yield. That doesn't count towards the refusal.
- **The boot grace** no longer covers a window that stays: on the screen for 5 s without a break (200 ms), in spite of being hidden at every look, it is stopped while it boots too.

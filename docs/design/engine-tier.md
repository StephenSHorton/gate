# `gate test --tier engine`: specs in r-engine, no Studio

Status: built on branch `engine-tier` (fakes, plus one live run of the real r-engine 0.32.0 on a
scratch fixture: see "Built" at the end). Deviations from this design are listed there. Routing
updated to the whole-suite parity on branch `engine-routing` (fakes only): see "Whole-suite parity
routing" at the end, which wins where it and the sections above disagree.

r-engine is a separate local Roblox engine emulator (Anime-Vanguards/r-engine, v0.32.0). It runs
a Rojo project's Luau headless with Roblox's services, without Studio. This tier runs a project's
Jest specs in it, one fresh DataModel per spec file, on parallel workers, and needs no
`gate serve`.

- **Studio stays the check before landing.** Results from r-engine are inner-loop feedback only
  (shared-studios.md, "Rule for any cheaper tier").
- **Some files are routed to Studio.** The evidence below says which ones r-engine can't be
  trusted for. Those files are reported as routed, and they run in a normal Studio `gate test`
  only when asked for.

## Evidence

All of it is in `~/.gate/research/shared-studios/spikes/rengine/`.

**`report.md` (spike 2)**
- Gateway's base suite at f63abaf0 ran under r-engine: 1031 spec files and 9912 tests. 97.3 %
  passed, 1.3 % failed and 1.4 % were Blocked ("X is not emulated").
- The whole suite took 622 s of wall time with 4 workers.
- Per file: a median of 1.9 s, against 35 s for a Studio `gate test`.
- One worker peaked at 285 MB and 0.94 cores (1.03 over about 1 s windows).
- Four workers in one process peaked at 631 MB, about 2 cores on average.
- Scaling is sublinear: per-file time grew 1.6-2x going from 1 to 4 workers.

**`check.md`**
- The counts and costs reproduce.
- The parity sample that `report.md` used is not informative.
- It names two structural risks: virtual time and per-file isolation.

**`studio/parity.md`** (whole suite; the first, server-roots-only version is kept at its end)
- Studio and r-engine ran **every root** at the same commit: 1031 files, 9912 joined tests (the 7
  files that failed to load in a shared Studio DataModel taken from their runs alone).
- **Without routing:** 2.6 % of tests disagree, under the 5 % KILL bar for the whole suite
  (ServerScriptService/TS alone 11.3 %, from Blocked tests).
- **r-engine passed and Studio failed on 2 of 9912** (the risky direction): `ways/bake.spec`
  (fails alone too; inferred: the game's own server boot runs beside Jest in Studio and not in
  r-engine, so a too-broad spec assertion sees its world) and `move/mover.spec` (failed once in a
  chunk, passed 56/56 alone: Studio flake or order).
- **r-engine non-passes mostly pass in Studio:** 124 of 129 fails and 133 of 135 Blocked. The other
  7 fail in Studio too.
- **Client roots had 0 risky cases.** StarterPlayerScripts' 57 disagreements are all r-engine
  failing where Studio passes (client specs run as `--run-context server`).
- **Virtual time caused no false passes.** `summary.frames > 60` caught every physics and
  movement, virtual-time and terrain spec; with it and Blocked/unemulated routing 0.61 % disagree.
- **Isolation explains the Blink load errors** (`An instance of blink is already running`: 7 files
  in one Studio DataModel, 64/64 pass alone), not `bake`.

**Probes for this design** (scratch fixture, `hearth run --`, `R_INTERFACE_STATE_DIR` in scratch;
no window, no sound, no listener, no `r-engine.exe` left running):

| Probe | Result |
|---|---|
| `r-engine --version` | `r-engine 0.32.0`, exit 0 |
| `run --batch -` with each job's `"harness"` given as text | Works: no harness file on disk. The stdin JSON is the whole job list. |
| `--identity 5 --load-string` | `loadstring` works in the harness |
| A test calling `BasePart:UnionAsync` with `--unemulated error` | Raises `<script>:<line>: BasePart.UnionAsync is not emulated`, which `pcall` catches. The summary has `unemulated: [{member, count, first}]` and an output line of kind `missing`. |
| Harness error | Job `code` 1, `summary.status` `error`, `failure` set |
| Unknown job argument | Job `code` 1, `"error"` set, no summary. The other jobs still run. |
| Busy loop, `--script-timeout 0 --max-wall-seconds 3` | Job `code` 124 after 3.0 s of real time. Its siblings are unaffected. |
| Busy loop, `--script-timeout 1` | `code` 126 after 12 s of real time. The script timeout counts the work clock, so it is no real-time bound. |
| Harness that yields forever, `--seconds 600` | Ends in 0.18 s, `code` 0, `status` `yielded`, no result line. `--seconds` is virtual time. |
| Harness that returns without `@done` | `code` 0, `status` `ok`, no result line |
| `os.clock()` busy-wait of 3 s | Takes 0.6 s of real time: `os.clock` is r-engine's work clock |
| Project file with a `"gate": {...}` key | Mounts fine. r-engine ignores the key. |
| stderr | One `r-engine: run <status>; ...` line per job as it ends (no job id). Only stdout's single `{"results": [...]}` line comes at the end. |

A real Jest run through gate's own runner hasn't been probed yet. The spike's harness ran Jest the
same way over the whole Gateway and toolbox suites. The first implementation step repeats that on
a scratch fixture (see Tests).

## CLI

    gate test [paths...] [-t <regex>] [--project <file>] --tier engine|auto|studio
              [--workers <n>] [--file-timeout <s>] [--then-studio]
              [--timeout 300] [--wait] [--copy [<id>]] [--sound] [--force] [--json] [--port]

- **`--tier studio`** (the default) is today's `gate test`, unchanged.
- **`--tier engine`** runs the selected spec files in r-engine and reports the files it can't
  trust as routed. It makes **no request to serve's port** unless `--then-studio` is given. So it
  works the same whether serve is up or down, and a live serve is never touched.
- **`--tier engine --then-studio`** then runs the routed files in one normal Studio `gate test`
  (through serve's queue and budget, honouring `--wait`, `--timeout`, `--sound`, `--force` and
  `--copy`) and merges the results.
  - If serve can't be reached, that is an error: exit 1, with the engine results still in the
    output.
- **`--tier auto`** works like `--then-studio`, but a missing serve isn't an error. If
  `GET /gate/status` answers, the routed files go to Studio. If not, they are reported as
  `notRun`, with one line on what to run.
  - It is meant for scripts that want "as much as can run here".

**Why Studio follow-up is opt-in rather than the default when serve is up:**
- A test Studio costs about 5 GB of RAM, a boot and a place in serve's queue.
- The engine tier's whole point is an inner loop that costs about 300 MB and seconds.
- Starting a Studio silently whenever a file touches `UnionAsync` would bring the Studio cost
  back on most runs. Gateway's gymBuilders specs alone are 23 of 1031 files.
- The agent sees the routed list and decides: fix the inner loop now and route later, or ask for
  `--then-studio`.
- Plain `gate test` before landing runs everything in Studio anyway.

**Flags only the engine tier takes:**
- `--workers <n>`: r-engine worker threads. Default: see "Workers". 1 to 16.
- `--file-timeout <s>`: real seconds per spec file, passed as `--max-wall-seconds`. Default 120.
  The spike's slowest file took 94 s with 4 workers.
- **What `--timeout` covers.** It keeps its meaning: it bounds the Studio run, and so only the
  follow-up. The engine run's bound is derived (see "Timeouts").

**Combinations that are refused (exit 1, before anything runs):**
- `--workers`, `--file-timeout` or `--then-studio` without `--tier engine|auto`.
- `--then-studio` with `--tier auto`, which already includes it.
- `--copy` with `--tier engine` and no `--then-studio`. There is nothing for the copy to do, so
  the flag must not be silently ignored.

`gate engine install` and `gate engine status` are described in "Finding and installing
r-engine".

## Which files run, and the file list

Today's `testrun::filter` returns Jest regexes plus roots. The engine tier needs the files
themselves, so a new pure `testrun::spec_files(d, cwd, paths) -> Result<Vec<Spec>, String>` walks
the same specs `filter` walks and keeps, for each:

- `instance`: its instance path, `ServerScriptService/common/move/climb-start.spec`;
- `root`: its test root, `ServerScriptService/common`;
- `file`: its Jest path, `common/move/climb-start.spec`. This is the JSON `file` value, as
  today.
- `source`: the built file relative to the project file's folder,
  `out/common/src/server/move/climb-start.spec.luau`;
- `pattern`: the exact pattern `filter` already builds, `(^|/)move/climb-start\.spec$` relative
  to its root.

**How path arguments pick specs**
- A spec file, or a folder of them (in `src/` or `out/`), selects exactly those specs, as in
  `filter`.
- **A raw regex argument** (not an existing path) is matched in gate against each spec's Jest
  path, as Jest matches `testPathPattern`. This needs the `regex` crate. It is already compiled
  transitively through `globset`, and its MIT/Apache licence is listed in `about.toml`.
- A pattern that Rust's regex syntax refuses gets exit 1, with "give a spec path instead".
- Without paths, every spec is selected.
- `-t` goes into every job as `testNamePattern`.

## Routing: when a file's r-engine results aren't trusted

A file is **routed** when any of the reasons below holds. Its r-engine results aren't trusted:
with a Studio verdict that verdict counts instead. With none, a file routed for an r-engine
non-pass (`engineFail`, `engineError`, `noResult`) counts as an **unconfirmed** failure (see
"Whole-suite parity routing"); any other routed file's tests don't count. The output keeps them
under that file for diagnosis.

| Reason | Decided | Source |
|---|---|---|
| `studioOnly` | before running: the file never reaches r-engine | a project glob matches |
| `tagged` | before running: never reaches r-engine | the compiled spec carries the tag |
| `blocked` | after: a test's failure message, or the suite error, contains `is not emulated` | first parity (parity.md) |
| `unemulated` | after: the job's `summary.unemulated` is non-empty. This catches a `pcall` that hid the error: 64 hidden passes and 8 hidden fails in the spike. | first parity (parity.md) |
| `engineError` | after: job `code` ≠ 0 (1 harness or argument error, 124 wall cap, 126 script timeouts, 101 panic, 125 parent watch). `code` and the reason go in `files[].engine`. | probes |
| `noResult` | after: `code` 0 but no result line with this run's nonce (it yielded past `--seconds`, or Jest never finished) | probes |
| `suiteMismatch` | after: Jest reported ≠ 1 suite for a one-file job. This catches gate's project loader and r-engine's `--rojo` reader disagreeing on where a spec is. | design |
| `engineFail` | after: a test failed (not Blocked, by count or by status), the file failed to load, or Jest failed the suite with neither (a hook). Studio's verdict decides; without one the results count as `unconfirmed` (below). | whole-suite parity rule 1 |
| `virtualTime` | after: `summary.frames` > `gate.test.engine.maxFrames` (default 60), even if every test passed; or no frame count in the summary while the threshold is on | whole-suite parity rule 3 |

**Why route the whole file and not just the Blocked tests**
- Routing whole files gave the same 1.2 % as routing tests in parity.md.
- Studio passed all 17 hidden-Blocked tests in the joined sample.
- A file is also the smallest unit Studio can re-run by path.

**Why a crashed or timed-out file is routed rather than failed outright**
- A hang in r-engine is as likely an emulation gap as a real bug: virtual time, or physics
  waits that never come (`ragdoll/shed`).
- Its Studio run says which it is.
- Every routed file's reasons and engine detail are in the output, so a real crash still shows.
- With no Studio verdict it is an unconfirmed failure (exit 2), as for `engineFail`: an inner
  loop that adds an endless loop or a forever-wait must not read exit 0. In parity every job
  had code 0, so these are rare and likely real.

### Project config: `gate.test` in the project file `gate test` uses

```json
"gate": {
  "test": {
    "studioOnly": [
      "common/move/**",
      "common/ragdoll/shed.spec",
      "TS/stealthHall/piece.spec",
      "StarterPlayer/**"
    ],
    "engine": { "workers": 4, "fileTimeoutSecs": 120 }
  }
}
```

**`studioOnly`: globs (`globset`, `/` separators, case-sensitive)**
- A glob matches a spec when it matches **either** its Jest path (`file`, what the output shows)
  **or** its instance path (`instance`).
- The instance path tells apart roots that share a name: in Gateway, `ServerScriptService/common`
  and `ReplicatedStorage/common` both give Jest paths `common/...`.
- A glob that matches no spec gives a warning (`studioOnlyUnmatched`), so renames don't silently
  drop a route.
- An invalid glob is exit 1.

**`engine.workers` and `engine.fileTimeoutSecs`** are defaults that the flags override.

**Reading the config**
- `gate.test` is read as a `serde_json::Value`, like `gate.world` and `gate.builds`.
- The existing readers take what they need and ignore other `gate` keys. The implementation adds
  a test (below) that `test` doesn't trip `gate.world`/`builds` parsing or `gate push`.
- r-engine ignores the key (probed).
- It lives in the project file `gate test` loads (`test.project.json` in most repos). Gateway
  has one per place, so each place lists its own routes.

### Spec-file tag

A spec can route itself with a comment line in its source:

```ts
// gate-test: studio-only (NPC climbs need real humanoid physics)
```

**How the tag is read**
- roblox-ts keeps leading comments. Checked on `template/places/common/src/client/blood/blood.spec.ts`
  in roblox-ts-toolbox, whose built `.luau` has the comment as line 3.
- gate reads the tag from the **compiled** module's source, which `Desired` already holds:
  - a line matching `^\s*--\s*gate-test:\s*studio-only\b` in the first 40 lines;
  - so it works for plain Luau projects too;
  - the text after it is shown as the reason.
- **Unverified:** whether roblox-ts keeps a comment that isn't leading, for example inside
  `describe`. The docs tell people to put it at the top.

### Roots (parity rule 4): all trusted

- The first parity covered only ServerScriptService roots, so gate trusted only those and routed
  the rest as `unmeasuredRoot`. The whole-suite parity measured every root: client roots had 0
  risky cases and ReplicatedStorage 1 (`mover`, a Studio flake), so **every root is trusted** and
  `unmeasuredRoot` is gone.
- **`trustRoots` stays readable** (older configs parse; any value, malformed too, only warns) but
  does nothing; a run that finds it warns `trustRootsIgnored`. A replacement opt-out list was not
  added: `studioOnly` with an instance-path glob (`StarterPlayer/**`) already keeps a whole root on
  Studio.
- StarterPlayerScripts' false failures (run context) cost a Studio run through `engineFail`; the
  learned list that would route them up front is under "Later".

## Exit codes and counts

**What the counts include**
- Top-level counts (`numPassed`, `numFailed`, ...) and `tests`/`failures`/`suiteErrors` hold only
  **counted** results: files trusted from r-engine, files run in the Studio follow-up, and
  **unconfirmed** files (`engineFail`, `engineError` or `noResult` with no Studio verdict; see
  "Whole-suite parity routing").
- Each entry carries `tier`.
- Any other routed file's engine results never count. Studio passed 106 of the 108 joined Blocked
  tests.

| Code | Engine tier |
|---|---|
| 0 | Every counted test passed, and at least one test was counted. Routed files may be `notRun`: then `complete: false` and the text output says to run Studio for them. |
| 2 | A counted test failed, or a counted spec file failed to load. Engine or Studio, `tier` says which; an r-engine failure, crash or hang with no Studio verdict is `unconfirmed`. |
| 1 | It couldn't run: r-engine missing or too old, a bad project (no specs, no Jest, RuntimeLib changed, a bad glob), the r-engine process failed as a whole (no results line, killed at the backstop), `--then-studio` and the follow-up couldn't run, or **no test was counted** (every selected file routed and none run in Studio, or `-t` matched nothing). |

- **Every file routed and not run is exit 1, not 0.** Nothing was tested. The error lists the
  routes and says `--then-studio`.
- **Some files routed and not run, the rest passing, is exit 0**, unless one of them is an
  r-engine non-pass (`engineFail`, `engineError`, `noResult`): that is exit 2, unconfirmed. The
  inner loop is green for what r-engine can judge. `complete: false` and the stderr line keep it from reading as a whole
  run.
- `TEST_EXIT_CODES` in `src/main.rs` gets these lines, and `docs/agents.md` says the same.

## `tested` is never written from r-engine

- `tested` in `copies.json`, which `gate world status --shared` and hand-ins read, means "ran in a
  real Studio". An engine run never writes it: `tested: null`, and
  `testedNote: "engine results are not recorded; run gate test (Studio) before landing"`.
- **The Studio follow-up** runs a subset, so it records with `partial: true` through the existing
  `record_tested`. A partial pass never replaces a whole run's record. It is recorded with
  `ran_in` `place` or `copy`, as today.
- No new `Tested` field is needed.

## The runner (gate's own Luau)

**Where it lives and how it is delivered**
- `src/engine/runner.luau`, MIT like the rest of gate, `include_str!`'d.
- Each job delivers it as its `"harness"` text, with `--harness GateTest.luau` only naming it. No
  file is written (probed).

**Origin**
- It is written fresh from the plugin's `runJest` (`plugin/Gate.server.luau`), which is gate's
  own code.
- The spike's `tools/JestRun.luau` was written by the spike agent, modelled on that same
  `runJest`, and is not third-party. It is not copied: the runner needs a nonce, the name pattern
  and durations that the spike's harness lacks.

**What it does (Context fields come from `--context`)**
1. **`loadstring` check.** It checks that `loadstring` works (`--load-string` is passed, and
   `--identity 5` is needed for Jest to read `Source`). If not, it reports the error.
2. **RuntimeLib patch.** For every `RuntimeLib` under `ReplicatedStorage/rbxts_include` it reads
   the source with `Context.ReadSource` and, when it holds `Context.Anchor`, gives it
   `Context.StandIn` with `Context.Patch`.
   - gate passes `testrun::RUNTIME_ANCHOR` and `RUNTIME_PATCH`, so the strings have one source.
   - gate already ran `testrun::prepare` on its own `Desired`, so a changed RuntimeLib is refused
     before r-engine starts.
3. **`jest.config`.** Under the job's root, if it has none, it adds a `jest.config` ModuleScript
   with `Context.StandIn(cfg, Context.JestConfig)` (`testrun::JEST_CONFIG_SOURCE`).
4. **Jest.** It requires Jest at `Context.JestPath` (`testrun::jest_path`) and runs
   `Jest.runCLI(script, {ci = true, passWithNoTests = true, testPathPattern = {Context.Pattern},
   testNamePattern = Context.NamePattern}, {root})`.
5. **The result.** It builds the plugin's result shape: `numPassed`, `numFailed`, `numPending`,
   `numTodo`, `numTotal`, `numSuites`, `numFailedSuites`, `tests[{file, name, status,
   failureMessages, durationMs}]` and `suites[{file, error}]`, with ANSI codes stripped as
   `cleanMessage` does. An error thrown anywhere becomes `{error}`. An encode failure becomes
   `{error = "couldn't encode ..."}`, as in the plugin.
6. **Output.** It prints `@@GATE-RESULT-<nonce>@@<json>`, then `@done`.
   - The nonce is per run (`getrandom`, as `testrun::Run::new`), so no spec can print a fake
     result line.
   - gate takes the **last** output line of kind `print` that starts with the marker.

The `durationMs` values are r-engine's virtual time, which says nothing about real speed.
`docs/agents.md` says so.

**Checks**
- `luau-compile` over `src/engine/runner.luau`, like the plugin.
- A unit test that the `include_str!`'d text contains the marker prefix and every Context field
  that `engine::job_args` sends.

## Invocation and the worker model

**One r-engine process per `gate test`:** `r-engine run --batch -`, with the job list on stdin.

**Why one process**
- The jobs share the process's compiled bytecode and parsed files (cli.md "Batches"). That is why
  four workers peaked at 631 MB rather than four times 285 MB.
- Per-job panics and refused arguments come back as per-job results.
- Even a Luau assertion still prints the results line, with the unfinished jobs marked.
- So several processes would buy little fault isolation and cost the shared cache.

**The batch JSON**

```json
{"workers": W, "jobs": [{"id": "<n>", "harness": "<runner text>", "args": [
  "--harness", "GateTest.luau", "--rojo", "<abs project file>",
  "--mode", "play", "--run-context", "server", "--identity", "5", "--load-string",
  "--unemulated", "error", "--physics", "off",
  "--seconds", "600", "--max-wall-seconds", "<file-timeout>", "--script-timeout", "0",
  "--context", "{\"Root\":..., \"Pattern\":..., \"NamePattern\":..., \"JestPath\":..., \"Anchor\":..., \"Patch\":..., \"JestConfig\":..., \"Nonce\":...}"]}]}
```

**Why these flags**
- **One job per spec file:** one fresh DataModel per file, as in the spike and parity.md.
- **`--physics off`, explicitly:** an `R_ENGINE_PHYSICS` in the environment can't flip it.
  `--physics on` fixed 1 of the 18 physics gaps, so it isn't offered.
- **`--unemulated error`, explicitly:** for the same reason, against `R_ENGINE_UNEMULATED`.
- **`--seconds 600`:** virtual time. A run that is still yielding at 600 virtual seconds ends as
  `noResult`.
- **`--max-wall-seconds`:** the real per-file bound. The busy-loop probe hit it at exactly 3.0 s.
- **`--script-timeout 0`:** two Gateway specs ran more than 10 work-clock seconds without
  yielding, and the default script timeout counts that clock (the probe took 12 s of real time
  to stop). The wall cap is the bound instead.
- **`workers` is always written:** r-engine's default is every processor.
- **Never `--service`:** the batch runs in-process, as in the spike. That means no daemon, no
  token file, no listener and nothing left running.

**The process itself**
- **No console window, below-normal priority (Windows only):** `CREATE_NO_WINDOW` and
  `BELOW_NORMAL_PRIORITY_CLASS`, as gate spawns its Studios (`runner.rs`) and git
  (`copies.rs`). On a Mac or Linux r-engine runs at normal priority, the CPU limit on workers
  is skipped (`cpuBusy` null), and the backstop kills r-engine itself, not helpers it started.
- **The parent watch is left on** (r-engine's default): if gate dies, r-engine exits with 125.
  Nothing is orphaned, which matters on Windows, where killing a shell doesn't kill its children.
- **Pipes:** gate writes stdin on its own thread and closes it. One thread drains stdout, which
  carries only the final results line. Another reads stderr line by line.

**Environment**
- `R_INTERFACE_STATE_DIR=<gate home>/engine/state` keeps r-engine's caches (`module-store`,
  `record`) under gate's home, not in a per-user folder of its own.
- `R_ENGINE_HOST_CALL`, `R_ENGINE_HOST_TOKEN`, `R_ENGINE_PHYSICS`, `R_ENGINE_UNEMULATED` and
  `R_INTERFACE_VERBOSE` are removed from the child's environment.

**Progress (text mode)**
- r-engine prints one `r-engine: run ...` stderr line per finished job.
- gate counts them: `gate: engine 37/182 files` (said at most every 2 s).
- Other stderr lines are kept, and the last 20 go into `engine.stderrTail` when the process
  fails.

### Workers

`engine::workers(requested, cores, cpu_busy, free_ram_mb, floor_mb, files) -> u32` is a pure
function, unit-tested.

- **Requested** (flag, else `gate.test.engine.workers`, else `GATE_ENGINE_WORKERS`): that many,
  clamped to 1..=16 and to the file count.
- **Default:** min(by CPU, by RAM, 4, files), at least 1.
  - **By CPU:** idle cores (`cores` × (1 − `cpu_busy`), from `runner::cpu_meter`), minus one left
    for the person, rounded down.
  - **By RAM:** (`free_ram_mb` − `floor_mb`) / 300.
  - `floor_mb` is serve's `watchdogFloorMb` from `~/.gate/budget.json` (default 6 GB). An engine
    run then never pushes the PC under the floor where serve starts stopping copies.
  - **Cap 4:** the spike measured scaling only up to 4 workers, and sublinear there.
- An unreadable meter (`None`) counts as unknown, not zero: that part of the formula is skipped.
- The JSON reports the result and why (`engine.workers`, `engine.workersWhy`: `requested`,
  `cpu`, `ram`, `cap`, `files`).

**Several agents at once**
- Each gate process sizes its workers from what is free when it starts, so the sizing adapts
  without a machine-wide lock.
- On Stephen's PC, whole-suite engine runs go through `hearth run --` like any heavy command.

### Timeouts

- **Per file:** `--file-timeout` (default 120 s), enforced inside r-engine (`code` 124, routed as
  `engineError`).
- **Whole process:** gate kills r-engine only at a backstop of
  ceil(jobs / workers) × file-timeout + 120 s.
  - That can only happen if r-engine itself hangs. A batch prints its results only at the end, so
    a kill loses them all: exit 1 with the stderr tail.
  - There is deliberately no whole-run `--timeout` on the engine side. Gateway's whole suite took
    622 s, and cutting it off at 300 s would return nothing.

## Results: reading the batch

For each job `{id, code, wallSeconds, summary | error}`:

Below, "not trusted" means routed; with no Studio verdict, 1 to 3 (and `engineFail`) count as
an unconfirmed failure (a synthetic suite error), the rest don't count.

1. **Not trusted:** `code` ≠ 0, or an `"error"` with no summary → routed `engineError` (`code`,
   `error`, `summary.failure`, `summary.status`).
2. **Not trusted:** no `@@GATE-RESULT-<nonce>@@` line in `summary.output` → `noResult`, with the
   last 5 output lines kept.
3. **Not trusted:** the result's own `{error}` (Jest couldn't start) → `engineError`, with that
   message. If **every** job fails this way, the run is exit 1 with the first error, which says
   "no Jest" or "RuntimeLib" plainly (the same project fails the same way in every file); in
   some files only, each is an unconfirmed failure.
4. **Not counted:** `numSuites` ≠ 1 → `suiteMismatch`.
5. **Not counted:** a test's failure messages, or the suite error, match
   `(\w+\.\w+) is not emulated` → `blocked`, with the members collected.
6. **Not counted:** `summary.unemulated` is non-empty → `unemulated`, with
   `[{member, count, first}]`.
7. **Counted:** otherwise the file is **trusted**. Its tests go through `testrun::report` and get
   `tier: "engine"`.

A file can have several reasons; all are listed.

**The Studio follow-up**
- When it runs, the routed specs become one Studio body: `roots` = their roots, `testPathPattern`
  = their exact patterns. It goes through the same code path as plain `gate test`. `run_tests`'
  post-and-poll loop is factored into `studio_run(body) -> Value` for both callers.
- One test place runs all routed files, in one DataModel, as today.
- Its tests get `tier: "studio"`, and each routed file gets `studio: "passed" | "failed" |
  "notRun"`.

## Output JSON (`gate test --tier engine --json`)

The same top-level shape as `gate test --json`, with these additions:

```json
{"tier": "engine",
 "numPassed": 1531, "numFailed": 0, "numSkipped": 0, "numTotal": 1531, "numSuites": 163, "numFailedSuites": 0,
 "tests": [{"file": "common/ways/bake.spec", "name": "...", "status": "passed", "failureMessages": [], "durationMs": 3, "tier": "engine"}],
 "failures": [], "suiteErrors": [],
 "complete": false,
 "routed": ["TS/gymBuilders/stealthHall.spec", "common/move/climb-start.spec"],
 "files": [
   {"file": "common/ways/bake.spec", "instance": "ServerScriptService/common/ways/bake.spec",
    "source": "out/common/src/server/ways/bake.spec.luau", "tier": "engine", "routed": null,
    "engine": {"code": 0, "status": "ok", "wallMs": 1840, "passed": 4, "failed": 0, "blocked": 0, "skipped": 0}},
   {"file": "TS/gymBuilders/stealthHall.spec", "instance": "ServerScriptService/TS/gymBuilders/stealthHall.spec",
    "source": "...", "tier": "none", "studio": "notRun",
    "routed": {"reasons": ["blocked", "unemulated"], "detail": "ProceduralModel.ForceGeneration is not emulated"},
    "engine": {"code": 0, "status": "ok", "wallMs": 2100, "passed": 1, "failed": 0, "blocked": 15, "skipped": 0,
               "unemulated": [{"member": "ProceduralModel.ForceGeneration", "count": 31, "first": "ReplicatedStorage.common.procedural.place:88"}],
               "tests": [{"name": "...", "status": "failed", "blocked": true, "failureMessages": ["..."]}]}},
   {"file": "common/move/climb-start.spec", "...": "...", "tier": "none", "studio": "notRun", "routed": {"reasons": ["studioOnly"], "detail": "common/move/**"}, "engine": null}
 ],
 "engine": {"path": "C:/Users/me/.gate/engine/r-engine-0.32.0/r-engine.exe", "version": "0.32.0", "pinned": "0.32.0",
            "source": "install", "workers": 4, "workersWhy": "cap", "fileTimeoutSecs": 120, "ms": 41200, "files": 182, "ran": 163},
 "studio": null,
 "tested": null, "testedNote": "engine results are not recorded; run gate test (Studio) before landing",
 "error": null, "warnings": [], "exitCode": 0, "ms": 41900}
```

**Field notes**
- **The plain `gate test` fields stay as they are.** `id`, `studioName`, `target`, `bootMs`,
  `pushMs`, `runMs` and `push` move under `studio` (null without a follow-up). An engine-only run
  has no test place.
- **`files[].tier`:** `engine` (trusted), `studio` (routed and run there) or `none` (routed and
  not run; an unconfirmed file too, with `unconfirmed: true`, its counted entries `tier: "engine"`).
- **`studio`:** with a follow-up, it holds the Studio run's own JSON (the `gate test --json`
  fields), or `{"ran": false, "reason": "serve not running on 127.0.0.1:34880"}` under `auto`.
- **`warnings`:** `studioOnlyUnmatched` globs, and an r-engine version that isn't the pinned one.
- **`complete`:** true when every selected file has counted results from one tier.

**The text form**
- One `PASS`/`FAIL`/`SKIP` line per counted test, prefixed `[engine]` or `[studio]`.
- Then a `ROUTED` block, with each file and its reasons.
- Then the count line plus `engine: 163 files, studio: 0, routed not run: 19`.
- Always the last line: `gate: r-engine results are for the inner loop; run gate test (Studio)
  before landing`.

## Finding and installing r-engine

**Lookup order** (the first that exists wins; `engine.source` says which):
1. **`GATE_RENGINE`:** a path to the executable (`source: "env"`). Tests use this.
2. **`<gate home>/engine/r-engine-<pinned>/r-engine[.exe]`:** where `gate engine install` puts
   it (`source: "install"`).
3. **`r-engine` on PATH** (`source: "path"`).

**Version check**
- `r-engine --version` must print `r-engine X.Y.Z`.
- Older than `MIN_VERSION` (0.32.0) is refused, exit 1. 0.32.0 is the first version whose flags
  this design uses and has evidence for: `--batch -` with inline harnesses, `--unemulated
  error`, `--identity`, `--load-string`.
- Newer is allowed, with a warning that parity was measured on 0.32.0.
- The answer is cached in `<gate home>/engine/version.json`, keyed by path, size and mtime, to
  save a process start per run. Starts are the expensive part on a busy PC (test-speed.md).

**When nothing is found** (exit 1):

    r-engine isn't installed. gate test --tier engine runs specs in r-engine, a separate GPL program
    gate doesn't ship. Install the pinned version: gate engine install
    (or download r-engine-0.32.0-<platform>.zip from https://github.com/Anime-Vanguards/r-engine/releases/tag/v0.32.0,
    check its SHA-256, unzip it, and set GATE_RENGINE to r-engine.exe). Plain gate test runs in Studio.

### `gate engine install [--json]`

It is simple and checksum-pinned, so gate has one.

- **Pins in source:** `ENGINE_PINS: [(target, file, sha256)]` for 0.32.0, from the release's
  `SHA256SUMS` (verified against the spike's download):
  - `windows-x86_64`: `965c9f2301c11a68306b6d02e71959919d401424d617076b6310e11fb901481f`
  - `macos-aarch64`: `893d90f0253f489e66347f369bf4b2317bae7d4c3f18a08978913a4c60e1bca7`
  - `linux-x86_64`: `2f93618ae6c8eaf705787c39332070ee2117935909b2337359d0395de352dd5d`
  - Any other platform: refused with the manual steps.
- **Download:** `ureq`, already a dependency, from
  `https://github.com/Anime-Vanguards/r-engine/releases/download/v0.32.0/<file>`. Checked
  without auth: the repo is public, and the asset URL answers 302 to GitHub's release storage.
- **Checksum:** the SHA-256 (`sha2`, already a dependency) is checked against the **compiled-in
  pin**, never a downloaded `SHA256SUMS`. A mismatch deletes the download, exit 1.
- **Unzip:**
  - A small `zip` dependency (deflate only), so it works the same on all three platforms without
    a process start. Its licence is added to `about.toml`.
  - Into `<gate home>/engine/r-engine-0.32.0.tmp/`, renamed into place when complete.
  - The release's `LICENSE`, `LICENSE-GPL-3.0.txt`, `NOTICE`, `SOURCE.md` and third-party files
    stay beside the binary.
- **Output:** the path, version, licence and source link.
- **Test hook:** `GATE_RENGINE_URL` overrides the base URL (a 127.0.0.1 test server). The tests
  never touch the network.

**`gate engine status [--json]`:** what lookup finds: `{path, source, version, pinned,
ok, error?}`. Exit 0 found and new enough; 1 otherwise.

**Updating the pin** is a code change: a new version, new checksums, and a parity re-check noted
in this doc.

## Licensing

What the release's own files say:

- **`LICENSE`:** the GNU GPL **version 2** text.
- **`NOTICE`:** "licensed under the GNU General Public License, version 2 or (at your option) any
  later version".
- **`SOURCE.md`:** "This binary is distributed under GPL-3.0-or-later", and `LICENSE-GPL-3.0.txt`
  ships beside it.

The files disagree on 2-or-later against 3-or-later. Neither reading changes the conclusion:

- **gate doesn't ship it.** gate's MIT repository and its releases never contain r-engine, its
  source or its docs. No vendoring, no bundling, no `include_bytes!`.
  - `gate engine install` downloads it from upstream onto the person's machine, as any installer
    script would, and keeps upstream's licence, notice and source files with it.
  - The spike's binary under `~/.gate/research` is not referenced anywhere.
- **gate runs it as a separate program.** It talks to r-engine only through its command line,
  stdin JSON and stdout JSON: an arm's-length exchange between separate programs, never linking.
  This is the condition `report.md` and shared-studios.md already set ("must stay a separate
  program because of its licence").
- **The runner is gate's own.** It is MIT Luau that r-engine executes as input data, as it
  executes the user's game code. It isn't derived from r-engine. It is written fresh from gate's
  plugin and copies nothing from the spike's harness.
- **The docs name the licence.** README and `gate engine install` say r-engine is GPL and
  separately installed, and link its source (`SOURCE.md`'s commit).

## Limits the docs must state

- **Virtual time.** Clocks advance as stepping would, and idle frames are skipped. So waits and
  Jest's 5000 ms timeouts pass in virtual time, and `os.clock` is a work clock (probed).
  - A test that depends on real time can pass in r-engine and fail in Studio.
  - The whole-suite parity found no such false pass (Studio hit no Jest timeouts); `virtualTime`
    routes long runs anyway.
- **Isolation differs.** One DataModel per file here; one per run in Studio.
  - A suite that leaks into later suites passes here and fails in Studio (`ways/bake.spec`).
  - A suite that needs another's leftovers fails here.
- **Physics and humanoid movement** are not trusted. Route them with `studioOnly` or the tag.
- **Measured scope:** Gateway's whole suite, every root: 2.6 % disagreement with no routing,
  0.61 % with `virtualTime` and Blocked/unemulated routing, 1 risky test left with `engineFail`.
- **No world content** that isn't in the test project file (Workspace from a gate world folder,
  terrain). Specs that need it should be `studioOnly`.
- **`durationMs` is virtual.**

## Code layout

- **`src/engine/mod.rs`** (pure, unit-tested):
  - `workers`, `job_args`, `batch_json`;
  - `route` (the result to a file outcome), `merge` (the engine report plus the Studio report);
  - `exit_code`, `parse_version`;
  - `studio_only` (globs and tag), `find` (the lookup, given an env and home);
  - the install pins and `verify_and_unzip(bytes)`.
- **`src/engine/run.rs`:** spawning r-engine, the pipes, progress, the backstop.
- **`src/engine/runner.luau`:** the runner.
- **`src/testrun.rs`:** `spec_files` (`filter` stays for Studio).
- **`src/main.rs`:**
  - `--tier`, `--workers`, `--file-timeout`, `--then-studio` on `Test`;
  - `Cmd::Engine { Install, Status }`;
  - `studio_run` factored out of `run_tests`;
  - `TEST_EXIT_CODES`.
- **`examples/gate-fake-rengine.rs`:** the fake (below).
- **No serve change, no protocol bump, no plugin change.**

## Tests (fakes only, run by exact name)

**The fake r-engine** (`examples/gate-fake-rengine.rs`, built by `cargo test`; tests point
`GATE_RENGINE` at it):
- **`--version`** prints `r-engine $GATE_FAKE_RENGINE_VERSION` (default 0.32.0).
- **`run --batch -`** reads the jobs JSON from stdin and writes it to `$GATE_FAKE_RENGINE_LOG`, so
  tests assert `workers`, the flags and one job per file.
- **What each job answers** comes from `$GATE_FAKE_RENGINE_PLAN`: a JSON map from a job's
  `Pattern` to an outcome:
  - `pass` / `fail` with tests;
  - `blocked` (a "X is not emulated" failure);
  - `hiddenUnemulated` (passes, but `summary.unemulated` is set);
  - `code` 124 / 126 / 1;
  - `noResult`, `suites: 2`;
  - `jestError`;
  - `hang` (sleeps until killed, for the backstop).
- **Outputs:** it echoes the runner's nonce from the job's `--context` into its result line, as
  the real runner would. It writes one stderr status line per job, then the results line.
- **Parallelism:** it runs jobs on `workers` threads and records the most that ran at once.

**Every test also:**
- uses its own temp gate home (`GATE_HOME`-style, as `tests/testrun.rs` does);
- uses a dead `--port` unless it starts a serve;
- for missing-binary cases, clears `GATE_RENGINE` and runs with a PATH that holds no `r-engine`;
- listens on 127.0.0.1 only;
- never touches the real r-engine, serve, Studio or `~/.gate`.

Unit tests, `engine::tests`:
- `workers_fit_idle_cores_free_ram_and_the_cap`
- `requested_workers_win_but_stay_within_files_and_16`
- `unknown_cpu_or_ram_skips_that_limit`
- `job_args_pin_identity_load_string_unemulated_physics_and_caps`
- `blocked_and_unemulated_route_the_whole_file`
- `bad_code_no_result_and_suite_mismatch_route_the_file`
- `a_fake_result_line_without_the_nonce_is_ignored`
- `jest_errors_in_every_file_are_one_run_error`
- `studio_only_globs_match_jest_and_instance_paths`
- `studio_only_tag_is_read_from_the_compiled_spec`
- `unmatched_globs_warn_and_bad_globs_refuse`
- `counts_take_only_trusted_and_studio_files`
- `exit_codes_for_engine_runs` (all pass; a counted fail; every file routed; routed not run with
  the rest green; no test counted)
- `version_lines_parse_and_old_versions_are_refused`
- `lookup_prefers_env_then_install_then_path`
- `install_checks_the_pinned_sha_before_unzipping`
- `runner_text_carries_the_marker_and_every_context_field`

Unit tests elsewhere:
- `testrun::tests::spec_files_lists_each_spec_for_paths_folders_and_regexes`
- `testrun::tests::a_regex_rust_cant_compile_is_refused_with_a_hint`
- `project::tests::a_gate_test_key_leaves_world_and_builds_parsing_alone`

Integration tests, `tests/engine_tier.rs` (CLI against the fake; no serve unless named):
- `engine_tier_passes_with_no_serve_and_never_calls_the_port` (a listener on the port records any
  connection; there must be none)
- `engine_failures_exit_2_with_tier_on_each_test`
- `blocked_and_unemulated_files_are_routed_not_counted`
- `studio_only_and_tagged_files_never_reach_r_engine`
- `missing_r_engine_exits_1_with_install_steps`
- `old_r_engine_is_refused_and_a_newer_one_warns`
- `each_file_is_one_job_and_workers_reach_the_batch`
- `engine_json_keeps_the_gate_test_shape_plus_tier_files_and_engine`
- `every_file_routed_exits_1_and_says_then_studio`
- `auto_with_serve_down_reports_routed_files_not_run`
- `then_studio_with_serve_down_exits_1_and_keeps_engine_results`
- `engine_runs_never_record_tested`
- `a_hung_r_engine_is_killed_at_the_backstop`
- `engine_install_from_a_local_server_checks_the_sha` (`GATE_RENGINE_URL` = a 127.0.0.1 server
  holding a zip made in the test; one good pin, one bad)

Integration test in `tests/testrun.rs`, with its fake Studio rig:
- `then_studio_runs_routed_files_in_one_test_place_and_merges_results` (fake r-engine and fake
  Studio; checks the Studio body's patterns are exactly the routed files', then `tier: "studio"`
  results, `studio: "passed"`, and a partial `tested`)

**Live check once built** (one batched run, through `hearth run --`, never Stephen's worktrees):
- `gate test --tier engine` on a scratch copy of a small built roblox-ts fixture against the real
  r-engine 0.32.0. That project has one passing spec, one failing spec, one using `UnionAsync`,
  one `studioOnly`.
- Expect:
  - pass counted;
  - fail exit 2;
  - Blocked routed;
  - studioOnly never run;
  - no window, no sound, no `r-engine.exe` left afterwards.
- This is also the first real Jest run through gate's own runner.

## Docs to change

- **`docs/agents.md`:**
  - the `gate test` row's new flags;
  - `gate engine install|status`;
  - exit codes for the tier;
  - `gate test --tier engine --json`, with the field notes above;
  - the routing reasons;
  - `gate.test` in the project file;
  - the tag;
  - the limits.
- **`skill/SKILL.md`, step 7 Test:**
  - use `gate test <paths> --tier engine --json` in the inner loop (no Studio, seconds per file,
    no serve needed);
  - read `routed`, and run `--then-studio` when those files matter now;
  - plain `gate test` (Studio) before land, always;
  - an engine pass is never what a hand-in names as tested.
  - Keep its commands in step with `main.rs`; the existing `lib.rs` test checks the skill.
- **README:**
  - a short "Fast tests without Studio (r-engine)" section: install with `gate engine install`,
    the licence note, the Studio rule;
  - the `gate.test` config.
- **CLAUDE.md:** one bullet: `src/engine/`, the tier, routing, never `--service`, the fake, and
  the test names.
- **This doc:** a status line as parts land.

## Later

- **`gate test --tier engine --parity`** (parity rules 4 and 7): run both tiers on one commit,
  store the per-test difference beside `tested` with the r-engine version, and write the files
  r-engine fails and Studio passes into a learned routing list, so they go to Studio up front
  instead of paying an r-engine run and a Studio rerun each time (Gateway: 12 client files plus
  `lines/watch`). Re-run on each r-engine version bump to check the risky count.
- **Route up front by cache** (parity rule 2): remember a file's `virtualTime`/Blocked/unemulated
  routing per spec path plus content hash, so the next run skips its r-engine job.
- **Blink files alone up front** (parity rule 5): r-engine's output carries no Blink signal (the
  word appears in 9 jobs, all spec names), so only the reactive rerun is built. A project glob for
  them would be the next step.
- **Client run context:** run StarterPlayerScripts jobs with `--run-context client` or edit mode,
  measured with `--parity` first.
- **Default `--tier` for `bun run test`.** Leave it on Studio for now.

## Built

Built as designed on `engine-tier`, with these differences:

- **`regex` is a new dependency.** The design said `globset` already compiles it; it only pulls in
  `regex-automata` and `regex-syntax`. `regex` (MIT/Apache) is added with default features off.
- **No `zip` dependency.** `engine::unzip` is a small reader of flat zips on `flate2` (already a
  dependency): stored and deflated entries, read through the central directory, CRC and size
  checked, and any name with a folder, `..` or a drive refused. It unpacked the real 0.32.0
  Windows release zip (served from 127.0.0.1) with the compiled-in pin.
- **Patterns keep the root's own name** (`(^|/)TS/ecs/spin\.spec$`), exactly as `filter` builds
  them; the example above leaves it out.
- **The runner gets one more Context field**, `PatchedMark`, so a RuntimeLib that is already
  patched is left alone, as `testrun::patch_runtime` does.
- **Test hooks, debug builds only:** `GATE_ENGINE_BACKSTOP_SECS` (the backstop test) and
  `GATE_RENGINE_TEST_PIN` (the install test's good and bad pin). A release build reads neither.
- **`studioOnlyUnmatched`** is only judged on whole runs: with paths, most globs match nothing by
  design.
- **`--tier auto`** reports `tier: "auto"`.
- **`files[].engine.failed`** leaves out Blocked tests, which `blocked` counts.
- **A failed r-engine process** (backstop, no results line) answers
  `{tier, error, exitCode: 1, engine: {..., stderrTail}, warnings}`.
- **The version cache** keeps only answers that parse as `r-engine X.Y.Z`.
- **One Jest path in two roots** (fixed after review): `engine::studio_groups` keeps one Studio run
  when it would select exactly the routed files and no two of them share a Jest path; else one run
  per root, one after another. Each routed file takes its status from its own root's run, so no
  file counts twice or takes another's result. `studio` is `{runs: [...]}` with more than one run.

**After review** (findings on 8f6e4d6..8613d00):

- **`unmeasuredRoot`** (since removed: "Whole-suite parity routing") and **`noTests`**: a file whose Jest result has `numTotal` 0, no
  failed suite or suite error and no `-t` is routed.
- **Environment allow-list:** every `R_ENGINE_*` / `R_INTERFACE_*` (case-insensitive) is taken out
  of r-engine's environment; gate sets `R_INTERFACE_STATE_DIR`. On Windows r-engine is assigned to
  a job object with kill-on-close right after the spawn (before it reads its jobs), so a killed
  gate takes r-engine and its helpers with it even under `R_ENGINE_PARENT_WATCH=0`; the backstop
  terminates the job. `--version` gets 15 s (`GATE_RENGINE_VERSION_SECS` in debug builds).
- **Machine-wide worker slots:** `engine::run::take_slots`, lock files `~/.gate/engine/slots/slot-<n>`
  (8, `GATE_ENGINE_SLOTS`), `File::try_lock`, held until the batch ends; at least one, waiting at
  most 600 s. A requested worker count keeps the RAM limit (`GATE_ENGINE_FREE_RAM_MB` pins free RAM
  in debug builds for tests). `engine.cpuBusy` is null off Windows, where the CPU limit is skipped.
- **`--tier auto`:** `studio_run` tells "serve didn't start it" (`StudioErr::NotStarted`) from
  "it started and failed"; under auto the first is `{ran: false, reason}`, not an error. No usable
  r-engine falls back to plain `gate test` with a `noEngine:` warning. A failed r-engine process
  says `tier: "auto"`.
- **`--strict`:** exit 1 (with `error`) when the run would be 0 but `complete` is false.
- **`gate engine install`:** nothing downloaded when the executable and `LICENSE` are there
  (`state: "alreadyInstalled"`, `--force` reinstalls); unpacked into `<dir>.new-<random>`, the old
  folder renamed to `<dir>.old-<random>` first (refused, old install untouched, while r-engine runs
  from it) and removed after.
- **Not changed:** `unzip` still refuses entries inside folders; only the Windows release zip was
  opened, so the Mac and Linux zips' layout is unchecked. The tag above an `import type` line (which
  roblox-ts drops) is unchecked.

**Live check** (debug gate, the spike's r-engine 0.32.0 through `GATE_RENGINE`, scratch home and
a scratch fixture made from roblox-ts-toolbox's Jest packages, through `hearth run --`, a dead
port): pass counted, fail exit 2, `UnionAsync` routed `blocked` + `unemulated`, a `studioOnly`
file and a tagged file never sent to r-engine, `complete: false`, `tested: null`; 1 worker
(`workersWhy: cpu`, the PC was busy), about 1 s of engine time for 3 files. No window, no sound,
no `r-engine.exe` left afterwards. This was the first real Jest run through gate's runner.
Not run live: `--then-studio` against a real Studio (only with the fake Studio rig).

## Whole-suite parity routing (branch `engine-routing`)

The tier above was built on the first parity, which covered only ServerScriptService roots, and
counted r-engine failures as failures. The whole-suite parity (`studio/parity.md`, "Routing rules
for `gate test --tier engine`") changes four things. Fakes only; not run live.

**1. Every root is trusted.** `unmeasuredRoot` and `TRUSTED_ROOTS` are gone; `trustRoots` parses
and warns (`trustRootsIgnored`). See "Roots" above.

**2. An r-engine non-pass is never final** (rule 1).
- `read_job` adds `engineFail` when a test failed that isn't Blocked (by `numFailed` or by a
  test's `status`), a suite failed to load for a reason other than an unemulated member, or
  `numFailedSuites` > 0 with nothing Blocked and no failed test or error text to explain it (a
  hook Jest counts at suite level). Blocked, unemulated, `engineError`, `noResult`,
  `suiteMismatch` and `noTests` were already routed.
- With a Studio follow-up (`--then-studio`, or `--tier auto` with serve) the file is run there and
  Studio's verdict decides, as for any routed file.
- **Without a Studio verdict** (engine only, serve down under auto, a run that didn't start or
  didn't report the file) its r-engine results **still count**, its Blocked tests left out (and,
  for a job that ran two spec files, the other file's results: that file's own job counts them),
  each `tests`/`failures`/`suiteErrors` entry marked `unconfirmed: true`, the file `tier: "none"`,
  `unconfirmed: true`, `studio: "notRun"`; top-level `unconfirmed` (Jest paths) and
  `numUnconfirmedFailed`; `complete: false`. Text: `[engine, unconfirmed]` lines and a
  `gate: UNCONFIRMED: N failures in M files; ...` line saying most pass in Studio and to confirm
  with `--then-studio`.
- **Exit code: 2**, as before for an r-engine failure. Why: an agent's inner loop must never read
  exit 0 when r-engine saw a failure; with the failures counted, `testrun::exit_code`, `--strict`
  and the "no test was counted" check agree without a special case, and a single spec file that
  fails in r-engine exits 2 with its message (counting nothing would have made it exit 1, "no test
  ran"). The JSON keeps its shape; the new fields are additions. The cost is that most such exits
  are false (124 of 129 in parity): the words say so, and the docs and skill tell agents to
  confirm before fixing.
- **Crashes and hangs count the same way.** `engineError` (124 wall cap, 101 panic, 126 script
  timeouts, a harness error, a result line that isn't JSON, Jest not starting in that file),
  `noResult` (yielded past 600 virtual seconds: a deadlock or forever-wait) and a job r-engine
  gave no result for have no test results, so each adds one synthetic suite error
  (`r-engine: <the routing detail>`, `tier: "engine"`, `unconfirmed: true`) and the run exits 2.
  The rule kept for every unconfirmed file: it adds at least one to `numFailedSuites` (a
  synthetic suite error when nothing else of it failed). Jest not running in **every** file is
  still the run's error (exit 1).
- **Compatibility note.** Before, routed and not run always meant `tier: "none"` and not counted.
  The file row keeps `tier: "none"`, but `numFailed`, `numPassed`, `numSuites`,
  `numFailedSuites`, `tests`, `failures` and `suiteErrors` now include unconfirmed entries; tell
  them apart by `unconfirmed: true` (per entry and per file) and the top-level `unconfirmed` list.
- Other routed files with no Studio verdict stay as before: not counted, `complete: false`,
  exit 0 when the rest passed (`blocked`, `unemulated`, `virtualTime`, `noTests`,
  `suiteMismatch`, `studioOnly`, `tagged`).

**3. Long virtual time routes the file** (rule 3).
- The batch output has it: every job's `summary` carries `frames` (and `fps`, 60), checked in the
  spike's `raw/final.json` (`"frames": 5` for a typical file). `files[].engine.frames` reports it.
- A job with `frames` > `gate.test.engine.maxFrames` (default 60, `engine::MAX_FRAMES`; a whole
  number at least 1, or `false` for never) is routed `virtualTime` even when every test passed.
  A float count (`61.0`) is read as a number. A summary with no usable `frames` (missing,
  renamed, not a number) while the threshold is on is routed `virtualTime` too (detail "no frames
  in r-engine's summary", `engine.framesMissing`, one `framesMissing` warning): r-engine 0.32.0
  (the minimum) always writes it, so its absence means a newer r-engine changed it, and the rule
  must not switch off silently.
- **`-t` weakens it.** Frames are counted per job, and with `-t` only the selected tests run: a
  physics file whose one selected test runs under 60 frames isn't routed, and if that test passes
  vacuously in r-engine (physics off) the file is trusted. `engineFail` covers it only when the
  test fails. The fix needs the per-path cache of earlier `virtualTime` routes (parity rule 2,
  "Later"); until then, confirm `-t` runs over physics, movement or terrain specs in Studio.
- The threshold is fitted on one sample (60 to 120 all catch the 10 physics files; 300 misses 3);
  a physics spec it misses still reaches Studio through `engineFail` when it fails in r-engine.
- Parity's frames came from the spike's harness (`tools/JestRun.luau`), not gate's runner. Neither
  yields itself (no `task.wait`, `defer` or `Heartbeat` in either, read), so the counts should
  match, but gate's runner hasn't been measured against the real r-engine for frames.
- Decided after the run, not up front: gate has no cache of earlier runs (see "Later").

**4. Shared-DataModel load errors are run again alone** (rule 5).
- After a Studio follow-up run that held more than one routed file, `engine::clashed` lists the
  files whose suite error contains `instance of blink is already running`
  (`SHARED_DATAMODEL_ERRORS`, matched lowercase). That is the one load error parity traced to the
  shared DataModel; others are Studio's verdict, so the match is kept narrow.
- Each is run again alone in Studio (its own root and exact pattern, through `studio_groups`),
  at most `ALONE_CAP` (10) per follow-up (one `gate test`, counted across all its Studio groups,
  only reruns actually made); past that a `sharedDataModel` warning names the file.
- `engine::rerun_merged` takes the file's tests, failures, suite error and counts out of the first
  run and puts the alone run's in, so `files[].studio`, the counts and the `tested` record (from
  `combined`) all see the rerun; `studio.rerunAlone` lists `{file, id}`. A rerun that didn't start
  leaves the file `notRun` (never failed by the clash, `error` in its note). One that started and
  failed does the same for that file only: the group's other verdicts (real Studio failures
  included) stay counted, an `engineFail` file falls back to unconfirmed, no further file of the
  follow-up is run alone (each gets the `sharedDataModel` warning and keeps Studio's clash), and
  when nothing else fails the run it is the run's error (exit 1), so it is never green.
- Blink-loading files aren't put alone up front: nothing in r-engine's output says a file loads
  Blink (see "Later").

**Not done:** `--parity` (5) and the learned list (rule 4); recording tier and r-engine version in
`tested` (rule 7) stays as before: engine runs never write `tested`.

**Tests** (fakes): `engine::tests::an_engine_fail_is_routed_and_studio_decides_else_it_counts_unconfirmed`,
`a_job_past_the_frames_threshold_is_routed_even_when_it_passed`,
`a_job_with_no_whole_frame_count_is_read_as_a_float_or_routed`,
`a_crash_hang_or_missing_job_with_no_studio_verdict_is_an_unconfirmed_failure`,
`a_failed_suite_with_no_failed_test_or_error_text_is_an_engine_fail`,
`an_unconfirmed_job_that_ran_two_files_counts_only_its_own`,
`a_shared_datamodel_load_error_is_found_and_the_file_alone_replaces_it`,
`every_root_is_trusted_and_studio_only_keeps_one_on_studio`, `unmatched_globs_warn_and_bad_globs_refuse`
(config), `a_file_with_no_tests_is_routed_unless_t_was_given_or_it_failed_to_load`;
`tests/engine_tier.rs` `engine_failures_exit_2_with_tier_on_each_test` (unconfirmed, text, a load
error alone), `every_root_reaches_r_engine_and_an_old_trust_roots_only_warns`,
`a_file_past_the_frames_threshold_is_routed_even_when_it_passed`,
`an_engine_fail_goes_to_studio_and_studios_verdict_decides`,
`a_blink_load_error_in_studio_runs_that_file_again_alone`,
`a_failed_solo_rerun_loses_only_that_files_verdict`,
`the_rerun_alone_cap_counts_across_studio_groups` (the last four against a stand-in serve on
127.0.0.1 that answers `POST /gate/test` and its polls), `blocked_and_unemulated_files_are_routed_not_counted`
(a wall-cap kill and a hang exit 2). The fake r-engine reports `frames` (plan key, default 5; a
float stays one, `"missing"` leaves it null) and has a `loadError` kind.

## Real Jest in the repo (1.10.1)

Until 1.10.1 every test here used the fake r-engine, so nothing in the repo showed that what
real Jest writes parses. `tests/fixtures/jest-engine` is a small roblox-ts-shaped project with
the real Jest runtime vendored (`@rbxts/jest` 3.16.0-ts.2 and its dependencies, all MIT, each
with its own licence; roblox-ts 3.0.0's `RuntimeLib`; provenance in its README) and two
hand-written specs in roblox-ts's compiled shape: `sum.spec` (2 passing tests) and
`wrong.spec` (one passing, one failing). `tests/engine_tier.rs`
`real_rengine_runs_real_jest_specs_and_gate_parses_them` runs it, copied to a temp folder with
a temp home and a dead port, through the r-engine `gate engine install` put in the user's own
`~/.gate` (only read) or `GATE_RENGINE` (never PATH), and checks counts, Jest's test names, the
`Expected`/`Received` message and the `engineFail` route. Without an r-engine it passes and
writes a `SKIPPED` line to stderr (visible without `--nocapture`). r-engine stays outside the
repo. First run on the PC with r-engine 0.32.0: passed, about 1.5 s.

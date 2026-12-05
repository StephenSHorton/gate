# Test speed on a busy PC

Gate's tests took about 13 min for a full `cargo test` on a quiet PC. Under 55-90% CPU from
another process the same run took 39 min, and 21 tests failed on timeouts. This note records
where the time goes, what changed, and how to measure again.

## How it was measured

`GATE_TRACE=<file>` (`src/trace.rs`) makes every gate process (the CLI and the serve a test runs
in-process) append one line per event: `<epoch ms> <pid> <ms> <what>`. The events are git runs
(`land::git*`, `deliver::git`, `Mirror::run`), HTTP calls from the CLI (`http1::request`), land
phases, and `cli start <subcommand>` (the subcommand only, never flag values). Because every
process writes epoch times, a test's processes line up on one clock. Tracing is off, costing one
env read, unless the variable is set.

The PC was busy throughout (`LoadPercentage` 63-88%, from other apps). Every test was run alone,
by exact name, from the built test binary:

    GATE_TRACE=trace.log target/debug/deps/land-<hash>.exe --exact <name>

## Findings

**Process spawns are the cost, not sleeps.** On this PC, starting any process stalls in steps of
about 0.5 s. The same stalls show for `git --version` and `cmd /c exit 0`, which do no work. The
times below come from 20 starts of each, measured in PowerShell:

    git --version: 436 517 41 994 2542 1010 93 57 47 42 88 553 61 54 550 63 544 982 1002 59 ms
    cmd /c exit 0:  67  71 37 514   64   62 568 47 558 520 1500 1435 64 72 234 516 68 703 58 593 ms

A fast start takes about 50 ms; about half of starts take 500, 1000 or 1500 ms. Windows Defender
real-time protection is on. Whether the steps come from Defender or from CPU contention wasn't
isolated (see open questions).

By comparison, an HTTP round trip to the in-process serve takes 1-3 ms. A record job (a lease or
a record read through the fake plugin) takes about 80 ms: the CLI polls every 80 ms and the fake
plugin every 30 ms. The settle and regen waits are 0 in tests (`GATE_LAND_SETTLE_MS`,
`GATE_LAND_REGEN_WAIT_MS`).

One world test, `owned_units_land_whole_into_the_shared_place_and_a_persons_edit_is_refused`,
took 290 s with 25 CLI runs. Its 413 traced git runs took 222 s, about 540 ms each, and 214 of
them took 400 ms or more. The test's own fixture git runs aren't traced, so the real share is
higher.

One `gate land --init` (`an_unchanged_main_is_already_landed`, first CLI run) took 17.9 s:

| phase                                   | ms (cumulative) | what ran                                        |
|-----------------------------------------|-----------------|-------------------------------------------------|
| repo find, tip, repo id                 | 5300            | 8 git runs (`show` of the project file twice)   |
| record read + lease, settle re-read     | 5500            | 2 record jobs, about 80 ms each                 |
| guard + plan                            | 6100            | ref read (2 runs), `show` again                 |
| worktree prepare                        | 7400            | `worktree prune/add`, `clean`                   |
| push (serve: bases refs, plan)          | 12500           | 8 git runs inside `POST /gate/push`             |
| push applied; serve's mirror commit     | 16900           | 8 mirror git runs under the Gate lock           |
| record, ref cache, regen                | 17900           | 2 git runs, 2 jobs                              |

The test's own setup cost 9.5 s before the first CLI run: 6 git runs for the project repo, and
the mirror repo's init and first commit (about 14 runs).

**Repeated questions.** Within one land, git was asked the same thing several times:

- `show <sha>:default.project.json` 2-3 times.
- `refs/gate/landed/<place>` 4 times (`Repo::landed` used 2 runs per read, and was read 2-3 times).
- `cat-file -e <sha>` and `merge-base --is-ancestor` twice each.
- `Repo::find` used 3 runs.
- `rev-parse --is-shallow-repository` and `rev-list --max-parents=0` on every land.

In the world test, `rev-parse --verify` ran 89 times (57 s), `cat-file -e` 38 times (23 s) and
`merge-base` 19 times (11 s).

**Why tests failed under load** (inferred from the failure kinds reported for the 39 min run and from reading the code; no test was run to failure under contention here). They hit fixed limits, not slowness as such:

- The CLI's 60 s HTTP read timed out while serve sat behind slow git runs under its lock.
- Serve's 120 s job timeout and the CLI's busy and apply waits.
- Test-side loops with fixed counts: `wait_attr` and `wait_planned` gave up after 200 x 25 ms,
  and the racer thread in `a_lease_taken_during_the_settle_wait_aborts_the_land` after 60 s.
- Choreography sleeps such as "sleep 1500 ms, then the other land is surely waiting". When the
  child gate took longer than 1.5 s to start, `lands_wait_for_each_other` never saw its
  `waiting:` line.
- `elapsed() < 30 s` asserts.

## What changed

1. **Fewer spawns per land** (`src/land.rs`, `src/record.rs`, `src/main.rs`):
   - `land::git*` memoize, per process, answers that can't change because every object they
     read is named by a full id: `show <sha>:<path>`, `rev-parse --verify --quiet <sha>:<path>`,
     a yes from `cat-file -e <sha>^{commit}`, `merge-base --is-ancestor <sha> <sha>`, and
     `rev-list --first-parent --max-parents=0 <sha>`.
   - The memo never caches refs, a commit's absence (a fetch may bring the commit), or failures
     other than "path not in commit". It keeps no answer over 64 KB and no `cat-file blob`
     (world units, up to MBs, are read about once per land), and clears itself past 4096
     entries in a long-lived serve. The unit test counts git runs per thread to prove a repeat
     costs none and that a "no" for a commit turns "yes" once it is fetched.
   - `Repo::landed` uses 1 run instead of 2, deciding "no ref" by exit code 1 (never by what
     git prints on stderr).
   - `Repo::find` uses 1 run instead of 3. It reads `<common>/config` to tell the usual layout
     from anything else: a `bare` key set to anything but false (`true`, `yes`, `on`, `1`, or
     the key alone) or a `worktree` key still asks `git worktree list`.
   - `record::repo_id` tells a shallow clone by `<git dir>/shallow` instead of asking git.
   - `land` reads the landed-ref cache once: only a land moves the ref, and this land holds the
     repo's land lock. The ref still moves by compare-and-swap.
2. **Fixtures with fewer git runs.** `set_test_config` in `tests/land.rs` and `tests/world.rs`
   writes `user.*` and `core.autocrlf` into `.git/config` instead of 3 `git config` runs. Land
   rigs run serve without a mirror, except `first_land_needs_init_then_lands_and_records_main`
   and `lands_wait_for_each_other` (`rig_mirrored`), which keep the mirror commits under the
   Gate lock while lands wait. No land test asserts on the mirror.
3. **Load-tolerant limits** (`gate::time_scale`, `gate::patience`, `gate::set_time_scale`):
   - `GATE_TIME_SCALE` (at least 1, default 1) multiplies only safety limits: the CLI's HTTP read
     (60 s), the busy wait (unless `GATE_BUSY_WAIT_SECS` is set), the apply and record waits,
     the land lock wait, `world` CLI waits, and serve's job timeout, session liveness,
     first-push patience and `gate test`'s push wait.
   - It never changes what a wait means: leases, settle and regen waits, and Studio boot or stuck
     budgets keep their values.
   - The test files `land`, `world`, `protocol5`, `mirror`, `studios`, `testrun` and `runner`
     default to 10. They pass the value to their CLI and serve children and call
     `gate::set_time_scale` for their in-process serves. Their wait loops are deadlines times
     the scale, as are their "exits within", "job.wait" and "elapsed() <" bounds. Lower bounds
     (`>= 2 s`) and the Studio boot and stuck configs are unchanged. `copies` and `oauth` have no
     such waits. `cli_json` has one bound, fixed by hand (below).
   - `http1::request` retries the connect errors a busy PC gives a live serve (no free local
     port, a timed-out handshake) for up to `patience(10 s)`. A refused connection (no serve
     there) still fails at once.
4. **Conditions, not sleeps.** `lands_wait_for_each_other` and
   `a_held_lease_waits_until_it_expires` read the child's stderr on a thread (`spawn_watched`)
   and wait for its `waiting:` line before they release the lock or move the clock. The tests
   are stricter now: before, a slow child made the "it waited" check pass vacuously or fail.
   - The racer's window in `a_lease_taken_during_the_settle_wait_aborts_the_land` is
     `settle_ms(1000)`, which grows to at most 3 s under the scale.
   - "Fails fast" bounds stay well under the limit they guard: `land_without_a_connected_studio`
     uses `patience(30 s)` against a `patience(120 s)` busy wait. `cli_json` uses 90 s against
     the default 120 s, since its busy wait is set to 1 s. In `protocol5`, "killed at once" is
     at most 12 s, against the 15 s a Studio gets to close by itself.
5. **Side by side.** `scripts/test-all.sh` builds once (`cargo test --no-run
   --message-format=json`) and takes the test executables from cargo's own list, never a glob of
   `deps/`. It runs the binaries from the repo root, `-j` at a time (default 3), each with
   `--test-threads` `-t` (default 4). It prints a summary and exits 1 if any binary failed.
   - Example: `scripts/test-all.sh -j 2 skill runner` runs just those binaries.
   - Arguments after `--` go to every binary.
   - nextest isn't installed, so there is no `.config/nextest.toml`.

### Isolation across test binaries (checked)

- Ports are `127.0.0.1:0` everywhere. CLI tests that must not reach a serve pass a dead port.
- Temporary folders and homes include the process id and a counter.
- Each file has its own desktop (`gate-p5-test`, `gate-runner-test`, `gate-studios-test`,
  `gate-testrun-test`, `gate-world-test`, `gate-clijson-test`).
- The orphan sweep kills only fake Studios whose command line names a file under that serve's
  own `copies` folder.
- Tests that look for fake Studio processes pick theirs by pid (`runner`, `studios`,
  `protocol5`) or by the command line naming their own copy file (`testrun`'s
  `wait_until_fakes_gone`). Before the review fix, `testrun` counted every fake Studio on the
  PC and compared the count with one taken before the run: a fake from another binary (or
  another `testrun` thread) starting or exiting meanwhile could fail it or hide a leak.
- The orphan sweep test (`runner`) only lists candidates and then looks for its own pid; it
  kills nothing it didn't start.
- Process-wide knobs (`set_session_live`, `set_time_scale`) are per test binary.
- `tests/world_fixtures.rs` uses `env!("CARGO_MANIFEST_DIR")`, which is fixed at compile time.

## Numbers

Each test ran alone, from its binary, on the busy PC. Spawns are traced git runs, counting the
CLI, serve and the land tests' fixture git (which goes through `Mirror::run`); the world tests'
fixture git isn't traced. Wall times vary with the other load (63-88% during these runs). The
spawn count doesn't vary: it is the number to compare.

| test                                                                        | before: wall / spawns | after: wall / spawns |
|-----------------------------------------------------------------------------|-----------------------|----------------------|
| land `fast_forward_lands_then_moved_main_is_refused_unless_forced`          | 136 s / 171           | 75 s / 87            |
| land `two_pcs_land_in_turn_through_the_place_record_and_a_stale_land_is_refused` | 215 s / 239      | 166 s / 110          |
| land `an_unchanged_main_is_already_landed`                                  | 138 s / 175 (also 113 s, 91 s) | 90 s / 86   |
| world `a_second_pc_lands_on_top_of_the_first_ones_stamp`                    | 115 s / 113           | 65 s / 74            |

Spawns fell by 35-54%. Two kinds of change are mixed in these counts:

- Product changes, which also help a real `gate land`: the memo, one-run `landed` and `find`, the
  shallow marker, and the ref read once. These save about 6-10 git runs per land CLI run. In the
  world test, which has no fixture or mirror git in its trace, that is all of the drop
  (113 to 74).
- Test-only changes: the config written instead of set (3 runs per fixture repo) and the
  mirror-less rigs. The rig mirror's init and commits are about 20 runs per land test.

In the two-PC run, the average git run took 1.3 s, against 0.96 s in its baseline.

**Not measured:** the full suite, alone or side by side. The rules for this work allowed only
named tests and a smoke test of `scripts/test-all.sh` on two small files (`-j 2 skill runner`:
both ok, 9 s and 10 s). How much running the files side by side saves (land, world and mirror
were about 4, 4 and 2 min one after another) is for the next release's full run to show.

## Still open

- **Mirror coverage in land tests.** 20 of 22 land tests now run serve without a mirror. Two keep
  it (`rig_mirrored`). Is that enough coverage of mirror commits running under the Gate lock
  while lands wait? Turning it back on everywhere costs about 20 git runs per test.

- **The 0.5 s spawn steps.** Whether they come from Defender's process scanning or from CPU
  contention wasn't isolated, and no system setting was touched. Measure with the other load
  stopped, or with a Defender exclusion for the target and temp folders if Stephen chooses one.
- **The CLI binary itself** is a spawn per command: 5-25 per test.
- **Serve's mirror commit** (about 8 git runs under the Gate lock per commit) and the bases
  refs in `deliver` (about 8 runs per push) are now the largest per-land costs that remain in
  serve. Both could be cut further (for example, read `user.name` once, batch the ref reads), and
  that would help the live serve too.

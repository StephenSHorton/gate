gate 1.10.1: fixes.

**To upgrade:** replace gate, run `gate plugin install` (copy and test Studios load it at their next start) and restart gate serve with `gate serve stop --handover` and `gate serve`.

**Fixed**

### `gate test` ends at once when the test Studio doesn't start the run

- On a busy PC a test Studio could load, take the run and never start it: run mode gave up after 10 s waiting to run and 5 s for its test args and said nothing, so `gate test` waited out its whole `--timeout` (900 s in one report) before exit 1. Run mode now waits up to 120 s, counted only while Studio lets it run (a CPU-starved Studio waits longer in real time), from when the plugin loads in run mode.
- When the run still can't start, the plugin says so (run mode ends itself with `notStarted`; so does a failed `ExecuteRunModeAsync`), and `gate test` ends at once: exit 1, `notStarted: true`, `error` starting `the test Studio didn't start the run`. Nothing ran, so it is never a test failure; run `gate test` again.
- Serve watches the start too: run mode now tells serve when it begins (plugin feature `testStart`). A test Studio whose plugin took the run but never began it within 180 s (waiting longer while the CPU is busy), or whose plugin never took the run, ends the same way, also when run mode died without a word. A test Studio with an older plugin keeps waiting until `--timeout`.
- Jest runs on its own thread, watched: if Studio ends that thread without a result (a script timeout, say), the run reports `the thread running Jest ended without a result` at once instead of hanging until `--timeout`.
- Under `--tier auto` a Studio follow-up that didn't start counts like one serve refused: the routed files are `notRun`, the engine results stand. `--then-studio` still exits 1 with the files not run, never as failures.

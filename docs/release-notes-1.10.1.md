gate 1.10.1: fixes.

**To upgrade:** replace gate, run `gate plugin install` (copy and test Studios load it at their next start), restart serve (`gate serve stop --handover`, then `gate serve`), and run `gate skill install` and restart agent sessions so they read the updated skill.

**Fixed**

### `gate land --wait` covers the wait for another land in the repo

- `--wait <s>` used to cover only the place's land lease. The repo's land lock (another `gate land` in the same repo, into any place) always waited a fixed 900 s, so a land given `--wait 3600` still gave up after 900 s. Now `--wait` is one budget for both waits, in `gate land`, `gate world pull --from shared` and `gate world adopt --shared`. The default stays 900 s.
- A land that gives up waiting for the lock exits 2, like one that gives up on the lease (it was exit 1). The error says what it waited for, how long, and that nothing was changed. The waiting line now shows the limit: `waiting: another gate land in this repo is running (up to <s> s, --wait)`.
- `--wait 0` now also means not waiting for another land in the repo: it gives up at once (exit 2) where it used to wait up to 900 s.
- Lands into different places of one repo still take turns. They share the one `.gate/land` checkout and its build output, so they can't run side by side.

### `gate test` ends at once when the test Studio doesn't start the run

- On a busy PC a test Studio could load, take the run and never start it: run mode gave up after 10 s waiting to run and 5 s for its test args and said nothing, so `gate test` waited out its whole `--timeout` (900 s in one report) before exit 1. Run mode now waits up to 120 s, counted only while Studio lets it run (a CPU-starved Studio waits longer in real time), from when the plugin loads in run mode.
- When the run still can't start, the plugin says so (run mode ends itself with `notStarted`; so does a failed `ExecuteRunModeAsync`), and `gate test` ends at once: exit 1, `notStarted: true`, `error` starting `the test Studio didn't start the run`. Nothing ran, so it is never a test failure; run `gate test` again.
- Serve watches the start too: run mode now tells serve when it begins (plugin feature `testStart`). A test Studio whose plugin took the run but never began it within 180 s (waiting while the CPU is busy, up to 540 s), or whose plugin never took the run, ends the same way, also when run mode died without a word. A test Studio with an older plugin keeps waiting until `--timeout`.
- Jest runs on its own thread, watched: should Studio end that thread without a result reaching the plugin (as a script timeout might; not seen in real Studio yet), the run reports `the thread running Jest ended without a result` instead of hanging until `--timeout`.
- Under `--tier auto` a Studio follow-up that didn't start counts like one serve refused: the routed files are `notRun`, the engine results stand. `--then-studio` still exits 1 with the files not run, never as failures.

### Accessories Studio attaches are no one's edit

- A land that writes a character with an `Accessory` (hair, a hat) no longer ends `changedDuringLand` (exit 2) because Studio attached the accessory after the write. Studio moves the `Handle` onto the body part's attachment and makes or joins the `AccessoryRigidConstraint` (or `AccessoryWeld`) under it; the read-back now knows that, so the unit is stamped as landed. A merge's read-back doesn't call that `contended` either. Only the `Handle`'s `CFrame` and that joint are let through, and only where the model has a `Humanoid` and the `Handle` really sits on the attachment; any other change to the model is still reported.

### `gate plugin install` keeps the plugin it replaces

- Installing over an older (or newer) Gate plugin used to overwrite it with no copy. Now the old file goes first to `~/.gate/plugin-backup/Gate-<UTC time>.lua` (never over an existing file), and the install prints where it went and the command that puts it back (`Copy-Item` on Windows, `cp` on a Mac), then restart Studio. `gate doctor --fix` keeps a stale plugin it replaces the same way (`fixed.pluginBackup` in its JSON).
- gate keeps the newest 5 of its own backups there and deletes older ones. Files there with other names (a copy made by hand) are left alone.
- If the copy can't be made (no home folder, `~/.gate` not writable), the old plugin is left as it was and the command exits 1.

### For gate's own development: real Jest in the tests, fakes rebuilt before a release

- `tests/fixtures/jest-engine` carries the real Jest runtime (`@rbxts/jest` 3.16.0-ts.2 and its dependencies, all MIT, with their licences). A new engine-tier test runs it through the r-engine installed in your `~/.gate` (only read) and checks that gate reads real Jest's results. Without r-engine it is skipped and says so. r-engine itself is still never in the repo.
- The release checks now say to run `cargo build --release --examples` before `cargo test --release --test studios` and the other test files that start the fake Studio, r-engine or viewer: a test file run by itself doesn't rebuild them, and during the 1.10.0 release a stale fake made 17 `engine_tier` and 2 `testrun` tests fail.

**Not tested**
- A test Studio that really fails to start its run: that path, the plugin's give-up and serve's start limit, ran with a stand-in Studio only. A normal `gate test` passed in real Studio with the new plugin (3 of 3).
- Accessories: the read-back was checked against a real Gateway character unit's bytes with Studio's recorded attach, not in a live land.
- The plugin backup ran live once on Windows (`gate plugin install` kept the 1.10.0 plugin). Restoring from it was not run.

**Checks:** every test file passed on Windows, except `studios`, where two timing tests (signed-out boot retry, auto-recovery move) each failed once under load and passed on reruns, alone and as a whole file. `plugin_luau` was fixed for the new started post and passes. The real-Jest engine test passed against r-engine 0.32.0.

gate 1.10.1: fixes.

**Fixed**

### `gate plugin install` keeps the plugin it replaces

- Installing over an older (or newer) Gate plugin used to overwrite it with no copy. Now the old file goes first to `~/.gate/plugin-backup/Gate-<UTC time>.lua` (never over an existing file), and the install prints where it went and the command that puts it back (`Copy-Item` on Windows, `cp` on a Mac), then restart Studio. `gate doctor --fix` keeps a stale plugin it replaces the same way (`fixed.pluginBackup` in its JSON).
- gate keeps the newest 5 of its own backups there and deletes older ones. Files there with other names (a copy made by hand) are left alone.
- If the copy can't be made (no home folder, `~/.gate` not writable), the old plugin is left as it was and the command exits 1.

### For gate's own development: real Jest in the tests, fakes rebuilt before a release

- `tests/fixtures/jest-engine` carries the real Jest runtime (`@rbxts/jest` 3.16.0-ts.2 and its dependencies, all MIT, with their licences). A new engine-tier test runs it through the r-engine installed in your `~/.gate` (only read) and checks that gate reads real Jest's results. Without r-engine it is skipped and says so. r-engine itself is still never in the repo.
- The release checks now say to run `cargo build --release --examples` before `cargo test --release --test studios` and the other test files that start the fake Studio, r-engine or viewer: a test file run by itself doesn't rebuild them, and during the 1.10.0 release a stale fake made 17 `engine_tier` and 2 `testrun` tests fail.

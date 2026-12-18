gate 1.10.0: agents share a PC's hidden Studios through a queue, built units can't land stale, land can take over a new place's template values, and specs run without Studio.

**To upgrade:** stop serve with `gate serve stop --handover`, replace gate, run `gate plugin install`, then start `gate serve` again and restart your own Studio. The protocol stays 11, so adopted copy Studios keep working. They keep the old plugin until they restart, though. Restart them with `gate studio down <id>` and `gate studio up <id>` to get the play guard, the world check and the per-byte colour compare. Reinstall the plugin on the PC that runs the shared Studio too. For engine-tier tests, run `gate engine install` once on each computer that runs them.

**New**
- **Queue for hidden Studios:** when there's no free slot or memory, `gate studio up --wait` and `gate test --wait` wait in serve's queue, first come, first served. They say who is ahead and what they wait for. `gate copy list` shows the queue.
- **Idle reclaim:** while someone waits, serve stops the copy that has been idle longest (no push, world job, edit or Studio MCP call for 90 s, or a play nobody works in for 15 minutes). It never stops a copy within 10 minutes of a world edit, during a job, test or sign-in, or while its world units or terrain hold edits that aren't pulled to disk. `gate studio up <id> --wait` brings a reclaimed copy back. The limits live in `~/.gate/budget.json`, and `reclaimLingerSecs: 0` turns reclaim off.
- **Who asked:** every Studio request carries a requester (`GATE_AGENT`, `GATE_CARD`, `GATE_SESSION` or the Claude Code session, else the worktree's folder). Queue lines, reclaim notes, events and `gate copy list` (`madeBy`) name it. Serve logs each queue and reclaim event to `~/.gate/studio-log.jsonl`.
- **`gate touch`:** tells serve that a copy is in use. `gate touch --hook` is a Claude Code hook for Studio MCP calls, which serve can't otherwise see. It is opt-in: install it in your own Claude Code settings (docs/agents.md, "The queue, reclaim and the play guard"). gate never installs it.
- **Play guard:** pushes and world jobs into a copy that is playing are refused (exit 2). Stop the play first.
- **Built units:** declare what a builder script builds from (`"gate": {"builds": {...}}` in the project file, shared globs in `gate-inputs.json`). `gate world pull <unit>` records the inputs in `<unit>.built.json`, `gate world stale` lists units whose inputs changed, and `gate land` refuses a stale or never-built unit unless you pass `--allow-stale <unit>`.
- **`gate world stamp`:** when a place adopts builds and its units are already current, stamp them once from `HEAD` instead of rebuilding (`<unit>...`, `--all` or `--all-places`). It vouches for units nobody rebuilt, so get the person's yes first.
- **`gate land --take-values`:** takes over property values that gate never set on instances that already exist: services, and the instances every new place starts with (`Lighting.Atmosphere`, `Bloom`, `Sky`, `SunRays`, `Workspace.Terrain`'s water). Read the place's values and get the person's yes first.
- **Fast tests without Studio:** `gate test --tier engine` runs specs in r-engine, a local Roblox engine emulator. `gate engine install` fetches the pinned r-engine 0.32.0 (SHA-256 checked) into `~/.gate/engine`, and `gate engine status` shows which one is in use. Files r-engine can't be trusted for are listed as routed, and `--then-studio` runs them in Studio. Plain `gate test` in Studio stays the check before landing. r-engine is GPL and installed separately: gate doesn't ship it.

**Changed**
- `--take-service-values` is now an old name for `--take-values` and covers the wider scope. A yes given for services alone doesn't cover template instances, so ask again. A serve older than 1.10.0 can't take template values: `gate land --take-values` refuses before it starts rather than land half.
- Terrain water values (`WaterColor` and the rest) land like service values instead of being refused as "already set in Studio".
- A Color3 counts as unchanged when each channel rounds to the same 0-255 byte, so a colour set in Studio's panel no longer reads as an edit. Write such a colour as bytes: `{"Color3uint8": [12, 84, 92]}`.

**Upgrade notes**
- An old plugin in a copy makes reclaim skip that copy, never stop it, because the plugin can't check the copy's world. Serve still refuses pushes into a copy it knows is playing, but the plugin's own last-moment check is missing. Restart old copies after `gate plugin install`.
- Serve handover carries each copy's idle and world clocks to the new serve. A handover file from 1.9.0 counts its copies as just edited, so reclaim waits 10 minutes before it can take them.
- Install the `gate touch --hook` hook only after this gate is installed. With an older gate on the PATH the hook's `gate touch` doesn't exist.
- Going back to 1.9.0 or older: those gates refuse a `budget.json` that has the reclaim keys (`reclaimLingerSecs` and the rest) in it.
- A gate older than 1.10.0 doesn't know `gate.builds` and lands without the stale check. A place's `GateMinGate` isn't raised for this: until every computer that lands has 1.10.0, a land from an older one can put a stale unit in.
- A place that declares builds reads every unit as never built until they are pulled or stamped. Plan a `gate world stamp` (with the person's yes) or a rebuild before the next land.

**Not tested**
- The queue, idle reclaim, the play guard, `gate touch` and the hook, and the world check before a reclaim: tested with a stand-in Studio only, not in real Studios.
- Built units, `gate world stamp` and the land check: tested with fakes only.
- `--take-values` and terrain water values against a real shared place, and how the per-byte colour compare reads in real Studio.
- `gate test --tier engine` ran live on Windows against r-engine 0.32.0 set through `GATE_RENGINE`. `gate engine install`'s real download, the Mac and Linux r-engine zips, `--then-studio` against a real Studio, and the engine tier on a Mac were not run.
- The Mac builds: <fill in after the Mac build>.

**Checks:** <fill in: test-all.sh run, clippy and luau-compile results, live Studio checks>.

---
name: roblox-gate
description: The one skill for Roblox Studio work (any card or task that uses Studio MCP or edits a Roblox place, alone or alongside other agents). Code is edited in git, pushed and playtested in your own hidden copy of the place through gate, and reaches the shared Team Create place only through `gate land`. So does world, as units, terrain boxes and service values, where the project has a world folder. Live world edits in the shared place are only for places without gate world and for hot-fixes the person says yes to, under Coord claims unless the place retired Coord (`gate world coord`). Use before the first gate command or Studio MCP call of any such card, and as the lead before starting several. A place without gate gets gate set up first (ask the lead).
---

# Working on a gate place
Run `gate workflow --json` in the intended worktree before starting and again before delivery. Use `--project <path>` for each project. Read the current setting every time, including when working without Hearth. Never change policy to unblock your task. If it changes or conflicts with your assignment, pause shared delivery and resolve it with the owner.

- **team**. Use a feature branch, its own worktree and a private copy. Push the feature branch when authorized, open a pull request against `landBranch` and hand off the link, SHA and test results. Stop there. Never merge, land or use `--integration-owner` unless explicitly designated to integrate after review.
- **solo**. Work and test in a private copy. The author handles authorized integration and landing from `landBranch`.
- **unset**. Follow project instructions. If delivery ownership is unclear, ask before merging or landing. Never infer solo from a quiet workspace.

Use `landBranch` wherever this guide says `main`. Check `registeredCopies` against `gate copy list` for the right place and live connection. Use `gate push --copy <id>`. Create a copy if missing. An offline registration alone cannot establish that Studio is connected.

One Team Create place, the **shared place**, is where everything merges. You don't work in it. You work in:

- **your branch**, in its own git worktree: all code, edited as files.
- **your copy**: a local `.rbxl` of the shared place (`gate-<card>.rbxl`), opened by a hidden Studio that `gate serve` starts on its own desktop. You push into it, playtest in it and break it freely. Nobody else sees it, and nothing in it reaches the shared place.

Code reaches the shared place only through `main` and `gate land`. So do **world units** (models and buildings built in your copy and kept in git) and **terrain boxes** (see "World"). Service values the project names (`"Lighting": {"$properties": {"ClockTime": 14.5}}`) land with the code too (see "World"). In a place with gate world, make no live world edits: a change to something not in a unit, a box or the project file gets one first. Live edits in the shared place are only for places without gate world and for hot-fixes the person says yes to (see "World edits"); run `gate world coord` once per card before any live world edit (see "Places that retired Coord").

Throughout this skill:
- "your card" is your Hearth card ref (for example `boxes#7`); `<card>` is its id form for gate (`boxes-7`: lowercase letters, digits and `-`)
- "you" is your session name
- "the person" is whoever owns the place (Stephen on his PC)

**Without Hearth** (you work alone, or a person runs their agents by hand): "your card" is a short task id you pick (`fix-door`), and blockers, questions and the hand-in go straight to the person. The Hearth steps (card threads, `hand_in`, `take_resource`, `p_machine`/`p_held`, the play lock) don't apply: follow the workflow above, and don't play the shared place. Coord claims matter only for live edits in a shared place that has `ServerStorage.AgentTools` and hasn't retired Coord (`gate world coord`). "For the lead" applies when you start several agents yourself.

This is the only Roblox skill. A place without gate (no project file with `servePlaceIds`) gets gate set up first ("Setting up a new place for gate"): ask the lead, and don't work in its Studio until then.

`gate <command> -h` lists every flag (never `--help` on Windows: it opens a browser). `--json` prints exactly one JSON object; exit codes are 0 ok, 1 error (the message says what to do next), 2 refused or not applied.

## Rules

1. **Your copy's Studio is yours; the shared Studio is not.** Every Studio MCP call carries your copy's `studio_id`. The shared place's `studio_id` is for the few live world edits left (see "World edits") and, rarely, a play under the lock (see "Playing in the shared place"). Never run `gate test`, edit scripts, experiment or play there, except a play under the lock.
2. **Code lives in git.** Edit files in your worktree, build, `gate push`. Never `multi_edit` or `execute_luau` a script's `Source` in any Studio: in your copy it's lost at the next restart, and in the shared place it is overwritten by the next land.
3. **One copy per card,** removed when the card is done (`gate copy rm <card>`).
4. **Never save or publish.** Never save the shared place (one save writes everyone's half-done work into version history). Never `save_place`, publish, or publish a package from a copy: the copy marker (`ServerStorage.GateCopy`) would go with it, and gate then refuses the real place's own Studio.
5. **One Studio session per place; never start or open a Studio yourself.** Only `gate studio up` starts one (hidden). Never open the shared place in a second Studio window or on another computer: one Roblox account gets one session per place, and a second one gets RCC-276 "Multiple Sessions Detected" and closes the first under every other agent. If a step needs the shared place and no `list_roblox_studios` row shows it, or you have no Studio MCP tools at all, stop: post a blocker in your card's thread saying the card must run on the PC with the place open and `gate serve` running. Don't explore. (A land that can't reach the place is the exception: hand in without landing, see step 8.)
6. **No input tests while the person is at the PC.** No `user_keyboard_input`, `user_mouse_input` or focus-grabbing harnesses unless they said they're away. Never use the Studio MCP `subagent` tool (Roblox's own playtest agent): it spends the person's capped Roblox AI usage and can't be steered.
7. **Never `Player:Kick()` in a test.** It pops a "Disconnected" modal. To end a test, stop play (below).
8. **Short Studio scripts, no undo.** `execute_luau` runs on Studio's main thread and freezes it until it yields: keep calls short and add `task.wait()` between chunks of heavy work. Never use undo (Ctrl+Z, ChangeHistoryService undo) and never create ChangeHistoryService recordings: in the shared place undo history is everyone's.
9. **Nothing that overrides gate's guards on the shared place without the person's yes:** no `gate land --force` or `--partial`, no `--force` or `--adopt` push into the shared place, no `gate land --replace` or `--take-ours`, no `gate world adopt <unit> --shared`, `gate world adopt terrain:<range> --shared` or `gate world pull <unit> --from shared` (it writes ids into the shared place; propose it and name the unit or range; the yes is for that one), no first `gate land --init` into a place that already holds someone's work or that the person didn't give this project. Each can throw away someone's work. The first `gate land --init` into an empty place (only Roblox's defaults) the person gave this project needs no yes: just run it. (In your own copy, `--force` is fine.)

## The workflow

### 1. Branch

```sh
git worktree add ../<repo>-<card> -b <card> main
cd ../<repo>-<card>
rokit install                     # the project's tools (blink, rojo, ...) when it has a rokit.toml
bun install && bun run build      # or the project's own build; a Luau project has none
```

Build before the copy's Studio starts: serve pushes the worktree's built project into the copy as soon as its plugin connects. Build tools come from rokit (`rokit install`), not from whatever happens to be on PATH: a build that says `'blink' is not recognized` (or `command not found`) is a missing tool, so run `rokit install` and build again.

### 2. Copy

```sh
gate copy new --id <card> --json
```

Run it from the worktree. The place is the one in the project's `servePlaceIds` (`--place <id>` if there are several; `--project <file>` if the project isn't `default.project.json`). It downloads the place's latest Team Create save (cached; at most one autosave, about 4 minutes, behind the shared place), marks it, and registers it for this worktree. Note `studioName`: the copy's file name, `gate-<card>.rbxl`. If the project has specs, use `gate copy new --id <card> --tests --json`: then `gate test --copy` can run them in this copy (see "Test").

- Exit 1 "gate isn't signed in to Roblox and has no API key": ask the person to run `gate login` (it needs their browser). Never run `gate login` yourself while they're away: it waits five minutes for a click.
- Exit 2 (401/403/409): Roblox refused the sign-in or key for this place. Tell the person; don't retry.
- Exit 1 "a copy named <card> already exists": `gate copy list` shows whose. If it's yours from an earlier run of this card, reuse it.

### 3. Start its Studio

```sh
gate studio up <card> --wait --json
```

Serve starts Studio on the copy on its hidden desktop. Always use `--wait`: it takes a place in serve's queue (first come, first served, `gate test --wait` too) and waits for a free copy slot or enough free memory instead of failing at once. It says what for, and your place in line with who is ahead, on stderr (`waiting in line: 2 of 3, for a slot ...`; `gate copy list` shows the `queue:`). Memory decides how many copies run; `gate copy list` shows how many more fit. Studios start one after another (`waiting for sign-in`: the next waits until the last one has signed in, usually about 7 s; two at the same moment can sign the person out of Studio). Don't loop on starts yourself. It does **not** wait for the boot. The copy boots in about 5-11 s, and its row isn't in `list_roblox_studios` until then. So after `gate studio up <card> --wait`, check `gate copy list --json` every few seconds (`Start-Sleep -Seconds 3` between checks) until your copy shows `state: "up"` (the Gate plugin in it connected), then go to step 4. `up` comes before the first push of your project: before you build on delivered code, wait until `firstPush` says `pushed` too (with its `ops` and `refused`). `failed` and `skipped` are final: read its `error`, fix that and `gate push` yourself (`firstPush` stays as it was).

Exit 1 with "no gate serve": the serve isn't running. Start it yourself when you need it, on the PC with the place's Studio: `gate serve --project <file>` as a background task, then wait until `gate status` answers (`gate serve add <file>` adds more projects to a running serve). Never make it start with the computer (no Task Scheduler, login item or service): gate runs only once something needs it.

### 4. Pick the Studio

Load the Studio MCP tools in one `ToolSearch` first (`select:mcp__Roblox_Studio__list_roblox_studios,mcp__Roblox_Studio__execute_luau,mcp__Roblox_Studio__get_studio_state,mcp__Roblox_Studio__start_stop_play,mcp__Roblox_Studio__get_console_output,mcp__Roblox_Studio__screen_capture,mcp__Roblox_Studio__script_read,mcp__Roblox_Studio__inspect_instance,mcp__Roblox_Studio__search_game_tree`).

Call `list_roblox_studios` and take the row whose `file` or `name` is your copy's `studioName`, **`gate-<card>.rbxl`** (its placeId is 0). Match on either: `file` is there from the start, while `name` can be null while Studio is still loading the place. That `studio_id` goes on every call from now on. Every restart of the copy (`gate studio down` then `up`, a low-RAM stop) gives it a new `studio_id`: look it up again, never reuse an old one.

`execute_luau`, `screen_capture`, `start_stop_play`, `get_console_output` and the read tools work in a hidden copy as in any Studio. Rows whose file is `gate-test-*.rbxl` belong to `gate test`: leave them alone.

### 5. Code

Edit in git, build, then:

```sh
gate push --json
```

A push delivers scripts, `$properties`/`$attributes`, meta files, `.txt`, `.json` and `.model.json` like Rojo; `.rbxm`/`.rbxmx` models are delivered whole and `.csv` as LocalizationTables; files it lists in `skipped` don't reach Studio, so don't rely on them. A model refused as edited in Studio means someone changed it there: bring the edit into the file, or `--force` only with the person's yes. A model whose root or a script inside it is open in a script editor isn't replaced or deleted (`failed`: "... is open in an editor in Studio"; no flag overrides it): in your copy close it, in the shared place ask the person to, then push again. From a worktree with one copy, `gate push` goes into the copy (`target: "copy:<card>"`). It is the same compare-and-swap as a push into the shared place, so a push after an unchanged build plans nothing. In your copy nobody else edits, so a refusal there means you changed a script in the copy's Studio by hand: don't; push again with `--force` in **your copy only** (`gate push --copy <card> --force`), which is fine because the copy is yours.

- Push exit 1 "copy <card> has no Studio connected": `gate studio up <card>`, then push again. A copy still booting makes the push wait by itself until it is up or serve gives it up (8 minutes at most).
- Never `gate push --shared` (or `--place`) from a card. In a project with `gate.requireCopy` it is refused. Otherwise it warns, and the next land of a new `main` overwrites whatever it put there that `main` lacks (an unchanged `main` is `alreadyLanded` and leaves it there).

**Shared files are git files.** Config, Style, HUD, the server's world module, the Blink definition: edit them in your branch like any file. These conventions keep merges clean: **only add** (a key, a component, a helper, an event) unless the card or the lead says to change existing behaviour; put additions at the end of their block; mark them `-- added by <card>`. Conflicts are resolved in git when you merge `main`, not by holding anything.

**Blink** (networking): the source is a `.blink` file in git (for example `net/net.blink`); the build regenerates the Luau (in test-gate, `bun run net`, run by `prebuild`). Add events, never reorder or remove other cards' events, mark yours `-- added by <card>`, and never edit or commit the generated files (they're gitignored). Event numbers change when events are added: anything that reads one (a test sending a raw buffer) reads it from the generated client module of the current build.

### 6. Playtest, freely, in your copy

Playtests happen here. There is no lock and no queue: the copy is yours. (Play in the shared place is rare and needs the lock: "Playing in the shared place".) Still:

- **Edit-mode checks first,** because they're faster than play: that your code loads (in `pcall`), your logic with test data, geometry with the lint.
- **Play:** `start_stop_play(true)`, then `execute_luau` with `datamodel_type` `"Server"` or `"Client"`; `start_stop_play(false)` when done. Play-mode changes are thrown away.
- **How to wait:** not inside `execute_luau` (Studio-side `task.wait` loops are refused in play and freeze Studio otherwise). Wait between tool calls with a short `Start-Sleep -Seconds 5`, then check again. That is for your copy only: never sleep or poll for the shared-place lock or for a path someone else holds.
- **Several players, at most 2:** in the Edit datamodel, `task.spawn(function() game:GetService("StudioTestService"):ExecuteMultiplayerTestAsync(2, {}) end)` (the second argument is required). The server and each client get their own rows in `list_roblox_studios` (rows that appear after the start); drive each with `execute_luau` in its datamodel. **Stop it** with `game:GetService("StudioTestService"):EndTest("done")` in the **Server** datamodel of the server row; `start_stop_play(false)` there can say "Game Stopped" and leave every test process running. Then `list_roblox_studios` again and check only your copy's Edit row is left. Each player is a separate Studio process counted against the PC's RAM.
- **A lighter load test:** one client, plus extra state made through the game's debug hooks, instead of more players. A `require` of a server module from `execute_luau` is a separate copy, not the one the game runs: read live state through the game's own debug hook (Boxes Inc: `World.DebugPort:Invoke("debugSnapshot")` in the Server datamodel).
- **Never `require` the Blink client from a test command.** A second copy of it in a Client datamodel has no listeners, and once that player has state it floods `Event queue of "..." exceeded 256`, which looks like a game bug but isn't. To send as a client, fire the Blink reliable remote yourself (a buffer: the u8 event number, then the event's fields), or click the real button.
- **Assets load lazily.** Right after Play starts, `ContentProvider:GetAssetFetchStatus` can say Loading or Failure for assets that are fine; check again in a later call.
- **Known console noise** (report only errors with a script name in the stack): "Asset type does not match" for ids `16888522xxx` (engine and avatar loads) and for `rbxassetid://203785492`.
- **Someone else's error in your playtest** (from `main`): note it in your thread and post it in their card's thread; don't fix their code in your branch.
- **Return one table from `execute_luau`:** only the first of several return values comes back (`return a, b` gives you `a`). Write `return { a = a, b = b }`.
- **Drive like a player** in driving tests: full throttle on straights, steer along waypoints with lookahead; report route time and top speed; log every hit with its position, and fix your own steering before calling a hit a layout problem.
- **Cloud services don't work in a copy** (`PlaceId` is 0): DataStores, MemoryStores, Teleports and MessagingService fail ("publish this place to the web"). The game's own Studio fallback (an in-memory store) is what runs. Data paths can't be proven in a copy; say so in `not_proven`. Never `SetPlaceId`/`SetUniverseId` a copy to real ids: it would write live data. Real DataStore and MemoryStore writes work only from a playtest's Server in the shared place, under its lock, never from Edit.
- **`require` caches by instance** in Edit-mode `execute_luau`: it returns whatever was loaded first. After a push, use `require(module:Clone())` (or `Coord.fresh(module)`), and refresh the modules it requires first. Requiring a module that builds things at load (a world module) runs that code: clean up what it made. Playtests always load fresh code.
- **Proof:** `screen_capture` works in a hidden copy. Record camera positions, take "before" shots before your first change and "after" shots from the same positions; copy the images from tool-results into the card's files folder. The first shot after the camera jumps may show coarse terrain: take a second.

Everything you do in the copy's Studio other than `gate push` is lost when it stops: a stop is a kill and saves nothing. That's expected; the copy is scratch.

### 7. Test

```sh
bun run test                                             # the templates define it as: bun run build && gate test
bun run build && gate test --json                        # every spec, one JSON object
gate test src/shared/ecs --json                          # only the specs under a folder (or one .spec.ts file; in a multi-place repo, places/<place>/src/...)
gate test -t "spin stops" --json                         # only tests whose full name matches
gate test src/shared/ecs --copy --json                   # the same, in your own running copy: no second Studio
gate test src/server/ecs --tier engine --json            # the inner loop: in r-engine, no Studio, no serve, seconds per file
gate test src/server/ecs --tier engine --then-studio --json   # then the routed files in one Studio test place
```

Flags: `[paths...] [-t <regex>] [--project <file>] [--timeout 300] [--wait] [--copy [<id>]] [--json]`. Build first: it pushes what the build wrote. The default project is `test.project.json`, else `default.project.json`; it should map `rbxts_include` to the real `include` folder (gate patches RuntimeLib itself). One that maps it to `.jest-roblox/include` fails in a fresh worktree, since only the old jest-roblox prep made that folder: fix the mapping in your branch.

**While you work, use `gate test --copy`** (paths go before it): it runs the build on disk inside your copy (pushed or not, deleted modules gone too), with no boot and no extra RAM. The copy must be up, not playing, and made with `--tests`; its edit mode is untouched, and gate never stops it. Your copy's world and Scripts run beside the specs, so whoever lands the work runs plain `gate test` once, on the commit that lands (see "Land"). If you hand in instead of landing, run only the specs your change touches. Exit 1 "loadstring is off in this copy": the copy was made without `--tests`. Use plain `gate test`, or make the copy again. Don't start Play or drive the copy until it is done.

**For the inner loop, `gate test <paths> --tier engine --json`** runs the specs in r-engine (a separate engine emulator; `gate engine status` says whether it is installed, `gate engine install` installs the pinned version: ask the person before the first install). No Studio, no serve, about 300 MB a worker and seconds per file, so use it while you iterate. **Exit 0 doesn't mean every file ran: read `complete` and `routed`** (or pass `--strict`, which makes routed files not run exit 1). `files[].routed.reasons` says why a file's r-engine results aren't trusted (unemulated APIs, long virtual time (`virtualTime`: physics, movement, waits), crashes, no tests, `studioOnly` globs in the project file's `gate.test`, a `// gate-test: studio-only (why)` line at the top of the spec). Every root is trusted. **An r-engine failure is never final** (`engineFail`; a crash or hang, `engineError`/`noResult`, too): most test failures pass in Studio (a crash or hang is more likely real, e.g. a loop you just added). Without a Studio run they still give exit 2 but are marked `unconfirmed` (`unconfirmed`, `[engine, unconfirmed]` in text): confirm with `--then-studio` before you fix anything, and never report one as a real failure unconfirmed. When routed files matter now, add `--then-studio` (one Studio test place for just those files; Studio's verdict decides). Its limits: virtual time (real-time waits pass), one DataModel per file (Studio shares one), no physics, no world folder content. **An engine pass never replaces a Studio run:** whoever lands still runs plain `gate test` first, and an engine pass is never what you hand in as tested (`tested` stays null).

**Test Studios don't take a copy slot,** so run `gate test` with your copy up; never `gate studio down` your copy to make room for a test. A test Studio still needs RAM: if there isn't enough, `gate test` exits 1 ("not enough free RAM"); run it again with `--wait`, which waits (up to 10 minutes) for RAM instead of failing.

Without `--copy` it is a one-shot run of the project's specs in a fresh hidden test Studio (`gate-test-<n>.rbxl`) that serve starts, pushes into and kills: exit 0 all passed, 2 some failed or a spec file failed to load (`failures` names file, test and message; `suiteErrors` the spec files that didn't load), 1 it couldn't run (`error` says why: no serve, no specs, no Jest, a changed RuntimeLib, not enough RAM, the Studio didn't start, `notStarted` (the test Studio didn't start the run: nothing ran, never a test failure; run it again), `--timeout`, or no test ran). It doesn't touch your copy, so run it with your copy up. Exit 1 "run gate plugin install": the Gate plugin in Studio is older than this gate; tell the person (installing it needs a Studio restart). Snapshots (`toMatchSnapshot`) and coverage aren't supported.

### 8. Land

Recheck `gate workflow --json`. In team mode, feature authors submit the PR and skip to hand-in below. Only the designated integration owner proceeds after review, using `--integration-owner` on every land command including previews.

For reviewed team work, sync the approved integration branch, build, run plain `gate test` once on its tip and start at step 3. Respect repository merge rules and permissions.

For solo integration or explicitly authorized local merges:

1. Merge the integration branch into your branch following repository commit conventions.
   ```sh
   git merge main
   ```
   If a unit file conflicts (`CONFLICT ... world/units/<unit>.rbxm`), run `gate world merge <unit> --json` (see "Unit file conflicts"), then `git commit` to finish the merge. Then build, `gate push` (into the copy), `gate world push`, plain `gate test` (the one full run, on the commit that lands), and playtest whatever the merge touched.
2. Fast-forward `main` to your branch where `main` is checked out (the main worktree):
   ```sh
   git -C <main worktree> merge --ff-only <card>
   ```
   (`git worktree list` shows the main worktree first). Don't use `git push . HEAD:main`: git refuses to update a branch checked out in another worktree. If it isn't a fast-forward, someone moved `main`: go back to 1.
3. `gate land --dry-run --json` says what would change, and writes nothing. Then `gate land --json` (from any worktree of the repo, or another clone of it on the same PC: serve takes the same project file from a clone that shares a remote with the served repo, into the places both list). It builds `main`'s tip in a clean checkout (`<main worktree>/.gate/land-<placeId>`), pushes it into the **shared place** (never your copy), and on a fully applied push records it in the place itself (`ServerStorage.GateLanded_<repoId>`: commit, branch, who, which PC, when; cached in `refs/gate/landed/<placeId>`, which gate also shares with the remote once `main` is pushed there: push `main` before landing, or `refPush.note` says it was skipped). Different places can build concurrently. Lands into the same place take turns in a repo through a local lock ("waiting: another gate land in this repo is running"), and across PCs through a lease in the place (`GateLandLease_<repoId>`; "waiting: another land into place ... holds the lease"). `--wait <seconds>` (default 900) is how long it waits in all, for the local lock and the lease; past it the land changes nothing and exits 2, so land again. `gate status` shows the place's record, the lease and `GateMinGate`.

- **Omitted world units** appear in `world.retirements` even when code is current. Review each with the person. A missing root needs no choice. Use `--preserve-unit ID` to leave a root in place and stop managing it. Only with explicit permission for that root, `--remove-unit ID` requests removal if unchanged and safe. What a `ProceduralModel` in it generated goes with it. Repeat per unit. An unresolved retirement blocks delivery, and its `reason` says why: do what it says first (a unit adopted on a branch that isn't merged yet wants that merge, not a flag). Only a root that no flag settles is deleted by hand in the shared Studio, with the person's yes for that one and any other unit's root moved out of it: land again and gate lets go of it. If it was changed in Studio, look at that change first and ask whose it is: Git only has the version that landed. Check the final receipt for `preserved`, `removed` or `missing`; after `state: "incomplete"`, read each `reason` and land again with the flags the message names.
- **Already landed** (exit 0, `state: "alreadyLanded"`): the place's record already names `main`'s tip (and this project file), so nothing was built or pushed. That's success; don't re-land with `--again` unless the person asks (it rebuilds and pushes the same `main`).
- **The build runs with your PATH.** The tools come from rokit: if land's build fails with `'blink' is not recognized` (or `command not found`), run `rokit install` in the repo and land again.
- **`warnings`** with `--json` are only in the JSON (not on stderr too). The `GateMinGate` one ("place ... has no ServerStorage.GateMinGate") comes with every land until the person sets it: it's theirs to act on, mention it once in your hand-in at most.
- **Doubled procedural models** are repaired by the land itself: after it wrote, it re-points the `Generator` of every `ProceduralModel` Team Create generated twice (`regenerated` in the JSON). A warning that some are still doubled, or were skipped, goes in your hand-in with their names; don't fix them by hand in the shared place. A warning that the plugin can't do it means the person runs `gate plugin install` and restarts Studio: tell them.

The shared place has to be open in the person's Studio with the Gate plugin connected. If it isn't (exit 1, "place <id> isn't connected to this gate serve: no Studio is connected ..."), hand in without landing and say so; never open it yourself.

**When land refuses:**

| Message | Why | What to do |
|---|---|---|
| `main moved since the last land: main <sha> doesn't contain <sha>, the commit last landed ...` (exit 2) | Someone landed a `main` yours doesn't contain; landing would revert their change. | Step 1 again (fetch first if `main` comes from elsewhere), fast-forward, land. Never `--force` without the person's yes. |
| `... was landed into place <id>, and this clone doesn't have that commit` (exit 2) | Someone landed from another clone or PC (gate already fetched your remotes once). | Get it from where they push (`git fetch <their remote>`, or pull `main` from there), merge their `main` into your branch, re-test, fast-forward `main`, land again. |
| `CONFLICT (content): Merge conflict in world/units/<unit>.rbxm` (from `git merge main`) | `main` and your branch both changed the unit. | `gate world merge <unit> --json` (see "Unit file conflicts"), then `git commit`. |
| `another land into place <id> holds the lease ...` (exit 2) | Another PC is landing right now. | Land again in a few minutes, or with a longer `--wait`. A lease from a land that died runs out by itself. |
| `... took the lease at the same moment` / `the land lease ran out during the build` (exit 1 or 2; nothing was pushed) | Two lands raced. | `gate land` again. |
| `this place needs gate <v> or newer` / `update gate` (exit 1) | The place's `GateMinGate` is newer than this gate. | Tell the person: gate needs updating on this PC (`gate serve stop --handover`, install the new gate, `gate plugin install`, `gate serve`; copy Studios survive and reconnect, but keep the old plugin until they restart, and stay `stuck` across a protocol change; the person restarts their own Studio). Hand in without landing. |
| `this clone is shallow` (exit 1) | gate names the record by the repo's root commit. | `git fetch --unshallow`, land again. |
| `place <id> has never been landed` (exit 2) | The place has no landed record yet (and no local ref). | An empty place (only Roblox's defaults) the person gave this project: `gate land --init`, without asking. A place that holds someone's work, or isn't yours to use: ask the person first. |
| `place <id> is already landed` (exit 2) | `--init` on a landed place. | `gate land` without `--init`. |
| `not landed, and nothing written: ... were landed from history main ... lacks` (exit 2) | Another land wrote those scripts (each `refused[].reason` says whose): from a commit `main` doesn't contain, one this clone doesn't have, or another repo. | Same repo: fetch, merge that commit into your branch, re-test, fast-forward `main`, land again. Another repo: tell the lead or the person. `--partial` only with the person's yes. |
| `not landed: Studio kept some scripts` (exit 2) | Someone edited those scripts in the shared Studio on the same lines; the record didn't move. | Read the `refused` paths and their `conflicts` (each clash: Studio's line, and the base, Studio and git text there). For more context, see what Studio has (the mirror branch `studio/<placeId>`, or `script_read` on the shared `studio_id`, read-only). Bring their edit into the source in your branch, re-test, fast-forward `main`, land again. Never `--force`/`--adopt` without the person's yes. |
| `failed` entries (ops not applied) | Someone was typing in the script, or it (or a script inside a model file gate replaces or deletes: `... is open in an editor`) was open in an editor. | `gate land` again; still open: ask the person to close it. |
| `<script> is open in an editor in Studio; close it there (nothing of <unit> was written; land again)`, or the same after `<path> comes with unit <other>, which waits: ` (exit 2) | Someone has a script open that `main` changed or deleted. Landing the unit would close their editor, and what they typed there could be lost. A unit that points at something the waiting one brings waits too. The code and the other units landed. | Ask the person to close it, then `gate land` again. |
| `the build ... failed` (exit 1) | `main` doesn't build in a clean checkout (a file you didn't commit, say). | Fix it on your branch, fast-forward `main`, land again. |
| `pushed, but couldn't record the land` (exit 1) | The record or the lease changed during the push (another PC's land got in). | `gate land` again; it re-checks against that land. |
| `not landed, and nothing written (code included): N world unit(s) refused` (exit 2) | You and a person in the shared place changed the same thing in a unit since the last land (`world.units[].conflicts`: base, main and live per clash), or `main` deletes something they edited or something points at. | Tell the lead or the person, with the conflicts. Theirs is right: build it into the unit in your copy, pull, commit, merge, land again. Yours is right, with their yes: `gate land --take-ours <unit>/<GateId>.<property>`. `--partial` (lands the rest) and `--replace <unit>` (yours whole, their edits gone) only with their yes too. |
| `... has a change a land can't write in place` (exit 2) | `main` changed something on the unit's root that Studio can't set on the live one. Nobody's edit is in the way. | Undo that change in `main`, or ask the person: `gate land --replace <unit>` puts your whole file over the unit, their edits in it gone. |
| `... the Gate plugin running in the shared Studio is too old to move what it generated`, or `... to see whether someone has that script open in an editor` (exit 2) | You moved a `ProceduralModel`, or changed, deleted or reordered a script (or what holds one) in a unit, and that Studio runs an older Gate plugin. | Ask the person to run `gate plugin install` on that PC and restart that Studio, then land again. |
| `terrain box <id>: N voxel(s) were changed both in main and in the shared place` (exit 2) | Someone painted live on voxels your change also changed (often paint over your cut); the message gives the count, bounds in studs and materials. Paint elsewhere in the box merges by itself. | Ask who painted it. Theirs is right, with their yes: `gate world adopt terrain:<id> --shared` takes the place's box into git (its box replaces your change: push it into your copy, redo yours on top). Merge the adopt commit into `main` before the next land, then land. Yours is right in those voxels, with their yes: `gate land --take-ours terrain:<id>` (their other paint stays), or `gate land --replace terrain:<id>` (your whole box). |
| `terrain box <id> was changed in the shared place since it last landed ... can't merge voxels` (exit 2) | That PC's Gate plugin is older and can't merge your change with live paint. | `gate plugin install` there and a Studio restart (the person's), then land again; or the two ways above. |
| `terrain box <id> already holds terrain ... no land of this repo put there` (exit 2) | Terrain from before gate. | Ask the person which of two, and do neither without their yes for that range: `gate world adopt terrain:<id> --shared` takes it into git (merge the adopt commit into `main` before the next land), or `gate land --replace terrain:<id>` puts yours over it. |
| `main changes material slot <n> ... holds voxels painted with that slot`, or `slot <n>: not set: terrain box <id> holds voxels painted with it` (exit 2) | Someone painted live with a slot `main` empties or gives another material (or a box using it didn't land); their voxels would change with it. | Ask who painted it: the box goes one of the two ways above, then land. |
| `slot <n>: a land set out to set it ... and didn't finish cleanly` (exit 2) | An earlier land stopped halfway, and the slot was changed since. | Ask who. Theirs is right: set the slot so in your copy, pull, commit, land. `main`'s is right, with their yes: `gate land --replace terrain:slots`. |
| `uses material slot <n>, which was repurposed` or `slot <n> was changed both in main ... and in the shared place` (exit 2) | Someone changed a terrain material slot live. | Ask who. Yours is right, with their yes: `gate land --replace terrain:slots`. Else use another slot in your copy, pull, land. |
| `can't land terrain boxes` (exit 2, code landed) | That PC's Gate plugin or serve is older. | `gate plugin install` there and a Studio restart (the person's), then land again. |
| `unit <id> holds content that isn't uploaded (...)` (exit 2) | A unit in `main` holds a mesh or image that was never uploaded; no other Studio could load it. | `gate world assets <id>` in your copy (see "World"), commit the unit and `world/assets.json`, merge, land again. `--force` lands it empty, and also skips the check that `main` holds the last land: only with the person's yes. |
| `... no land of this repo put it there` (exit 2) | The unit is in the shared place, but not from a land. | Ask the person: `gate world adopt <unit> --shared` makes what is there the unit (committed on your branch), or `gate land --replace <unit>` puts yours over it. |

The record lives in the place, so a land from another PC (a collaborator's own gate) is guarded the same way as one from yours, as long as their gate is 0.4.0 or newer. World units need 0.6.0 or newer on every PC: a land with 0.4.0 drops the units' stamps from the record, and one with 0.5.0 lands a unit whole over the live edits an earlier merge kept. So when a place starts using world units, tell the person it should get `GateMinGate` 0.6.0 (`gate land --min-gate 0.6.0`, once every PC that lands or pushes there has updated; `gate land` warns while it is lower). Properties and data files (`$properties`, meta `properties`/`attributes`, `.txt`, `.json`, `.model.json`) need 0.6.0 the same way: an older gate deletes the scripts made for `.json` files; `gate land` warns about it until the place's `GateMinGate` is 0.6.0. Never set `--min-gate` yourself: raising `GateMinGate` locks out the other PCs until they update, so it's the person's call.

### 9. Finish

Keep the copy and worktree while review or integration is pending. Clean up only after checking for unsaved work and active users.

```sh
gate copy rm <card>      # stops its Studio and deletes the copy
git worktree remove ../<repo>-<card>     # when the card's work is merged and landed
```

`gate copy list` marks left-over copies `stale` (down with their worktree gone, or a `gate test` place whose run ended, which only a running serve can tell); `gate copy prune` removes all of them. Prune only removes stale ones, so it never touches a copy in use.

- Release any Coord claims you took in the shared place (none in a place that retired Coord; `Coord.release(card)` returns the cards waiting; name them in your hand-in), and the play lock if you hold it.
- Follow-up cards you create are pinned to the PC that runs `gate serve` (`p_machine`) and held (`p_held`) unless the lead said to start them: the board starts cards on its own.
- Hand in the commit with `hand_in`:
  - `what_changed`: files and systems changed, every **Interface** you added (below), and any world paths you changed live
  - `how_checked`: `gate test` JSON counts and the commit it tested (`tested.commit`; say so when `tested.dirty` is true, and `tested.partial` means only some specs ran: expected when someone else lands, so name the specs; if you landed, give the whole run), lint counts, what the playtest showed, and the PR link for pending team work or the land (`main` sha, `landed`). `gate world status --shared --json` shows per copy the commit last tested there, how far it is behind `main` and the PR link for pending team work or the landed commit, how old the copy's base is (`behindSecs`) and whether its Studio version differs from the shared Studio's: re-test when your commit is behind `main`
  - `not_proven`: a one-line reason for each done-when point with no proof (data paths in a copy, an interface another card hasn't landed yet, a land you couldn't do)

## Resources: share the PC

Each copy Studio holds about 3.7 GB of RAM in Edit and 4.5 GB in Play, about 1 GB of GPU memory, half a core idle and about one core while playing. The person's own Studio and games run on the same PC.

- **CPU yields when the PC is busy.** Each hidden Studio (a copy, or a `gate test` run) and its multiplayer-test processes together get the lowest CPU weight once it has booted (`cpuWeight` 1; `gate copy list` shows it and `cpuSecs`): no limit while the CPU is free, the smallest share while the person's apps or other copies want it. So a copy can run slower when the PC is loaded: allow for that in timing checks, and don't read a low frame rate there as a game bug. If `gate copy list` shows a `cpuCapPercent`, a hard cap is on: it freezes the whole copy for a moment each time its share runs out, so short hitches in timing tests there are the cap, not the game.

- **Free memory decides how many copy Studios run.** A start, copy or test, needs the size of the biggest running Studio (at least 4.5 GB) plus 8 GB kept free, after what running Studios will still grow into; `maxStudios` (3) is only a ceiling on copies (`gate test` Studios don't count against it). `gate copy list` shows free RAM and how many more fit (`fits`). `gate studio up --wait` and `gate test --wait` wait for room and say what for; don't loop on starts yourself.
- **An idle copy may be stopped for someone waiting** (reclaim): while a `studio up --wait` or `gate test --wait` waits for a slot or memory, serve stops the copy idle longest (no push, world job, edit, MCP call or multiplayer test for 90 s; a play nobody works in for 15 min counts idle; never within 10 min of a world job or edit, never while a job or `gate test --copy` runs in it, never while it signs in), yours too. `lastKill` then says `reclaimed for <who> ...`. Bring it back with `gate studio up <card> --wait`; the first push puts your worktree's branch back, and serve keeps a copy whose declared units or terrain hold edits you haven't pulled, but edits outside units aren't seen: **pull world edits early** (`gate world pull`), which also lets an idle copy go again. With the person's MCP hook (below) Studio MCP calls count as use; without it a copy driven only through `execute_luau` or `screen_capture` looks idle after 90 s.
- **Don't push while your copy plays.** A push or world job into a copy that plays is refused (exit 2, `playing: true`, nothing applied): stop the play (`start_stop_play(false)`, or `EndTest` for a multiplayer test), then run it again.
- **Say who you are:** set `GATE_AGENT` (your agent name) and `GATE_CARD` (your card, e.g. `horton#1412`) in the environment of gate commands when your harness gives them; the queue, `gate copy list` and serve's log show them. Without them gate uses your session or worktree name.
- **The MCP hook is the person's choice:** `gate touch --hook` as a Claude Code `PreToolUse` hook on `mcp__Roblox_Studio__.*` (docs/agents.md "gate touch"). Never install it or edit anyone's settings yourself.
- **Stop your copy when you aren't using it** for a while (`gate studio down <card>`): waiting on a review, on another card, on the person. `gate studio up <card>` later restarts it and pushes your worktree's project again, but not your world: `gate world push <unit>` (and `terrain`) puts back what you pulled, and what you never pulled is gone, except in Studio's last autosave of the copy if it made one (`gate studio down --json` names its folder in `recoveryMoved`).
- **Multiplayer tests: at most 2 players,** stopped with `EndTest` as soon as the check is done.
- **Copies are muted** (Windows): `gate copy list --json` shows `sound` per copy (`muted`, `pending` until Studio opens its audio, `on`, `notMuted` with `soundNote`). Never use `--sound` (`gate studio up --sound`, `gate test --sound`) unless the person asks to hear a copy, not even when muted starts fail: gate never starts one with sound by itself, and a start that can't be muted fails with the reason and what to do (`gate can't start this hidden Studio muted`: tell the person). `NOT MUTED: ...` in `gate copy list` or `gate status` (`audible` in `--json`) means a copy can be heard in the person's speakers: tell them, with the reason (on a Mac every copy reads `notMuted`: there is no mute there yet).
- **Low RAM.** Below 6 GB free, serve stops idle copies first (no push, edit, Play or multiplayer test for 2 minutes; `gate copy list --json` shows `idleSecs`, `playing` and `lastActivity`), then the multiplayer-test processes of the newest copy; below 4 GB also `gate test` Studios, newest first (run the tests again with `--wait`). It never stops a copy in use: it warns loudly instead, and `gate copy list` shows `RAM LOW: ...` / `RAM CRITICALLY LOW: ...` (`budget.ramAlarm` in `--json`): tell the person at once. You see it as Studio MCP calls failing or your rows gone. `gate copy list --json` says why in `lastKill` (`low RAM: ...`). Wait for RAM, `gate studio up <card> --wait`, pick the new `studio_id`, carry on. If the person's PC is short of RAM, tell them at once.
- **Copy states** (`gate copy list --json`):

| State / field | Meaning | Do |
|---|---|---|
| `booting` | Studio started, plugin not connected yet | wait a few seconds; `gate push` waits by itself |
| `up` | plugin connected | work |
| `stuck` | Studio runs, plugin unheard for 30 s: a dialog on the hidden desktop, or a script hanging Studio (an endless loop of yours?) | `gate studio down <card>`, then `up` |
| `down` | no Studio | `gate studio up <card>` |
| `orphan` | its worktree is gone (`stale: true`) | `gate copy rm <id>` if it's yours, or `gate copy prune` |
| `stale: true` | left over: worktree gone, or a `gate test` place whose run ended | `gate copy prune` |
| world in the copy behind the shared place | a person changed it there since your copy's save | `gate copy refresh <card> --paths <units>` for a few units now, or after the next autosave `gate copy refresh <card>` (pull your own world edits first) |
| `Studio is signed out: sign in to Roblox Studio on this PC` (from `gate studio up`, `gate test`, `gate push`, `lastKill`, `gate copy list`) | nobody is signed in to Studio, so no hidden Studio can boot; gate stopped the one that tried and starts no more | **tell the person once, and stop trying:** retries can't help. gate notices the sign-in by itself within seconds (`gate copy list --json` has no `signedOut` any more); run your command again then, or once they say they signed in. Only if it still refuses then: `--force` (`gate studio up <card> --force`, `gate test --force`) |
| `note: still booting after 45 s, but ...` | a slow boot, not a broken one: its log still moves or the PC's CPU is full | wait; gate gives it up to 180 s |
| `lastKill: boot timeout: ...` | plugin didn't connect. Stuck (no sign of moving after 45 s): serve starts Studio once more by itself, muted as before (a copy still `booting` or `up` after that is fine), and only a second timeout leaves it `down`. `... It was slow rather than stuck`: it still moved after 180 s; no retry. The Studio log tail follows | slow: start it again when the PC is less busy, and start fewer at once. Stuck: a dialog that is up, or no Gate plugin: run `gate doctor` (Studio's sign-in, the Gate plugin, RAM) and tell the person what it fails or warns about |
| `lastKill: boot timeout: ... connected ... but gate serve refused it: plugin speaks protocol ...` | the Gate plugin installed in Studio is older (or newer) than this gate | tell the person: `gate plugin install` (copy Studios load it at their next start) |
| `lastKill: Studio exited by itself (exit code 0x80000003)` | Studio crashed (often out of graphics memory) | if world edits weren't pulled, note the folder under `~/.gate/recovery-moved/` that `lastKill` names (Studio's last autosaves of the copy, expire 14 days after last modification; `up` clears `lastKill`) and look with `gate view <file>`. Then `gate studio up` again; if it repeats, fewer copies. Pull often |

## World

**In your copy, world goes in git as units.** Build a model in your copy, then `gate world add Workspace.Map.Harbor --owned` (needs `"gate": {"world": "world"}` in the project file) and commit `world/`. gate sets git up itself: it writes the `.gitattributes` line at the top of the repo and sets `diff.gate-world.textconv`; commit `.gitattributes` with the unit. The `world/` folder sits beside the project file (`places/<place>/world/...` in a multi-place repo). After that, `gate world pull <unit>` takes what you built since, `gate world status` says whether the copy and the file differ, and `gate world push <unit>` puts the files into a copy (a new copy, after merging `main`, after a checkout). **Name your units:** never a bare `gate world pull` in a repo with other people's units. A push of several can exit 2 with some pushed and some refused: read each unit's `state`. `git diff` reads units in words. A push refuses a unit edited in the copy since its last pull or push: pull it first, or `--force` to throw those edits away. **A person's live edit to a landed unit** (a land clash where the person says live's value is right) reaches git with `gate world pull <unit> --from shared` (with the person's yes): on your branch with the world folder clean, it writes what the shared place holds into the unit's files and nothing else (no commit, no stamp; parts the person added get a `GateId` in the shared place, under the land lease). If the person moved the unit, lands refuse it until `world/units.json` has its new path: the pull's warning says so. Review the diff, commit, push the unit into your copy (`gate world push <unit> --force`), and merge as usual. Where the project switches on the world mirror (`"gate": {"world": "world", "worldMirror": true}` in the project file serve binds to the place, per project, the person's call; it runs only under `gate serve --mirror <repo>` with a Gate plugin that has it), the mirror branch `studio/<placeId>` also holds landed units as the shared place has them (`world/units/<id>.rbxm`; `git log -p studio/<placeId> -- world` reads people's live edits in words, `Gate-Live-Changed:` trailers); it only reads, so it changes nothing about the steps above. **Code stays in the project, not in units:** `add` and `pull` refuse a unit holding a script the project also delivers at the same path (move the mapping out of the unit's path, or the unit away from it: deleting the script from the copy doesn't last, `gate push` puts it back), and warn about other scripts in a unit (they land as world, unguarded by provenance: move them into the project). Details: docs/agents.md "World".

**Terrain in your copy goes in git as boxes** of 128 studs: `gate world add terrain:0_0_0..1_0_1` (corners in box units, both ends inclusive) declares them, says which studs they span, and pulls their voxels (`world/terrain/<box>.vox` and `.rbxm`) and the material slots (`slots.json`). You can declare an empty box first and sculpt after. The surface of a filled voxel sits above the height you filled to (filled to y 16, surface at y 18): raycast for the ground before you place anything on it. `gate world pull terrain` takes what you sculpted since (only changed boxes are written), `gate world push terrain` puts the files into a copy (slots first, then each box, read back), `gate world status terrain` says per box what differs. `slots.json` is the whole place's: a pull merges the copy's slot changes into it, and refuses a slot both sides changed (the error names the fix). Committed boxes land with `gate land`: a box someone painted live since it last landed is merged per voxel (your changes written, their paint kept), and only voxels both of you changed refuse the land, with how many and where (see "When land refuses"). Terrain that was there before gate: propose the range to the person, and with their yes `gate world adopt terrain:<range> --shared` takes it into git first. Merge the adopt commit into `main` before the next land: until then a land that needs one of those boxes or slots is refused for everyone. Details: docs/agents.md "Terrain" and "Terrain lands".

**Units land with the code, merged.** Every unit in `world/units.json` reaches the shared place through `gate land`, after the code: what `main` changed since the last land goes in property by property, and what people changed there meanwhile stays. If you and a person changed the same property, the land refuses whole and writes nothing (see "When land refuses"). Add a unit with `--owned` when the code builds it (a builder script, a procedural model). Then:

- **One unit per exhibit or building**, at its own path (`Workspace.Gym.Exhibits.Pinball`). **Never a unit for a shared parent** (`Workspace.Gym.Exhibits` itself): units don't nest and the parent is everyone's.
- **Generators are deterministic and built around the centre of `Size`:** a `ProceduralModel`'s output (its `GeneratedFolder`) depends only on its properties and the generator, and is laid out around the model's centre, so it lands the same wherever the unit stands. gate keeps that folder in the bytes, and a land never counts a change there as an edit (Studio regenerates it); `git diff` shows it as `derived: N instances`. In your copy a regeneration still reads as an edit: `gate world pull <unit>` after changing a generator. The `Generator` module stays code in git; the reference to it is re-pointed after each land and copy push (a missing module is a warning).
- **Never hand-place or hand-edit a unit in the shared place**, not even to fix it: change it in your copy, pull, commit, merge to `main`, land. A builder script may destroy and rebuild its model in your copy: the pull keeps the ids, and the land sends only the properties that changed. Keep the script in git and run it in the copy: deliver it as a ModuleScript with a copy-only project file (the Boxes Inc repo's `places/gym/copy.project.json` adds the tools under `ServerStorage`; `gate push --project <that file>`) and `require` a clone of it, parented beside the original (builders often read `script.Parent`; destroy the clone after).
- **Lighting and other service values go in the project file**, not in a unit: `$properties`/`$attributes` on the service node (`"Lighting": {"$className": "Lighting", "$properties": {"ClockTime": 14.5, "Brightness": 2}}`). Every push and land delivers them with the code, per property like any delivered value; only the keys you name are yours, the rest of the service stays everyone's. A key you add is taken over in your copy whatever it held; in the shared place a land leaves it alone and lists it as not delivered, until you read the place's value, get the person's yes and run `gate land --again --take-values` (the old `--take-service-values` still works). `Workspace.Terrain`'s values (`WaterColor`, `WaterWaveSize`, ...: `$properties` on a `"Terrain": {"$className": "Terrain"}` node under `Workspace`) work the same way. So do `$properties` on an instance the place template made, when the project names it (`Lighting.Atmosphere`, `Lighting.Sky`, `Lighting.Bloom`, `Lighting.SunRays`): a land without the flag fails on them ("already set in Studio and gate didn't set it", the flag named) and doesn't record (its code may already be in the place); the same land again with `--take-values` (`gate land --init --take-values` for a first land) takes those property values over (`--dry-run` lists them under `taken`). It never takes scripts, models, tables, a `.txt` file's text or attributes (those still need `gate push --adopt`; an attribute among the keys still fails the instance), so prefer it to `--adopt` or `--force`. It needs a serve from this gate: on an older one gate refuses the land before it writes anything (restart serve once, with the person's yes). Delete a service's values but keep its node (`"Lighting": {"$className": "Lighting"}`) so gate takes its stamp and attributes off. A key a plugin can't set (`Lighting.Technology`) is listed as not delivered: ask the person to set it in Studio. Lighting's children (`Atmosphere`, `Sky`) are units.
- **Welds to another unit** travel beside the file (`units/<id>.joints.json`; the pull warns) and are made again after every land: commit that file too.

**Units a builder makes are built units: declare what they are built from.** For every unit a builder script makes (`tools/**`, a generator run in your copy), add a build to the place's project file, beside `"world"`: `"gate": {"builds": {"<unit>": {"builder": "tools/<place>/<Builder>.luau", "inputs": ["<repo-relative glob>", ...], "sets": ["<set>"]}}}` (`steps` instead of `builder` for several builders in order). Inputs are repo-relative, from the repo's top: name the **sources** git carries (`places/base/src/shared/bodyLooks.ts`), never compiled `out/` files. Shared code used by units in several places goes in a named set in `gate-inputs.json` at the repo's top. Declare generously (whole folders, the shared sets): a missed input is a unit that looks fresh and isn't.

- **Rebuild, then pull it by name.** `gate push` (after the build) so your copy runs your worktree's code, run the builder(s) there, then `gate world pull <unit>`: the named pull writes `world/units/<unit>.built.json` (what it was built from); commit it with the unit. A bare `gate world pull` records no builds.
- **Run `gate world stale` before handing in and before `gate land`** (`--all-places` when you changed shared code other places build from). Each stale or never-built unit says its `fix`: rebuild with its builder in your copy, `gate world pull <unit>`, commit. Another place's stale units are that place's card: say so in your hand-in.
- **`gate land` refuses** a stale or never-built unit of the place it lands. Rebuild it; never `gate land --allow-stale <unit>` without the person's yes.
- **Adopting builds: `gate world stamp <unit>... | --all | --all-places`.** A place that just declared builds has every unit `neverBuilt`. If the units were checked as current, `gate world stamp` writes their records from `HEAD` (marked `stamped`) without a rebuild. Use it once, when adopting builds, and only with the person's yes: it vouches for units nobody rebuilt. Commit first (it refuses uncommitted inputs, builders, unit files or declarations), then commit the records. `--force` replaces a real build's record: never without the person's yes. `--all`/`--all-places` skip (and list under `skipped`) units not declared yet or already really built. `gate world stale` and `gate land` list stamped units; a rebuild and `gate world pull <unit>` replaces the stamp with a real record.

**Meshes and images made in your copy get uploaded first: `gate world assets [unit]`.** An `EditableMesh`, an `EditableImage` or generated content lives only in that Studio's memory, so a pull refuses a unit holding one (`unuploaded`), and `gate world add` declares it but exits 2. Studio saves such a mesh as empty and a land can't see it afterwards, so upload before you push or merge over it too: only pulls, `gate world adopt --shared` and `gate copy refresh --paths` refuse (`gate view --copy` warns). Made in the shared place's own Studio, whoever made it uploads it there. An upload can't be undone: `gate world assets <unit> --dry-run` first lists what goes up and as whom. Then run `gate world assets <unit>` in the worktree with your copy up: it uploads them as the experience's owner (the group, on a group's place), swaps the asset ids in (a MeshPart stays the same instance) and pulls the unit. Commit `world/assets.json` with the unit, merge and land as usual. Then:

- **It failed partway:** run it again. What was uploaded is recorded and isn't uploaded twice.
- **It can't tell the owner:** the project file names it (`"gate": {"assetCreator": {"group": <id>}}`). Ask the lead for the group id, don't guess. A group upload refused for permission means the signed-in account's role can't create group items: tell the lead, and don't switch to `--user` on a group's place (other accounts couldn't load the meshes).
- **New uploads are moderated:** the shared place may show them empty for a while after the land. Say so in your hand-in.
- **`gate land --force`** lands a unit whose content still isn't uploaded, empty: only with the person's yes.

**Unit file conflicts.** git can't merge a unit's bytes, so when `main` and your branch both changed one unit, `git merge main` leaves `world/units/<unit>.rbxm` in conflict. Never pick a side with `git checkout --ours/--theirs` by habit: run `gate world merge <unit> --json` in the worktree. It takes base, yours and `main`'s from git, puts yours into your copy, applies what `main` changed property by property, pulls the result and `git add`s the unit's files; you `git commit`. It refuses (exit 2, nothing written):
- `editedInCopy`: your copy holds edits you haven't pulled. Yours: `git merge --abort`, `gate world pull <unit>`, commit, merge again. Not needed: `gate world push --force <unit>`, then merge.
- `conflicts` (each with `base`, `ours` = your branch, `theirs` = `main`, and `take`): both changed the same property differently. Decide per clash which is right (ask the card's lead or the person when it's someone else's work), then `--take <take>=ours` or `=theirs` (repeat it), or `--ours`/`--theirs` for all of them; or rebuild that bit on your branch. `--dry-run` shows the plan without touching the copy.
- A unit added on both branches, or deleted on one: take one side's files with git, `gate world push <unit>`, and redo the other side's change.
- Terrain box files aren't merged by git: take one side's `world/terrain/<box>.vox` and `.rbxm` together with git, `gate world push terrain`, and redo the other side's change.

## World edits

**Check first: `gate world coord`** (or `coordRetired` in `gate world status --json`), and whether the project file has a world folder (`"gate": {"world": "world"}`). `gate world coord` reads only the project file. When it says Coord is retired, follow "Places that retired Coord" below instead of this section's live edits and Coord claims.

**In a place with gate world, make no live world edits.** Every world change is a unit, a terrain box or a service value: build it in your copy, `gate world pull <unit>`, commit, merge to `main`, `gate land`. New world (an exhibit, a building, a builder script's output) is a unit from the start: `gate world add <path>` in your copy (`--owned` when code builds it). Something already in the shared place but not in git: propose taking it in, and with the person's yes for that one, `gate world adopt <unit> --shared`, or name the service value in the project file.

**Terrain inside a declared box is not a live edit:** sculpt it in your copy and land it. Painted live, the next land of that box keeps the paint beside your change; where both changed the same voxels it refuses until the person says whose is right (with their yes, `gate world adopt terrain:<box> --shared` takes it into git, as it does a range never declared).

**Live edits in the shared place** (its `studio_id`) are left for two cases, under Coord claims where the place keeps Coord:

- **A place without gate world** (no world folder in its project file): world changes go live, as before.
- **A hot-fix the person says yes to:** only the change they named, claimed and released at once. In a place with gate world this also covers what isn't a unit, a box or a service value yet, when the person would rather have it edited live than taken into git: ask first. Inside a unit or a declared box the next land merges with the fix (it is a person's live edit); to keep a unit's fix in git, `gate world pull <unit> --from shared` (with their yes).

Keep those edits as small and as few as you can:

- **Generated content stays code:** builder code in git (`tools/*.luau`). In a place with gate world its output is an owned unit, landed. Elsewhere, run it in your copy to try it and lint it, then in the shared place under a claim. It checks `Coord.mayEdit` at the top, rebuilds only paths you hold, and is safe to re-run.
- **Short scripts and no undo** (rule 8) matter most here: a long call freezes the person's Studio, maybe while they're in it.
- **Never rebuild, move or delete anything outside your claim,** even to tidy. **Never run a generator** that rebuilds shared content (on Boxes Inc, `ServerStorage.PlotTools.BuildPlots`); placing into your own claimed folder is fine.
- **Shared parent folders** (`Workspace.Gym.Exhibits` and the like) are nobody's: find-or-create in one `execute_luau` call (`FindFirstChild`, create only if missing; one call can't be interrupted, so two agents can't both create it). Never delete, rename or rebuild one; only your own child of it is yours.
- **While someone plays the shared place, its Edit datamodel is unreachable**, Coord included. An edit or Coord call failing with "not available in Play mode" wrote nothing: wait until `get_studio_state` shows Edit, re-read what you were changing, and redo it. If play keeps cutting off your edit, ask the lock holder in their card thread for a gap before their next play. (`Coord.editWindow` binds only Coord's own lock, which nobody takes now.) If nothing else is left to do while you wait for Edit or for a held path, end your turn with Hearth's wait (on the holder's card, or a date a few minutes ahead); never sleep or poll.

**Bringing the shared place's world into your copy:**

- **A world change shows up in a copy** only after the shared place's next autosave (about 4 minutes): then `gate copy refresh <card>` rebuilds your copy from that save and restarts its Studio, and the first push on connect puts your branch back (pick the new `studio_id`). World edits made only in your copy are lost: pull them first (`gate world pull <unit>`). It refuses while the copy plays, runs a multiplayer test or a push into it runs; "already has the newest save" means the autosave hasn't happened yet.
- **Just a few units, now:** `gate copy refresh <card> --paths shelf,Workspace.Map.Dock` swaps only those (unit ids or paths) into your running copy, read live from the shared Studio: no autosave wait, no restart, the rest of your copy and your files untouched. A unit you edited in the copy is refused (pull it first, or `--force`); afterwards `gate world pull <unit>` takes the refreshed unit into your worktree. It needs the shared place open in Studio on this PC's serve.

### Places that retired Coord

A place retires Coord for world edits with `"gate": {"world": "world", "coordRetired": true}` in its project file (one place at a time, Test Gate first, each with the person's yes). The switch is the project's: a project serving several places (`servePlaceIds`) retires Coord in all of them. `gate world coord` says whether the place you work in has (exit 0 either way; `coordRetired` in `--json`). In a retired place:

- **Take no Coord claims and make no live world edits** for anything gate carries. Every such world change is a unit, a terrain box or a service value: build it in your copy, `gate world pull <unit>`, commit, merge to `main`, `gate land`. Something not yet in a unit (an exhibit, a building) gets one: `gate world add <path>` in your copy, or, for what already stands in the shared place, `gate world adopt <unit> --shared` (with the person's yes).
- **What gate doesn't carry yet stays live under Coord** (partial retirement): terrain outside declared boxes, service values the project doesn't name. Take it into git where you can (declare the box, name the value); otherwise it is a hot-fix: ask the person first, and take Coord claims for it as below.
- **Coord stays in the place for hot-fixes:** a live fix only when the person says yes, under a Coord claim, released at once. Inside a unit or a declared terrain box, the next land merges with it (it is a person's live edit to gate).

To retire Coord in a place (the lead, with the person's yes): `Coord.summary()` shows no open claims; every exhibit and building is a unit (`gate world add` in a copy, or `gate world adopt <unit> --shared`), landed; then set `coordRetired` in the project file, commit it to `main`, and tell the agents on that place's cards. `AgentTools.Coord` is not deleted.

### Coord claims (shared place only)

Coord (`ServerStorage.AgentTools.Coord`) is the only truth about who holds what in the shared place. Call it with `execute_luau` in the shared place's **Edit** datamodel.

- Coord in your copy is a stale copy of the shared one: claims there protect nothing. Never claim, release or read claims in a copy. A `claim` or `want` made in a playtest's Server datamodel vanishes when the test stops.
- A thread message about a claim may be out of date, and an empty `Coord.summary()` is no promise: try the claim. Every claim call returns the summary too.
- Claim before your first live edit, and claim anything new before you create it. A claim covers everything below its path: claim your own model or folder, never a parent of other people's work. If you need a world path your card doesn't list, claim it and say so in your thread.
- A claim is all or nothing; a refusal changes nothing. Claim your own area on its own first.
- Refused: don't edit there. Line up with `Coord.want(card, you, path)` and keep working elsewhere; retry between steps (a freed path is kept for the first waiter for 2 minutes). For a small change inside someone else's claim, ask in the holder's card thread (`to_agent`) with the exact paths and change.
- **Property edits in one call:** claim, change and `releasePath` inside one `execute_luau`, returning before and after values.
- Sweep cards: one sub-tree at a time, `Coord.claimAvailable` for lists; hold only your own territory between steps.
- Something outside your territory that nobody holds: post its exact path and the change to the lead and keep building in your area until you get a yes.
- Release with `Coord.releasePath(card, path)` as soon as you're done; `Coord.release(card)` at the end.
- Never use Coord's own playtest lock or queue (`Coord.lockPlaytest`, `unlockPlaytest`): Hearth keeps the lock (next section). Script paths need no claims; they're git files.

```lua
local Coord = require(game.ServerStorage.AgentTools.Coord)
local ok, conflicts = Coord.claim("boxes#7", "your-session-name", { "Workspace.Gym.Exhibits.Forklift" })
return { ok = ok, conflicts = conflicts, summary = Coord.summary() }

-- refused, need it later: line up (returns your place in line)
Coord.want("boxes#7", "your-session-name", "Workspace.Gym.Walkway")

-- a sweep: take what's free, report what's held
local got, held = Coord.claimAvailable("boxes#10", "your-session-name", { "ServerStorage.PlotTemplate.WallBack" })

Coord.mayEdit("boxes#7", "Workspace.Gym.Exhibits.Forklift.Mast") -- true if yours or unclaimed
Coord.touch("boxes#7")   -- refresh a long-running claim (stale after 3 hours)
Coord.summary()          -- who holds what, who waits
Coord.log(30)            -- the last 30 claim / release events

-- a property edit: claim, change, release, all in ONE call
local okP = Coord.claim("boxes#10", "your-session-name", { "ServerStorage.PlotTemplate.DockDoor" })
if okP then
	local door = game.ServerStorage.PlotTemplate.DockDoor
	local before = door.Material
	-- ... change it ...
	Coord.releasePath("boxes#10", "ServerStorage.PlotTemplate.DockDoor")
	return { before = before, after = door.Material }
end

local _, waitingForMe = Coord.release("boxes#7") -- finishing
```

## Playing in the shared place (rare)

Playtests belong in your copy. Play the shared place only when the check needs it (a real DataStore write, say). A play there takes over the whole Studio and blocks every live edit, so it goes under a per-computer lock that Hearth keeps (without Hearth, don't play it: ask the person). `<COMPUTER>` is this machine's name as Hearth shows it (`$COMPUTERNAME` on Windows, for example `PlayLock.DESKTOP-STEPHEN`).

- **Before Play:** Hearth's `take_resource` with `name: "PlayLock.<COMPUTER>"`, `wait: true` and `minutes` for the play (30 if left out). Free: you hold it. In line: end your turn at once. Don't call it again, sleep, `Monitor` or check Coord; Hearth wakes this session when the hold is yours. Hearth's Play guard refuses `start_stop_play` on the shared place without this hold. Never use `Coord.lockPlaytest` or the `Studio.Play` queue.
- **Keep it short:** a few minutes, ten at most while others wait. A play that may outlast `minutes`: call `take_resource` again before they run out, or the hold passes to the next card under you.
- **After Play:** stop it, then `release_resource` at once. Never hold the lock across edits or between plays; do your Edit work before taking it again.
- **Multiplayer tests** run in their own windows, so the Edit row still shows Edit while one runs: a held lock plus Edit doesn't mean the holder is gone. Stop them with `EndTest` and check `list_roblox_studios` (step 6) before you release.
- **A feature that's off** may be turned on for the play only, and off again before you release.

## Building rules

Lint only what you built, and fix everything it reports before you finish.

**Check what you built:** `gate world pull <unit> && gate view world/units/<unit>.rbxm --shots out --json`, then read `out/iso.png`, `front.png`, `top.png`. Read `approximated` in the JSON first: MeshParts are always drawn as boxes of their `Size` (`--assets fetch` doesn't change that) and textures aren't drawn, so judge layout and size there, and those looks with Studio MCP's `screen_capture` of your copy (docs/agents.md "Seeing what you built"). For something outside every unit, no pull needed and nothing written to your copy: `gate view --copy Workspace.Path.To.It --shots out --json`.

**`ServerStorage.AgentTools` (`LintGeometry`, `Ground`, `Coord`) and `Style` exist only in places that installed them.** Check with `search_game_tree` or `game.ServerStorage:FindFirstChild("AgentTools")` first. Where they're missing (Test Gate, for one), check geometry by hand in `execute_luau`: for each part or model, raycast down from its bottom (`workspace:Raycast(origin, Vector3.new(0, -50, 0), params)` with your own model excluded) and report the gap between its bottom face and the hit (within 0.2 studs; negative is sunk in); find overlaps with `workspace:GetPartBoundsInBox(part.CFrame, part.Size - Vector3.new(0.05, 0.05, 0.05), params)` (the shrink skips flush neighbours), excluding the part itself. Return the counts and the worst offenders in one table. Pick colours and materials by hand, consistent with what's around them.

- **Neon only for parts that give off light** (attribute `LightSource = true`).
- **No overlapping parts and no coplanar faces** (z-fighting).
- **Touching parts are flush; nothing floats** unless meant to (attribute `IntentionalFloat = true`). Compute every position from the faces of what it touches, never by eye.
- **Everything sits on the ground:** never sunk in, never floating. After placing or moving anything, raycast down from its lowest contacts (each wheel, each building corner) and set its pivot so it touches the surface within 0.2 studs. Vehicles tilt with the slope; buildings on slopes get a foundation down to the ground; runtime spawners ground at spawn too. Use `ServerStorage.AgentTools.Ground.groundModel(model)` where it exists; elsewhere, the raycast check above. Check from player eye height.
- **Colours and materials come from Style** (`Style.apply(part, role)`) where the place has it, not hand-picked `Color3`s. When you rebuild or resize a styled part, apply its `StyleRole` again.
- **Text on a SurfaceGui stays inside its part.** SurfaceGuis don't clip, and a Top face's canvas x follows the part's local Z.
- **Vehicles and other jointed assemblies:** wheels rest flush on the ground; the lint doesn't follow hinges, so tag the parts carried by joints `IntentionalFloat` and say so in your hand-in.
- **Real-world size:** measure imported, generated or Store models with `GetExtentsSize()` against a player (5 studs per player, 3.6 studs per metre: a door is 7.5, a car 16). Say the final size in your hand-in.

Lint, where the place has `LintGeometry` (in the copy for things you're trying, in the shared place for what you built there):

```lua
local lint = require(game.ServerStorage.AgentTools.LintGeometry:Clone())
local res = lint({ workspace.Gym.Exhibits.Forklift })
return res -- res.counts: overlap, zfight, gap, floating, neon all 0; res.examples names the parts
```

To lint or screenshot a template stored in ServerStorage, do it **in your copy**: place it anywhere in Workspace there, lint, look, done. The copy is thrown away, so no cleanup dance.

### One game's own rules

These apply only in the game named; skip the rest. A game can keep more rules in its own repo (`AGENTS.md` or `CLAUDE.md`): read them too.

- **Extraction Ops (Brennen's rules):** no flat crossed-card ("X") grass (never place `Grass.Card` or `CoastFlora.DryCard`, never re-run the tall-grass builders; `TallGrass` folders stay empty); cover in open fields about every 50-100 studs in loose clusters, no solid fields of objects, no pale pink or salmon rocks; every building reads as American (made-up American-style English names, no other scripts or real brands).

## Assets and images

- **Creator Store inserts:** `insert_asset` into a scratch folder first. Before anything moves out, count its `LuaSourceContainer`, `RemoteEvent` and `RemoteFunction` descendants; destroy any asset that has them, then search for same-named leftovers. Try inserts in your copy; an insert into the shared place is a world edit (claim a scratch folder, delete it before hand-in). Prefer images or self-made textures: they can't carry code.
- **Meshes and images made in your copy** are uploaded with `gate world assets` before a pull takes their unit (see "World").
- **Your own files (images, models, audio, video): `gate upload`.** Studio MCP's `open_cloud_invoke` uploads a file only from a folder the person approved in Assistant Settings -> MCP Permissions. They approved one folder for good, `~/RobloxUploads`, and `gate upload` copies every file there, so **never ask the person to approve a folder**. Steps:
  1. `gate upload <file>... --json` checks each file (ase, aseprite, bmp, fbx, flac, glb, gltf, jpeg, jpg, mov, mp3, mp4, ogg, png, rbxm, rbxmx, tga, wav; at most 20 MB) and stages it as `~/RobloxUploads/<hash>-<name>`. A file whose bytes the project's `gate-uploads.json` already records comes back `uploaded` with its `content` (`rbxassetid://<id>`): use that and upload nothing (Roblox assets can't be deleted).
  2. For each `staged` file, call `open_cloud_invoke` with its `invoke` object as it is (method, endpoint, body, files, scopes) plus `studio_id`, then poll `GET /assets/v1/operations/<operationId>` until `done` is true for the asset id.
  3. Run its `record` line with the id (`gate upload record <file> --asset-id <id>`, `--moderation <state>` when the operation says one) and commit `gate-uploads.json` with your work.
  If an upload is refused for the folder, the place may need its own approval: ask the person to approve `~/RobloxUploads` for this place, never a new folder. A 403 for `asset:write` means the person hasn't granted that scope: ask once. With no `gate.assetCreator` in the project, `gate upload` warns and the body's creator is a placeholder: put the experience owner's id in (a group-owned experience uploads as the group), or pass `--group`/`--user`. `upload_image` (images served from a local `python -I -m http.server <port> --bind 127.0.0.1`) is only for when `open_cloud_invoke` can't upload at all; it uploads to the person's own account, so record its ids with `gate upload record` too. List the asset ids in your hand-in and keep the generator script.

## Switching things on last

Anything players can see or buy (a shop item, a button, a feature gate) is switched on last, after the playtest that proves it works. Until then it stays off in Config in `main`. Turn it on in your copy to test it. A half-finished card must never land something on sale that does nothing.

## Interfaces between cards

Cards running together depend on each other's names: an attribute, a world hook, a Config key.

- **Find before you ask:** grep `main` and the other card's branch, and read its thread.
- **Propose, don't ask open questions:** post the exact names, types, owner and call order in the **providing** card's thread (`to_agent`). The provider answers there with the final names.
- **Code against what isn't there yet** with a guarded fallback (`if W.statOf then v = W.statOf(plot, "BoxValue") else v = 1 end`), and put the dependency in `not_proven`.
- **A provider adds a stub first** and lands it early, so callers can merge `main` and use it.
- **Record interfaces where later cards look:** the header comment of the shared module, plus an **Interface** post in your thread (`Added:` each name with a one-line how-to; `Changed:` anything an earlier yes allowed).
- **Tell a waiting card in its own thread** (`to` set to it): a release, a landed stub, an answer it asked for. A post in your own thread doesn't wake it. Never set a Hearth wait for "until X posts": if the post goes elsewhere, you sleep through your turn.

**A new server system is a new file**, not an edit to a shared one, where the game is split that way (Boxes Inc: one ModuleScript per system under `Warehouse.Systems` with `order`, `init(W)` and `step(dt)`; read the world module's header for the current interface). Unfinished systems stay out of the systems folder in `main` (the `SystemsWip` convention): `main` must never land a system that errors at startup.

**jecs (0.11):** set a component's hooks right after creating it; don't add or remove components while iterating a query (collect, then change); an uncached `world:query(...)` is single-use; never `world:remove(e, pair(Rel, jecs.Wildcard))` (it corrupts archetype tables), remove the exact pair with `world:target(e, Rel)`.

## Studio MCP gotchas

- The tools may start deferred: load them in one `ToolSearch` (step 4). Every `execute_luau` needs `datamodel_type` (`"Edit"`, `"Server"` or `"Client"`).
- Keep `execute_luau` calls short; wrap property probes in `pcall` (one unknown property fails the whole call). Return one table: only the first of several return values comes back.
- Errors arrive wrapped in Studio assistant paths (`...ExecuteLuauTool:101: ...`); the real message follows the last colon.
- Folders have no `GetBoundingBox` or `GetPivot`; compute their bounds from their parts.
- `script_read` of a range needs `start_line_one_indexed` and `end_line_one_indexed_inclusive` with `should_read_entire_file: false`.
- Studio Comments pins are invisible to MCP and Luau: leave notes as attributes or `--` comments.
- `game:Shutdown()` isn't allowed from a plugin or `execute_luau`; to stop your copy, `gate studio down <card>`.
- Studio's assistant HTTP allowlist blocks `HttpService` fetches from localhost.

## For the lead: before starting several cards

- **Check each card against `main` and the live place:** the exact files and systems it will change (including existing ones it rewrites), the units and boxes it will change (and any live edit it needs: only in a place without gate world, or a hot-fix with the person's yes), and drop asks that are already done. Quote decisions; don't cite design docs by number.
- **Give out what's unowned,** and write each cross-card contract (attribute names, hooks, Config keys) on every card involved, with one owner.
- **Gym slots and world territory:** give each card that adds an exhibit its slot (centre and footprint).
- **Ready?** `gate doctor --json` on the PC that runs serve: exit 1 means a check failed (no Studio, Studio signed out, an old Gate plugin, no sign-in or key, a RAM alarm). Exit 0 can still carry checks with `level: "warn"`: no serve, no RAM for another hidden Studio, Studio's sign-in not confirmed, plugins in the way. Read those too. A check's `fix` is usually for the person: tell them. Plugins in the way (Rojo's, JestRobloxRunner) and an old or missing Gate plugin: `gate doctor --fix --json` moves those plugins into `~/.gate/plugins-moved/<time>/` (never deletes; `fixed.moved[].restore` moves each back) and installs the Gate plugin; tell the person what moved and that open Studios need a restart. It also moves auto-recovery files ended copies left (`recoveryFiles`) into `~/.gate/recovery-moved/<time>/`, where gate deletes them after 14 days without changes.
- **Budget:** at most 3 copy Studios on the PC (`gate test` Studios come on top, limited by RAM only). Run no more Studio cards at once than fit (`gate copy list` shows the budget); the rest wait with `gate studio up --wait` or stay held. After a run, `gate copy prune` clears left-over copies.
- **Pin every card to the computer that runs `gate serve`** (the one with Studio, Windows or a Mac), and hold it (`p_held`) until you start it on purpose. On a Mac a hidden Studio's window flashes briefly as it starts, and a crash shows macOS's "quit unexpectedly" dialog for that copy.
- **Landing order**. Read `gate workflow --json`. In team mode name an integration owner and route reviewed PRs through them. Serialize lands per repo and retest changes affected by integration.
- **While they run:** quote `gate copy list`, `gate status` and `Coord.summary()` (where Coord isn't retired); don't state from memory. Re-read the board before saying it's clear.
- **Saving the shared place:** Team Create autosaves; don't save by hand.

## Setting up a new place for gate

- The project file lists the place in `servePlaceIds`; with `gate serve` already running, `gate serve add <file>` serves it at once (no restart; copies keep running). Otherwise `gate serve --project <file>` runs on the PC with the shared place open in the person's Studio and the Gate plugin installed (`gate plugin install`, then they restart Studio).
- First land by the authorized integrator (add `--integration-owner` in team mode): `gate land --init`, as soon as something works. Don't ask if the person gave this project the place and it's empty (only Roblox's defaults); ask if it holds someone's work.
- If `ServerStorage.AgentTools` is missing (needed only for live world edits; not in a place that retires Coord from the start: set `"coordRetired": true` beside `"world"` in its project file instead and build every world change as units), create `Coord` and `LintGeometry` from this skill's `scripts/AgentCoord.luau` and `scripts/LintGeometry.luau` as ModuleScripts in the shared place (paste the sources; HTTP to localhost is blocked). Set the `SharedPaths` attribute on `AgentTools` if the place's shared world paths differ from Coord's defaults.
- **Updating Coord while agents run:** create the new version beside it as `AgentTools.CoordNext`, test it, then in one `execute_luau` destroy `Coord` and rename `CoordNext` to `Coord`. Claims live in `AgentTools.Claims`, so they survive the swap.

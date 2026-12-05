# Design: agent place copies, `gate test`, and the gate skill

Status: S1 and S2 done (results at the end); steps 1-3 built (copy files, hidden copy Studios held by serve, protocol 5 copy sessions and push targets; notes at the end), first run with a real Studio in S3 (results in "S3 result"; the fixes it called for are on branch `s3-fixes`); step 4 (`gate test`) built and tested with fakes (branch `gate-test`, "Step 4 notes"), live proof owed (S5); the per-copy CPU cap and activity reporting ("CPU cap and activity"), `gate land`'s record in the place (protocol 6, `world.md` W1) and step 6 (the `roblox-gate` skill) built and tested with fakes, all merged on `round4`. Studio 0.749.x, Windows PC only (the Mac has no Studio).

## 1. Goal

One Team Create place (the **shared place**) is where everything merges. Agents work in **copies**: local `.rbxl` files, each opened by its own hidden Studio started by gate, where they push, playtest and test without a queue and without touching the shared place or Stephen's screen. Code reaches the shared place only through `gate land`. Third-party jest-roblox-cli is replaced by `gate test` on the same hidden-Studio runner. The `roblox-shared-studio` skill moves into this repo, rewritten for copies.

Hard limits that shape everything:

- One Roblox account, so one Studio per *cloud* place (a second session on the shared place kicks the first with RCC-276). Copies are local files with no Team Create session, so they don't count; jest-roblox's hidden Studios already run beside the shared one on this PC.
- RAM: each Studio is 1.5-3.5 GB (the shared one: 2.6 GB working set, 3.7 GB private). The PC has run out before. Copies are admitted against a budget, not started freely.
- Nothing appears on Stephen's desktop or takes focus. 127.0.0.1 only. The shared place is never saved by gate or an agent.

## 2. How a copy is made

### Chosen path: cloud base + live overlay

1. **Base file (Open Cloud).** `GET https://apis.roblox.com/asset-delivery-api/v1/assetId/{placeId}` (header `x-api-key`) answers with a CDN `location` holding the binary `.rbxl` of the latest version; `.../version/{n}` fetches a given one. This is the only source with full fidelity: every service property (including the ones scripts can't read: `Workspace.SignalBehavior2`, `UseNewLuauTypeSolver`, streaming flags, `FluidForces`, `Lighting.ExtendLightRangeTo120`, ...), terrain, package links. Cached at `~/.gate/bases/<placeId>/<sha256>.rbxl` (content-addressed, so gate doesn't depend on a version number); every copy made from the same download shares it. When `GET /assets/v1/assets/{placeId}/versions` answers for a place, gate also records the version number and skips the download when it hasn't moved. Team Create writes versions itself (seen ~4 minutes apart while people edit), so no save is needed.
   - **Unverified, S1 decides:** the Creator Hub reference lists both asset-delivery endpoints as *Experimental* and the versions list as *Beta*, names no scopes for them, and doesn't say whether Place assets are supported or whether "latest" means latest **saved** (Team Create autosave) or latest **published**. If it is latest published, the base can be arbitrarily old on a place nobody publishes, and the live overlay stops being optional. The scope set below is the designer's reading, not the docs'.
   - Auth: **any Open Cloud key that can reach the place** (decided 2026-12-03). How people get one (their own group key, the owner's, whatever their team does) is up to them, not gate; gate only needs `legacy-asset:manage` + `asset:read` on the experience and says clearly when a key can't reach it. Stored in Windows Credential Manager by `gate auth set`, keyed by experience; never in a file or env dump.
2. **Live overlay (Gate plugin in the shared Studio).** On `gate copy new` (unless `--no-live`), serve asks the shared session's plugin for a snapshot. The plugin calls `SerializationService:SerializeInstancesAsync(children)` per saved service (the children, never the service itself: checked live in Studio 0.749, serializing `Lighting` fails with "Provided instances can't be serialized"). Terrain goes in as `workspace.Terrain` itself, not `Terrain:CopyRegion`: checked live, `SerializeInstancesAsync({workspace.Terrain})` returns an rbxm (`<roblox!`) that carries `SmoothGrid`, which serve can splice as the Terrain instance, whereas a `TerrainRegion` can only be applied by `PasteRegion` inside a running Studio. It yields between services, then zstd-compresses (`EncodingService:CompressBuffer`) and base64s each buffer and posts it in chunks of at most 1 MB (the plugin's existing `CHUNK_BYTES`) to `/gate/snapshot`, dropping each service's buffers before the next, so the shared Studio's extra memory peaks at about three copies of the biggest service (raw, compressed, base64), not of the whole place. That Studio already uses 3.7 GB private; S4 measures the peak. Serve replaces those services' children in the base file and **keeps the base's service properties**. This closes the gap since the last autosave and includes committed script edits; uncommitted Collaborative Editing drafts are never included.
   - Services overlaid: an explicit allow-list (`Workspace` minus `Camera`/`Terrain`-as-instance, `ReplicatedFirst`, `ReplicatedStorage`, `ServerScriptService`, `ServerStorage`, `StarterGui`, `StarterPack`, `StarterPlayer`, `Lighting`, `SoundService`, `Teams`, `Chat`, `TextChatService`, `MaterialService`). Runtime-only instances (`StatsItem`, `ClientReplicator`, `ScriptDocument`, ...) are never listed.
3. **Marker.** Serve writes `ServerStorage` attribute `GateCopy = {"id","kind":"copy"|"test","source":<placeId>,"version":n,"live":bool,"commit":<sha>}` into the file. It has to be in the file: the plugin starts (7.9 s into boot) before any RunScript bootstrap (8.2 s).
4. **Agent's code.** When the copy's Studio first connects, serve runs an ordinary `gate push` of the worktree's project into it (same plan, compare-and-swap, swaps and folder adoption as every push), and only then reports the copy `up`. Stamps carried over from the shared place stay valid: bases are content-addressed in `refs/gate/bases`. Writing the project into the file offline with `rbx_dom_weak` was the first idea; it is dropped for now because it would be a second implementation of `deliver.rs`'s plan and apply against a WeakDom, and any difference between the two (swaps, `GateFolder` adoption, init-file folders) breaks the promise that later pushes plan as no-ops. A whole-project push into a fresh copy is one job of a few hundred writes. Offline writing can come back later as a speed-up if boot-to-ready is measured as too slow.
5. **The copy is not a mirror source.** Copy sessions never commit to `studio/<placeId>` (the mirror is the shared place's history), and the plugin keys its on/off setting by `GateCopy.id`, not `game.PlaceId` (it is 0 for every copy, so today's `GateMirror_0` would be shared by all of them).

New dependencies: `rbx_binary`, `rbx_dom_weak`, `rbx_reflection_database`, `zstd`, `base64`, `windows`. Splicing must keep property bytes rbx-dom doesn't know (spike S2).

### Fallbacks

| Situation | What gate does | Says |
|---|---|---|
| Shared Studio not open | base only | `"live": false`, up to one autosave behind |
| No API key / download refused | plugin overlay on gate's blank template `.rbxl` | `"fidelity": "partial"`: service properties gate couldn't read are defaults; warn, don't refuse |
| The key can't reach the place | same as no key | `"fidelity": "partial"`; `gate auth check` says the key was refused and which permissions it needs |
| Neither | exit 1: "open the place in Studio or run `gate auth set`" | |
| Code-only project (`--seed <file>`) | seed file + project | world is the seed's |

### Freshness

Code is always the agent's branch, so only world drift matters. `gate copy new` uses the newest cloud version plus a live overlay by default. `gate copy refresh <id>` rebuilds the file the same way and restarts its Studio; `--paths a,b` (later, step 9) swaps only those subtrees into a running copy.

### What a copy has and lacks

Has: the whole world, all scripts, service settings (cloud base), the agent's code. Lacks: `PlaceId`/`GameId` (both 0), so DataStores, MemoryStores, TeleportService, MessagingService and other cloud-backed services fail ("You must publish this place to the web", seen with lapis); other people's unsaved drafts. **Never `SetPlaceId`/`SetUniverseId` to the shared ids**: the copy would write live data. A separate test universe (`--universe`) is a later option.

## 3. Runner

One supervisor inside `gate serve`, in-process with the `windows` crate (no PowerShell `Add-Type` per launch).

**Lifecycle**

1. Find Studio: newest `%LOCALAPPDATA%\Roblox\Versions\*\RobloxStudioBeta.exe`, each launch (updates swap the folder).
2. Admission (below). Refusal is exit 1 with the numbers, or `--wait` to queue for a slot.
3. `CreateDesktopW("gate-studio")` once per serve; `CreateProcessW` suspended with `lpDesktop = "WinSta0\gate-studio"` and `BELOW_NORMAL_PRIORITY_CLASS` (a hidden Studio keeps simulating and may keep rendering; it must lose to Stephen's foreground apps and games); one job object per Studio with `KILL_ON_JOB_CLOSE` and a **per-process** memory cap (`JOB_OBJECT_LIMIT_PROCESS_MEMORY`), not a per-job one; assign, resume. Why per-process: Studio starts a separate `RobloxStudioBeta.exe` for the server and each client of a multiplayer test (`ExecuteMultiplayerTestAsync`, Test > Start). Those children inherit the job and the hidden desktop (the default for child processes), so a 4 GB per-job cap would kill a copy the moment an agent starts a 2-player test.
4. Arguments:
   - interactive copy: the file path as the only argument, `RobloxStudioBeta.exe "<file>"`, which is what Windows' own `.rbxl` association runs on this PC (`HKCU\Software\Classes\Roblox.Place\shell\Open\command` = `RobloxStudioBeta.exe "%1"`). `--task EditFile --localPlaceFile <file>` is the alternative if S3 finds the plain form shows a start page or prompt; `EditFile` was assumed, not seen, so S3 tries both;
   - test: first designed as `--task RunScript --localPlaceFile <file> --runScriptFile <boot.luau> --outputFile <log> --quitAfterExecution`; built instead as an interactive launch of a test copy, like any copy (section 6, "Step 4 notes"). `run_script_args` stays unused.
5. Ready = the copy's plugin `begin`s with the right `GateCopy.id` within the boot timeout (45 s; usual is ~8 s). No `begin` means "probably not logged in, or a dialog is up": kill the job, report the last 15 lines of the output file and Studio log.
6. Stop = kill the job at once. (The first design asked the plugin to close Studio first; S3 found plugins can't, see "S3 result".)

**Identity.** A copy is `Target::Copy(id)`; a real place is `Target::Place(placeId)`. The id is a short ULID-like string; for cards, `--id boxes-7`. The file is `gate-<id>.rbxl` so the Studio MCP row and `game.Name` read `gate-<id>` (spike S3 confirms what the row shows). Serve refuses:
- `PlaceId 0` without a marker (as today);
- `PlaceId != 0` **with** a marker (a copy pretending to be the place);
- a marker whose id serve didn't create or whose session is already live.

The second refusal also catches the one way a copy can leak into the cloud: an agent publishing or `save_place`-ing a copy over a real place (or publishing a package edited in a copy) would carry `GateCopy` into it, and that place's own Studio would then be refused. The refusal message says to remove the `ServerStorage.GateCopy` attribute, and the skill forbids publishing anything (place or package) from a copy.

**Resource limits.** Budget defaults (from spike S3's measurements, see "S3 result"):
- `maxStudios` 3 (copies + tests, the shared Studio not counted);
- a copy is estimated at 4.5 GB (`launchEstimateMb` 4608), and free RAM after launch ≥ 8 GB; per-process memory cap 12 GB (`processMemoryCapMb` 12288; a 4 GB cap crashed Play);
- a multiplayer test inside a copy is not admitted by gate (the agent starts it through Studio MCP, which gate doesn't see), so the budget is also enforced **after** launch: serve samples free RAM and every job's process list every 5 s. Below 4 GB free it stops idle copies first, then kills the multiplayer-test children of the job that started most recently (the copy's own Edit Studio survives), and records why (`gate copy list` shows `lastKill: "low RAM"`, and the next MCP call fails in a way the skill explains). The skill caps multiplayer tests at 2 players and says each one costs a slot per process;
- one-shot tests count against the same slots; an idle interactive copy is stopped (Studio only; the file stays) after 20 minutes without a push, test, play or plugin-reported edit (`--idle`), and restarted by the next `gate studio up`.

**Cleanup.** Serve owns every job handle, so serve exiting kills every copy Studio. On start serve sweeps `~/.gate/copies/*` for copies whose worktree is gone (`gate copy list` marks them `orphan`), and kills any `RobloxStudioBeta.exe` whose command line names a `gate-*.rbxl` it doesn't hold a job for. Test files and logs older than a day are deleted.

**Invisible dialogs.** A modal on the hidden desktop blocks forever. Every operation has a timeout that ends in a job kill, and `gate copy list` shows `stuck` when the plugin heartbeat (10 s) stops while the process lives. Prompts that could appear, each checked in S3:
- **Auto-recovery.** A job kill looks like a crash to Studio. The fresh file name per launch was assumed to avoid the "recover your work?" prompt, but where Studio keeps recovery state (and whether the prompt is per file or per start) is unverified. The worse case is that the prompt appears in **Stephen's** next visible Studio start, not in a hidden one. S3 kills a copy hard, then starts a hidden copy and checks the next visible start. S3: no recovery prompt appeared on the next copy boot after a crash or a kill, so every stop is a kill.
- **Plugin HTTP permission.** The Gate plugin's first request to 127.0.0.1 asks for permission. Studio stores the answer per plugin for the user, so a hidden Studio should inherit Stephen's earlier "allow"; if it doesn't, every copy is stuck at boot. `gate doctor` checks it.
- **Shared user state.** Every Studio on the account shares `%LOCALAPPDATA%\Roblox\GlobalSettings_13.xml`, `rbx-storage.db` and `placeIDEState`; a copy exiting may write its settings over ones Stephen changed in his open Studio meanwhile, and each `gate-*.rbxl` lands in his Recent files. jest-roblox's hidden Studios already do this, so it is not new, but S3 records what changes. S3 saw `GlobalSettings_13.xml` change; serve now guards the settings files ("S3 result", settings guard).

**Plugin interference.** Hidden Studios load every user plugin; Studio has no flag to turn them off.
- Gate: wanted. In a copy it reads `GateCopy` and starts a copy session; in a `kind: "test"` copy it skips the mirror upload and only runs the test handler.
- Studio MCP (`StudioMCP.exe` on 127.0.0.1:13469): wanted for interactive copies. Test Studios show up briefly too; their name `gate-test-*` tells agents to leave them alone.
- Rojo managed plugin and JestRobloxRunner: removed by `gate doctor --fix` once `gate test` replaces jest (they poll ports and add boot time).
- Anything else: `gate doctor` lists `%LOCALAPPDATA%\Roblox\Plugins` and flags what isn't known-harmless.

## 4. CLI surface

All commands take `--json` (exactly one object on stdout, errors as `{"error","exitCode"}`) and `--port`. Exit codes keep gate's meaning: **0** ok, **1** error (with what to do next), **2** ran but the answer is no (refused, not applied, tests failed).

| Command | Does | `--json` |
|---|---|---|
| `gate auth set [--place P]` / `gate auth check` | Store the Open Cloud key in Credential Manager; `check` lists versions and tries a download | `{place, scopes, latestVersion, downloadOk}` |
| `gate copy new [--id ID] [--place P] [--project F] [--no-live] [--seed F] [--up]` | Base + overlay + marker + project → `~/.gate/copies/<id>/gate-<id>.rbxl`; registers the current worktree. `--up` also starts Studio | `{id, file, studioName, sourcePlace, version, live, fidelity, worktree, commit}` |
| `gate copy list` | Every copy: worktree, state (`down`/`booting`/`up`/`stuck`/`orphan`), pid, RAM, idle s, base version, snapshot age | `{copies:[...], budget:{studios, maxStudios, freeRamMb}}` |
| `gate copy refresh <id> [--no-live] [--paths a,b]` | Rebuild from a newer base/overlay, re-apply the branch, restart if up | as `new` |
| `gate copy rm <id>` | Stop Studio, delete files, unregister | `{id, removed}` |
| `gate studio up <id> [--wait]` / `gate studio down <id>` | Start/stop the copy's hidden Studio. `up` prints the Studio MCP name to pick | `{id, pid, studioName, bootMs}` |
| `gate push [...existing]` | From a worktree with a copy: into that copy. With no copy: into the shared place as today; when that place has a `refs/gate/landed/<placeId>` ref the push still goes in, with a warning (`warnings`, stderr) that the next land overwrites what it changes and `main` lacks (decided 2026-12-03, see Q4). `--shared` from a worktree with a copy follows the same rule | unchanged shape, plus `"target": "copy:<id>"` and `warnings` |
| `gate test [paths...] [-t name] [--copy ID] [--project test.project.json] [--timeout S]` | See section 6 | see section 6 |
| `gate land [--project F] [--place P] [--branch main] [--build CMD] [--dry-run] [--force] [--init]` | Ancestry guard, build `main` in `.gate/land`, push into the shared place, move `refs/gate/landed/<placeId>` | push shape plus `{landed, previous}`; exit 2 "main moved" |
| `gate status` | Adds `copies[]` and `budget` | |
| `gate doctor [--fix]` | Studio found, logged in (last log), plugins, API key, budget | `{checks:[{name, ok, fix}]}` |
| `gate skill install [--path]` | Writes the skill (section 8) to `~/.claude/skills/roblox-gate/` | |

Serve: session key `Target`; `begin` takes `copy:{id}`; `/gate/snapshot` (chunks in), `/gate/outbox` gains `snapshot`, `test` ops (a `quit` op was built and dropped after S3); `/gate/test` (results in); copy registry at `~/.gate/copies.json`. `PROTOCOL` 5 in `src/server.rs` and the plugin.

## 5. Agent workflow, end to end

1. **Branch:** `git worktree add ../<repo>-<card> -b <card>`; build.
2. **Copy:** `gate copy new --id <card> --up` from the worktree. Note `studioName`.
3. **Pick the Studio:** `list_roblox_studios`, take the row named `gate-<card>`. Every Studio MCP call carries that `studio_id`. The shared place's id is for world edits under a claim only (section 7), never play, test or script edits.
4. **Code:** edit in git, build, `gate push`. It lands in the copy. Never `multi_edit` scripts in any Studio.
5. **Playtest:** freely, in the copy: `start_stop_play`, `execute_luau` per datamodel, `ExecuteMultiplayerTestAsync(n, {})` stopped by `EndTest` in the Server datamodel, then check only the copy's Edit row is left. No lock, no queue.
6. **Test:** `gate test` (fresh one-shot) or `gate test --copy <card>` (later, step 8).
7. **Land** (the agent does it):
   1. `git merge main` into the branch, build, `gate push`, `gate test`, playtest what the merge touched;
   2. fast-forward `main` to the branch;
   3. `gate land`. Exit 2 "main moved since the last land": go back to 7.1. Refused scripts (Studio edits in the shared place): follow agents.md "What to do about a refusal"; no `--force`/`--adopt` without the person's yes.
8. **Finish:** `gate copy rm <card>`, release Coord claims, hand in the commit with test JSON.

**Why `gate land` needs a guard.** gate's compare-and-swap protects Studio edits, not other pushes: a land from a tree missing another agent's just-landed change would delete or revert it silently (those scripts are stamped and unedited). `refs/gate/landed/<placeId>` records each landed commit; `gate land` always builds `main`'s tip, and refuses when that tip doesn't descend from the landed commit. Lands take turns on a file lock (`.git/gate/land.lock`) held from checkout to the ref move; the per-place push lock alone would let two lands interleave build, push and ref move. The first land on a place has no ref yet: it needs `gate land --init`, which says what the place holds now will be treated as landed.

The guard only holds if nothing else writes code into the place: a `gate push --shared` from a branch puts code in the place that `main` lacks, and the next land deletes or reverts it. **Decided 2026-12-03 (Stephen): a warning, not a refusal.** People may still push straight to the shared place; gate warns that the next land will overwrite what `main` lacks (section 4). People editing scripts in Studio are fine either way: that's what the compare-and-swap covers.

Two things still wait in line: lands (one at a time per place, each a push of a few seconds) and world edits in the shared place (Coord claims, as today). Lands also need the shared Studio open with the Gate plugin connected; when it isn't, `gate land` exits 1 and the agent hands in without landing.

## 6. `gate test`

Replaces jest-roblox-cli (studio-cli backend), keeping what it got right: hidden desktop, job object, `ExecuteRunModeAsync`, boot/run timeouts, output-file tail, lock-file teardown.

**Run (one-shot), as built** (step 4; the first design launched Studio with `--task RunScript` and a boot script, dropped for the copy path S3 proved):
1. The CLI loads the test project (`--project`, default `test.project.json`, else `default.project.json`) and checks it before anything starts: spec modules exist (`*.spec`/`*.test` ModuleScripts outside packages; their mounts are the **test roots**), Jest is found (`jest.config.json` `jestPath`, else `@rbxts/jest/src`), the RuntimeLib patch applies. It maps path arguments to Jest path patterns and roots, and posts `POST /gate/test` to the running serve. **Serve is required** (it is the only thing that starts Studios); without one, exit 1.
2. Serve makes a test copy `test-<n>`: gate's blank template (`assets/test-template.rbxl`, made by `examples/gen-test-template.rs`: the services a project maps into, `ServerStorage` for the marker, `ServerScriptService.LoadStringEnabled = true` because Jest loads modules with `loadstring` and gate delivers no `$properties` on services) with the marker (`GateCopy` = id, `GateCopySourcePlace` = 0), registered with `kind: "test"`, no worktree (so `gate push` never routes to it) and the project. No world, no cloud download.
3. `Studios::up` launches it like any copy (hidden desktop, job, budget). Its plugin `begin`s with `features: ["test"]` (old plugins are told to update: exit 1). After the first upload serve pushes the project into it (not the automatic first push: the test run does it, so it can wait for the job). That push, and only pushes into a test copy (the flag comes from serve's registry via the session, never from a request), gets `testrun::prepare`: the RuntimeLib#3011 patch below and a `jest.config` ModuleScript (`testMatch {"**/*.spec", "**/*.test"}`, ignore `/node_modules/`) under each test root without one (jest-roblox injects the same stubs at run time). Its merge bases go to a temporary folder, never `.gate/objects` or `refs/gate/bases`. Any refused or failed op ends the run (exit 1).
4. **RuntimeLib#3011 patch:** in every `rbxts_include` `RuntimeLib` the push replaces `\t\tif _G[module] then\n` with `\t\tif false then -- roblox-ts#3011 ...\n` (sources are LF by then). An already patched file (a project still pointing at jest-roblox's `.jest-roblox/include`) is left alone; a RuntimeLib with neither: exit 1 "RuntimeLib changed; re-check roblox-ts#3011". The project's `include/` and every real place are never touched. This retires `scripts/test-runtime.ts`.
5. Serve answers the copy's next outbox poll with `{job: null, test: {id, nonce, roots, jestPath, testPathPattern, testNamePattern, timeoutSecs}}` (only ever to a test copy's session, once). The edit-mode plugin calls `StudioTestService:ExecuteRunModeAsync({gate = args})` in its own thread (the poll loop is the heartbeat). In the run-mode DataModel the Gate plugin (it used to return at once under `RunService:IsRunning()`) sees a `test-*` marker and `GetTestArgs().gate`, checks `loadstring`, requires Jest, calls `Jest.runCLI(script, {ci, passWithNoTests, testNamePattern, testPathPattern}, roots)`, reduces the AggregatedResult to counts, tests and suite errors (ANSI stripped, messages cut at 4000 chars), posts it to `POST /gate/test/result` with the nonce, and calls `EndTest({gateResult})`. The edit side posts what `ExecuteRunModeAsync` returned as well; serve takes the first. Results over HTTP sidestep the nil-return bug. The args sit under `gate` and never set `test = true`, so JestRobloxRunner (still installed) stands down.
6. Serve waits: boot (the watchdog's `bootTimeoutSecs`, then the log tail), the push job (serve's 120 s job timeout), the run (`--timeout`, default 300 s). Every end (result, error, timeout, Studio gone) kills the Studio, removes the copy, forgets its session. The CLI polls `GET /gate/test?id=` and prints. Serve start removes test copies a dead serve left. A test Studio counts against `maxStudios` and is never stopped as idle (`interactive: false`).

**Output:** text like jest's (PASS/FAIL per test, failures, totals, boot/push/run times). `--json`:
```json
{"id": "test-12", "studioName": "gate-test-12.rbxl", "target": "copy:test-12", "state": "done", "project": "...",
 "numPassed": 41, "numFailed": 1, "numSkipped": 0, "numTotal": 42, "numSuites": 9, "numFailedSuites": 1,
 "tests": [{"file": "TS/ecs/spin.spec", "name": "spin turns entities", "status": "failed", "failureMessages": ["..."], "durationMs": 3}],
 "failures": [{"file": "TS/ecs/spin.spec", "test": "spin turns entities", "message": "..."}], "suiteErrors": [],
 "push": {"job": 1, "ops": 1840, "applied": 1840, "failed": [], "refused": []},
 "bootMs": 8200, "pushMs": 9000, "runMs": 2400, "ms": 20000, "error": null, "exitCode": 2}
```
Exit 0 all pass, 2 a test or spec file failed, 1 couldn't run (no serve, bad project, no slot, boot, push, timeout, no test ran at all). `file` is Jest's path (instance path below the root), not the `.ts` file.

**Later: `--copy <id>`** runs the same handler inside a running copy (no boot). Needs the patched RuntimeLib in that copy's run-mode DataModel; spike S6 decides how. **Mac:** exit 1 "no Studio here"; an Open Cloud Luau-execution backend on a scratch place is possible but not planned.

**Template change** (roblox-ts-template and test-gate): `"test": "bun run build && gate test"`, drop `jest-roblox` from `rokit.toml`, `jest.config.json` becomes `gate.test` in the project or flags; the tests skill becomes a section of the gate skill.

## 7. What stays in the shared place, and why

**World edits** (parts, models, terrain, lighting, UI instances) are made live in the shared place through Studio MCP, under Coord claims, exactly as today.

Why: gate delivers scripts only. A model built in a copy has no way back (rbxm model delivery isn't built; `$properties`, meta files and `.model.json` are delivered since protocol 8, `docs/design/models.md`), so it would be lost at `gate copy rm`. Team Create is the world's only source of truth, and the shared Studio is the one session that can edit it. Building never needed the playtest lock; only playtests did, and those move to copies.

To playtest a world edit: `gate copy refresh <card>` (whole copy) or, later, `--paths` for just the edited subtrees. Generated content stays code: builder scripts in git (`tools/*.luau`), run in the copy to test and in the shared place under a claim to land.

Later (`gate models push`): export claimed subtrees from a copy to `models/*.rbxm` in git and deliver them with a subtree compare-and-swap. The CAS design is open (no per-instance property stamps; serialization determinism unproven).

## 8. Skill: `gate/skill/SKILL.md` (name `roblox-gate`), replaces `roblox-shared-studio`

Shipped `include_str!` and installed by `gate skill install`; `AgentCoord.luau` and `LintGeometry.luau` move into `gate/skill/scripts/`.

**Carries over (mostly as is):**
- Coord claims for world territory in the shared place: all-or-nothing, `want`/`claimAvailable`, sweep cards one sub-tree at a time, shared parent folders find-or-create, never delete one; Coord calls only count in Edit.
- Property edits claim-change-release in one `execute_luau`; short Studio scripts with `task.wait()` chunks; never undo or ChangeHistory recordings; never run shared generators; own builder code in `tools/*.luau`.
- All building rules (Neon, overlaps, flush, Style roles, vehicles, Brennen's rules: grounding, real size, no X-grass, cover spacing, American theme), lint your territory, previewing templates.
- Assets and images rules; switching things on last; interfaces between cards; adding a server system; jecs notes; Studio MCP gotchas; `require` caching and `Coord.fresh` (now in the copy).
- Playtest craft: drive like a player, assets load lazily, known console noise, never `require` the Blink client, stop multiplayer with `EndTest`, no Kick, no Studio MCP `subagent`, no input while Stephen is at the PC.
- Never save the shared place; never open it in a second Studio; never point gate at Boxes Inc.
- New for copies: never publish, `save_place` to the cloud, or publish a package from a copy; Coord claims only mean something in the shared place (a copy holds its own stale `AgentTools` copy, so claiming there protects nothing); multiplayer tests in a copy at most 2 players, and stop them when done (each player is a Studio process against the RAM budget). Lead section: check cards against the live place, hand out unowned paths, cross-card contracts, gym slots, pin cards to the PC.

**Rewritten:**
- Rule 1 "one Studio session, ever" → one Studio per cloud place; one copy per card; always pass the copy's `studio_id`.
- Shared files (Config, Hud, Style, World, Blink) → git files: add-only by convention, merged in git, no 20-minute holds, no claim + `multi_edit` dance.
- Blink → `.blink` in git, regenerated at build (no StringValue source or in-place compiler snippet).
- Testing → copy + `gate test`; Edit-mode checks still first because they're faster, not because play is scarce.
- Finishing → a real commit and `gate land`; hand in test JSON and lint JSON.

(2026-12-05: `PlayLock.<COMPUTER>`, Hearth's per-computer hold, came back for the rare play in the shared place, such as a real DataStore write; along with "Edit datamodel unreachable while someone plays", for live world edits. `editWindow` stays dropped: only Coord's own lock honours it. Copies still take every other playtest.)

**Dropped:** `PlayLock.<COMPUTER>`, `lockPlaytest`, the queue, `maxHold`, `editWindow`/`editGap`, "Edit datamodel unreachable while someone plays", `SystemsWip` as playtest protection (kept only as a convention for unfinished systems), holding the lock across a multi-file switch, "there is no commit for Studio work".

## 9. Build steps, in order

Each step is a mergeable PR with `cargo test`, `cargo clippy --all-targets`, `luau-compile` on the plugin.

| # | Build | Proves |
|---|---|---|
| 0 | Spikes S1-S5 (section 10) | the unknowns that could change this design |
| 1 | rbx-dom crates; `gate auth`; base download + cache; marker; `gate copy new --no-live` without Studio | a byte-faithful copy file with its marker, made without touching the shared Studio |
| 2 | Runner: hidden desktop, jobs, budget + low-RAM watchdog, `gate studio up/down`, `copy list/rm`, orphan sweep | a copy boots unseen, shows in `list_roblox_studios`, dies with serve, never exceeds the budget even with a 2-player test running |
| 3 | Protocol 5: `Target`, copy sessions, masquerade refusals, first push on connect, `gate push` defaults to the copy, `--shared` | a fresh copy comes up on the agent's branch; pushes reach the copy and provably not the shared place |
| 4 | `gate test` one-shot with the #3011 patch and run-mode handler | same pass/fail counts as jest-roblox on test-gate's specs; then jest-roblox is removed from the templates |
| 5 | `gate land` + `--init` + `refs/gate/landed` guard; plain pushes to a landed place warn | two agents landing in turn can't revert each other; a stray `--shared` push is called out |
| 6 | Skill migration + `gate skill install`; roblox-shared-studio deleted | an agent on a fresh card runs branch → copy → push → playtest → test → land from the skill alone |
| 7 | Live overlay (`/gate/snapshot`, plugin serializer, splice) | a copy includes an edit made in the shared place seconds before |
| 8 | `gate test --copy`, `gate doctor --fix` plugin cleanup | tests without a boot |
| 9 | `copy refresh --paths`, `gate models push`, test universe | world edits testable and deliverable from copies |

Step 7 can run in parallel with 3-6; until it lands, copies are up to one autosave behind.

## 10. Open risks and the spike that retires each

| # | Risk | Spike | Retired when |
|---|---|---|---|
| S1 | Place download unproven: scopes, Place support and saved-vs-published are not in the docs, endpoints are Experimental | Stephen makes the key as owner; `gate auth check` on Test Gate; make a Team Create edit, wait for the autosave, download again | a `.rbxl` downloads and opens, **and** it holds the edit made since the last publish (else the base is the last *published* version and the overlay becomes required); note whether `/assets/v1/.../versions` answers for a place |
| S2 | rbx-dom drops or rewrites unknown properties | read + write the S1 file with `rbx_binary`; diff chunks and open in a hidden Studio; same for a `SerializeInstancesAsync` buffer | round trip is byte-equal per property chunk, or unknown chunks are carried verbatim |
| S3 | Hidden copy cost and behaviour unknown: RAM/VRAM/CPU/GPU while hidden, plain path vs `--task EditFile`, MCP row name, `screen_capture` hidden, dialogs | launch one Test Gate copy hidden while Stephen is away; measure idle and during play and a 2-player test (child processes in the job? on the hidden desktop?); call `list_roblox_studios`, `screen_capture`; kill it hard, start another, then check the next **visible** Studio start for a recovery prompt; diff `GlobalSettings_13.xml` before/after; check the HTTP permission carries over | numbers set the budget; the row reads `gate-<id>`; screenshots work or the skill says they don't; no prompt reaches Stephen's Studio |
| S4 | Overlay freezes the shared Studio and adds memory to it; refs across service chunks break | serialize every service on the biggest place gate serves, timing each and sampling the shared Studio's private bytes; splice (Terrain as an instance) and check ObjectValues/attributes across services | worst freeze < 1 s per service, peak extra memory known, refs survive, else chunk finer or serialize everything in one call |
| S5 | `gate test` live: plugin-called `ExecuteRunModeAsync` in a hidden copy Studio, run-mode plugin HTTP, the template file | `gate test` on test-gate and roblox-ts-template beside jest-roblox (Stephen away or not at the PC) | same pass/fail counts as jest-roblox; results arrive every run (see "Step 4 notes") |
| S6 | Patched RuntimeLib inside a running copy | try patching the run-mode DataModel's RuntimeLib before jest loads, vs pushing a test-only include | `gate test --copy` passes multi-file specs |
| R1 | An agent drives the shared Studio's `studio_id` by mistake | skill rule + `gate studio up` prints the id; later the plugin refuses `start_stop_play` in the shared place when a copy agent asks (if MCP allows detecting it) | — (process risk, watched in the first batch) |
| R2 | Invisible modal blocks a copy | covered by timeouts + `stuck` state; S3 looks for first-run prompts | no stuck copies across a batch |
| R3 | DataStore/Teleport features can't be proven in copies | games keep a Studio fallback; test universe in step 9 | — |
| R4 | Desktop heap / `CreateDesktopW` limits with many Studios | S3 launches `maxStudios` at once | budget runs clean |
| R5 | Plugin changes need every Studio restarted, shared one included | copies restart themselves; the shared one is Stephen's call | — |

## 11. Checked during review (Studio 0.749, Test Gate, read-only `execute_luau`)

- `SerializationService:SerializeInstancesAsync` works from Studio-level Luau and returns an rbxm buffer (`<roblox!`); an `ObjectValue` pointing at a sibling inside the same call serializes fine.
- Services can't be serialized ("Provided instances can't be serialized" for `Lighting`); `workspace.Terrain`, `workspace.CurrentCamera` and `StarterPlayerScripts` can. The Terrain buffer carries `SmoothGrid`.
- `EncodingService.CompressBuffer`, `StudioTestService.ExecuteRunModeAsync`, `GetTestArgs`, `EndTest`, `ExecuteMultiplayerTestAsync` exist.
- `.rbxl` files open with `RobloxStudioBeta.exe "<file>"` (this PC's file association); `--task EditFile` is not what Windows uses.
- The PC has 61.6 GB RAM; the shared Studio is the only Studio running during the review.
- Not checkable without a key: everything about the Open Cloud download (S1). The Creator Hub lists the endpoints but no scopes, no Place support and no saved-vs-published rule.

## 12. What Stephen has to do by hand

- Make a key that can reach the places he works on (S1 and after).
- Keep the shared place open in his Studio when agents land or want a live overlay (lands wait for it; copies fall back to the cloud base).
- Say yes before `gate doctor --fix` deletes the Rojo and JestRobloxRunner plugins from his Plugins folder.
- Restart his Studio after a plugin update that bumps the protocol (R5); copies restart themselves.
- Be away from the PC for S3 (it launches Studios and kills them hard).

## 13. Open questions for Stephen

1. ~~Places he doesn't own.~~ **Decided 2026-12-03:** gate takes any key that can reach the place; how people get one is their business. Without one, copies run partial on the plugin overlay. Studio's stored login is not used.
2. **DataStores and Teleports in copies.** Copies have `PlaceId` 0, so any game that loads player data on join fails at the first `GetAsync`. (a) Games keep a Studio fallback (an in-memory store when `PlaceId == 0`): no setup, but the data path is never tested in a copy. (b) A separate test experience (one per game) that copies `SetPlaceId`/`SetUniverseId` to, with Studio API access on: real DataStores, isolated from live data, but one more experience per game to create and keep, and every copy shares its data unless keys are prefixed by copy id. (c) Test data paths only in the shared place, as today: needs the old playtest lock back for those cards. Recommendation: (a) now, (b) when a card needs it.
3. **What happens to copies when serve stops.** (a) As designed, `KILL_ON_JOB_CLOSE`: serve updating or crashing kills every agent's Studio mid-playtest, but no Studio is ever left behind. (b) Copies outlive serve: serve writes pids and re-adopts the processes on start (jobs can't be re-opened, so the memory cap and watchdog are lost until then), and orphans are swept by command line. (a) is safer for RAM; (b) is kinder to agents during gate updates. Recommendation: (a), and `gate serve` refuses to restart while copies are up unless `--force`.
4. ~~Shared-place pushes once landing exists.~~ **Decided 2026-12-03: (b), with a warning.** Direct pushes into a landed place go in; gate warns that the next land overwrites what they change and `main` lacks. Original question: as changed in this review, a place with a landed ref takes code only through `gate land`, Stephen's own pushes included. (a) Keep that: one way in, the guard always holds. (b) Let Stephen's main checkout still push directly: convenient, but each such push is a revert risk for the next land unless he also lands it. Recommendation: (a).
5. **How fresh a copy must be.** The live overlay freezes the shared Studio (Stephen's, while he may be in it) for a moment per service and adds memory to it. (a) Overlay by default, as designed. (b) Cloud base only by default, `--live` on request: no freezes in his Studio, copies up to one autosave behind (if S1 shows the download is the latest saved version; if it's the latest published, (b) isn't viable). Decide after S1 and S4.
6. **Budget numbers.** S3 set the per-copy estimate (4.5 GB) and cap (12 GB); `maxStudios` 3 and 8 GB free after launch are kept. With 61.6 GB and a game running, more slots fit, but Studio VRAM and the GPU are the likelier limit. Decide after S3; the watchdog makes a too-generous number recoverable rather than a crash.

## S1 result (2026-12-03, Test Gate, user key)

- **Works.** A user API key with `legacy-asset:manage` (+ `asset:read`) downloaded Test Gate: `asset-delivery-api/v1/assetId/{placeId}` -> CDN `location` -> 246 KB binary `.rbxl` (`<roblox!`).
- **It is the latest Team Create save, not the last publish.** The file held code gate pushed ~4 minutes earlier (`publishPortalPartners`, 97 `GateFolder` marks) and none of a tree pushed and removed before that. `/assets/v1/assets/{id}/versions` answers for places: Team Create saves a version about every 4 minutes (versions 14-18 within 20 minutes, none published). So a copy is at most one autosave behind; the plugin overlay is an optional top-up, not a requirement.
- **Group API keys can't do it**: the Creator Dashboard won't offer Legacy Assets for a group key (Roblox staff confirm asset delivery takes user keys only). A group member's own user key reaches group places when their role allows it; reports differ on which role ("Create and edit community experiences" vs legacy Admin), so gate reports a 409 with that hint.
- **OAuth later**: an OAuth app ("Creation & Productivity Tools") may request `legacy-asset:manage` with PKCE and a `localhost` redirect; it acts as the signing-in user (same rights as their user key), refresh tokens last 90 days, private apps allow 10 users without review. Worth it if pasting a key proves a hurdle.
- **Where gate reads the key**: `ROBLOX_API_KEY` from the environment, else `~/.gate/.env` (`ROBLOX_API_KEY=...`), else Windows Credential Manager `gate-opencloud`. Any key that reaches the place; how people get it is up to them.

## S2 result (2026-12-03, Test Gate version 18, rbx_binary 3.0.1)

Spike: `cargo run --release --example s2_roundtrip -- <in.rbxl> <out.rbxl>` reads a place with `rbx_binary`, writes it back, and diffs the two files per chunk and per (class, property) chunk after unpacking; then it applies gate's marker edit and diffs that too. Input: `gate place download 96587548194166` (246,460 bytes; 88 classes, 355 instances, 1,603 property chunks, 1,694 chunks, every one zstd but `END`).

**A read + write through rbx_binary is not faithful.** Same classes and instance counts, but only 1,494 of 1,603 property chunks come back byte-equal:

- **Lost:** `Terrain.VoxelGridAssetContentMap` (property type `0x23`, which rbx_binary doesn't know). A terrain property, gone silently.
- **Rewritten:** `Tags` on all 88 classes, from SharedString (`0x1c`, what Studio 0.749 writes) to String (`0x01`); the SharedString table rebuilt (437 -> 714 bytes) and the `ModelMeshData`/`SlimHash`/`SlimNormalizationData` SharedString references renumbered; `Part.CFrame` re-encoded (345 -> 273 bytes); `CustomPhysicalProperties` bytes changed; `Workspace.CurrentCamera` referent renumbered.
- **Reordered:** instances within a class (`Folder`/`ModuleScript` `Name`, `Source`, `UniqueId`, `AttributesSerialize`, `ScriptGuid` chunks keep their length, not their order). Values such as `UniqueId` and attributes survive as values.
- The file grows from 246 KB to 356 KB (different compression).

Any of these could matter to Studio or to gate (stamps, unique ids, terrain), and the next Studio release can add more unknown types. So **gate never round-trips a place through rbx-dom.**

**What gate does instead (`src/rbxl.rs`):** a targeted chunk edit. It walks the chunks, copies every one verbatim, and rewrites exactly one: the `ServerStorage` `AttributesSerialize` property chunk. Only that attribute blob goes through `rbx_types::Attributes` (ServerStorage's own attributes are kept); the new chunk is packed like its neighbours (zstd). Studio 0.749 already writes that chunk (empty) for ServerStorage; for a file without it, gate adds a new `PROP` chunk right before `PRNT`. The header is untouched (no instances are added). Measured on Test Gate: 1 of 1,694 chunks changed (57 -> 118 bytes), header byte-equal, file +61 bytes, 2.4 ms; `rbx_binary` reads the result and sees both attributes. No Studio was opened (not allowed in this step); S3 opens a marked file in a hidden Studio.

**The marker, as built:** `ServerStorage` attributes `GateCopy` = the copy id (string) and `GateCopySourcePlace` = the shared place id (number; place ids are < 2^53, exact as a double). The rest of the JSON marker in section 2 (`kind`, `version`, `live`, `commit`) lives in `~/.gate/copies.json` instead, where serve looks a copy up by id; a test copy can add `GateCopyKind` the same way when step 4 needs it.

**Dependencies:** `rbx_types` (the attribute blob), `lz4_flex` and `zstd` (chunk packing; the versions rbx_binary uses). `rbx_binary` and `rbx_dom_weak` are dev-dependencies only (fixtures and the spike). The live overlay (step 7) has to splice the same way, by chunk, or first prove its rbx-dom path keeps unknown properties. A `SerializeInstancesAsync` buffer was not checked (step 7).

## S3 result (2026-12-04, Studio 0.749, Test Gate copy, hidden desktop)

Live run with hidden copy Studios on the PC (copies `s3`, `s3b`, `s3c`).

- **Boot:** launch to the plugin's `begin` 4.9-6.3 s.
- **Memory:** a copy in edit mode holds about 3.8 GB private bytes, about 4.5 GB in Play. GPU memory rises about 1.3 GB per copy.
- **Per-process cap:** with the old default cap of 4 GB, Play crashed with `RBXCRASH` `OutOfMemoryGraphics` (exit code `0x80000003`). With a 12 GB cap (`~/.gate/budget.json` `{"processMemoryCapMb": 12288}`) Play worked.
- **Plugin quit:** `game:Shutdown()` fails in a plugin: "The current thread cannot call 'Shutdown' (lacking capability LocalUser)". Serve then waited `quitWaitSecs` (15 s) before killing every time.
- **Recovery prompt:** none appeared on the next copy boot after a crash or a kill.
- **Settings file:** after the copy Studios exited, `%LOCALAPPDATA%\Roblox\GlobalSettings_13.xml` (shared by every Studio of the account) had `CameraNavigationModel` changed from 1 to 0. The file's modified time is 00:52:58 local time. By the Studio logs, the copy killed before that ended at about 00:52:20 and the next ones started at 00:53:46, while a Studio without a place file (started 00:45:19, ended 00:56:27) was running. Copies `s3b`, `s3c` and `s3` were killed later (00:55:50-00:56:28) and none of the guarded files changed then (checked after the run). So the write most likely came from the Studio that wasn't a copy, and killed copies write nothing. A job kill can't write anything on the way out, but a copy that exits by itself (a crash, a close) can. The guard below covers that case either way.

**What changed (branch `s3-fixes`):**
- **Budget defaults** (`runner::Budget`): `processMemoryCapMb` 12288 (was 4096), `launchEstimateMb` 4608 (was 3584, from the 4.5 GB in Play). `minFreeAfterLaunchMb` 8192 and `watchdogFloorMb` 4096 stay: S3 gave no reason to change them (8 GB free after a launch already counts the 4.5 GB copy, and leaves room for Stephen's own apps). `maxStudios` stays 3. GPU memory (+1.3 GB per copy, about 4 GB for three) isn't budgeted; watch it when a game runs alongside copies.
- **Stop = kill at once.** The plugin's `quit`, the `/gate/quitting` report and the wait are gone (see "Step 3 notes"). `quitWaitSecs` in `budget.json` is accepted and ignored, so an existing file still loads.
- **Settings guard** (`src/settings_guard.rs`, run by `Studios`). When serve launches a copy and holds no other copy, it reads the bytes of every guarded file in `%LOCALAPPDATA%\Roblox` (or `GATE_ROBLOX_DIR`). Whenever a copy's Studio exits, by a kill, a crash or by itself, serve compares each file with that snapshot:
  - unchanged: nothing happens;
  - changed, and last written from 10 s before to 2 s after the exit time (`GetProcessTimes`) of a copy Studio that exited by itself (crash, close; also any other copy found dead in the same pass): the copy wrote it, so the snapshot bytes go back (temp file + rename; a file the copy created is removed). A Studio gate killed (`down`, `copy rm`, watchdog, serve stopping) writes nothing, so a kill never puts anything back;
  - changed at another time (Stephen's own Studio closed and saved): the new bytes become the snapshot.
  Each watchdog pass (every 5 s, after reaping, so every held copy is alive) also adopts any change last written more than 10 s ago: it can't fall in a later exit's window, so it is Stephen's. A file that can't be read (held mid-write) is skipped for that pass, never taken as missing; a watchdog pass never adopts a missing file. The snapshot is dropped when the last copy is gone. `gate copy list` shows `settingsGuard {dir, holding, last}`, and serve logs each restore.
  - **Files guarded:** `GlobalSettings_*.xml` (Studio settings), `GlobalBasicSettings_*_Studio.xml` (Studio basic settings) and `frm.cfg` (frame-rate manager). All three are rewritten when a Studio closes: Stephen's Studio closing at 00:45:15 wrote `GlobalBasicSettings_13_Studio.xml` and `frm.cfg` together.
  - **Not guarded:** `GlobalBasicSettings_13.xml` (the Roblox player's); `ClientSettings\*.json` (flags fetched from Roblox); `rbx-storage.db*` and `LocalStorage\appStorage.json` (shared app storage that may hold sign-in state; restoring it could sign Studio out); `placeIDEState\*` (per-place editor state, which copies key by their own place); `AssistantSettings\<user>.json`.
  - **Limits:** if Stephen's Studio saves within 10 s before (or 2 s after) a copy Studio exits by itself, his change is undone; kills never undo anything. A restore that is skipped (file held) or fails (rename refused) isn't retried: the copy's bytes stay, and a later watchdog pass adopts them. A save older than that is adopted by the next watchdog pass, so a later self-exit puts back his save, not the bytes from before it. A copy that writes a settings file mid-life, not near its exit, has its write adopted. If serve dies without running its exit path, nothing is restored, but killed copies can't write on the way out anyway.
  - **Tests:** unit tests of the decision and the snapshot flow over a temporary folder (`settings_guard`), and an in-process test where the fake Studio (`--write-on-exit`, given through `<place>.rbxl.fake-args`) rewrites `GlobalSettings_13.xml` as it exits by itself (restored), plus a change dated a second earlier, then `down` (adopted: a kill restores nothing) (`tests/studios.rs`). `Config::new` leaves the guard off, and the serve-process tests set `GATE_ROBLOX_DIR` to a temporary folder. No test touches the real files.

## Runner (step 2 core, `src/runner.rs`)

The OS layer and the pure budget/watchdog policy. Wired into serve by `src/studios.rs` (next section).

**Implemented**
- `find_studio(root)`: newest `<root>\*\RobloxStudioBeta.exe` by the exe's modified time, folders without one skipped; `default_versions_root()` = `%LOCALAPPDATA%\Roblox\Versions`. Called per launch.
- `launch(&LaunchOptions) -> StudioJob`: `CreateDesktopW` once per process per name (opened, never closed; refuses `Default`/`Winlogon`), a job with `KILL_ON_JOB_CLOSE`, `PROCESS_MEMORY` (per process, default 4 GB), `PRIORITY_CLASS` = below normal (forced on every process in the job, so multiplayer children can't climb back to normal) and `DIE_ON_UNHANDLED_EXCEPTION` (no WER crash dialog on a desktop nobody sees); then `CreateProcessW` with `CREATE_SUSPENDED | CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS`, `lpDesktop = WinSta0\<name>`, no inherited handles; assign; resume. Nothing runs before it is in the job.
  - `CREATE_NO_WINDOW` does nothing for Studio (a GUI program); the hidden desktop is what hides it. It is kept because a console program launched this way would otherwise get a console window, which Windows 11 can hand to Windows Terminal on the visible desktop. No `SW_HIDE`: Studio's main window would start hidden, which may stop rendering and Studio MCP screenshots.
  - Nested jobs (Windows 8+) mean this works when serve itself runs inside a terminal's or tool's job; no breakaway is asked for.
- `StudioJob`: `pid`, `desktop`, `processes()` (`JobObjectBasicProcessIdList`: Studio and every descendant; an exited process can stay listed for a moment), `memory()` (`GetProcessMemoryInfo`: working set and `PrivateUsage` per process), `is_alive`, `exit_code`, `wait(timeout)`, `kill()` (`TerminateJobObject`), `kill_process(pid)` (only a process `IsProcessInJob` confirms is this job's: the watchdog's child kill). Drop closes the job and kills the tree.
- Arguments: `interactive_args(file)`, `edit_file_args(file)`, `run_script_args(file, boot, log)`, and `command_line`/`quote_arg` (C runtime quoting rules).
- Budget (pure): `Budget` defaults `maxStudios` 3, 8 GB free after a launch estimated at 3.5 GB, 4 GB per-process cap, watchdog floor 4 GB, idle after 120 s. `admit(budget, running, freeMb)` refuses with the numbers. `watchdog(budget, freeMb, running) -> WatchdogPlan` stops idle interactive copies (longest idle first), then the multiplayer children of the newest launches, never an active copy's Edit Studio or a one-shot test, and reports what is still short. `free_ram_mb()` = `GlobalMemoryStatusEx.ullAvailPhys`.
- Orphans: `sweep_orphans(heldPids)` lists `RobloxStudioBeta.exe` processes (Toolhelp snapshot) and reads each command line with `NtQueryInformationProcess(ProcessCommandLineInformation)` (needs only `PROCESS_QUERY_LIMITED_INFORMATION`; no WMI/COM, no reading the other process's memory); a command line naming `gate-<id>.rbxl` whose pid isn't held is a candidate. `kill_pid` is there; killing is the caller's choice.
- Off Windows every call returns "hidden copies need Windows ..."; the pure parts work everywhere.

**Proven by tests** (`tests/runner.rs`, with `examples/gate-fake-studio.rs`, a windowless GUI-subsystem stand-in launched through the same `launch`; an example so it is never installed): the fake and the grandchild it starts both report their thread desktop as the private one (`GetThreadDesktop` + `UOI_NAME`), both run below normal, the job lists both with their memory, and dropping the `StudioJob` kills both; a 256 MB commit under a 64 MB cap is refused (the fake exits 3) while 96 MB under 256 MB commits and shows in private bytes; `kill_process` kills a child but refuses another job's process; the sweep reads the fake's real command line and skips held pids; wait and exit codes. Pure logic (find, arguments, quoting, admission, watchdog order, gate-file matching) has unit tests. Studio itself is never started.

**S3 still has to confirm** (live, Stephen away)
- Studio on the hidden desktop: logs in, loads the place, the Gate plugin connects; plain path vs `--task EditFile`; nothing reaches the visible desktop (including any console helper Studio might start, which `CREATE_NO_WINDOW` can't cover for a GUI parent).
- Studio under `JOB_OBJECT_LIMIT_PRIORITY_CLASS` and `DIE_ON_UNHANDLED_EXCEPTION` behaves (its own crash reporter may expect to run); the 4 GB per-process cap doesn't kill a normal copy or a 2-player test.
- Multiplayer test children: in the job (expected), on the hidden desktop, and which pids they are. The watchdog treats every non-main pid as a test child; if Studio keeps helper processes (crash handler, web view), the caller has to tell them apart (by command line), or a low-RAM kill could hit a helper.
- The real numbers for the launch estimate, `maxStudios`, the floors and the cap; desktop heap with `maxStudios` Studios on one hidden desktop (R4).
- That the orphan sweep sees a real Studio's command line with the `gate-*.rbxl` path in it (its form depends on the argument choice above).

## Step 2 wiring (`src/studios.rs`, branch `copies`)

What step 2 delivers without the plugin, and how.

- **Serve owns every copy Studio.** `Studios` (one per serve, `Gate.studios`) holds each `StudioJob`. CLI endpoints `POST /gate/studio/up {id}`, `POST /gate/studio/down {id}`, `GET /gate/copies` run outside the Gate lock (lock order Gate -> Studios; `Gate::status` reads Studios). When serve stops, `stop_all` kills them, and if serve dies the job handles close and `KILL_ON_JOB_CLOSE` does it.
- **`gate studio up <id> [--wait]`**: 404 no such copy; 409 when `<file>.lock` exists and serve holds no Studio for it (a visible Studio has it open); admission (`runner::admit`) refusals are 409 `retry: true`, which `--wait` polls every 2 s up to `--wait-secs` (600). Launch: `interactive_args(file)` (the plain path; S3 decides between that and `--task EditFile`), cwd the copy's folder, the budget's per-process cap, desktop `gate-studio`. A second `up` returns the running one (`alreadyUp`). The registry records `booting` + pid.
- **Ready is not detected yet.** State goes `down -> booting` and stays there with a note. Hook for protocol 5: `Studios::copy_began(id)` flips it to `up` (the plugin's `begin` with a `GateCopy` id calls it), `Studios::touch(id)` resets idle time on a push, test, play or edit. `stuck` (heartbeat lost) and the 45 s boot timeout need the plugin too.
- **`gate studio down <id>`** kills the job at once (S3: the plugin can't close Studio), deletes the stale `<file>.lock` the killed Studio leaves, and sets `down`.
- **`gate copy rm`** asks serve to stop the copy's Studio first (no serve, or one older than copies, means none runs), then removes. A lock file from a Studio gate didn't start still refuses.
- **Watchdog**: a thread in serve runs `Studios::tick` every 5 s: forget Studios that exited by themselves (`lastKill: "Studio exited by itself (exit code N)"`), then `runner::watchdog` on free RAM and each job's process memory, applying its stops (`lastKill: "low RAM: ..."`). Idle time counts from `up` until the plugin reports activity, so under low RAM a copy started more than `idleAfterSecs` (120 s) ago counts as idle. That is the intended order (idle copies before test children), but until protocol 5 "idle" means "not just started".
- **Orphan sweep at serve start**: every `RobloxStudioBeta.exe` (or `GATE_STUDIO_EXE`'s name) whose command line names a `gate-*.rbxl` is reported; it is killed only when the command line names a path under `~/.gate/copies\` and the process has no top-level window on serve's own (the person's) desktop; a copy someone double-clicked open is left alone (`onScreen`). Only one serve per home runs copies: it holds `~/.gate/copies-serve.lock` (port in `copies-serve.port`); a second serve on another port skips the reset and the sweep and answers the copy routes 409 naming the first, so it can't kill the first one's Studios as orphans. Registry states a dead serve left (`booting`/`up`) are reset to `down` first. Copies whose worktree folder is gone read `orphan` (files are not deleted; `gate copy rm` does that). Deleting test files older than a day comes with `gate test`.
- **`gate copy list` / `gate status`**: per copy `state`, `pid`, `ramMb` (private bytes of every process in the job), `workingSetMb`, `processes`, `idleSecs`, `upSecs`, `lastKill`, `note`; `budget {studios, maxStudios, freeRamMb, ...limits}`. Without a serve, `copy list` reads the registry and says `serve: false`.
- **Budget overrides**: `~/.gate/budget.json` (camelCase `Budget` fields), so S3's numbers can be set without a rebuild.
- **Test seams**: `GATE_STUDIO_EXE` (the fake Studio) and `GATE_STUDIO_DESKTOP` (a private test desktop); `Config.free_ram` is injectable in-process. `tests/studios.rs` drives a real `gate serve` process with the fake: sweep (kills a leftover under the temp home's `copies`, leaves one elsewhere), up/again/list/status, slot refusal and `--wait` giving up, down, the lock-file refusal, `copy rm` stopping through serve, a second serve on another port leaving the first one's copy and registry alone, and killing serve killing the copy; and in-process: low RAM stops an idle copy, admission refuses on RAM, `copy_began` flips to `up`, an externally killed Studio is reaped.

**Protocol 5 (step 3)** brought the `up`/`stuck` states, `bootMs`, the boot timeout with the log tail, idle from real activity and the masquerade refusals (its plugin `quit` before the kill was dropped after S3): see "Step 3 notes".

**Still needs S3 (live, Stephen away)**: everything in the Runner section's list, plus whether killing a copy's Studio hard leaves a recovery prompt (stop is a hard kill until protocol 5), and the real budget numbers for `~/.gate/budget.json`/the defaults.

## Step 3 notes (protocol 5)

What was built, and what it decided.

- **`Target`** (`src/server.rs`): `Place(placeId)` or `Copy(id)`. `Gate.sessions`, `Gate.jobs` and the push counters are keyed by it; mirror stats stay per place. Job reports and dry runs carry `target` (`place:<id>`/`copy:<id>`) and `copy`; `placeId` is null for a copy.
- **`begin`** gains `copy: {id, sourcePlace}`; the plugin sends it whenever `ServerStorage.GateCopy` is a string. Refusals (409, each saying what to do): PlaceId 0 without a marker; PlaceId != 0 with one (remove `GateCopy`/`GateCopySourcePlace` from the real place's ServerStorage; never publish from a copy); an id not in `copies.json`; a `sourcePlace` that disagrees with the registry; a live session for the copy from another plugin (`client`); a serve without the copy supervisor. A good begin calls `Studios::copy_began` (state `up`, `bootMs`). A copy someone opened by hand (not held by serve) is still served (`held: false`), so pushes work into it, but it gets no first push, heartbeat state or quit.
- **No mirror for copies.** Copy sessions upload scripts (pushes plan against them) and track edits, but `commit_now` only clears their pending changes. Merge bases need no per-target split: they are content-addressed (`refs/gate/bases`) and shared with the shared place, which is what keeps stamps valid across both.
- **First push on connect.** `gate copy new` records the project (`--project`, else `./default.project.json`) in the registry entry (`project`). When a copy Studio serve holds finishes its first upload, `Gate` queues `(id, project)`; serve's ticker takes the queue and runs an ordinary push (`copy: id`) on its own thread outside the lock, retrying a busy target for up to 120 s, once per launch. The outcome is `firstPush` in `gate copy list`. The copy reads `up` at `begin`, not after the push (the push can take a while and its result is visible on its own); an agent's own `gate push` during it waits for it like any in-flight push.
- **Push routing.** The CLI picks the target: `--copy`, else `--shared`/`--place` (shared), else the copy whose registry `worktree` equals the git toplevel of the current folder (several: exit 1). Serve checks a copy push: the copy's session is live and uploaded (booting or uploading: `409 retry`, so the CLI waits up to two minutes), and the project's `servePlaceIds` lists the copy's source place. A copy push doesn't need a served project: the project only has to be for that place.
- **"Land only" is a warning, not a refusal** (decided 2026-12-03, Stephen): pushing straight into the shared place stays allowed; `--shared` from a worktree with a copy carries a warning (in `warnings`) that the next `gate land` will overwrite what `main` lacks. Section 4's refusal of plain pushes to a landed place is replaced by a warning too (step 5).
- **Heartbeat and stuck.** Any request from a copy's session (outbox poll every 0.5 s, `scripts` at least every 10 s) is a heartbeat (`Studios::heartbeat`); edits and pushes reset idle time (`touch`). The watchdog (every 5 s) kills a copy still `booting` after 45 s and puts the last 15 lines of the newest `*.log` written since the launch in `%LOCALAPPDATA%\Roblox\logs` (`GATE_STUDIO_LOGS` or `Config.log_dir` to override) into `lastKill`; an `up` copy unheard for 30 s while its process lives is `stuck` (not killed), and `up` again when heard. With several Studios booting at once the newest log may be another one's; the report names the file. Timings: `bootTimeoutSecs`, `stuckAfterSecs` in `~/.gate/budget.json` (`quitWaitSecs` is still accepted and ignored).
- **Quit (dropped after S3).** As first built, stops asked the copy's plugin to close Studio (outbox op `quit`, report `POST /gate/quitting`) and waited up to 15 s before the kill. S3 showed `game:Shutdown()` is refused to plugins, so every stop waited the full 15 s for nothing. Now `gate studio down`, `gate copy rm` (through serve) and the low-RAM watchdog kill the job at once; the reply is `{id, stopped}`. The op and the route are gone; `PROTOCOL` stays 5 because both sides still work with the other's older build (an old plugin is never sent `quit`; a new plugin ignores an old serve's `quit`, which then kills after its wait).
- **The plugin never closes Studio.** It has no way to: `game:Shutdown()` from a plugin fails with "The current thread cannot call 'Shutdown' (lacking capability LocalUser)" (S3), and nothing it holds needs flushing (a copy's edits are never saved or mirrored).
- **Plugin setting** is keyed `GateCopy_<id>` in a copy (every copy has PlaceId 0).
- **Tests** (`tests/protocol5.rs`, Windows, the fake Studio, in-process serve on 127.0.0.1:0, fake plugin clients over HTTP): every begin refusal and the duplicate session; a copy session's edits never commit or create a mirror branch; push routing over HTTP and through the CLI from the worktree, a subfolder and outside it (`--shared` with its warning, `--place`, `--copy`, unknown copy, a project for another place, dry runs); a booting copy's push is `retry`; `begin` flips `booting` to `up` with `bootMs`; the first push lands in the copy by itself; the boot timeout kills the job and reports the log tail; `stuck` and back; `down` with a plugin connected, paused, or none: killed at once, `{id, stopped}`, the stale lock file removed, no `quit` op ever sent.

**Needs live verification (S3, Stephen away):** the plugin reading `GateCopy` in a real copy and Studio's `game.PlaceId` being 0 there; `bootMs` on this PC; ~~`game:Shutdown()` from a plugin~~ (S3: not allowed); that Studio holds `<file>.lock` for a local file and drops it on close; the real first push into a Test Gate copy (a few hundred ops) and that a later `gate push` plans as a no-op; `stuck` under a real modal; the log folder and file naming for the boot-timeout tail.

## CPU cap and activity (branch `cpu-activity`)

- **One hard CPU cap per copy.** Serve sets `JobObjectCpuRateControlInformation` with `JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | HARD_CAP` on the copy's job when its plugin first `begin`s (`Studios::copy_began`; `runner::launch` can also set it before resume, which the runner test uses), so Studio boots uncapped (below-normal priority only) and a capped boot can never run into the 45 s boot timeout (review of `round4`: boot is the most CPU-hungry part and was only measured uncapped). From then on every process in the job together, the copy's Studio and its multiplayer-test server and clients, gets at most `cpuCapPercent` of the whole machine (`~/.gate/budget.json`, default 12, about 2 of 16 logical processors; 0 = no cap, over 100 refused). Windows counts `CpuRate` in 1/100 of a percent of all processors, so 12 becomes 1200. Below-normal priority stays as well: the cap bounds how much a copy takes, the priority who wins while it is under it. S3 measured about half a core idle and one core playing, so 12 leaves room; no separate "active play" boost (one number to reason about; raise it in `budget.json` if a heavy scene plays badly). `gate copy list` shows `cpuCapPercent` (read back from the job) and `cpuSecs` (`JobObjectBasicAccountingInformation`). Test: `tests/runner.rs` spins one thread per core in the fake under a 10% cap and checks the job's CPU time stays near 10% (measured 4.9 s of CPU in 3.5 s on 16 cores, against 56 s uncapped).
- **Activity resets idle time** (the watchdog's "idle" is `idleAfterSecs` without any):
  - pushes into the copy (`push`), as before;
  - the plugin's `scripts` post in a copy carries `activity: {playing?, edits}`. `edits` counts `ChangeHistoryService.OnRecordingFinished`/`OnUndo`/`OnRedo` and `DescendantAdded`/`DescendantRemoving` under the mirrored services since the last post (`edit`); a pending edit or a change of the play state makes the plugin post at its next sweep (3 s). Property changes outside an undo recording (some `execute_luau` scripts) aren't seen. `playing` is `not StudioTestService.EditModeActive`, or `RunService:IsRunning()` in the edit DataModel for Run (`play (edit plugin)`); `false` clears `playing` at once;
  - the plugin also loads in Play's server DataModel; there it reads `ServerStorage.GateCopy` (copied with the place) and posts `POST /gate/activity {id}` every 5 s (`play (test server)`), served by `studios` outside the Gate lock; it is a heartbeat too, so a copy whose edit plugin goes quiet during Play isn't `stuck`;
  - each watchdog pass counts other `RobloxStudioBeta.exe` processes in the copy's job (a multiplayer test) and treats the copy as in use (`multiplayer test`, `testProcesses`). Only Studio's own image counts.
  No protocol bump of its own (both fields and the route are optional, an older plugin just never reports, an older serve ignores `activity` and answers the route 404); the plugin and serve are at protocol 6 since the landed record merged.
- **`gate test` copies get the same cap** (they start through the same `Studios::up` and `copy_began`), so the test push and Jest run under `cpuCapPercent` too; they are never stopped as idle (`interactive: false`), and the Play-server activity loop skips `test-*` copies (their run-mode DataModel runs Jest instead).
- **Tests:** in-process (`tests/studios.rs`): under low RAM the idle copy is stopped, the playing copy and the testing copy's Studio live (the test's extra process is killed instead), then an edited copy lives while the one that stopped playing goes. Over HTTP with fake plugins (`tests/protocol5.rs`): `activity` in scripts posts and `/gate/activity` set `playing`/`lastActivity`/`idleSecs`, an unknown id is `held: false`, a place session's `activity` is ignored, the watchdog stops only the silent copy, `playing: false` clears it.
- **Needs live proof** (build this branch and `gate plugin install` first; the installed plugin reports nothing): `testProcesses` reads 0 on a plain copy (a same-image helper process would keep every copy busy forever); a Play longer than 30 s keeps the copy `up`; a two-player test's three Studios under the one cap; Run (F8) read through `RunService:IsRunning()` in the edit DataModel; `EditModeActive` reads true in a quiet edit session and false during Play (if it is inverted every copy reads `playing` and never idles: `lastActivity` `play (edit plugin)` on an untouched copy shows it); the plugin's HTTP from Play's server DataModel reaching serve; that an untouched copy's `idleSecs` climbs (no background `DescendantAdded` noise); boot time under the 12% cap against the 45 s boot timeout and the 30 s stuck threshold.

## Step 5: `gate land` (`src/land.rs`)

Built alongside protocol 5 (merged on `copies-p5`): a land goes into the shared place through the existing push path (`/gate/push` with the land worktree's project file, which routes like any other worktree of the served repo). No serve or plugin change.

- **Order:** take `<git common dir>/gate/land.lock` (a file lock; waits up to 15 min, saying `waiting: ...` once) -> `main`'s tip -> the place (`--place`, else the one `servePlaceIds` of the project file read from that commit with `git show`, no checkout) -> the guard (`git merge-base --is-ancestor <landed> <tip>`) -> check the tip out detached in `<main worktree>/.gate/land` (`git worktree add --detach`, later `checkout --detach --force`), `git clean -ffdx -e node_modules -e .gate` -> build -> push (no `--adopt`/`--force`) and wait for Studio -> `git update-ref refs/gate/landed/<placeId> <tip> <previous>` (compare-and-swap; creating it requires it to be absent). A refusal costs no checkout or build.
- **The ref moves only on a fully applied push** (exit 0). Refusals or ops not applied: exit 2, ref unchanged; the next land pushes again. A failed push (no Studio, Studio never applied) is exit 1 as for `gate push`.
- **The lock is per repo, not per place,** because every place's land shares the one `.gate/land` worktree. The ref lives in the repo, so a different repo serving the same place has its own guard (one PC runs Studio, so one repo per place in practice). `refs/gate/landed/*` is not shared to `origin` (unlike `--share-bases`); add that if lands ever run from two machines.
- **`.gate/land` stays out of `git status`:** `/.gate/` is appended to `.git/info/exclude` once, never to a tracked file.
- **`--init`** with no ref lands and records the tip. With a ref it is refused (exit 2) rather than resetting the guard; `--force` is the explicit override and warns on stderr and in `warnings`.
- **Direct pushes:** `gate push` looks up `refs/gate/landed/<placeId>` in the pushed project's repo after routing and adds a warning (`warnings` in `--json`, always present, `[]` when none; `gate: WARNING:` on stderr). No refusal.
- **Tests** (`tests/land.rs`): temp git repos, an in-process serve on 127.0.0.1, the built CLI, a thread playing the plugin (applies jobs with `expect` checks, reports scripts). First land refused without `--init`; `--init` lands and records `main`; `--init` again refused; the main worktree stays clean. A fast-forward moves the ref; `main` reset to a sibling is refused (exit 2, nothing pushed, ref kept), in text mode too; `--force` lands it, warns, and reverts. `--dry-run` plans (stale files in `.gate/land` are cleaned, not planned), queues nothing and leaves the ref. A land waits while the lock is held, and two concurrent lands with slow builds never overlap (`start end start end`). A direct push into a landed place warns and still applies, and the next land removes what `main` lacks. The project file's `gate.land.build` runs; a failing `--build` is exit 1 with the ref unchanged. A unit test covers the build-command order.

### Land and copies together (merge of steps 3 and 5)

- **A land always goes into the real place.** `gate land` sends `place` and never `copy`, whatever copies the repo's worktrees have, so serve routes it as `Target::Place`. The CLI's worktree-copy lookup (`push_target`) is only for `gate push`.
- **Only real-place pushes warn.** `gate push` builds one `warnings` list (always present): the landed-place warning when the place has `refs/gate/landed/<placeId>`, then the `--shared`-from-a-copy-worktree warning. A push into a copy (`Target::Copy`) never warns, even when the place it copies is landed: the copy is the agent's own. Protocol 5's single `warning` field became an entry in `warnings`.
- **Test** (`tests/protocol5.rs`, `land_from_a_copy_worktree_targets_the_real_place_and_only_place_pushes_warn`): a repo on `main` plus a linked worktree with copy `a`; from that worktree a plain push goes into the copy without a warning, `gate land --init` and a later `gate land` go into place 1 (the copy's plugin sees no job), a copy push after the land still doesn't warn, `--shared` carries both warnings (JSON and text), and a push from the main worktree carries only the landed warning.

## Step 4 notes: `gate test` (`src/testrun.rs`, branch `gate-test`)

Built as a test **copy** (`kind: "test"`) on the copy machinery S3 proved, not the `--task RunScript` launch first designed: no boot script, no output file, no nil-return workaround, and boot, the hidden desktop, the job, the budget and the first-push path are the ones copies already use. Section 6 describes the run.

- **Serve required.** `gate test` only talks to a running `gate serve` (the one holding `copies-serve.lock`); serve-less runs would need a second serve on the plugin's fixed port (34880), which the person's own Studio would then connect to. Not built; exit 1 says to start serve.
- **No protocol bump of its own** (it was built on protocol 5; with the landed record merged the plugin and serve are at 6). `begin` gains `features` (old serves ignore it; old plugins don't send it, and a test run then fails fast telling the person to run `gate plugin install`). The outbox's `test` field goes only to test copies, so other sessions see no change. Routes: `POST /gate/test`, `GET /gate/test?id=`, `POST /gate/test/result` (the nonce in the op must come back).
- **Test filtering.** Path arguments that are spec files or folders (under `out/`, or `src/` mapped to `out/`) become `(^|/)<root leaf>/<rel path>$` patterns and restrict the roots; anything else is a raw Jest path regex over all roots. Jest names a test by `getRelativePath(script, rootDir)` (`TS/ecs/spin.spec`), or by `CoreScriptSyncService:GetScriptFilePath` when that service is reachable (jest-roblox mocks it to the full DataModel path `ReplicatedStorage/TS/ecs/spin.spec`); the pattern matches both forms.
- **Not supported yet:** snapshot files (jest-roblox mocks `FileSystemService` for `.snap` writes; gate doesn't), coverage, `--copy` (S6), parallel VMs.
- **Tests** (`tests/testrun.rs`, Windows, fake Studio, in-process serve on 127.0.0.1:0 with no mirror and no project, a thread playing the test copy's plugin, the real CLI): a passing run (exit 0; the marker in the file; the push carries the project, the patched RuntimeLib and both `jest.config`s; the project's RuntimeLib file unchanged and no `.gate/objects` written; `-t` and a `src/...spec.ts` path reach the op as `testNamePattern` and one root plus pattern; afterwards no copy entry, no folder, no session, the fake Studio gone; the next run gets `test-2` (ids are never reused within a serve; `test-1` stays readable) over both roots); a failing test plus a spec load error (exit 2, `failures`, `suiteErrors`, ANSI stripped, the edit side's duplicate result taken as duplicate); Jest erroring in the place (exit 1); no test ran (exit 1); a hung run with `--timeout 1` (exit 1, Studio killed); a plugin without the `test` feature (exit 1, "gate plugin install"); boot timeout with the Studio log tail (exit 1); no Studio slot (exit 1); a changed RuntimeLib, no serve (dead port) and no specs all fail before any Studio; test copies registered without a worktree and swept at serve start (after the orphan sweep, lock file and all). Unit tests (`testrun`): roots, the patch (and already-patched, and refused), `jest.config` kept when the project has one, Jest lookup, path patterns, exit codes and the report, and the template (services, `LoadStringEnabled`, marker round trip).

**Needs live proof (S5, real Studio, nobody at the PC; then S6 for `--copy`):**
- the template `.rbxl` (1.2 KB, written by rbx_binary) opens in a hidden Studio without a dialog, the plugin reads `GateCopy` = `test-<n>` and begins, and `LoadStringEnabled` is really on;
- `StudioTestService:ExecuteRunModeAsync` called from a plugin in edit mode (not RunScript) starts run mode, and the run-mode DataModel loads the Gate plugin with `GetTestArgs().gate` visible within 5 s;
- the run-mode plugin's `HttpService:RequestAsync` to 127.0.0.1 is allowed (else only the edit-side post of `ExecuteRunModeAsync`'s return arrives; if neither does, the run times out);
- `Jest.runCLI(script, argv, roots)` from the plugin, with gate's `jest.config` stubs, finds the specs (`testMatch` against the path form Jest uses there) and the RuntimeLib patch lets several spec files run; `-t` and path patterns select what they should;
- the push of the whole test project fits the 120 s job timeout, and its time. Measured without Studio on test-gate's `test.project.json`: 629 instances, 513 scripts, 2.56 MB of source, all in one push job, so one outbox response of about 2.6 MB of JSON to the plugin (check Studio's HTTP response limit for plugins; if it is too big, serve has to split the job);
- the same pass/fail counts as jest-roblox on test-gate's 4 spec files / 7 tests and on roblox-ts-template; then the templates switch to `"test": "bun run build && gate test"` and drop jest-roblox, `scripts/test-runtime.ts` and `jest.config.json`;
- `EndTest` with the result table doesn't fail on its size (the HTTP post is the main path either way);
- the run-mode gate in the plugin: it treats `RunService:IsRunning() or not RunService:IsEdit()` as a playtest DataModel and, in a `test-*` place, waits up to 10 s for `IsRunning()` (as jest-roblox's runner does) before reading `GetTestArgs()`; check the run-mode DataModel really is `IsServer()` and that nothing in the edit path runs there;
- if Jest finds no specs live: check what `CoreScriptSyncService` gives a plugin (Jest's `getDataModelService` uses it for test paths when reachable; jest-roblox mocks it in `snapshot-patch.luau`), and what path form `testMatch` then sees.

Checked without Studio (dead `--port`): `gate test` on test-gate's real `test.project.json` (which still points at jest-roblox's patched `.jest-roblox/include`) gets through spec discovery, the Jest lookup and `prepare` to "needs a running gate serve", with and without a path argument; test-gate's unpatched `include/RuntimeLib.lua` holds the anchor once. The committed template's bytes match the generator's output (`core.autocrlf` is on here; git treats the file as binary).

## Step 6 notes (the skill)

- `skill/SKILL.md` (name `roblox-gate`) with `skill/scripts/AgentCoord.luau` and `LintGeometry.luau` (byte copies of the `roblox-shared-studio` ones), built in (`gate::SKILL_FILES`) and written by `gate skill install [--path <dir>] [--json]` to `~/.claude/skills/roblox-gate/` (new / updated / current per file; other files in the folder kept). 2026-12-05: the trial is over. `roblox-shared-studio` was folded into `roblox-gate` and deleted; `roblox-gate` is the one Roblox skill, and a place without gate gets gate set up first.
- Workflow as built, not as section 5 first sketched it: `gate copy new --id <card>` then `gate studio up <card> --wait` (there is no `copy new --up`), the Studio MCP row `gate-<card>.rbxl` (S3), `gate test` per section 6 with its built flags (`[paths...] [-t] [--project] [--timeout] [--wait] [--json]`), no `copy refresh`: a new copy after the autosave carries world edits.
- World edits stay live in the shared place under Coord claims (world.md is design only); Coord's playtest lock, queue and edit windows are dropped from the skill, the module itself is unchanged (Hearth's `PlayLock.<COMPUTER>` hold returned 12-05 for shared-place plays; see section 8).
- A unit test (`skill_tests` in `src/lib.rs`) fails when SKILL.md names design-only commands (`copy refresh`, `gate doctor`, `gate auth`, `test --copy`, `gate world`, `copy new --up`) or Coord's own playtest lock (`lockPlaytest(`), and when the built commands (and `PlayLock.<COMPUTER>`) go missing.
- Merged on `round4` with steps 4 and W1: the skill documents `gate test`'s flags and exit codes, `gate land`'s record in the place, its lease and `GateMinGate` refusals (agents never set `--min-gate`), and the per-copy CPU cap and activity-based idle.
- **Needs live proof:** an agent on a fresh card running branch -> copy -> push -> playtest -> test -> land from the skill alone; multiplayer-test rows' names in `list_roblox_studios` for a hidden copy.

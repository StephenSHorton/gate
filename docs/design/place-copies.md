# Design: agent place copies, `gate test`, and the gate skill

Status: design, nothing built. Studio 0.749.x, Windows PC only (the Mac has no Studio).

## 1. Goal

One Team Create place (the **shared place**) is where everything merges. Agents work in **copies**: local `.rbxl` files, each opened by its own hidden Studio started by gate, where they push, playtest and test without a queue and without touching the shared place or Stephen's screen. Code reaches the shared place only through `gate land`. Third-party jest-roblox-cli is replaced by `gate test` on the same hidden-Studio runner. The `roblox-shared-studio` skill moves into this repo, rewritten for copies.

Hard limits that shape everything:

- One Roblox account, so one Studio per *cloud* place (a second session on the shared place kicks the first with RCC-276). Copies are local files with no Team Create session, so they don't count; jest-roblox's hidden Studios already run beside the shared one on this PC.
- RAM: each Studio is 1.5-3.5 GB (the shared one: 2.6 GB working set, 3.7 GB private). The PC has run out before. Copies are admitted against a budget, not started freely.
- Nothing appears on Stephen's desktop or takes focus. 127.0.0.1 only. The shared place is never saved by gate or an agent.

## 2. How a copy is made

### Chosen path: cloud base + live overlay

1. **Base file (Open Cloud).** `GET /assets/v1/assets/{placeId}/versions` gives the latest version `n`; `GET https://apis.roblox.com/asset-delivery-api/v1/assetId/{placeId}/version/{n}` (header `x-api-key`) answers with a CDN `location` holding the binary `.rbxl`. This is the only source with full fidelity: every service property (including the ones scripts can't read: `Workspace.SignalBehavior2`, `UseNewLuauTypeSolver`, streaming flags, `FluidForces`, `Lighting.ExtendLightRangeTo120`, ...), terrain, package links. Cached once per version at `~/.gate/bases/<placeId>/v<n>.rbxl`; every copy of that version starts from the same download. Team Create writes these versions itself (seen ~4 minutes apart while people edit), so no save is needed.
   - Auth: a gate API key with `legacy-asset:manage` + `asset:read`, scoped to the experience, made by the place owner (group-place keys are reported to fail for some members). Stored in Windows Credential Manager by `gate auth set`; never in a file or env dump. The key can download any asset the owner can, which is why it lives there.
2. **Live overlay (Gate plugin in the shared Studio).** On `gate copy new` (unless `--no-live`), serve asks the shared session's plugin for a snapshot. The plugin calls `SerializationService:SerializeInstancesAsync(children)` per saved service (the children, never the service itself), plus `Terrain:CopyRegion(Terrain.MaxExtents)`, yielding between services, then zstd-compresses (`EncodingService:CompressBuffer`) and base64s each buffer and posts it in chunks of at most 1 MB (the plugin's existing `CHUNK_BYTES`) to `/gate/snapshot`. Serve replaces those services' children in the base file and **keeps the base's service properties**. This closes the gap since the last autosave and includes committed script edits; uncommitted Collaborative Editing drafts are never included.
   - Services overlaid: an explicit allow-list (`Workspace` minus `Camera`/`Terrain`-as-instance, `ReplicatedFirst`, `ReplicatedStorage`, `ServerScriptService`, `ServerStorage`, `StarterGui`, `StarterPack`, `StarterPlayer`, `Lighting`, `SoundService`, `Teams`, `Chat`, `TextChatService`, `MaterialService`). Runtime-only instances (`StatsItem`, `ClientReplicator`, `ScriptDocument`, ...) are never listed.
3. **Marker.** Serve writes `ServerStorage` attribute `GateCopy = {"id","kind":"copy"|"test","source":<placeId>,"version":n,"live":bool,"commit":<sha>}` into the file. It has to be in the file: the plugin starts (7.9 s into boot) before any RunScript bootstrap (8.2 s).
4. **Agent's code.** Serve writes the worktree's built project into the file directly (`rbx_dom_weak`), with `GateHash` stamps and `GateFolder` marks exactly as a push would leave them, so the copy opens already on the agent's branch and later pushes into it plan as no-ops. Stamps carried over from the shared place stay valid: bases are content-addressed in `refs/gate/bases`.

New dependencies: `rbx_binary`, `rbx_dom_weak`, `rbx_reflection_database`, `zstd`, `base64`, `windows`. Splicing must keep property bytes rbx-dom doesn't know (spike S2).

### Fallbacks

| Situation | What gate does | Says |
|---|---|---|
| Shared Studio not open | base only | `"live": false`, up to one autosave behind |
| No API key / download refused | plugin overlay on gate's blank template `.rbxl` | `"fidelity": "partial"`: service properties gate couldn't read are defaults; warn, don't refuse |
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
3. `CreateDesktopW("gate-studio")` once per serve; `CreateProcessW` suspended with `lpDesktop = "WinSta0\gate-studio"`; one job object per Studio with `KILL_ON_JOB_CLOSE` and `JOB_MEMORY` cap; assign, resume.
4. Arguments:
   - interactive copy: `--task EditFile --localPlaceFile ~/.gate/copies/<id>/gate-<id>.rbxl` (falls back to `RunScript` without `--quitAfterExecution` if `EditFile` misbehaves, spike S3);
   - test: `--task RunScript --localPlaceFile <file> --runScriptFile <boot.luau> --outputFile <log> --quitAfterExecution`.
5. Ready = the copy's plugin `begin`s with the right `GateCopy.id` within the boot timeout (45 s; usual is ~8 s). No `begin` means "probably not logged in, or a dialog is up": kill the job, report the last 15 lines of the output file and Studio log.
6. Stop = ask the plugin to close (`/gate/outbox` op `quit`), wait up to 15 s for `<file>.lock` to go, then close the job.

**Identity.** A copy is `Target::Copy(id)`; a real place is `Target::Place(placeId)`. The id is a short ULID-like string; for cards, `--id boxes-7`. The file is `gate-<id>.rbxl` so the Studio MCP row and `game.Name` read `gate-<id>` (spike S3 confirms what the row shows). Serve refuses:
- `PlaceId 0` without a marker (as today);
- `PlaceId != 0` **with** a marker (a copy pretending to be the place);
- a marker whose id serve didn't create or whose session is already live.

**Resource limits.** Budget defaults (set after spike S3 measures one copy):
- `maxStudios` 3 (copies + tests, the shared Studio not counted);
- free RAM after launch ≥ 8 GB (one copy's cap + headroom); job memory cap 4 GB;
- one-shot tests count against the same slots; an idle interactive copy is stopped (Studio only; the file stays) after 20 minutes without a push, test, play or plugin-reported edit (`--idle`), and restarted by the next `gate studio up`.

**Cleanup.** Serve owns every job handle, so serve exiting kills every copy Studio. On start serve sweeps `~/.gate/copies/*` for copies whose worktree is gone (`gate copy list` marks them `orphan`), and kills any `RobloxStudioBeta.exe` whose command line names a `gate-*.rbxl` it doesn't hold a job for. Test files and logs older than a day are deleted.

**Invisible dialogs.** A modal on the hidden desktop blocks forever. Each launch uses a fresh file name (no auto-recovery prompt), every operation has a timeout that ends in a job kill, and `gate copy list` shows `stuck` when the plugin heartbeat (10 s) stops while the process lives.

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
| `gate push [...existing]` | From a worktree with a copy: into that copy. Never the shared place unless `--shared` | unchanged shape, plus `"target": "copy:<id>"` |
| `gate test [paths...] [-t name] [--copy ID] [--project test.project.json] [--timeout S]` | See section 6 | see section 6 |
| `gate land [--project F] [--dry-run] [--force]` | Ancestry guard, build `main` in `.gate/land`, push into the shared place, move `refs/gate/landed/<placeId>` | push shape plus `{landed, previous}`; exit 2 "main moved" |
| `gate status` | Adds `copies[]` and `budget` | |
| `gate doctor [--fix]` | Studio found, logged in (last log), plugins, API key, budget | `{checks:[{name, ok, fix}]}` |
| `gate skill install [--path]` | Writes the skill (section 8) to `~/.claude/skills/roblox-gate/` | |

Serve: session key `Target`; `begin` takes `copy:{id}`; `/gate/snapshot` (chunks in), `/gate/outbox` gains `snapshot`, `quit`, `test` ops; `/gate/test` (results in); copy registry at `~/.gate/copies.json`. `PROTOCOL` 5 in `src/server.rs` and the plugin.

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

**Why `gate land` needs a guard.** gate's compare-and-swap protects Studio edits, not other pushes: a land from a tree missing another agent's just-landed change would delete or revert it silently (those scripts are stamped and unedited). `refs/gate/landed/<placeId>` records each landed commit; a land whose `HEAD` doesn't descend from it is refused. The per-place push lock already serialises lands.

## 6. `gate test`

Replaces jest-roblox-cli (studio-cli backend), keeping what it got right: hidden desktop, job object, `ExecuteRunModeAsync`, boot/run timeouts, output-file tail, lock-file teardown.

**Run (one-shot):**
1. Build `test.project.json` (or `--project`) into a fresh `gate-test-<n>.rbxl` from gate's blank template (no world, no cloud download), marker `kind: "test"`. Specs are compiled `out/**/*.spec.luau`; jest comes from the project's `node_modules/@rbxts/jest`.
2. **RuntimeLib#3011 patch**, applied in memory to the test file only: in every `rbxts_include` `RuntimeLib` the build replaces `\t\tif _G[module] then\n` with `\t\tif false then -- roblox-ts#3011\n`. Jest loads each spec in its own sandbox, each runs RuntimeLib again and re-registers the packages, and the "multiple TS runtimes" check fails every spec file after the first ("Invalid module access"). If the anchor text is missing, exit 1 "RuntimeLib changed; re-check roblox-ts#3011". The project's `include/` and the live place are never touched. This retires `scripts/test-runtime.ts` and its `.jest-roblox/include` copy.
3. Launch with `RunScript ... --quitAfterExecution`. The boot script waits for the place to go idle, then calls `StudioTestService:ExecuteRunModeAsync({gate = {id, testNamePattern, paths, jestPath}})`.
4. The Gate plugin's new run-mode branch (it returns early under `RunService:IsRunning()` today) sees `GetTestArgs().gate`, requires jest, runs `runCLI`, posts results to `/gate/test`, then `EndTest(summary)`. Results go over HTTP regardless of the return value, which sidesteps the ExecuteRunModeAsync nil-return bug before PlaceIdle.
5. Timeouts: boot 45 s (to `begin`), run `--timeout` (default 300 s) from run start; exit or timeout ⇒ kill job, tail output.

**Output:** text like jest's. `--json`:
```json
{"target": "test:gate-test-12", "project": "...", "numPassed": 41, "numFailed": 1, "numSkipped": 0,
 "failures": [{"file": "src/shared/ecs/spin.spec.ts", "test": "spin turns entities", "message": "..."}],
 "bootMs": 8200, "runMs": 2400, "log": "~/.gate/tests/12/output.log", "exitCode": 2}
```
Exit 0 all pass, 2 any failed, 1 couldn't run (build, boot, timeout, no Studio on this computer).

**Later: `--copy <id>`** runs the same handler inside a running copy (no boot). Needs the patched RuntimeLib in that copy's run-mode DataModel; spike S6 decides how. **Mac:** exit 1 "no Studio here"; an Open Cloud Luau-execution backend on a scratch place is possible but not planned.

**Template change** (roblox-ts-template and test-gate): `"test": "bun run build && gate test"`, drop `jest-roblox` from `rokit.toml`, `jest.config.json` becomes `gate.test` in the project or flags; the tests skill becomes a section of the gate skill.

## 7. What stays in the shared place, and why

**World edits** (parts, models, terrain, lighting, UI instances) are made live in the shared place through Studio MCP, under Coord claims, exactly as today.

Why: gate delivers scripts only. A model built in a copy has no way back (models/`$properties` delivery isn't built), so it would be lost at `gate copy rm`. Team Create is the world's only source of truth, and the shared Studio is the one session that can edit it. Building never needed the playtest lock; only playtests did, and those move to copies.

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
- Never save the shared place; never open it in a second Studio; never point gate at Boxes Inc. Lead section: check cards against the live place, hand out unowned paths, cross-card contracts, gym slots, pin cards to the PC.

**Rewritten:**
- Rule 1 "one Studio session, ever" → one Studio per cloud place; one copy per card; always pass the copy's `studio_id`.
- Shared files (Config, Hud, Style, World, Blink) → git files: add-only by convention, merged in git, no 20-minute holds, no claim + `multi_edit` dance.
- Blink → `.blink` in git, regenerated at build (no StringValue source or in-place compiler snippet).
- Testing → copy + `gate test`; Edit-mode checks still first because they're faster, not because play is scarce.
- Finishing → a real commit and `gate land`; hand in test JSON and lint JSON.

**Dropped:** `PlayLock.<COMPUTER>`, `lockPlaytest`, the queue, `maxHold`, `editWindow`/`editGap`, "Edit datamodel unreachable while someone plays", `SystemsWip` as playtest protection (kept only as a convention for unfinished systems), holding the lock across a multi-file switch, "there is no commit for Studio work".

## 9. Build steps, in order

Each step is a mergeable PR with `cargo test`, `cargo clippy --all-targets`, `luau-compile` on the plugin.

| # | Build | Proves |
|---|---|---|
| 0 | Spikes S1-S5 (section 10) | the unknowns that could change this design |
| 1 | rbx-dom crates; `gate auth`; base download + cache; marker; project written into the file; `gate copy new --no-live` without Studio | a byte-faithful copy file on the agent's branch, made without touching the shared Studio |
| 2 | Runner: hidden desktop, jobs, budget, `gate studio up/down`, `copy list/rm`, orphan sweep | a copy boots unseen, shows in `list_roblox_studios`, dies with serve, never exceeds the budget |
| 3 | Protocol 5: `Target`, copy sessions, masquerade refusals, `gate push` defaults to the copy, `--shared` | pushes reach the copy and provably not the shared place |
| 4 | `gate test` one-shot with the #3011 patch and run-mode handler | same pass/fail counts as jest-roblox on test-gate's specs; then jest-roblox is removed from the templates |
| 5 | `gate land` + `refs/gate/landed` guard | two agents landing in turn can't revert each other |
| 6 | Skill migration + `gate skill install`; roblox-shared-studio deleted | an agent on a fresh card runs branch → copy → push → playtest → test → land from the skill alone |
| 7 | Live overlay (`/gate/snapshot`, plugin serializer, splice) | a copy includes an edit made in the shared place seconds before |
| 8 | `gate test --copy`, `gate doctor --fix` plugin cleanup | tests without a boot |
| 9 | `copy refresh --paths`, `gate models push`, test universe | world edits testable and deliverable from copies |

Step 7 can run in parallel with 3-6; until it lands, copies are up to one autosave behind.

## 10. Open risks and the spike that retires each

| # | Risk | Spike | Retired when |
|---|---|---|---|
| S1 | Place download unproven (needs `legacy-asset:manage`) | Stephen makes the key as owner; `gate auth check` on Test Gate | a `.rbxl` of the latest version downloads and opens |
| S2 | rbx-dom drops or rewrites unknown properties | read + write the S1 file with `rbx_binary`; diff chunks and open in a hidden Studio; same for a `SerializeInstancesAsync` buffer | round trip is byte-equal per property chunk, or unknown chunks are carried verbatim |
| S3 | Hidden copy cost and behaviour unknown: RAM/VRAM/CPU, `EditFile` on a hidden desktop, MCP row name, `screen_capture` hidden, dialogs | launch one Test Gate copy hidden while Stephen is away; measure; call `list_roblox_studios`, `screen_capture` | numbers set the budget; the row reads `gate-<id>`; screenshots work or the skill says they don't |
| S4 | Overlay freezes the shared Studio; refs across service chunks break | serialize every service on the biggest place gate serves, timing each; splice and check ObjectValues/attributes | worst freeze < 1 s per service and refs survive, else chunk finer or serialize everything in one call |
| S5 | `ExecuteRunModeAsync` + `EndTest` from a hidden RunScript Studio, results via HTTP | minimal plugin + boot on a blank file | results arrive every run, nil-return or not |
| S6 | Patched RuntimeLib inside a running copy | try patching the run-mode DataModel's RuntimeLib before jest loads, vs pushing a test-only include | `gate test --copy` passes multi-file specs |
| R1 | An agent drives the shared Studio's `studio_id` by mistake | skill rule + `gate studio up` prints the id; later the plugin refuses `start_stop_play` in the shared place when a copy agent asks (if MCP allows detecting it) | — (process risk, watched in the first batch) |
| R2 | Invisible modal blocks a copy | covered by timeouts + `stuck` state; S3 looks for first-run prompts | no stuck copies across a batch |
| R3 | DataStore/Teleport features can't be proven in copies | games keep a Studio fallback; test universe in step 9 | — |
| R4 | Desktop heap / `CreateDesktopW` limits with many Studios | S3 launches `maxStudios` at once | budget runs clean |
| R5 | Plugin changes need every Studio restarted, shared one included | copies restart themselves; the shared one is Stephen's call | — |

//! `gate serve`: the localhost endpoint the Studio plugins talk to.
//!
//! One serve handles several places at once (a lobby and a game place, say). Each served
//! project is bound to the places in its `servePlaceIds`; every Studio's plugin gets its own
//! session, keyed by its place id. A second Studio for a place that already has a live session
//! is refused.
//!
//! Protocol (mirror part):
//! - `GET  /gate/hello`   -> `{gate, protocol, places, features}` (`features`: [`SERVE_FEATURES`])
//! - `POST /gate/begin`   `{protocol, placeId, placeName, userId, client}` -> `{ok, session}`;
//!   starts a fresh copy of that place. 409 if the place isn't one this gate serves, or another
//!   Studio (a different `client`) holds a live session for the same place.
//! - `POST /gate/scripts` `{session, scripts:[ScriptMsg], removed:[id], claims?, initialDone}`.
//!   During the first upload nothing is committed; the chunk with `initialDone` commits the
//!   whole snapshot. After that, changes are committed once Studio has been quiet for `quiet`,
//!   or at the latest `max_wait` after the first one. 409 `unknown session` tells the plugin to
//!   begin again (gate restarted, or the plugin was replaced).
//! - `GET  /gate/status`  -> every place: its session, mirror commits and last push.
//!
//! The mirror is one repo with a branch `studio/<placeId>` per place. Commits for different
//! places share its working tree, so they run one at a time (under the serve's lock), each
//! switching to its place's branch first.
//!
//! The world mirror (W9, `crate::world::mirror`; plugin feature `worldMirror`, protocol stays 11),
//! only for a real place a served project switches on (`gate.worldMirror`):
//! - a `scripts` answer carries `worldMirror: {units: [{id, path}], budget: {instances}}`, the
//!   landed units to watch (absent: watch none); the next `scripts` posts carry `worldDirty:
//!   [id]`, the units the plugin saw change;
//! - serve queues its own shared `read` job (`live: {budget, mirror: true}`) for units quiet for
//!   `world_quiet`, outside any land lease; the plugin answers `{unit, found: false, leased: true}`
//!   while a lease holds; serve commits the bytes as `world/units/<id>.rbxm` on `studio/<placeId>`.
//!
//! Protocol 2 adds delivery (`gate push`):
//! - `POST /gate/push` `{project, adopt, force, dryRun?, place?}` -> `{job, state, placeId,
//!   project, ops, refused, unchanged, merged, ...}`: plans a push of the caller's project file
//!   (`project`, an absolute path, required) against the mirror's view of a place (see
//!   `deliver`). The file must be a served project or one in the same git repo as one (any
//!   worktree of it), and its `servePlaceIds` must list a connected place (a serve's `--place`
//!   pins count only for that served project file). The same project file in another clone of a
//!   served project's repo (same `repoId` as the land record, same path in the repo, and the
//!   two repos share a remote or one's remote is the other's folder) goes too, but only to the
//!   places that served project is bound to and its own `servePlaceIds` list; serve plans from
//!   the pushing clone's files.
//!   When several connected places qualify, the one bound to the same served project file (or
//!   its clone) wins; otherwise the caller must name `place`.
//!   `dryRun: true` returns the plan (`plan: [{op, path}]`) without queueing anything. 400 for a
//!   missing, unreadable or foreign project; 409 when no Studio is connected, no connected place
//!   is listed, the place is ambiguous, or another push to that place is in flight or landed
//!   while this one was planned (`retry: true` on those: push again shortly). Planning runs
//!   without the serve's lock held, so a slow git never stalls the plugins.
//! - `GET  /gate/push?id=N` -> the job's state and per-op results. The last 32 finished jobs stay
//!   readable after later pushes.
//! - `GET  /gate/outbox?session=S` (plugin, polled) -> `{job, ops}` once per queued job for S's place.
//! - `POST /gate/applied` `{session, job, results:[{ok, reason?}]}` (plugin) -> closes the job.
//!   A job that gate gave up on (no report within 120 s, or Studio reconnected) still takes its
//!   results from the session it was sent to; its report then says `late: true`.
//!
//! Protocol 3 adds folders:
//! - `POST /gate/scripts` also takes `folders: [FolderMsg]` (`{id, chain, gate, foreign}`): every
//!   container carrying the `GateFolder` attribute, and every one a `dir` op found, whether or not
//!   it holds scripts. Their ids share `removed` with scripts. Folders produce no mirror files and
//!   never make the mirror dirty.
//! - Ops: `dir` creates its container with `GateFolder` set, or, finding one there, adopts it
//!   (sets `GateFolder`) when it carries no attributes or tags and holds only stamped scripts and
//!   plain Folders; either way it answers `existed: true` when it was there. `rmdir {path}` deletes
//!   a Folder carrying `GateFolder` only if it is empty and carries no other attribute or tag.
//!
//! Protocol 4 adds swaps (an index file appeared or went, or a script changed class):
//! - `FolderMsg` gains `extras`: the folder carries attributes (besides `GateFolder`) or tags of
//!   its own. Missing counts as true.
//! - Op `swap {path, from, class, source?, stamp?, expect?}`: replaces the instance at `path` (of
//!   class `from`) with a new `class` one and moves every child of the old one into it, then
//!   destroys the old one. From a Folder: only one carrying `GateFolder` and no other attribute
//!   or tag; the new script gets `source` and `stamp`. From a script: only if its Source equals
//!   `expect`, it isn't open in an editor and it carries no attribute or tag but `GateHash`; the
//!   new instance is a Folder marked `GateFolder`, or a script with `source` and `stamp`.
//!   Children keep their ids; their chains change, so the plugin re-sends them.
//!
//! Running serve (no protocol bump; CLI only, design `place-copies.md` "Serve without restarts"):
//! - `POST /gate/projects {add: <abs project file>, places?: [pins]}` / `{remove: <file>}` ->
//!   `{projects, places, added|removed}`: serve a project from now on, or stop serving it, without
//!   a restart. 400 a project that doesn't load or has no places; 409 a place another served
//!   project holds; 404 removing one that isn't served. `GET /gate/projects` lists them. Saved
//!   to `~/.gate/serve-<port>.json` (serve that owns copies only) for the next plain `gate serve`.
//! - `POST /gate/serve/stop {handover?: bool}` -> `{pid, handedOver, killedTests, failed, file}`:
//!   serve stops after answering. With `handover` its copy Studios outlive it and the next serve
//!   adopts them (`studios::Studios::hand_over`); without, copies die with serve as on Ctrl-C.
//! - Both refuse (403) a request carrying `Origin`: only a browser sends one (a web page could
//!   post them without a preflight); the CLI never does and the plugin never calls them.
//!
//! Copies (CLI, see `studios`): `POST /gate/studio/up {id}`, `POST /gate/studio/down {id}`,
//! `GET /gate/copies`. They run outside the Gate lock. Serve holds every copy Studio's job, runs
//! the watchdog every 5 s, mutes them (Windows, `studios::mute_loop`), and stops them all when it stops.
//!
//! Protocol 5 adds copy sessions. A session belongs to a [`Target`]: `Place(placeId)` or
//! `Copy(id)`; sessions, in-flight jobs and push counters are keyed by it.
//! - `begin` gains `copy: {id, sourcePlace}`, which the plugin sends whenever
//!   `ServerStorage.GateCopy` is set (with `GateCopySourcePlace`). Refused (409): PlaceId 0
//!   without `copy` (an unpublished place); PlaceId != 0 *with* `copy` (a copy pretending to be
//!   the place, or a copy published over it: remove the attribute, never publish from a copy);
//!   a copy id not in `~/.gate/copies.json`, or made of another place than the marker says; a
//!   copy whose session is live from another Studio; a serve that runs no copies. A good copy
//!   begin calls `Studios::copy_began` (state `up`, `bootMs`).
//! - Copy sessions upload scripts like places (pushes plan against them) but never commit to
//!   the mirror. Every request from one is a heartbeat for the copy; edits and pushes reset its
//!   idle time. Once a copy Studio serve started finishes its first upload, serve pushes the
//!   copy's project (`gate copy new` recorded it; else `<worktree>/default.project.json`) into
//!   it, once per launch (`firstPush` in `gate copy list`).
//! - `POST /gate/push` gains `copy: "<id>"`: plan against that copy's session instead of a place.
//!   The project's `servePlaceIds` must list the copy's source place; it needn't be a served
//!   project. 409 `retry: true` while the copy's Studio is still booting (`waitSecs`: the most
//!   seconds that can take, for how long the client asks again). Reports gain
//!   `target` (`"copy:<id>"` or `"place:<id>"`) and `copy`; `placeId` is null for a copy.
//! - No `quit`: serve stops a copy's Studio by killing its job, since a plugin can't close
//!   Studio (`game:Shutdown()` lacks the LocalUser capability, S3). The earlier outbox op
//!   `{job: null, op: "quit"}` and `POST /gate/quitting` are gone; plugins that know them
//!   still work (they are never sent `quit`), so `PROTOCOL` stayed 5 for it.
//! - The plugin keeps polling the outbox every 0.5 s and posts `scripts` at least every 10 s;
//!   any of them is the heartbeat.
//! - Activity (added without a `PROTOCOL` bump: optional on both sides). A copy's `scripts`
//!   post may carry `activity: {playing?, edits}`: `playing` true while Studio is in a play
//!   session (`StudioTestService.EditModeActive` false; left out when unreadable), `edits` the
//!   edits since the last post (undo recordings, undo/redo, instances added or removed under
//!   the mirrored services). Either resets the copy's idle time. While Play runs, the plugin in
//!   the Play server DataModel also posts `POST /gate/activity {id}` every 5 s (served by
//!   `studios`, outside the Gate lock). Places ignore `activity`.
//!
//! Terrain boxes in the shared place (W7-land, plugin feature `terrainLand`, no protocol bump;
//! `world::terrain_land`): `POST /gate/world {place, shared: true, gate, kind: "read" | "apply" |
//! "adopt", units: [], terrain: {boxes: [{id, corner, have?: [fp...], expectFp?, oursFp?, uses?}],
//! slots?, expectSlots?, settle?, lease?: {name, landId}}, blobs?}`, from `gate land` and
//! `gate world adopt terrain:<range> --shared` only: an apply or adopt names the land lease it
//! holds (400 without one; the plugin checks it against the place before every box). 409 for a
//! plugin without `terrainLand`, and by the place's `GateMinGate`. Nothing is stamped in the place.
//! Merged voxels (W8, plugin feature `terrainMerge` in `begin`, and in `features` of a read's
//! `~slots` answer, which the CLI plans by): an apply's box with `merge: true` carries
//! `expectFp`, `mergedFp`, `oursFp`, `uses` and its write set as `<box>.runs` in `blobs`
//! (`world::terrain_merge::runs`); the plugin writes those voxels only, in one step without a
//! yield, and answers as for a paste (`fp` of the read-back after the settle). 409 for a plugin
//! without `terrainMerge`.
//!
//! Terrain boxes in copies (design `world.md` W7, no protocol bump; `world::terrain_cli`):
//! - `begin` gains `"terrain"` in `features`. `POST /gate/world {copy, kind: "read" | "pull" |
//!   "apply", units: [], terrain: {boxes: [{id, corner, have?, expectFp?, uses?}], slots?,
//!   stampSlots?: [slot...], stamp?, slotsStamp?}, blobs?}` queues a world job whose `world` carries `terrain`. Refused (400) with
//!   kind `adopt` or any `units`; 409 for a plugin without `terrain`.
//! - The plugin answers per box `{unit: <x_y_z>, fp, stamp, blob?, written?, error?}` and for the
//!   slot table `{unit: "~slots", slots, stamp, results?}`; it uploads `<box>.vox` (on read and
//!   pull only when it isn't `have`; on pull `<box>.rbxm` too) to `world/blob`, and on apply
//!   downloads `<box>.rbxm` from `blobs`. The CLI's GET of a terrain upload takes it out of serve.
//!
//! Protocol 6 adds the shared landed record (`record`, design `world.md` W1):
//! - `begin` and `scripts` gain `gateAttrs: {name: text}`: a real place's `ServerStorage`
//!   attributes `GateLanded_<repoId>`, `GateLandLease_<repoId>` and `GateMinGate` (a copy sends
//!   none). `gate status` shows them per place (`gateAttrs`).
//! - `POST /gate/record {place, ops}` (the CLI's `gate land`) queues a record job in the place's
//!   push slot (409 `retry` behind a push or while Studio uploads): ops `landRead`, `landLease`,
//!   `landRelease`, `landRecord`, `landMinGate` (see `record::RecordOp`). Serve fills a
//!   `landRecord`'s `by.userId` from the session. The outbox sends it as `{job, ops, record:
//!   true}`; the plugin runs all ops in one step without yielding, stops at the first that fails,
//!   and reports `{session, job, results: [{ok, value?, values?, now, reason?}], gateAttrs}`.
//!   `GET /gate/push?id=N` reads it (`kind: "record"`, `results`). Record jobs never show as a
//!   place's `push` in `gate status`.
//! - `POST /gate/push` gains `gate` (the CLI's version). A push into a real place whose
//!   `GateMinGate` is newer than this serve or that CLI is refused (409, "update gate"); an
//!   unreadable `GateMinGate`, or one set while the CLI sends no `gate`, refuses too. Record jobs
//!   other than pure reads are refused the same way (the record request carries `gate` too).
//!   A record request for a place with no live Studio is 409 without `retry`.
//!
//! `gate world` (design `world.md` W2/W3; no protocol bump: additive, copies only):
//! - `begin` gains `"world"` in `features`. `POST /gate/world {copy, kind, units, bases?,
//!   blobs?}` (the CLI) queues a world job in the copy's push slot: refused for no `copy` (400),
//!   a `test-*` copy or a plugin without `world` (409), 409 `retry` while the copy boots,
//!   uploads or runs another job. `kind` is `read`, `pull` or `apply`; `units` are `{id, path}`
//!   (plus `ops`, `whole`, `insertUnit`, `expectFp`, `blob` for apply); `bases` the unit files'
//!   ids before a pull (`world::ids::BaseNode`); `blobs` the unit files, base64, for apply;
//!   `code` (pull) the project's scripts, `{dotted path: source file}`.
//! - The outbox sends `{job, world: {kind, units}}`. During the job the plugin calls
//!   `POST /gate/world/ids {session, job, unit, nodes, path?}` (pull: the scan, parent first;
//!   `path` the unit root's path) for `{set: [[i, id]], refused: [[i, why]]}` (a script at a
//!   path in `code` is refused, why "code belongs to the project: ...", so it isn't stamped), `GET /gate/world/blob?session&job&unit` for the
//!   unit file (raw bytes) and `POST /gate/world/blob?session&job&unit&part&parts` to upload its
//!   settled serialization in raw parts of up to 1 MB. It reports `/gate/applied` with one
//!   result per unit: `{unit, found, why?, fp, stamp?, path, idsSet?, refused?, results?,
//!   blob, error?}`. The CLI reads the report at `GET /gate/push?id=N` (`kind: "world"`) and the
//!   upload at `GET /gate/world/blob?job&unit` (no session). World jobs never show as a push.
//! - The plugin refuses world jobs outside a copy. Every push, record and world job that writes
//!   runs in its own ChangeHistory recording (W-S10).
//! - One `gate world` command can be several jobs (push: units, slots, boxes 32 at a time; pull:
//!   reads, then stamps). Its copy jobs carry `hold` (one token per CLI run): serve keeps the
//!   copy marked as in a world command from each such job until `POST /gate/world/release
//!   {copy, hold}` (the CLI, at its end; `{released}`) or [`WORLD_HOLD`] after the last one, and
//!   `gate test --copy` waits (409 `retry`) while the mark is there, so a run can't take the copy
//!   between two jobs of one command. A serve older than this ignores `hold`; an older CLI
//!   sends none.
//! - `gate copy refresh --paths` (no protocol bump, plugin feature `refreshPaths`): its copy
//!   jobs carry `refresh: true`. Serve refuses one (409) when the copy's plugin lacks the
//!   feature or the copy plays or runs a multiplayer test (`inUse`), and answers the queued job
//!   with `refresh: true` (the CLI refuses a serve that doesn't). Apply units carry `refresh`,
//!   `byPath`, `noStamp`, `expectFp`, `refs`, `joints` (src/world/refresh.rs).
//!
//! Assets (world W9-assets route A, additive, no protocol bump; `world::assets`):
//! - `begin` gains `"assets"` in `features` (a plugin that uploads copy-made meshes and images).
//! - `POST /gate/world {copy, kind: "assets", units: [{id, path, creator: {type, id}, max,
//!   known: [{path, gid?, property, source, assetId}], skip: [{path, property}]}]}`
//!   (the CLI's `gate world assets`) queues a world job in the copy's slot like any copy job;
//!   refused for the shared place (400) and for a plugin without `assets` (409, words).
//! - The plugin uploads each `EditableMesh`/`EditableImage` it finds under the unit
//!   (`MeshContent`/`TextureContent`/... of kind Object or Opaque) with
//!   `AssetService:CreateAssetAsync` as `creator`, at most `max` per job, swaps in the asset id
//!   and reports per unit `{unit, found, uploads: [{path, gid?, class, property, type, source,
//!   assetId?, reused?, swapped?, how?, error?}], left}`. `known`: recorded uploads whose swap
//!   failed; one with the same source is swapped in again by its id (`reused`), not uploaded.
//!   `skip`: what failed earlier in this run, not tried (nor counted in `left`). The CLI writes
//!   `world/assets.json` after each job and pulls.
//!
//! Owned units (W4a, additive, no protocol bump):
//! - `begin` gains `"worldLand"` in `features` (a plugin that lands owned units).
//! - `POST /gate/world {place, shared: true, gate, kind: "read" | "apply", units, blobs?}` (the
//!   CLI's `gate land`) queues a world job in the real place's push slot, `{job, world: {kind,
//!   units, shared: true}}` in the outbox. Refused: a copy and a place both, `shared` with a copy
//!   (or a place without it), `pull`, a plugin without `worldLand`, and an apply a place's
//!   `GateMinGate` keeps out (like a push). The plugin refuses a shared job in a copy and a copy
//!   job in a real place.
//! - Apply units carry `insertUnit` or `whole` (with `expectFp`) and `refs: [{instance,
//!   property, target}]`; the plugin points each reference again after the write (a missing
//!   target is one of the unit's `refWarnings`). A pull's result gains `refs`, the outside
//!   references it found.
//! - Derived subtrees (`GeneratedFolder` under `ProceduralModel`) get no `GateId`s and are never
//!   scanned or merged.
//!
//! `gate test` (no protocol bump of its own; see `testrun`):
//! - `begin` gains `features: ["test"]` (a plugin that can run tests). A test copy (registry
//!   `kind: "test"`) has no source place: its pushes skip the `servePlaceIds` check, get
//!   `testrun::prepare` (RuntimeLib#3011 patch, `jest.config` stubs) and keep merge bases in a
//!   temporary folder. Serve doesn't make the automatic first push into it; the test run pushes.
//! - The outbox answers a test copy's session once with `{job: null, test: {id, nonce, roots,
//!   jestPath, testPathPattern, testNamePattern, timeoutSecs}}`; no other session ever gets it.
//! - `POST /gate/test` (CLI) starts a run, `GET /gate/test?id=` reads it, `POST /gate/test/result
//!   {id, nonce, result}` (plugin) delivers the result; the first one wins.
//! - Later, with no protocol bump (1.10.1): `begin` gains `"testStart"` in `features`; such a
//!   plugin's run mode posts `POST /gate/test/started {id, nonce}` once it has its args. A test
//!   place whose plugin never takes the `test` op, or (with `testStart`) took it and never says
//!   it began, within `Config.test_start` (180 s, waiting while the CPU is busy) ends at once as
//!   not started. A result may carry `notStarted: true` (run mode never started, or
//!   `ExecuteRunModeAsync` failed): that run ends as not started too, never as a test failure.
//! - Later, with no protocol bump (see `copytest`): `begin` gains `"copyTest"` in `features` (a
//!   plugin that can run tests in an agent's own copy). `POST /gate/test/copy` (CLI; the body of
//!   `POST /gate/test` plus `copy`) starts such a run; that copy's session gets the `test` op with
//!   `copy: <id>`, its run-mode side reads `GET /gate/test/files?id=&nonce=` -> `{files: [{path,
//!   source}], also: [path], mounts: [path]}`, and `result` with `via: "edit"` says run mode ended. A plugin without the feature
//!   gets no such op (refused, 409); an older serve has no such route (404).
//! - Later, with no protocol bump (W5-stale-copy): `begin` gains `"studioVersion"` in `features`
//!   and `studioVersion` (Studio's `version()`) in its body. Serve keeps it on the session
//!   (`studioVersion` in `gate status`, per place and per copy session) and writes a copy's into
//!   its `copies.json` entry (`studio`, off the Gate lock, only when it changed) for `gate world
//!   status --shared`. A body version without the feature is ignored; an older plugin sends
//!   neither, and its Studio version is unknown (said in words where it is shown).
//!
//! `gate view --copy` (no protocol bump; see `view`): `begin` gains `"copyRead"` in `features`
//! (a plugin that reads a copy's subtree). `POST /gate/world/subtree {copy, path}` (the CLI)
//! queues a world job `{kind: "read", copyRead: true, units: [{id: "view", path}]}` (report
//! `worldKind: "subtree"`) in the copy's push slot; the plugin uploads the settled serialization
//! of the instance at the dotted `path` as unit `view` and reports `{unit, found, path?, class?,
//! instances?, bytes?, blob?, error?}`. It writes nothing to the copy (no ids, marks, stamps,
//! recording). Refused: a `place` or `shared` (400; the shared place is never read this way), no
//! `copy` or a bad path (400), a `test-*` copy or a plugin without `copyRead` (409). An older
//! serve has no such route (404).
//!
//! Protocol 7 adds the event log, for the Gate panel in the real place's Studio:
//! - `GET /gate/events?since=<seq>` -> `{events: [{seq, at, level, text}], next, serve}`: what serve saw
//!   happen, oldest first (`events`, the last 500 kept): plugin sessions connected, refused and
//!   gone quiet; pushes queued, applied (with counts) and refused; the landed record written;
//!   world jobs; `gate test` runs started and their results; copy Studios starting, stopped (and
//!   why: watchdog, boot timeout, exited) and stuck; mirror commits; mirror and git errors.
//!   `seq` counts up from 1 for the serve's life, `at` is unix seconds, `level` is `info` or
//!   `warn`. Ask again with `since=<next>` for only the new ones; a `since` beyond `next` (an
//!   earlier serve's) answers from the oldest kept. `serve` identifies this serve process (its
//!   start, unix milliseconds): when it changes, the caller's `since` belonged to an earlier
//!   serve and it asks again from 0. Older serves answer 404: the panel then shows no serve
//!   events.
//! - Job reports (`gate push --json`, `gate status`) gain `queuedAt` and `finishedAt` (unix
//!   seconds; `finishedAt` null while in flight). Additive.
//!
//! Protocol 8 adds properties (design `docs/design/models.md`):
//! - `ScriptMsg` and `FolderMsg` gain `props: {stamp, edited, texts?}` for an instance carrying
//!   `GateProps`: the raw attribute, the keys whose live value isn't the stamped base, and the
//!   live text of keys stamped by hash. The plugin reports every instance carrying `GateProps` as
//!   a folder (unless it is a script).
//! - Op `props {path, class, set: [{key, value, expect}], unset: [{key, expect}], stamp, adopt}`:
//!   checks every expect (a tagged value; `{"t": "new"}`: Studio holds `value` or the class
//!   default, or `adopt`; `{"t": "any"}`), then writes every key with no yield between, then sets
//!   `GateProps` to `stamp` (removes it for `{}`). Keys: property name, `@attribute`, `Tags`.
//! - `rmdir {path, class}` deletes a container of any class carrying `GateFolder` (not only a
//!   Folder), only when none of its `GateProps` keys is edited.
//! - `swap` and `del` refuse an instance with an edited `GateProps` key, except keys listed in
//!   their `dropEdited` (the edits serve saw and `--force` drops; absent: none). `del` also
//!   refuses a script with anything under it but plain Folders carrying no attribute or tag.
//! - The first scan reports every container carrying `GateFolder` or `GateProps`, like later
//!   additions.
//! - `GateProps`, the attributes it lists and the tags in its `Tags` are gate's own: they don't
//!   count as `extras` or `foreign`, and don't stop a swap or an adopt.
//! - Push reports gain `skipped`: project files gate didn't deliver (and, until feature
//!   `serviceProps` below, services whose `$properties` it didn't). Since protocol 11 model files
//!   and `.csv` are delivered.
//!
//! Protocol 9 adds Layer 3 of the landed record (design `world.md` section 8, provenance):
//! - `scripts` entries gain `land`: the script's `GateLand` attribute (`<repoId>:<sha>` of the
//!   land that last wrote it), when it has one.
//! - `put` and `swap` ops (to a script) gain `land`: the plugin sets `GateLand` to it beside
//!   `GateHash`. Only pushes made by `gate land` carry it. `swap`'s check allows `GateLand` on the
//!   old script beside `GateHash` (any other attribute still blocks).
//! - `POST /gate/push` takes `land: {repoId, sha, branch, check, partial}` (only `gate land`, only
//!   into a real place). Serve stamps every put and swap with `<repoId>:<sha>`, and unless
//!   `check` is false (`--force`) refuses each script whose `GateLand` isn't this branch's
//!   history (another repo, a commit the clone lacks after one fetch of its remotes, or one `sha`
//!   doesn't contain) unless Studio already holds the land's text. Any such refusal refuses the
//!   whole push before anything is queued (`state: "refused"`, `job: null`, `wholeRefused:
//!   true`) unless `partial`.
//!
//! Protocol 10 makes `gate land` merge world units into the shared place (design `world.md` W4,
//! sections 3.2, 3.3, 5.x, 8; `world::merge`, `world::land`):
//! - Every declared unit lands, not only owned ones. A `read` unit may carry `inbound: [GateId]`:
//!   the plugin then answers `inbound: [{holder, property, target, targetPath}]`, the references
//!   from anywhere else in the place into those instances (and below them).
//! - An `apply` unit may carry `merge: true` with `expectFp`, `ops`, `refs`, `joints` and `settle`
//!   (seconds, at most 10): the plugin checks the whole unit's fingerprint against `expectFp`
//!   (else `changed since gate read it`, nothing written), runs the ops (each a compare-and-swap,
//!   as in a copy, plus `pair {gid, parent, name, class, path}`: give a hand-added instance with
//!   no `GateId` main's id), uploads `<id>~written` right after, waits `settle`, then restores
//!   joints and points references. A `replace` op in the shared place re-points references from
//!   elsewhere at the new instance. A `delete` op carries `keep: [GateId]` (instances main keeps
//!   that an earlier `move` took out); the plugin refuses it while one is still inside.
//! - A merge that moves a `ProceduralModel` carries `pivotMerge: true` instead of `merge` and
//!   `pivot {gid, prop, value, expect, path}` ops (`WorldPivot`, and what the model generated with
//!   it). Only for a plugin whose shared results say `features: ["pivot"]`; an older one refuses
//!   the unit whole. (No protocol bump: serve only relays it.)
//! - A merge's `refs` entries may lack `target` (clear the reference) and carry `check: true`
//!   with `expect` (the path the plan read; absent: empty): a compare-and-swap. One that no longer
//!   matches is left and reported in the unit's `refsContended: [{instance, property, path, ours,
//!   now}]` (the land then marks the unit `contended`); what the job itself did to the old target
//!   is no such change. `now`: the path it names, `(empty)`, `<name> (gone)` or `(can't read it)`.
//! - An `attr` removal in a merge may carry `afterRefs: true` (the land re-points that model's
//!   `Generator`): the plugin runs it after the references, only if the Generator now points at
//!   the land's target, and waits `settle` again before the read-back. Its result says
//!   `late: true`; results stay one per op, in order. (No protocol bump: an older plugin runs
//!   it with the rest, and the unit ends `contended`.)
//! - A merge may end with `order {gid, children, expect, path}` ops (a parent's children by
//!   `GateId`: `expect` as the plan predicts them after the other ops, `children` the order they
//!   end in): the plugin runs them after the deletes, fails one whose children (those ids) aren't
//!   `expect` now, and moves only those children among their own slots. Only for a plugin whose
//!   shared results say `features: [.., "order"]`; an older one gets none (a unit whose only ops
//!   were `order` ops is refused, else the land warns). (No protocol bump.)
//! - An `apply` writes nothing of a unit while that would close a script's editor in that Studio:
//!   ops while a script they replace, or one in what they delete (but for what a `move` takes out
//!   first), is open; a unit replaced `whole` (`refresh` too) while any in it is. Its `error` then
//!   says `<path> is open in an editor in Studio; close it there`, and `written` stays unset. Nor
//!   does it write a unit with a reference or joint to what only such a unit of the job brings
//!   (`<path> comes with unit <id>, which waits: ..`). A plugin that looks says
//!   `features: [.., "openScripts"]` in its shared results; for an older one a land refuses a
//!   merge with such an op, or with an `order` over a script. (No protocol bump.)
//! - `joints: [{class, name, parent, part0, part1, c0, c1, enabled}]` (on `insertUnit`, `whole`
//!   and `merge`): `Weld`/`Motor6D` joints to a part outside the unit, which serialization drops
//!   whole; the plugin makes each again when its parent lacks one of that name and class
//!   (`part0`/`part1`: `gid:<GateId>` inside the unit, a path outside, empty for none). A pull's
//!   (and adopt's) result gains `joints`, the ones it found.
//! - Kind `adopt` (`{place, shared: true}` only; a copy gets 400): `gate world adopt <unit>
//!   --shared` marks the unit at its path in the real place and gives it ids, as a pull does in
//!   a copy. Like `apply`, it is refused by the place's `GateMinGate`.
//!
//! Protocol 11 delivers model files and localization tables (design `models.md` section 4):
//! - `FolderMsg` gains `model` (the raw `GateModel` attribute of a delivered model root) and
//!   `table: {stamp, edited}` (the raw `GateTable` of a LocalizationTable, and whether its
//!   canonical entries' FNV differs from the stamp's `fp`). A stamp that doesn't parse counts as
//!   edited.
//! - A world `read` job may carry `models: true` with units `{id, modelPath}`: the plugin answers
//!   per unit `{unit, found, path, class, stamp, fp, blob}` (`fp`: its FNV of the serialized
//!   root, which becomes the model op's `expect`) or `error`, and uploads the root's bytes under
//!   the unit id. Serve fingerprints the upload (`models::fingerprint`) against the stamp. Push
//!   plans wait on it outside the lock; a dry run reads too.
//! - Op `model {path, class, key, blob, expect, adopt}`: the plugin downloads the file's bytes
//!   under `key` (a push job's files), checks Studio's root against `expect` (`null`: nothing
//!   there, or `adopt`), decodes, replaces the root whole and stamps `GateModel`, then uploads the
//!   new root as `<key>~written`; serve answers `{ok, fp}` (or `fpError`) and the plugin finishes
//!   the stamp with that `fp`. A result may carry `warning`, collected in the report.
//! - Op `modelDel {path, blob, expect: {fp}}` deletes a delivered root that still matches.
//! - Op `table {path, entries, blob, expect, adopt}` (`expect`: `{fp}`, `{t: "new"}` or
//!   `{t: "any"}`): SetEntries and `GateTable`. `rmdir` refuses a table whose entries are edited.
//! - Push and dry reports gain `warnings` (`"<path>: <warning>"`) and `modelReads` (how many
//!   models the plan read).
//! - Later, with no protocol bump (a feature flag): `begin` gains `"modelOpen"` in `features`: the
//!   plugin refuses a `model` replace (adopt too) or a `modelDel` while the root or any script in
//!   it is open in an editor of that Studio (`"<path> is open in an editor in Studio; close it
//!   there, then push again"`, a `failed` entry), checked after `expect` and with no yield before
//!   the write, like `put`/`del`/`swap`. Serve does nothing with the flag yet: an older plugin
//!   still replaces such a model.
//!
//! Doubled `ProceduralModel`s (no protocol bump: additive, a feature flag):
//! - When a land's code changes the ModuleScript a `ProceduralModel`'s `Generator` points at,
//!   more than one Team Create Studio may regenerate it, and both outputs stay in its
//!   `GeneratedFolder`s: every generated part twice, same name, CFrame and size.
//!   `ForceGeneration()` leaves them; pointing `Generator` away and back regenerates it once.
//! - `begin` gains `"regen"` in `features` (a plugin that repairs them).
//! - `POST /gate/regen {place, settle?, gate?}` (the CLI's `gate land`, after it wrote code or
//!   units) queues a regen job in the real place's push slot. Refused: no `place` or a copy
//!   (400), a plugin without `regen` (409, no `retry`: `gate plugin install` and restart
//!   Studio), the place's `GateMinGate` (409); 409 `retry` behind another job or while Studio
//!   uploads. `settle` (seconds, at most 15, default 5: the plugin's poll loop is its heartbeat) is how long the plugin waits for Studio
//!   to regenerate before it looks again.
//! - The outbox sends `{job, regen: {settle}}`. The plugin (never in a copy) finds every
//!   `ProceduralModel` whose `GeneratedFolder` children hold two `BasePart`s with the same
//!   class, name, CFrame and size, sets its `Generator` to nil and, after a yield, back to the
//!   same instance if it is still nil and the module still there (a compare-and-swap; one
//!   model at a time, each in its own ChangeHistory recording; models not re-pointed are
//!   listed under `skipped` as `path (why)`; nothing while Studio plays: `error`), waits `settle` and looks
//!   again (after the whole `settle`: a late regeneration from another Studio is what doubles
//!   them). It reports one result `{doubled, repaired: [path], stillDoubled: [path], skipped:
//!   ["path (why)"], empty: [path], error?}` (paths are `GetFullName()`; `empty`: re-pointed, then no
//!   generated part at all). `GET /gate/push?id=N` reads it (`kind:
//!   "regen"`). Regen jobs never show as a push. Generated content is derived (`tree::DERIVED`),
//!   so this never shows in world diffs.
//!
//! Owned service values (world W6 path A; no protocol bump: additive, a feature flag):
//! - `$properties`/`$attributes` on a service node of the project (`Lighting.ClockTime`) are
//!   delivered by the same per-key `props` op, on the service itself (`path: ["Lighting"]`),
//!   in pushes and lands alike. A property key with no base yet goes with `expect {"t":"any"}`
//!   (a service's properties always hold something, and the plugin can't make a fresh service
//!   for a default) only in a copy, or in a real place with `adopt` or the land's
//!   `takeServiceValues`; otherwise the key is left alone and listed in `skipped`. Attributes
//!   and tags keep `new`. `Workspace.Terrain`'s `$properties` (a project node, not a service:
//!   its op is on `["Workspace", "Terrain"]`) follow the same rule. A service reported with `GateProps` that the project still names but
//!   gives no values gets a props op taking gate's attributes and the stamp off; one it doesn't
//!   name is left and listed under `kept`. With `takeValues` (`gate land --take-values`, which
//!   sends `takeServiceValues` too for an older serve; a `takeServiceValues` alone, from a 1.9.0
//!   `--take-service-values`, keeps its services-only scope; always in a copy) a property key with no base on any other non-script instance the push
//!   doesn't create (one the place template made: `Lighting.Atmosphere`) goes with `any` too,
//!   instead of `new`; such keys are listed in the report's `taken` (a job's: not those of a
//!   props op that failed or of an instance the push's own `dir` made; a land refused whole:
//!   none). Never on a file's instance (a `.txt` StringValue, a csv's table, a model): data files
//!   keep `--adopt`. A `new` key that fails because Studio holds another value comes back in
//!   `failed` with that hint added (only where the flag would take it). Serve says it does this
//!   with `"takeValues"` in hello's `features`; an older serve takes only services' keys, and
//!   `gate land --take-values` refuses one before it writes anything.
//! - `begin` gains `"serviceProps"` in `features`. A target whose plugin lacks it gets no
//!   service op: each such service is listed in `skipped` as `Name ($properties: <what to do>)`
//!   (in a land, `gate land --again`: the land records main without them).
//! - Scripts posts gain `services: [{name, class, props?}]`: every service carrying `GateProps`
//!   (its report as on a folder), and once with no `props` when the stamp went. Never in
//!   `folders` (older serves refuse a one-link folder chain); older serves ignore the field.

use crate::deliver::{self, Objects, Op, PushOpts, Refusal};
use crate::layout::{FolderMsg, Id, Place, ScriptMsg};
use crate::mirror::Mirror;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A Coord claim, as stored in `ServerStorage.AgentTools.Claims`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Claim {
    pub card: String,
    pub agent: String,
    pub paths: Vec<String>,
}

/// Claims come from StringValues other agents write, so one malformed entry is dropped
/// rather than failing the whole request.
fn parse_claims(raw: Vec<Value>) -> Vec<Claim> {
    raw.into_iter()
        .filter_map(|v| {
            let card = v.get("card")?.as_str()?.to_string();
            let agent = v.get("agent").and_then(Value::as_str).unwrap_or("").to_string();
            let paths = v
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect())
                .unwrap_or_default();
            Some(Claim { card, agent, paths })
        })
        .collect()
}

/// What happened to one script since the last commit.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pending {
    Added(String),
    /// Current path, and the path at the last commit if it has moved since.
    Modified(String, Option<String>),
    Removed(String),
}

impl Pending {
    fn line(&self) -> String {
        match self {
            Pending::Added(p) => format!("A {p}"),
            Pending::Modified(p, Some(old)) if old != p => format!("R {old} -> {p}"),
            Pending::Modified(p, _) => format!("M {p}"),
            Pending::Removed(p) => format!("D {p}"),
        }
    }
}

/// What a plugin session is: a real place, or a local copy serve made.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Target {
    Place(u64),
    Copy(String),
}

impl Target {
    pub fn place(&self) -> Option<u64> {
        match self {
            Target::Place(p) => Some(*p),
            Target::Copy(_) => None,
        }
    }

    pub fn copy(&self) -> Option<&str> {
        match self {
            Target::Copy(id) => Some(id),
            Target::Place(_) => None,
        }
    }
}

impl std::fmt::Display for Target {
    /// `place:<id>` or `copy:<id>`, as `--json` reports it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Place(p) => write!(f, "place:{p}"),
            Target::Copy(id) => write!(f, "copy:{id}"),
        }
    }
}

pub struct Session {
    pub id: String,
    pub client: String,
    pub target: Target,
    /// `game.PlaceId` (0 in a copy).
    pub place_id: u64,
    /// The place a copy was made of.
    pub source_place: Option<u64>,
    pub place_name: String,
    pub user_id: Option<u64>,
    pub place: Place,
    pub initial_done: bool,
    snapshot_pending: bool,
    pub dirty: bool,
    pub last_change: Instant,
    first_dirty: Option<Instant>,
    pending: BTreeMap<Id, Pending>,
    /// `Claimed-By:` trailers, fixed when each change arrived.
    credits: BTreeSet<String>,
    pub claims: Vec<Claim>,
    pub last_seen: Instant,
    /// The place's record attributes (`GateLanded_*`, `GateLandLease_*`, `GateMinGate`) as the
    /// plugin last reported them (protocol 6). Only real places report them.
    pub gate_attrs: BTreeMap<String, String>,
    /// What the plugin said it can do in `begin` (`"test"`: run `gate test`).
    pub features: Vec<String>,
    /// A one-shot `gate test` place (copy kind `test`): its pushes get the test changes.
    pub test: bool,
    /// The Studio version its plugin reported in `begin` (feature `studioVersion`); None from
    /// an older plugin.
    pub studio_version: Option<String>,
    /// Its going quiet is in the event log already.
    gone_noted: bool,
    /// The world mirror (W9, `crate::world::mirror`) is on for this real place: serve has a mirror
    /// repo and a served project bound to the place says `gate.worldMirror` (read at begin, and
    /// again when projects are added or removed).
    pub world_mirror: bool,
    /// Per landed unit, when the plugin last reported it changed (`worldDirty`), or when this
    /// session first saw it (`world_seen`).
    world_dirty: BTreeMap<String, Instant>,
    /// Units this session has marked for its one unasked read: an edit made while serve or the
    /// Studio was down fired no signal.
    world_seen: BTreeSet<String>,
    /// How many units one mirror read takes ([`MIRROR_BATCH`]; halved each time one runs out of
    /// time), and when the next may go: a pause between reads lets pushes and lands in.
    world_batch: usize,
    world_next: Instant,
    /// Units the mirror leaves alone, with why: `true` for the rest of the session (over the
    /// byte budget: serializing it again would only freeze Studio again), `false` until the
    /// plugin reports it changed again (missing, over the instance count, failed).
    world_held: BTreeMap<String, (String, bool)>,
}

impl Session {
    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.last_change = Instant::now();
        self.first_dirty.get_or_insert_with(Instant::now);
    }

    fn credit(&mut self, path: &str) {
        for c in &self.claims {
            for cp in &c.paths {
                if covers(cp, path) {
                    self.credits.insert(format!("Claimed-By: {} {} ({cp})", c.card, c.agent));
                }
            }
        }
    }

    fn clear_pending(&mut self) {
        self.dirty = false;
        self.first_dirty = None;
        self.pending.clear();
        self.credits.clear();
    }

    fn live(&self) -> bool {
        self.last_seen.elapsed() < session_live()
    }
}

/// A project this serve delivers, and the places it is bound to (its `servePlaceIds`, plus
/// `--place` when it is the serve's only project).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Served {
    pub project: PathBuf,
    pub places: Vec<u64>,
}

/// Mirror bookkeeping for one place; outlives its sessions.
#[derive(Default)]
struct PlaceStats {
    commits: u64,
    last_commit: Option<String>,
    last_error: Option<String>,
    /// The world mirror's units (W9), by id.
    world: BTreeMap<String, WorldStats>,
    /// Why the world mirror leaves something out or can't run (an older plugin, a unit id two
    /// repos stamp at different paths).
    world_notes: Vec<String>,
}

/// One unit in the world mirror, as `gate status` shows it.
#[derive(Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorldStats {
    /// `mirrored` (a person's edit committed), `landed` (what a land wrote, committed), `same`
    /// (read, the branch already had it), `held` (left alone: `why`), `failed` (`why`).
    state: String,
    commits: u64,
    last_commit: Option<String>,
    fp: Option<String>,
    why: Option<String>,
}

/// Units one world mirror read takes at most. The plugin settles each for 0.5 to 10 s, one after
/// another, and the whole job must answer within [`JOB_TIMEOUT`].
pub const MIRROR_BATCH: usize = 8;

/// The longest pause between two mirror reads of a place (`world_quiet` when that is shorter): a
/// waiting push or land gets the place's slot in between.
const MIRROR_PAUSE: Duration = Duration::from_secs(5);

/// One unit a world mirror read brought, on its way into a commit.
struct MirrorRow {
    id: String,
    bytes: Vec<u8>,
    /// The fingerprint `gate status` shows.
    fp: String,
    /// The live edits its land's stamp says it kept (`land::Stamp::live`).
    kept: Vec<String>,
    /// The stamps it matches (`<repoId> <sha>`): the lands that wrote it.
    by: Vec<String>,
    /// Matching none is surely an edit, even with no file on the branch yet (`knows_lands`).
    sure: bool,
}

/// A world mirror read serve queued itself (W9): the units it reads and the place's record
/// attributes when it was queued (an answer from beside a land is dropped).
pub struct MirrorRead {
    units: Vec<crate::world::mirror::MirrorUnit>,
    attrs: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobState {
    Queued,
    Sent,
    Done,
    Failed,
}

pub struct Job {
    pub id: u64,
    pub target: Target,
    pub ops: Vec<Op>,
    /// A record job (`POST /gate/record`) carries these instead of `ops`.
    pub record: Vec<crate::record::RecordOp>,
    /// A world job (`POST /gate/world`) carries this instead of `ops`.
    pub world: Option<Box<WorldWork>>,
    /// A regen job (`POST /gate/regen`) carries its spec (`{settle}`) instead of `ops`.
    pub regen: Option<Value>,
    pub refused: Vec<Refusal>,
    /// What the project dropped that stays (reported, not a failure).
    pub kept: Vec<Refusal>,
    /// The plan's `pending_roots` (a land records them).
    pub pending_roots: Vec<Vec<String>>,
    pub unchanged: usize,
    pub merged: Vec<String>,
    /// Project files (and service `$properties`) the push didn't deliver.
    pub skipped: Vec<String>,
    /// The plan's `taken`: property keys gate never set that the push takes over.
    pub taken: Vec<String>,
    pub state: JobState,
    pub sent_at: Option<Instant>,
    /// The plugin session the ops went to; its report is accepted even after gate gave up.
    pub sent_session: Option<String>,
    pub results: Vec<Value>,
    pub error: Option<String>,
    /// The project file this job delivers.
    pub project: PathBuf,
    /// Failed only because Studio was slow or reconnected: a late report may still close it.
    late_ok: bool,
    /// Studio's report came after gate had marked the job failed.
    pub late: bool,
    /// When the job was made, and when it finished (done or failed); `queuedAt`/`finishedAt`
    /// in reports, unix seconds.
    pub queued_at: SystemTime,
    pub finished_at: Option<SystemTime>,
    /// A push's model files (protocol 11): `outgoing` by `model` op key, and the plugin's
    /// `<key>~written` uploads in `incoming`.
    pub files: Option<Box<WorldWork>>,
    /// How many models serve read in Studio to plan this push (`modelReads`).
    pub model_reads: usize,
    /// Who asked for it (the CLI's `requester`; None from the plugin, serve itself or an older
    /// CLI). Reports show its label as `by`.
    pub by: Option<crate::requester::Requester>,
}

/// "push" or what else a job is, for the event log.
fn job_noun(j: &Job) -> &'static str {
    if j.world.is_some() {
        "world job"
    } else if j.regen.is_some() {
        "regen job"
    } else if !j.record.is_empty() {
        "land record job"
    } else {
        "push"
    }
}

/// The event line for a job Studio reported on, and whether it is a warning. None for record
/// jobs that only read or lease (a land runs several; the one that writes the record says it).
fn done_line(j: &Job) -> Option<(bool, String)> {
    let ok = |r: &Value| r.get("ok").and_then(Value::as_bool) == Some(true);
    let target = &j.target;
    if j.world.as_ref().is_some_and(|w| w.check) {
        return None; // reclaim's world check: its round says what it found
    }
    if let Some(w) = j.world.as_ref().filter(|w| !w.models) {
        let failed = j.results.iter().filter(|r| r.get("error").is_some_and(|e| !e.is_null())).count();
        let more = if failed > 0 { format!(", {failed} failed") } else { String::new() };
        return Some((failed > 0, format!("world {} {} in {target}: {} unit(s){more}", w.kind, j.id, j.results.len())));
    }
    if j.world.is_some() {
        return None; // a push's read of its models: the push says what happened
    }
    if j.regen.is_some() {
        let r = j.results.first().cloned().unwrap_or(Value::Null);
        let n = |k: &str| r[k].as_array().map_or(0, Vec::len);
        let still = n("stillDoubled") + n("skipped") + n("empty");
        if r["doubled"].as_u64().unwrap_or(0) == 0 && !r["error"].is_string() {
            return None; // most lands: nothing doubled, nothing to say
        }
        let line = match r["error"].as_str() {
            Some(e) => format!("regen {} in {target} failed: {e}", j.id),
            None => format!("regen {} in {target}: {} doubled ProceduralModel(s), {} regenerated, {still} still doubled", j.id, r["doubled"].as_u64().unwrap_or(0), n("repaired")),
        };
        return Some((still > 0 || r["error"].is_string(), line));
    }
    if !j.record.is_empty() {
        for (i, op) in j.record.iter().enumerate() {
            let r = j.results.get(i);
            match op {
                crate::record::RecordOp::LandRecord { value, .. } => {
                    let sha: String = value.get("sha").and_then(Value::as_str).unwrap_or("?").chars().take(7).collect();
                    let branch = value.get("branch").and_then(Value::as_str).map(|b| format!(" ({b})")).unwrap_or_default();
                    return Some(match r {
                        Some(r) if ok(r) => (false, format!("landed {sha}{branch} into {target}")),
                        r => {
                            let why = r.and_then(|r| r.get("reason")).and_then(Value::as_str).unwrap_or("no answer");
                            (true, format!("land record {sha} for {target} not written: {why}"))
                        }
                    });
                }
                crate::record::RecordOp::LandMinGate { value, .. } if r.is_some_and(ok) => {
                    return Some((false, format!("{target}: GateMinGate set to {value}")));
                }
                _ => {}
            }
        }
        return None;
    }
    let mut applied = 0;
    let mut existed = 0;
    let mut failed = 0;
    for r in &j.results {
        if r.get("existed").and_then(Value::as_bool) == Some(true) {
            existed += 1;
        } else if ok(r) {
            applied += 1;
        } else {
            failed += 1;
        }
    }
    let mut line = format!("push {} applied in {target}: {applied} changed", j.id);
    if existed > 0 {
        line += &format!(", {existed} already there");
    }
    if failed > 0 {
        line += &format!(", {failed} not applied");
    }
    Some((failed > 0, line))
}

fn unix(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// A world job's payload (`gate world`, design `world.md` W2/W3): what the plugin is sent,
/// base ids for a pull, unit files going to the plugin and serializations coming back.
pub struct WorldWork {
    /// `read`, `pull` or `apply` (`push` for a push job's model files).
    pub kind: String,
    /// A push's read of live models before it plans (protocol 11, `models: true`).
    pub models: bool,
    /// `{kind, units}`, sent as the outbox's `world`.
    pub spec: Value,
    /// Per unit, base's ids (the worktree's file) for a pull's id assignment.
    pub bases: BTreeMap<String, Vec<crate::world::ids::BaseNode>>,
    /// A pull's project scripts, dotted path -> source file: a script in a unit at one of these
    /// paths is refused while ids are given, so the plugin doesn't stamp the copy.
    pub code: BTreeMap<String, String>,
    /// Per unit, ours' rbxm for the plugin to take instances from.
    pub outgoing: BTreeMap<String, Vec<u8>>,
    /// Per unit, the serialization the plugin uploaded.
    pub incoming: BTreeMap<String, Vec<u8>>,
    parts: BTreeMap<String, BTreeMap<u64, Vec<u8>>>,
    /// Set on the world mirror's own reads (serve queued them, nobody waits on their report).
    pub mirror: Option<Box<MirrorRead>>,
    /// Set on reclaim's world checks (serve queued them, [`GateReclaim::world_check`] waits).
    pub check: bool,
}

/// The scripts in a pull's scan (root at `root`, parents first) that `code` (dotted path ->
/// source file) delivers: `(index, why)`.
fn code_refusals(nodes: &[crate::world::ids::ScanNode], root: &str, code: &BTreeMap<String, String>) -> Vec<(usize, String)> {
    let mut paths: Vec<String> = Vec::with_capacity(nodes.len());
    let mut out = vec![];
    for (i, n) in nodes.iter().enumerate() {
        let path = match usize::try_from(n.parent).ok().filter(|p| *p < i) {
            Some(p) => format!("{}.{}", paths[p], n.name),
            None => root.to_string(),
        };
        if crate::world::cli::SCRIPT_CLASSES.contains(&n.class.as_str()) {
            if let Some(file) = code.get(&path) {
                out.push((i, crate::world::cli::code_why(file, &path)));
            }
        }
        paths.push(path);
    }
    out
}

/// A props op's failure for property keys gate never set that Studio holds another value of
/// ("Color is already set in Studio and gate didn't set it", "Color, Density are ..."), on an
/// instance `take_values` would take keys over on (`takeable`: not a script, not a file's like a
/// `.txt` StringValue): the reason gains how a land takes the properties among them over, and
/// that attributes among them still need moving or --adopt. Anything else (only attributes or
/// tags, a script, a file's, another failure) stays as the plugin said it.
fn take_hint(op: &Op, why: &str) -> String {
    let Op::Props { takeable: true, .. } = op else { return why.to_string() };
    let keys = ["is", "are"].iter().find_map(|v| why.split_once(&format!(" {v} already set in Studio and gate didn't set "))).map(|(k, _)| k);
    let Some(keys) = keys else { return why.to_string() };
    if keys.split(", ").any(|k| k.is_empty() || k.contains(' ')) {
        return why.to_string();
    }
    let (props, rest): (Vec<&str>, Vec<&str>) = keys.split(", ").partition(|k| !k.starts_with('@') && *k != "Tags");
    if props.is_empty() {
        return why.to_string();
    }
    let rest = if rest.is_empty() {
        String::new()
    } else {
        format!(" ({} still {} it: the flag never takes attributes or tags, so move them in Studio or, with the person's yes, gate push --adopt)", rest.join(", "), if rest.len() == 1 { "blocks" } else { "block" })
    };
    format!(
        "{why}. The place has its own value of {} there (a place template's Lighting.Sky, a person's): a land takes the properties over with --take-values added to the same gate land command, only with the person's yes after checking the value{rest}",
        props.join(", ")
    )
}

fn op_path(op: &Op) -> String {
    op.path().join(".")
}

/// What an op will do, in words an agent can match on: dir, create, update, delete, rmdir, swap or
/// props.
fn op_kind(op: &Op) -> &'static str {
    match op {
        Op::Dir { .. } => "dir",
        Op::Put { expect: None, .. } => "create",
        Op::Put { .. } => "update",
        Op::Del { .. } => "delete",
        Op::Rmdir { .. } => "rmdir",
        Op::Swap { .. } => "swap",
        Op::Props { .. } => "props",
        Op::Model { .. } => "model",
        Op::ModelDel { .. } => "modelDel",
        Op::Table { .. } => "table",
    }
}

impl Job {
    /// A job carrying only `work` (serve's own world mirror reads).
    fn world_only(id: u64, target: Target, work: WorldWork) -> Job {
        Job {
            id,
            target,
            ops: vec![],
            record: vec![],
            world: Some(Box::new(work)),
            regen: None,
            refused: vec![],
            kept: vec![],
            pending_roots: vec![],
            unchanged: 0,
            merged: vec![],
            skipped: vec![],
            taken: vec![],
            state: JobState::Queued,
            sent_at: None,
            sent_session: None,
            results: vec![],
            error: None,
            project: PathBuf::new(),
            late_ok: false,
            late: false,
            queued_at: SystemTime::now(),
            finished_at: None,
            by: None,
            files: None,
            model_reads: 0,
        }
    }

    /// One of the world mirror's own reads (nobody waits on its report; it isn't kept).
    fn is_mirror(&self) -> bool {
        self.world.as_ref().is_some_and(|w| w.mirror.is_some())
    }

    /// A push (`POST /gate/push`), not a record, world or regen job.
    fn is_push(&self) -> bool {
        self.record.is_empty() && self.world.is_none() && self.regen.is_none()
    }

    fn report(&self) -> Value {
        let mut v = self.report_body();
        if let Some(o) = v.as_object_mut() {
            o.insert("by".into(), json!(self.by.as_ref().map(crate::requester::Requester::label)));
        }
        v
    }

    fn report_body(&self) -> Value {
        let mut failed = vec![];
        let mut applied = 0;
        let mut existed = 0;
        for (i, r) in self.results.iter().enumerate() {
            if r.get("existed").and_then(Value::as_bool) == Some(true) {
                existed += 1;
            } else if r.get("ok").and_then(Value::as_bool) == Some(true) {
                applied += 1;
            } else {
                let path = self.ops.get(i).map(op_path).unwrap_or_else(|| format!("op {i}"));
                let reason = match (r.get("reason").and_then(Value::as_str), self.ops.get(i)) {
                    (Some(why), Some(op)) => json!(take_hint(op, why)),
                    _ => r.get("reason").cloned().unwrap_or(Value::Null),
                };
                failed.push(json!({"path": path, "reason": reason}));
            }
        }
        if let Some(w) = &self.world {
            let blobs: BTreeMap<&String, Value> = w
                .incoming
                .iter()
                .map(|(u, b)| (u, json!({"bytes": b.len(), "sha256": crate::world::rbxm::sha256_hex(b)})))
                .collect();
            return json!({
                "kind": "world", "worldKind": w.kind, "job": self.id, "state": self.state, "target": self.target.to_string(),
                "copy": self.target.copy(), "results": self.results, "blobs": blobs, "error": self.error, "late": self.late,
                "queuedAt": unix(self.queued_at), "finishedAt": self.finished_at.map(unix),
            });
        }
        if self.regen.is_some() {
            return json!({
                "kind": "regen", "job": self.id, "state": self.state, "placeId": self.target.place(),
                "target": self.target.to_string(), "results": self.results, "error": self.error, "late": self.late,
                "queuedAt": unix(self.queued_at), "finishedAt": self.finished_at.map(unix),
            });
        }
        if !self.record.is_empty() {
            // The CLI reads each op's answer (values, raw text written, server time).
            return json!({
                "kind": "record", "job": self.id, "state": self.state, "placeId": self.target.place(),
                "target": self.target.to_string(), "ops": self.record.len(), "results": self.results,
                "error": self.error, "late": self.late, "queuedAt": unix(self.queued_at), "finishedAt": self.finished_at.map(unix),
            });
        }
        json!({
            "dryRun": false, "job": self.id, "state": self.state, "placeId": self.target.place(),
            "target": self.target.to_string(), "copy": self.target.copy(),
            "ops": self.ops.len(), "applied": applied, "warnings": self.warnings(), "modelReads": self.model_reads,
            "failed": failed, "refused": self.refused, "kept": self.kept, "pendingRoots": self.pending_roots, "unchanged": self.unchanged + existed,
            "merged": self.merged, "skipped": self.skipped, "taken": self.took(), "error": self.error, "project": self.project, "late": self.late,
            "queuedAt": unix(self.queued_at), "finishedAt": self.finished_at.map(unix),
        })
    }

    /// The plan's `taken` lines the push really took: not those of a props op that failed
    /// (nothing written), nor those of an instance this push's own `dir` made (Studio had none
    /// to take over). Before results come back, the plan's.
    fn took(&self) -> Vec<String> {
        let mut gone: BTreeSet<String> = BTreeSet::new();
        for (i, r) in self.results.iter().enumerate() {
            let Some(op) = self.ops.get(i) else { continue };
            let ok = r.get("ok").and_then(Value::as_bool) == Some(true);
            let existed = r.get("existed").and_then(Value::as_bool) == Some(true);
            match op {
                Op::Props { .. } if !ok && !existed => {
                    gone.insert(op_path(op));
                }
                Op::Dir { .. } if ok && !existed => {
                    gone.insert(op_path(op));
                }
                _ => {}
            }
        }
        self.taken.iter().filter(|t| !gone.contains(t.split(" ($properties").next().unwrap_or(t))).cloned().collect()
    }

    /// Op results' warnings (a model written but not fingerprinted): `"<path>: <warning>"`.
    fn warnings(&self) -> Vec<String> {
        self.results
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                let w = r.get("warning").and_then(Value::as_str)?;
                Some(format!("{}: {w}", self.ops.get(i).map(op_path).unwrap_or_else(|| format!("op {i}"))))
            })
            .collect()
    }

    fn give_up(&mut self, why: &str) {
        self.state = JobState::Failed;
        self.error = Some(why.into());
        self.late_ok = self.sent_session.is_some();
    }
}

/// Seconds a sent job may wait for the plugin's report before it's called failed.
const JOB_TIMEOUT: Duration = Duration::from_secs(120);

/// How old a copy's last play report may be before a play refusal says `retry`: the edit
/// plugin's sweep (3 s) says a play ended, and Play reports at least every 10 s while it runs.
const PLAY_SETTLE: Duration = Duration::from_secs(3);
/// How long after its last job a `gate world` command's mark on a copy lasts when the CLI never
/// releases it (killed): longer than one job (the CLI waits 180 s for one) plus the work between
/// two, so a live command never loses it.
pub const WORLD_HOLD: Duration = Duration::from_secs(300);

/// Finished jobs kept for `GET /gate/push?id=`.
const HISTORY: usize = 32;

/// What to tell someone whose push found no Studio.
pub const NO_STUDIO: &str = "no Studio is connected to this gate serve. Open the place in Studio; the Gate plugin connects by itself (run `gate plugin install` and restart Studio if it isn't installed, and check Gate is on: the switch in the Gate panel, opened by the Gate button on the Plugins tab)";

/// `fs::canonicalize` without Windows' `\\?\` prefix, which git and people don't read.
pub fn canonical(p: &Path) -> std::io::Result<PathBuf> {
    let c = std::fs::canonicalize(p)?;
    let s = c.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => Ok(PathBuf::from(rest)),
        _ => Ok(c),
    }
}

/// `p` made absolute against `base` without touching the disk (for a file that may be gone,
/// where [`canonical`] fails): `.` and `..` resolved, a `\\?\` disk prefix made plain, the
/// platform's own separators (`C:/a/../b` is `C:\b` on Windows).
pub fn lexical_abs(p: &Path, base: &Path) -> PathBuf {
    use std::path::Component;
    let joined = if p.is_absolute() { p.to_path_buf() } else { base.join(p) };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::Prefix(pre) => {
                let raw = pre.as_os_str().to_string_lossy().into_owned();
                match raw.strip_prefix(r"\\?\") {
                    Some(rest) if !rest.starts_with("UNC\\") => out.push(rest),
                    _ => out.push(pre.as_os_str()),
                }
            }
            Component::RootDir => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(n),
        }
    }
    out
}

/// `git -C <folder of file> rev-parse <args>`: its trimmed output, None when the folder is
/// outside git (no `.git` in it or above it), or why git failed in words for a person: the
/// folder, git's own message and its exit status. Local git only: never touches the network.
fn rev_parse(file: &Path, args: &[&str]) -> Result<Option<String>, String> {
    let folder = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let failed = |why: String| format!("git couldn't read {}: {why}", folder.display());
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(folder)
        .arg("rev-parse")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| failed(format!("couldn't run git ({e})")))?;
    if out.status.success() {
        return Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_string()));
    }
    // git found no repo because there is none: a plain "not in git", not a failure
    let absolute = if folder.is_absolute() { folder.to_path_buf() } else { std::env::current_dir().map(|d| d.join(folder)).unwrap_or_default() };
    if !absolute.ancestors().any(|d| d.join(".git").exists()) {
        return Ok(None);
    }
    let said = String::from_utf8_lossy(&out.stderr).split_whitespace().collect::<Vec<_>>().join(" ");
    let status = out.status.code().map_or_else(|| "no exit code".to_string(), |c| format!("exit {c}"));
    Err(failed(if said.is_empty() { status } else { format!("{said} ({status})") }))
}

/// The git dir shared by every worktree of the repo holding `file`, None outside git, or why
/// git couldn't tell (see [`rev_parse`]). Local git only.
fn common_dir(file: &Path) -> Result<Option<PathBuf>, String> {
    let Some(out) = rev_parse(file, &["--path-format=absolute", "--git-common-dir"])? else { return Ok(None) };
    canonical(Path::new(&out)).map(Some).map_err(|e| format!("git dir {out} of {}: {e}", file.display()))
}

/// Who a project file is across clones: its repo's id (the land record's `repoId`, see
/// `record`) and its path in the repo, `/`-separated. None outside git or when the id can't be
/// told (a shallow clone without `gate.repoId`); an error when git couldn't read the folder.
/// Local git only.
fn repo_key(file: &Path) -> Result<Option<(String, String)>, String> {
    let Some(prefix) = rev_parse(file, &["--show-prefix"])? else { return Ok(None) };
    let Some(name) = file.file_name() else { return Ok(None) };
    let rel = format!("{prefix}{}", name.to_string_lossy());
    Ok(crate::record::repo_id_for_project(file).map(|id| (id, rel)))
}

/// Whether the repos holding project files `a` and `b` are clones of one another: they share a
/// remote, or one's remote is the other's folder. A shared root commit or `gate.repoId` alone
/// isn't enough (games started from one template share both). An error when git couldn't read
/// either folder. Local git only.
fn linked_clones(a: &Path, b: &Path) -> Result<bool, String> {
    let (Some(ca), Some(cb)) = (common_dir(a)?, common_dir(b)?) else { return Ok(false) };
    let (ra, rb) = (remote_urls(&ca), remote_urls(&cb));
    let names = |c: &Path| -> Vec<String> {
        [Some(c.to_path_buf()), c.parent().map(Path::to_path_buf)].into_iter().flatten().map(|p| norm_remote(&p.to_string_lossy())).collect()
    };
    let (na, nb) = (names(&ca), names(&cb));
    Ok(ra.iter().any(|u| rb.contains(u) || nb.contains(u)) || rb.iter().any(|u| na.contains(u)))
}

/// The remote URLs of the repo whose git dir is `common`, normalized (`norm_remote`).
fn remote_urls(common: &Path) -> Vec<String> {
    let out = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(common)
        .args(["config", "--get-regexp", r"^remote\..*\.url$"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    // exit 1 is "no remotes": an empty list
    let Ok(out) = out else { return vec![] };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once(' ').map(|(_, url)| url.trim()))
        .filter(|u| !u.is_empty())
        .map(|u| match canonical(Path::new(u.strip_prefix("file://").unwrap_or(u))) {
            Ok(p) => norm_remote(&p.to_string_lossy()),
            Err(_) => norm_remote(u),
        })
        .collect()
}

/// A remote URL or folder in one form for comparing: no scheme, user, `.git` or trailing
/// slash, `host:path` as `host/path`, `\` as `/`, lowercase.
fn norm_remote(url: &str) -> String {
    let mut s = url.trim().replace('\\', "/").to_lowercase();
    let mut scheme = false;
    if let Some(i) = s.find("://") {
        s = s[i + 3..].to_string();
        scheme = true;
    }
    let s = s.trim_end_matches('/');
    let s = s.strip_suffix(".git").unwrap_or(s).trim_end_matches('/');
    // `user@host:path` (scp form) or `user@host/path`
    match s.split_once('@') {
        Some((user, rest)) if !user.contains('/') => {
            if scheme {
                rest.to_string()
            } else {
                rest.replacen(':', "/", 1)
            }
        }
        _ => s.to_string(),
    }
}

/// The push request body: `{project, adopt, force, dryRun?, place?, copy?}`.
struct PushRequest {
    project: PathBuf,
    opts: PushOpts,
    dry_run: bool,
    place: Option<u64>,
    copy: Option<String>,
    /// The pushing CLI's version (`gate`), checked against the place's `GateMinGate` too.
    gate: Option<String>,
    /// Set by `gate land` only: Layer 3 provenance (protocol 9).
    land: Option<LandPush>,
    /// Who asked (`requester`).
    by: Option<crate::requester::Requester>,
}

/// `land` of a push request: who lands what, and how the provenance check runs.
struct LandPush {
    integration_owner: bool,
    repo_id: String,
    sha: String,
    branch: String,
    /// False with `gate land --force`: stamp, but don't refuse other lands' scripts.
    check: bool,
    /// `gate land --partial`: queue what isn't refused instead of refusing the whole push.
    partial: bool,
    /// The paths the previous land delivered at the top (its record's `roots`): gate's own
    /// things under them that the project dropped are deleted, like inside a `$path`.
    prev_roots: Vec<Vec<String>>,
    /// Which of them were `$path` mounts (`prevRootMounts`).
    prev_mounts: Vec<Vec<String>>,
    /// `gate land --take-values` (wire `takeValues`, sent with `takeServiceValues` for older
    /// serves): take over property keys gate has no base for on instances that may already exist
    /// (services, Terrain, Lighting.Sky).
    take_values: bool,
    /// `takeServiceValues` alone (a 1.9.0 `gate land --take-service-values`): services' and
    /// Terrain's keys only, the scope that yes was given for.
    take_service_values: bool,
}

/// A copy as push routing sees it.
struct CopyView {
    source: Option<u64>,
    /// A live, fully uploaded session.
    connected: bool,
    /// Its Studio is starting, or its plugin is still uploading: worth waiting for.
    starting: bool,
    /// While its Studio boots ([`Gate::boot_wait`]).
    boot_wait: Option<u64>,
    /// A `gate test` place.
    test: bool,
    /// It has no Studio because Studio is signed out: why (`Studios::signed_out`).
    signed_out: Option<String>,
    /// It is down because a reclaim stopped it for a waiter: the `lastKill` text.
    reclaimed: Option<String>,
}

/// What routing a push needs from the Gate, taken under the lock.
struct PushView {
    served: Vec<Served>,
    /// Places with a live, fully uploaded session.
    connected: Vec<u64>,
    /// The copy the push names, if any.
    copy: Option<CopyView>,
}

/// Where a push goes, and what it delivers.
struct Route {
    target: Target,
    project: PathBuf,
    /// Into a `gate test` place: the push gets the test changes (`testrun::prepare`) and keeps
    /// no merge bases. Only ever set from serve's own registry, never from a request.
    test: bool,
}

/// What planning needs from the Gate, taken under the lock so planning can run without it.
struct PushSnapshot {
    /// Who asked for the push (set by `push_planned` from the request).
    by: Option<crate::requester::Requester>,
    share: bool,
    session: String,
    target: Target,
    place: Place,
    /// Pushes installed for this place so far; a change means the plan is stale.
    landed: u64,
    /// The place's record attributes (for naming who landed what).
    attrs: BTreeMap<String, String>,
    /// What the target's plugin said it can do (`serviceProps`: service `$properties`).
    features: Vec<String>,
    /// [`Gate::serve_no`].
    serve_no: u64,
}

fn refuse(code: u16, msg: impl Into<String>) -> (u16, Value) {
    (code, json!({"error": msg.into()}))
}

fn retry(msg: impl Into<String>) -> (u16, Value) {
    (409, json!({"error": msg.into(), "retry": true}))
}

/// [`retry`] for a copy that boots: `waitSecs` says how long that can take ([`Gate::boot_wait`]).
fn retry_boot(msg: impl Into<String>, wait: Option<u64>) -> (u16, Value) {
    let (code, mut v) = retry(msg);
    if let Some(secs) = wait {
        v["waitSecs"] = json!(secs);
    }
    (code, v)
}

fn push_request(body: &[u8]) -> Result<PushRequest, (u16, Value)> {
    let v: Value = serde_json::from_slice(body).map_err(|e| refuse(400, format!("bad push: {e}")))?;
    let project = v
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| refuse(400, "the push names no project file (update the gate CLI; it sends --project)"))?;
    let opts = PushOpts {
        adopt: v.get("adopt").and_then(Value::as_bool).unwrap_or(false),
        force: v.get("force").and_then(Value::as_bool).unwrap_or(false),
        ..Default::default()
    };
    Ok(PushRequest {
        project: PathBuf::from(project),
        opts,
        dry_run: v.get("dryRun").and_then(Value::as_bool).unwrap_or(false),
        place: v.get("place").and_then(Value::as_u64),
        copy: v.get("copy").and_then(Value::as_str).filter(|c| !c.is_empty()).map(String::from),
        gate: v.get("gate").and_then(Value::as_str).map(String::from),
        land: land_push(v.get("land"))?,
        by: crate::requester::Requester::of(&v),
    })
}

fn land_push(v: Option<&Value>) -> Result<Option<LandPush>, (u16, Value)> {
    let Some(l) = v.filter(|l| !l.is_null()) else { return Ok(None) };
    let s = |k: &str| l.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (repo_id, sha) = (s("repoId"), s("sha").to_lowercase());
    if !crate::record::valid_repo_id(&repo_id) || !crate::land::is_sha(&sha) {
        return Err(refuse(400, "bad push: land needs a repoId and a full commit sha"));
    }
    Ok(Some(LandPush {
        integration_owner: l.get("integrationOwner").and_then(Value::as_bool).unwrap_or(false),
        repo_id,
        sha,
        branch: Some(s("branch")).filter(|b| !b.is_empty()).unwrap_or_else(|| "main".into()),
        check: l.get("check").and_then(Value::as_bool).unwrap_or(true),
        partial: l.get("partial").and_then(Value::as_bool).unwrap_or(false),
        prev_roots: l.get("prevRoots").and_then(|r| serde_json::from_value(r.clone()).ok()).unwrap_or_default(),
        prev_mounts: l.get("prevRootMounts").and_then(|r| serde_json::from_value(r.clone()).ok()).unwrap_or_default(),
        take_values: l.get("takeValues").and_then(Value::as_bool).unwrap_or(false),
        take_service_values: l.get("takeServiceValues").and_then(Value::as_bool).unwrap_or(false),
    }))
}

/// Checks a push into copy `id`: its Studio is connected, and the project is one for the
/// copy's place. Reads the project file, so never call it with the Gate lock held.
fn route_copy(view: &PushView, requested: &Path, id: &str) -> Result<Route, (u16, Value)> {
    let project = canonical(requested)
        .map_err(|e| refuse(400, format!("project file {}: {e}. Pass --project <file> with the project to push", requested.display())))?;
    let not_up = || {
        refuse(
            409,
            format!("copy {id} has no Studio connected. Start it with gate studio up {id} (gate copy list shows the copies), or push into the shared place with --shared"),
        )
    };
    let Some(c) = view.copy.as_ref() else { return Err(not_up()) };
    if !c.connected {
        if c.starting {
            return Err(retry_boot(format!("copy {id}'s Studio is still starting; the push goes in once its Gate plugin has connected"), c.boot_wait));
        }
        if let Some(why) = &c.reclaimed {
            return Err(refuse(409, format!("copy {id} has no Studio connected: it was {why}")));
        }
        return Err(c.signed_out.as_ref().map_or_else(not_up, |why| refuse(409, format!("copy {id} has no Studio connected. {why}"))));
    }
    let ids = crate::project::serve_place_ids(&project).map_err(|e| refuse(400, e))?;
    if let Some(src) = c.source {
        if !ids.contains(&src) {
            return Err(refuse(
                400,
                format!(
                    "copy {id} is a copy of place {src}, but {} lists servePlaceIds {ids:?}. Push the project for place {src} (--project), or add {src} to its servePlaceIds",
                    project.display()
                ),
            ));
        }
    }
    Ok(Route { target: Target::Copy(id.to_string()), project, test: c.test })
}

/// Picks the place a project goes to. Runs git, so never call it with the Gate lock held.
fn route(view: &PushView, requested: &Path, place: Option<u64>) -> Result<Route, (u16, Value)> {
    if view.served.is_empty() {
        return Err(refuse(
            409,
            "this gate serve has no project, so it only mirrors. Restart it with --project <file> (one per place's project)",
        ));
    }
    let project = canonical(requested)
        .map_err(|e| refuse(400, format!("project file {}: {e}. Pass --project <file> with the project to push", requested.display())))?;
    let mut same: Option<&Served> = None;
    let mut eligible = false;
    // where git couldn't read a folder: such a project is treated as not the same repo (gate
    // refuses when unsure), and the refusal says why
    let mut git_failed: Vec<String> = vec![];
    fn noted<T: Default>(r: Result<T, String>, git_failed: &mut Vec<String>) -> T {
        r.unwrap_or_else(|e| {
            if !git_failed.contains(&e) {
                git_failed.push(e);
            }
            T::default()
        })
    }
    let mut mine: Option<Option<PathBuf>> = None;
    for s in &view.served {
        let Ok(sc) = canonical(&s.project) else { continue };
        if sc == project {
            same = Some(s);
            eligible = true;
            continue;
        }
        if eligible {
            continue;
        }
        if let Some(repo) = noted(common_dir(&sc), &mut git_failed) {
            if mine.get_or_insert_with(|| noted(common_dir(&project), &mut git_failed)).as_ref() == Some(&repo) {
                eligible = true;
            }
        }
    }
    // Another clone of a served project's repo (another PC's layout on this one, or its
    // `.gate/land-<placeId>` worktree): the same repo id and the same project file in it, and the repos
    // linked by a remote. It goes only to the places that served project is bound to and its
    // own servePlaceIds list.
    let mut clone_places: Vec<u64> = vec![];
    let mut clone = false;
    if !eligible {
        if let Some(key) = noted(repo_key(&project), &mut git_failed) {
            for s in &view.served {
                let Ok(sc) = canonical(&s.project) else { continue };
                if noted(repo_key(&sc), &mut git_failed).as_ref() == Some(&key) && noted(linked_clones(&sc, &project), &mut git_failed) {
                    eligible = true;
                    clone = true;
                    clone_places.extend(s.places.iter().copied());
                }
            }
        }
    }
    if !eligible {
        let list: Vec<String> = view.served.iter().map(|s| s.project.display().to_string()).collect();
        if !git_failed.is_empty() {
            return Err(refuse(
                400,
                format!(
                    "{}. So gate can't tell whether {} is in the same git repo as a project this serve delivers ({}), and it refuses the push. Fix what git says (git -C <folder> status shows it again) and push again",
                    git_failed.join("; "),
                    project.display(),
                    list.join(", ")
                ),
            ));
        }
        return Err(refuse(
            400,
            format!(
                "{} isn't a project this serve delivers: push one of its projects ({}) or a project in the same git repo as one (another worktree). To deliver this one, run gate serve add {} (no restart needed; if its places are another served project's, gate serve remove that one first)",
                project.display(),
                list.join(", "),
                project.display()
            ),
        ));
    }
    let ids = crate::project::serve_place_ids(&project).map_err(|e| refuse(400, e))?;
    let bound = |p: &u64| same.is_some_and(|s| s.places.contains(p)) || clone_places.contains(p);
    let allowed = |p: &u64| if clone { ids.contains(p) && bound(p) } else { ids.contains(p) || bound(p) };
    let candidates: Vec<u64> = view.connected.iter().copied().filter(allowed).collect();
    // a clone that can't go anywhere because its own file doesn't list a served place it could
    let clone_unlisted = clone && view.connected.iter().any(|p| clone_places.contains(p));
    if let Some(p) = place {
        if candidates.contains(&p) {
            return Ok(Route { target: Target::Place(p), project, test: false });
        }
        if !view.connected.contains(&p) {
            return Err(refuse(
                409,
                format!(
                    "place {p} has no Studio connected (connected: {:?}). Open it in Studio; the Gate plugin connects by itself",
                    view.connected
                ),
            ));
        }
        if clone && !clone_places.contains(&p) {
            return Err(refuse(409, clone_elsewhere(&project, &clone_places, &view.connected)));
        }
        return Err(refuse(
            409,
            format!("{} doesn't list place {p} in servePlaceIds (it lists {ids:?}); add it so a push can't land in the wrong place", project.display()),
        ));
    }
    match candidates.len() {
        0 if view.connected.is_empty() => Err(refuse(409, NO_STUDIO)),
        0 if clone && !clone_unlisted => Err(refuse(409, clone_elsewhere(&project, &clone_places, &view.connected))),
        0 => Err(refuse(
            409,
            format!(
                "{} doesn't list a connected place in servePlaceIds (it lists {ids:?}; connected: {:?}). Open its place in Studio, or add the place to servePlaceIds so a push can't land in the wrong place",
                project.display(),
                view.connected
            ),
        )),
        1 => Ok(Route { target: Target::Place(candidates[0]), project, test: false }),
        _ => {
            let bound: Vec<u64> = candidates.iter().copied().filter(bound).collect();
            if bound.len() == 1 {
                return Ok(Route { target: Target::Place(bound[0]), project, test: false });
            }
            Err(refuse(
                409,
                format!("{} can go to several connected places {candidates:?}; pass --place <id> to pick one", project.display()),
            ))
        }
    }
}

/// Why a project from another clone of a served repo can't go where it was asked: it goes only
/// to the places the served project is bound to.
fn clone_elsewhere(project: &Path, places: &[u64], connected: &[u64]) -> String {
    format!(
        "{} is another clone of a project this serve delivers, so it goes only to that project's places {places:?} (connected: {connected:?}). Open one of those in Studio. To push this clone to other places, give it its own servePlaceIds and run gate serve add {}; to have it take over the served project's places, gate serve remove that project first, then gate serve add {}",
        project.display(),
        project.display(),
        project.display()
    )
}

/// A push's project, read and ready to plan.
struct Loaded {
    desired: crate::project::Desired,
    objects: Objects,
    prov: Option<deliver::Provenance>,
    /// Take over service (and `Workspace.Terrain`) property keys with no base (a copy, or
    /// `gate land --take-values`).
    take_values: bool,
    /// Services' (and Terrain's) keys only: an older CLI's `takeServiceValues`.
    take_service_values: bool,
}

/// What this serve does that the wire doesn't show, in hello's `features`: `takeValues`, the
/// land's `takeValues` takes over instances the place template made too (`takeServiceValues`
/// alone, as an older CLI sends it, still takes services' keys only).
pub const SERVE_FEATURES: &[&str] = &["takeValues"];

/// Plugin feature for owned service values (`$properties`/`$attributes` on a service node).
pub const SERVICE_PROPS_FEATURE: &str = "serviceProps";

/// A plugin without [`SERVICE_PROPS_FEATURE`] neither reports a service's `GateProps` nor keeps
/// it out of its folders, so its service values aren't planned: each such service is listed in
/// `skipped` with what to do, and the rest of the push goes on. A land still records main, so
/// the next land of the same main is `alreadyLanded`: its words name `gate land --again`.
fn hold_service_props(desired: &mut crate::project::Desired, features: &[String], land: bool) {
    if features.iter().any(|f| f == SERVICE_PROPS_FEATURE) {
        return;
    }
    let again = if land {
        "land again with gate land --again (this land records main without them, so a plain gate land of the same main pushes nothing)"
    } else {
        "push again"
    };
    for name in std::mem::take(&mut desired.services).into_keys() {
        desired.skipped.push(PathBuf::from(format!(
            "{name} ($properties: the Gate plugin in this Studio is older than this gate; run gate plugin install and restart that Studio, then {again})"
        )));
    }
}

/// Loads the project for a push. Runs git (a land's provenance), so never call it with the
/// Gate lock held.
fn load_push(snap: &PushSnapshot, target: &Route, land: Option<&LandPush>) -> Result<Loaded, (u16, Value)> {
    if land.is_some() && target.target.place().is_none() {
        return Err(refuse(400, "a land goes into the real place, never a copy"));
    }
    let mut desired = crate::project::load(&target.project).map_err(|e| refuse(400, e))?;
    hold_service_props(&mut desired, &snap.features, land.is_some());
    if target.test {
        crate::testrun::prepare(&mut desired).map_err(|e| refuse(400, e))?;
    }
    // A one-shot test place keeps its base texts in a temporary folder (gone with the place),
    // never in the project's .gate/objects or its repo.
    let objects = match (&target.target, target.test) {
        (Target::Copy(id), true) => Objects::new(test_objects(snap.serve_no, id), None, false),
        _ => Objects::for_project(&target.project, snap.share),
    };
    let prov = land.map(|l| land_provenance(snap, target, l));
    // a service property key gate has no base for is taken over in a copy (the agent's own),
    // and in a real place only when asked (push --adopt below, land --take-values)
    let take_values = target.target.place().is_none() || land.is_some_and(|l| l.take_values);
    let take_service_values = land.is_some_and(|l| l.take_service_values);
    Ok(Loaded { desired, objects, prov, take_values, take_service_values })
}

/// Plans a loaded push with the models serve read for it. Runs git (possibly a network fetch
/// for a missing base), so never call it with the Gate lock held.
fn plan_loaded(l: &Loaded, snap: &PushSnapshot, target: &Route, opts: PushOpts, dry_run: bool, reads: &deliver::ModelReads) -> deliver::PlanOut {
    let opts = PushOpts { take_values: opts.take_values || opts.adopt || l.take_values, take_service_values: l.take_service_values, ..opts };
    let mut plan = deliver::plan_with(&l.desired, &snap.place, &l.objects, opts, l.prov.as_ref(), reads);
    // a copy is the agent's own and takes every such key: nothing worth listing
    if target.target.place().is_none() {
        plan.taken.clear();
    }
    // A one-shot test place leaves no merge bases in the project's repo.
    if !dry_run && !target.test {
        if let Err(e) = l.objects.keep(&plan.keep) {
            eprintln!("gate: couldn't keep merge bases in git: {e}");
        }
    }
    plan
}

/// Loads the project and plans the push without reading models in Studio (the inline route,
/// which can't wait for the plugin: a model that needs a read is refused, "push again").
fn plan_push(snap: &PushSnapshot, target: &Route, opts: PushOpts, dry_run: bool, land: Option<&LandPush>) -> Result<deliver::PlanOut, (u16, Value)> {
    let l = load_push(snap, target, land)?;
    Ok(plan_loaded(&l, snap, target, opts, dry_run, &deliver::ModelReads::new()))
}

/// How long a push waits for Studio's read of its models (stretched by `gate::patience`): under
/// the CLI's 60 s limit for `/gate/push`, so serve never installs a push the CLI gave up on.
const MODEL_READ_WAIT: Duration = Duration::from_secs(40);

/// Reads the live models a push needs before it plans (design 4.4): queues a read job in the
/// target's slot and waits for it outside the lock. 409 `retry` when the slot is busy, Studio
/// reconnected, or it didn't answer in time.
fn read_models(gate: &Mutex<Gate>, snap: &PushSnapshot, paths: &[Vec<String>]) -> Result<deliver::ModelReads, (u16, Value)> {
    let job = gate.lock().unwrap().queue_model_read(snap, paths)?;
    let deadline = Instant::now() + crate::patience(MODEL_READ_WAIT);
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let g = gate.lock().unwrap();
        match g.find_job(job) {
            Some(j) if j.state == JobState::Done => {
                let w = j.world.as_deref();
                let mut reads = deliver::ModelReads::new();
                for r in &j.results {
                    let unit = r["unit"].as_str().unwrap_or("");
                    let Some(path) = unit.strip_prefix('m').and_then(|k| k.parse::<usize>().ok()).and_then(|k| paths.get(k)) else { continue };
                    let s = |k: &str| r[k].as_str().map(String::from);
                    let fp = match w.and_then(|w| w.incoming.get(unit)) {
                        Some(b) => crate::models::fingerprint(b),
                        None => Err("Studio sent no serialization of it".into()),
                    };
                    reads.insert(
                        path.clone(),
                        deliver::ModelRead {
                            found: r["found"] == true,
                            stamp: s("stamp"),
                            class: s("class").unwrap_or_default(),
                            fnv: s("fp").unwrap_or_default(),
                            fp,
                            error: s("error").or_else(|| (r["found"].is_null() && r["error"].is_null()).then(|| "the plugin's answer says nothing".into())),
                        },
                    );
                }
                return Ok(reads);
            }
            Some(j) if j.state == JobState::Failed => {
                let why = j.error.clone().unwrap_or_default();
                return Err(retry(format!("gate's read of {} model(s) in Studio failed ({why}); push again", paths.len())));
            }
            _ => {}
        }
        drop(g);
        if Instant::now() > deadline {
            return Err(retry(format!("Studio didn't answer gate's read of {} model(s) in time; push again (the read goes on in Studio, and the next push waits on it)", paths.len())));
        }
    }
}

/// Layer 3 for a land's push: the stamp it writes, and (unless `--force`) the `GateLand` values
/// on the place's scripts that aren't the landing branch's history. Runs git (one fetch at most),
/// so never with the Gate lock held.
fn land_provenance(snap: &PushSnapshot, target: &Route, l: &LandPush) -> deliver::Provenance {
    let values: BTreeSet<String> = if l.check { snap.place.scripts.values().filter_map(|s| s.land.clone()).collect() } else { BTreeSet::new() };
    let dir = target.project.parent().unwrap_or(Path::new("."));
    let who = |id: &str, sha: &str| {
        let raw = snap.attrs.get(&crate::record::landed_attr(id))?;
        let rec = crate::record::parse_record(Some(raw)).ok()??;
        (rec.sha.eq_ignore_ascii_case(sha)).then(|| rec.who())
    };
    let mut p = crate::land::provenance(dir, &l.repo_id, &l.branch, &l.sha, &values, &who);
    p.prev_roots = l.prev_roots.clone();
    p.prev_mounts = l.prev_mounts.clone();
    p
}

/// A dry run's report; a land's says `wholeRefused` when the real land would refuse whole.
fn land_dry_report(route: &Route, plan: &deliver::PlanOut, land: Option<&LandPush>) -> Value {
    let mut v = dry_report(route, plan);
    if plan.refuses_land() && land.is_some_and(|l| !l.partial) {
        v["wholeRefused"] = json!(true);
        v["provenanceRefused"] = json!(plan.provenance);
    }
    v
}

/// A land's push that Layer 3 refuses whole: nothing queued, the refusals listed.
fn whole_refusal(route: &Route, plan: &deliver::PlanOut) -> Value {
    let mut v = dry_report(route, plan);
    v["dryRun"] = json!(false);
    v["state"] = json!("refused");
    // nothing was written, so nothing was taken over
    v["taken"] = json!([]);
    v["wholeRefused"] = json!(true);
    v["provenanceRefused"] = json!(plan.provenance);
    v
}

/// Where a test place's pushes keep base texts: a temporary folder `forget_copy` deletes.
/// `serve` ([`Gate::serve_no`]) keeps two serves in one process (gate's tests), each with a
/// `test-1`, out of each other's.
fn test_objects(serve: u64, id: &str) -> PathBuf {
    std::env::temp_dir().join(format!("gate-test-objects-{}-{serve}-{id}", std::process::id()))
}

/// The answer to a `dryRun` push: the job report's shape, plus `plan`, with nothing queued.
fn dry_report(route: &Route, plan: &deliver::PlanOut) -> Value {
    let ops: Vec<Value> = plan
        .ops
        .iter()
        .map(|o| match o {
            Op::Swap { from, class, .. } => json!({"op": "swap", "path": op_path(o), "from": from, "to": class}),
            Op::Props { set, unset, .. } => {
                let keys: Vec<&String> = set.iter().map(|p| &p.key).chain(unset.iter().map(|p| &p.key)).collect();
                json!({"op": "props", "path": op_path(o), "keys": keys})
            }
            Op::Model { path, expect, .. } => json!({"op": "model", "path": op_path(o), "file": plan.op_files.get(path), "replace": expect.is_some()}),
            Op::Table { path, entries, .. } => {
                json!({"op": "table", "path": op_path(o), "file": plan.op_files.get(path), "entries": entries.as_array().map_or(0, Vec::len)})
            }
            _ => json!({"op": op_kind(o), "path": op_path(o)}),
        })
        .collect();
    json!({
        "dryRun": true, "job": null, "state": "planned", "placeId": route.target.place(),
        "target": route.target.to_string(), "copy": route.target.copy(),
        "ops": plan.ops.len(), "plan": ops, "applied": 0, "failed": [], "warnings": [], "modelReads": plan.model_reads, "refused": plan.refused, "kept": plan.kept, "pendingRoots": plan.pending_roots,
        "unchanged": plan.unchanged, "merged": plan.merged, "skipped": plan.skipped, "taken": plan.taken, "error": null, "project": route.project, "late": false,
    })
}

/// `POST /gate/push` for a shared Gate: route and plan without the lock, then install the job
/// only if nothing changed meanwhile.
pub fn push(gate: &Mutex<Gate>, body: &[u8]) -> (u16, Value) {
    let (code, v) = push_planned(gate, body);
    // A refusal is news; a `retry` is a wait the caller is already handling.
    if code != 200 && v["retry"] != true {
        let why = v["error"].as_str().unwrap_or("refused");
        let project = serde_json::from_slice::<Value>(body).ok().and_then(|b| b["project"].as_str().map(String::from)).unwrap_or_default();
        let project = Path::new(&project);
        let name = match (project.parent().and_then(Path::file_name), project.file_name()) {
            (Some(d), Some(f)) => format!(" from {}/{}", d.to_string_lossy(), f.to_string_lossy()),
            _ => String::new(),
        };
        gate.lock().unwrap().events().warn(format!("push{name} refused: {why}"));
    }
    (code, v)
}

fn push_planned(gate: &Mutex<Gate>, body: &[u8]) -> (u16, Value) {
    let req = match push_request(body) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let view = gate.lock().unwrap().push_view(req.copy.as_deref());
    let target = match pick_route(&view, &req) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let mut snap = match gate.lock().unwrap().push_snapshot(&target.target, req.dry_run, req.gate.as_deref()) {
        Ok(s) => s,
        Err(e) => return e,
    };
    snap.by = req.by.clone();
    let loaded = match load_push(&snap, &target, req.land.as_ref()) {
        Ok(l) => l,
        Err(e) => return e,
    };
    // models that may change are read in Studio first, so a refusal is planned (design 4.4)
    let wanted = deliver::model_reads(&loaded.desired, &snap.place, req.opts);
    let reads = if wanted.is_empty() {
        deliver::ModelReads::new()
    } else {
        match read_models(gate, &snap, &wanted) {
            Ok(r) => r,
            Err(e) => return e,
        }
    };
    let plan = plan_loaded(&loaded, &snap, &target, req.opts, req.dry_run, &reads);
    if req.dry_run {
        return (200, land_dry_report(&target, &plan, req.land.as_ref()));
    }
    if plan.refuses_land() && req.land.as_ref().is_some_and(|l| !l.partial) {
        let n = plan.refused.len();
        gate.lock().unwrap().events().warn(format!("land into {} refused whole: {n} refusal(s), nothing written", target.target));
        return (200, whole_refusal(&target, &plan));
    }
    gate.lock().unwrap().install(&snap, target, plan)
}

fn pick_route(view: &PushView, req: &PushRequest) -> Result<Route, (u16, Value)> {
    match &req.copy {
        Some(id) => route_copy(view, &req.project, id),
        None => {
            let dest = route(view, &req.project, req.place)?;
            // Another worktree can lack the policy of the project serving this place.
            // Check both, including requests from older CLIs, before any Studio job.
            let place = dest.target.place().expect("shared route");
            let served = view.served.iter().filter(|s| s.places.contains(&place) && s.project != dest.project);
            for path in std::iter::once(&dest.project).chain(served.map(|s| &s.project)) {
                let policy = crate::project::DeliveryPolicy::read(path).map_err(|e| refuse(400, e))?;
                let check = match &req.land {
                    Some(l) => policy.check_land(&l.branch, l.integration_owner),
                    None => policy.check_shared(None),
                };
                if let Err(error) = check {
                    return Err((409, json!({"error": error, "deliveryPolicy": true})));
                }
            }
            Ok(dest)
        }
    }
}

/// A query value, percent-decoded (Roblox's UrlEncode escapes even `-`).
pub fn query(url: &str, key: &str) -> Option<String> {
    let raw = url.split_once('?')?.1.split('&').find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))?;
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

pub struct Gate {
    pub mirror: Option<Mirror>,
    /// The projects this serve delivers, each bound to its places.
    pub projects: Vec<Served>,
    /// Push `refs/gate/bases` to origin after each push (`--share-bases`).
    pub share_bases: bool,
    /// This serve's number within the process (names its test places' temporary folders).
    serve_no: u64,
    /// The push in flight (queued or sent) per target.
    jobs: BTreeMap<Target, Job>,
    /// Copies a `gate copy refresh` is restarting: no job may start in them until it ends
    /// ([`Gate::begin_refresh`]).
    refreshing: BTreeSet<String>,
    /// Copies a reclaim round is stopping (`GateReclaim`): no job may start in them until the
    /// round's mark comes off.
    reclaiming: BTreeSet<String>,
    /// Copies reclaim's world check kept running (unpulled world, or it couldn't tell), with the
    /// verdict and when it ages out: `claim` passes them over until then, a world job into the
    /// copy that writes, or a new Studio for it.
    reclaim_kept: BTreeMap<String, (String, Instant)>,
    /// Copies reclaim's world check last found clean: the Studio launch (`seq`) and when the
    /// check began. A copy that plays then reuses it while no world job or edit came since.
    reclaim_clean: BTreeMap<String, (u64, Instant)>,
    /// Copies world jobs ran in since serve started: one whose project serve can't find is
    /// judged `world unknown` by reclaim, not clean.
    world_worked: BTreeSet<String>,
    /// Finished jobs by id, the last `HISTORY` of them.
    history: BTreeMap<u64, Job>,
    next_job: u64,
    /// Pushes installed per target.
    landed: BTreeMap<Target, u64>,
    /// Places this gate serves. Empty means any (mirror-only serves without --place).
    pub places: Vec<u64>,
    pub quiet: Duration,
    pub max_wait: Duration,
    /// The world mirror (W9) serializes a unit only after it has been quiet this long (twice
    /// `quiet`: serializing freezes the person's Studio briefly, D13 (a)).
    pub world_quiet: Duration,
    pub push: bool,
    /// Mirror branches committed since the last `git push`.
    push_owed: BTreeSet<String>,
    /// One session per target (a place, or a copy).
    pub sessions: BTreeMap<Target, Session>,
    /// Mirror stats per place (copies have no mirror).
    stats: BTreeMap<u64, PlaceStats>,
    /// The most recent mirror error of any place (cleared by the next good commit).
    pub last_error: Option<String>,
    pub commits: u64,
    sessions_started: u64,
    /// The copy supervisor (hidden Studios), when this serve runs copies.
    pub studios: Option<Arc<crate::studios::Studios>>,
    /// Why this serve runs no copies (another serve does); copy routes answer 409 with it.
    pub copies_elsewhere: Option<String>,
    /// Copies whose plugin just finished its first upload: (id, project) to push into them.
    /// `serve` takes them and pushes outside the lock.
    first_pushes: Vec<(String, PathBuf)>,
    /// `gate test` runs (see `testrun`).
    pub tests: Arc<crate::testrun::Runs>,
    /// The `test` op waiting for each test copy's plugin (sent once, by `outbox`).
    test_ops: BTreeMap<String, Value>,
    /// Copies a `gate test --copy` runs in now, with the run's id: nothing else starts in them.
    copy_tests: BTreeMap<String, String>,
    /// Copies a `gate world` command is working in (its jobs' `hold`, and when its last job was
    /// queued): no `gate test --copy` starts in them until it releases them or [`WORLD_HOLD`]
    /// passes.
    world_holds: BTreeMap<String, (String, Instant)>,
    /// The event log when no `studios` holds one (see [`Gate::events`]).
    own_events: Arc<crate::events::Events>,
    /// The last refusal logged per place or copy: a plugin retrying every 5 s logs it once.
    refusals: BTreeMap<String, String>,
    /// Places a project-less serve was given (`--place`), kept to recompute `places`.
    extra_places: Vec<u64>,
    /// Started with nothing naming places (mirror only): any place, even after a project add.
    any_place: bool,
    /// `--place` pins of a served project (only a serve's one `--project` has them), by file.
    pub pins: BTreeMap<PathBuf, Vec<u64>>,
    /// Saved projects this serve couldn't load at start (missing, broken, clashing): kept in the
    /// saved state so one bad restart doesn't forget them; `gate serve remove` drops one.
    pub unloaded: Vec<SavedProject>,
    /// Projects served only because serve ran where `default.project.json` is (no `--project`):
    /// served, never saved (so one serve started in a worktree doesn't stick), unless the saved
    /// state already listed it or `gate serve add` names it.
    pub transient: Vec<PathBuf>,
    /// Where serve saves its projects and mirror for the next plain `gate serve`
    /// (`~/.gate/serve-<port>.json`); None: not saved (tests, a serve that doesn't own copies).
    pub state_file: Option<PathBuf>,
}

/// What `~/.gate/serve-<port>.json` holds: the projects (with their `--place` pins) and mirror
/// of the last serve on that port, which a plain `gate serve` there starts with.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ServeState {
    #[serde(default)]
    pub projects: Vec<SavedProject>,
    #[serde(default)]
    pub mirror: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavedProject {
    pub project: PathBuf,
    /// `--place` pins only; the rest comes from the file's `servePlaceIds` at each start.
    #[serde(default)]
    pub places: Vec<u64>,
}

/// `~/.gate/serve-<port>.json`.
pub fn serve_state_file(home: &Path, port: u16) -> PathBuf {
    home.join(format!("serve-{port}.json"))
}

/// The saved serve state; empty when there is none or it can't be read (said on stderr).
pub fn load_serve_state(file: &Path) -> ServeState {
    match std::fs::read(file) {
        Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
            eprintln!("gate: {} isn't valid ({e}); starting without the projects it saved", file.display());
            ServeState::default()
        }),
        Err(_) => ServeState::default(),
    }
}

/// Loads and checks one project for serving: it parses, and its `servePlaceIds` plus `pins`
/// name at least one place. The path comes back canonical.
pub fn served_project(p: &Path, pins: &[u64]) -> Result<Served, String> {
    if !p.is_file() {
        return Err(format!("project file {} doesn't exist. Give the path of a project file (default.project.json)", p.display()));
    }
    crate::project::load(p)?;
    let mut places = crate::project::serve_place_ids(p)?;
    places.extend(pins);
    places.sort_unstable();
    places.dedup();
    if places.is_empty() {
        return Err(format!(
            "{} has no servePlaceIds, so a push could land in whatever place is open. Add \"servePlaceIds\": [<placeId>] to it, or pass --place <placeId>",
            p.display()
        ));
    }
    Ok(Served { project: canonical(p).unwrap_or_else(|_| p.to_path_buf()), places })
}

/// A place `s` would take that another of `served` already serves (the same project file is
/// not "another": adding it again re-reads its places).
pub fn place_clash(served: &[Served], s: &Served) -> Option<String> {
    served.iter().filter(|o| !same_file(&o.project, &s.project)).find_map(|o| {
        s.places.iter().find(|x| o.places.contains(x)).map(|dup| {
            format!("place {dup} is in both {} and {}; each place is served by one project", o.project.display(), s.project.display())
        })
    })
}

/// Whether two project paths name the same file, by spelling (the file may be gone): compared
/// after [`lexical_abs`], ignoring case.
pub fn same_file(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| lexical_abs(p, Path::new("")).to_string_lossy().into_owned();
    norm(a).eq_ignore_ascii_case(&norm(b))
}

/// The `copy` part of a protocol 5 `begin`: the copy's `ServerStorage` marker.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CopyMarker {
    id: String,
    #[serde(default)]
    source_place: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Begin {
    protocol: u64,
    place_id: u64,
    #[serde(default)]
    place_name: String,
    #[serde(default)]
    user_id: Option<u64>,
    #[serde(default)]
    client: String,
    #[serde(default)]
    copy: Option<CopyMarker>,
    /// Protocol 6: the record attributes (an object; an empty one may come as `[]` from Luau).
    #[serde(default)]
    gate_attrs: Option<Value>,
    #[serde(default)]
    features: Vec<String>,
    /// Studio's `version()` (plugin feature `studioVersion`; an older plugin sends none).
    #[serde(default)]
    studio_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scripts {
    session: String,
    #[serde(default)]
    scripts: Vec<ScriptMsg>,
    #[serde(default)]
    removed: Vec<Id>,
    #[serde(default)]
    folders: Vec<FolderMsg>,
    /// Services carrying (or no longer carrying) `GateProps` (plugin feature `serviceProps`).
    #[serde(default)]
    services: Vec<crate::layout::ServiceMsg>,
    #[serde(default)]
    claims: Option<Vec<Value>>,
    #[serde(default)]
    initial_done: bool,
    /// Protocol 6: the record attributes (an object; an empty one may come as `[]` from Luau).
    #[serde(default)]
    gate_attrs: Option<Value>,
    /// What the plugin saw happen in Studio since its last post (copies; optional).
    #[serde(default)]
    activity: Option<Activity>,
    /// The world mirror's units the plugin saw change since its last post (plugin feature
    /// `worldMirror`; only while serve hands it the units, the mirror being on).
    #[serde(default)]
    world_dirty: Vec<String>,
}

/// The record attributes a plugin reported, as text; anything else is dropped.
fn record_attrs(raw: Option<Value>) -> BTreeMap<String, String> {
    let Some(Value::Object(map)) = raw else { return BTreeMap::new() };
    map.into_iter()
        .filter(|(k, _)| crate::record::is_record_attr(k))
        .map(|(k, v)| (k, v.as_str().map(String::from).unwrap_or_else(|| v.to_string())))
        .collect()
}

/// The `activity` of a `scripts` post: whether Studio is in a play session now
/// (`StudioTestService.EditModeActive` is false; absent when the plugin couldn't read it), and
/// how many edits it saw since its last successful post (Studio's undo recordings, undo/redo,
/// instances added or removed under the mirrored services).
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Activity {
    #[serde(default)]
    playing: Option<bool>,
    #[serde(default)]
    edits: u64,
}

/// `lastActivity` for a play report in a copy's `scripts` post (the edit DataModel's plugin).
pub const PLAY_FROM_EDIT: &str = "play (edit plugin)";

/// How long a session counts as live after its last request (the plugin sends at least every 10 s).
const LIVE: Duration = Duration::from_secs(30);

/// Seconds a session stays live, when a test set it (0: `LIVE`). Tests run many serves at once,
/// each committing its mirror under its own lock, and a busy PC can leave a fake plugin's
/// session idle past `LIVE` between two requests of one test.
static LIVE_OVERRIDE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// For tests: how long a session stays live after its last request, for every serve in this process.
pub fn set_session_live(d: Duration) {
    LIVE_OVERRIDE.store(d.as_secs().max(1), Ordering::Relaxed);
}

fn session_live() -> Duration {
    match LIVE_OVERRIDE.load(Ordering::Relaxed) {
        0 => crate::patience(LIVE),
        s => Duration::from_secs(s),
    }
}

/// "A.B" covers "A.B" and "A.B.C" (segment-wise, as Coord does).
pub fn covers(claim: &str, path: &str) -> bool {
    claim == path || (path.len() > claim.len() && path.starts_with(claim) && path.as_bytes()[claim.len()] == b'.')
}

/// Why a job can't start in copy `id` while a reclaim round holds it (its world check, or its
/// stop).
fn reclaiming_words(id: &str) -> String {
    format!("copy {id} is being checked by a reclaim (idle while others waited); this request counts as use, so it stays up unless its stop had begun: run it again in a moment (if it went down, gate studio up {id} --wait starts it again)")
}

/// The project a copy's first push delivers: the one `gate copy new` recorded, else
/// `<worktree>/default.project.json` when it exists.
fn copy_project(c: &crate::copies::CopyEntry) -> Option<PathBuf> {
    c.project
        .clone()
        .filter(|p| p.is_file())
        .or_else(|| c.worktree.as_ref().map(|w| w.join("default.project.json")).filter(|p| p.is_file()))
}

impl Gate {
    /// `projects` are the served projects with their places; `extra_places` adds places a
    /// project-less (mirror-only) serve accepts. No places at all means any place.
    pub fn new(mirror: Option<Mirror>, projects: Vec<Served>, extra_places: Vec<u64>, quiet: Duration, push: bool) -> Self {
        let extra = extra_places.clone();
        let mut places: Vec<u64> = projects.iter().flat_map(|p| p.places.iter().copied()).chain(extra_places).collect();
        places.sort_unstable();
        places.dedup();
        let any_place = places.is_empty();
        Self {
            mirror,
            projects,
            share_bases: false,
            serve_no: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            jobs: BTreeMap::new(),
            refreshing: BTreeSet::new(),
            reclaiming: BTreeSet::new(),
            reclaim_kept: BTreeMap::new(),
            reclaim_clean: BTreeMap::new(),
            world_worked: BTreeSet::new(),
            history: BTreeMap::new(),
            next_job: 0,
            landed: BTreeMap::new(),
            places,
            quiet,
            max_wait: (quiet * 4).max(Duration::from_secs(1)),
            world_quiet: quiet * 2,
            push,
            push_owed: BTreeSet::new(),
            sessions: BTreeMap::new(),
            stats: BTreeMap::new(),
            last_error: None,
            commits: 0,
            sessions_started: 0,
            studios: None,
            copies_elsewhere: None,
            first_pushes: vec![],
            tests: Arc::new(crate::testrun::Runs::default()),
            test_ops: BTreeMap::new(),
            copy_tests: BTreeMap::new(),
            world_holds: BTreeMap::new(),
            own_events: Arc::default(),
            refusals: BTreeMap::new(),
            any_place,
            extra_places: extra,
            pins: BTreeMap::new(),
            unloaded: vec![],
            transient: vec![],
            state_file: None,
        }
    }

    /// Recomputes `places` from the projects (after an add or remove). A serve that started
    /// with nothing naming places keeps serving any place.
    fn recompute_places(&mut self) {
        if self.any_place {
            return;
        }
        let mut places: Vec<u64> = self.projects.iter().flat_map(|p| p.places.iter().copied()).chain(self.extra_places.iter().copied()).collect();
        places.sort_unstable();
        places.dedup();
        self.places = places;
    }

    /// What `serve-<port>.json` should hold now.
    pub fn serve_state(&self) -> ServeState {
        ServeState {
            projects: self
                .projects
                .iter()
                .filter(|s| !self.transient.iter().any(|t| same_file(t, &s.project)))
                .map(|s| SavedProject { project: s.project.clone(), places: self.pins.get(&s.project).cloned().unwrap_or_default() })
                .chain(self.unloaded.iter().filter(|u| !self.projects.iter().any(|s| same_file(&s.project, &u.project))).cloned())
                .collect(),
            mirror: self.mirror.as_ref().map(|m| m.dir.clone()),
        }
    }

    /// Saves [`Gate::serve_state`] to `state_file`, when there is one.
    pub fn save_state(&self) -> Result<(), String> {
        let Some(f) = &self.state_file else { return Ok(()) };
        let bytes = serde_json::to_vec_pretty(&self.serve_state()).map_err(|e| e.to_string())?;
        crate::copies::write_atomic(f, &bytes)
    }

    fn projects_json(&self) -> Value {
        json!({"projects": self.projects, "places": self.places, "anyPlace": self.any_place, "unloaded": self.unloaded,
               "saved": self.state_file.as_ref().map(|f| crate::copies::display_path(f))})
    }

    /// Serves `s` from now on (checked by [`served_project`] outside the lock), or, when that
    /// project file is served already, takes its places afresh. 409 on a place clash.
    pub fn add_project(&mut self, s: Served, pins: Vec<u64>) -> (u16, Value) {
        if let Some(e) = place_clash(&self.projects, &s) {
            return (409, json!({"error": format!("{e}. To move the place to this project, gate serve remove the other one first, then add this one; or take the place out of one project's servePlaceIds")}));
        }
        self.transient.retain(|t| !same_file(t, &s.project));
        let again = self.projects.iter().position(|o| same_file(&o.project, &s.project));
        let dropped: Vec<u64> = again.map(|i| self.projects[i].places.iter().copied().filter(|x| !s.places.contains(x)).collect()).unwrap_or_default();
        match again {
            Some(i) => self.projects[i] = s.clone(),
            None => self.projects.push(s.clone()),
        }
        if pins.is_empty() {
            self.pins.remove(&s.project);
        } else {
            self.pins.insert(s.project.clone(), pins);
        }
        self.recompute_places();
        self.end_unserved_sessions(&dropped);
        self.refresh_world_mirror();
        let what = if again.is_some() { "places updated" } else { "added" };
        self.events().info(format!("project {} {what}: places {:?}", s.project.display(), s.places));
        let mut v = self.projects_json();
        v["added"] = json!(s);
        v["again"] = json!(again.is_some());
        if let Err(e) = self.save_state() {
            v["warnings"] = json!([format!("serves it now, but couldn't save it for the next serve: {e}")]);
        }
        (200, v)
    }

    /// The `--place` pins `project` is served with now (none when it isn't served): a re-add
    /// without `--place` keeps them.
    pub fn pins_for(&self, project: &Path) -> Vec<u64> {
        self.pins.iter().find(|(p, _)| same_file(p, project)).map(|(_, v)| v.clone()).unwrap_or_default()
    }

    /// Restricts serve to the places its projects name, even when none loaded: a serve whose
    /// saved state named projects is never a mirror-only "any place" serve.
    pub fn places_named(&mut self) {
        self.any_place = false;
        self.recompute_places();
    }

    /// Stops serving `project`: its places' live sessions end (their Studios are refused at
    /// their next `begin`). 404 when it isn't served.
    pub fn remove_project(&mut self, project: &Path) -> (u16, Value) {
        let abs = canonical(project).unwrap_or_else(|_| project.to_path_buf());
        let unloaded = self.unloaded.len();
        self.unloaded.retain(|u| !same_file(&u.project, &abs) && !same_file(&u.project, project));
        if self.unloaded.len() < unloaded && !self.projects.iter().any(|o| same_file(&o.project, &abs) || same_file(&o.project, project)) {
            let mut v = self.projects_json();
            v["removed"] = json!({"project": abs, "places": []});
            if let Err(e) = self.save_state() {
                v["warnings"] = json!([format!("forgot it, but couldn't save that for the next serve: {e}")]);
            }
            return (200, v);
        }
        let Some(i) = self.projects.iter().position(|o| same_file(&o.project, &abs) || same_file(&o.project, project)) else {
            let list: Vec<String> = self.projects.iter().map(|s| s.project.display().to_string()).collect();
            let kept: Vec<String> = self.unloaded.iter().map(|u| u.project.display().to_string()).collect();
            return (
                404,
                json!({"error": format!("{} isn't served (served: {list:?}; saved but not loaded: {kept:?}). Give the path as one of those lists spells it", abs.display())}),
            );
        };
        let gone = self.projects.remove(i);
        self.pins.remove(&gone.project);
        self.transient.retain(|t| !same_file(t, &gone.project));
        self.recompute_places();
        self.end_unserved_sessions(&gone.places);
        self.refresh_world_mirror();
        self.events().info(format!("project {} removed: places {:?} no longer served", gone.project.display(), gone.places));
        let mut v = self.projects_json();
        v["removed"] = json!(gone);
        if let Err(e) = self.save_state() {
            v["warnings"] = json!([format!("stopped serving it, but couldn't save that for the next serve: {e}")]);
        }
        (200, v)
    }

    /// Ends the sessions of `places` this serve no longer serves (a project removed, or a
    /// project's `servePlaceIds` lost them): their plugins begin again and are refused.
    fn end_unserved_sessions(&mut self, places: &[u64]) {
        if self.any_place {
            return;
        }
        for p in places {
            if !self.places.contains(p) {
                self.sessions.remove(&Target::Place(*p));
            }
        }
    }

    /// Whether the world mirror is on for `place`: serve has a mirror repo and a served project
    /// bound to the place switches it on (`gate.worldMirror`, `crate::world::mirror::switched_on`).
    fn world_mirror_on(&self, place: u64) -> bool {
        self.mirror.is_some() && self.projects.iter().filter(|p| p.places.contains(&place)).any(|p| crate::world::mirror::switched_on(&p.project))
    }

    /// Reads every connected place's world mirror switch again (projects were added or removed).
    fn refresh_world_mirror(&mut self) {
        let targets: Vec<Target> = self.sessions.keys().filter(|t| t.place().is_some()).cloned().collect();
        for t in targets {
            let on = self.world_mirror_on(t.place().unwrap());
            let s = self.sessions.get_mut(&t).unwrap();
            if s.world_mirror != on {
                s.world_mirror = on;
                if !on {
                    s.world_dirty.clear();
                    s.world_seen.clear();
                }
                self.note_world_mirror(&t);
            }
        }
    }

    /// The world mirror is on for `target` but its plugin can't take part: one warning, and the
    /// note `gate status` shows. Nothing is queued in that Studio.
    fn note_world_mirror(&mut self, target: &Target) {
        let Some(s) = self.sessions.get(target) else { return };
        let Some(place) = target.place() else { return };
        let old = world_mirror_lacks(s).filter(|_| s.world_mirror);
        let what = label(s);
        let st = self.stats.entry(place).or_default();
        st.world_notes.retain(|n| !n.contains(WORLD_MIRROR_OLD));
        if let Some(f) = old {
            let note = format!("the world mirror is on for {what}, but {WORLD_MIRROR_OLD} (it lacks the plugin feature {f}), so nothing of the world is mirrored there: run `gate plugin install` on that PC and restart its Studio");
            st.world_notes.push(note.clone());
            self.events().warn_once(note);
        }
    }

    /// The world mirror's turn in `tick` (W9): for each place it is on for, queues one read of
    /// the landed units that have been quiet for `world_quiet`, while the place's push slot is
    /// free and no land lease is held. Every unit is read once per session too (after a quiet
    /// spell): the branch may lack it, or an edit made while nobody watched.
    fn mirror_tick(&mut self) {
        if self.mirror.is_none() {
            return;
        }
        let now_unix = unix(SystemTime::now());
        let targets: Vec<Target> = self
            .sessions
            .values()
            .filter(|s| s.world_mirror && s.initial_done && s.live() && s.target.place().is_some() && world_mirror_lacks(s).is_none())
            .map(|s| s.target.clone())
            .collect();
        let mut queue = vec![];
        for target in targets {
            let place = target.place().unwrap();
            let s = self.sessions.get_mut(&target).unwrap();
            let (units, notes) = crate::world::mirror::units_of(&s.gate_attrs);
            let st = self.stats.entry(place).or_default();
            st.world_notes.retain(|n| n.contains(WORLD_MIRROR_OLD));
            st.world_notes.extend(notes);
            if self.jobs.contains_key(&target) || crate::world::mirror::lease_held(&s.gate_attrs, now_unix) {
                continue;
            }
            for u in &units {
                if s.world_seen.insert(u.id.clone()) {
                    s.world_dirty.entry(u.id.clone()).or_insert_with(Instant::now);
                }
            }
            if Instant::now() < s.world_next {
                continue;
            }
            let mut due: Vec<crate::world::mirror::MirrorUnit> = units
                .into_iter()
                .filter(|u| !s.world_held.contains_key(&u.id) && s.world_dirty.get(&u.id).is_some_and(|t| t.elapsed() >= self.world_quiet))
                .collect();
            if due.is_empty() {
                continue;
            }
            // the longest waiting first: one that can't be read never holds up the rest
            due.sort_by_key(|u| s.world_dirty.get(&u.id).copied());
            due.truncate(s.world_batch);
            for u in &due {
                s.world_dirty.remove(&u.id);
            }
            queue.push((target, due, s.gate_attrs.clone()));
        }
        for (target, units, attrs) in queue {
            let spec_units: Vec<Value> = units.iter().map(|u| json!({"id": u.id, "path": u.path})).collect();
            let live = json!({"budget": crate::world::live::BUDGET.json(), "mirror": true});
            let spec = json!({"kind": "read", "units": spec_units, "shared": true, "live": live});
            self.next_job += 1;
            let work = WorldWork {
                kind: "read".into(),
                models: false,
                spec,
                bases: BTreeMap::new(),
                code: BTreeMap::new(),
                outgoing: BTreeMap::new(),
                incoming: BTreeMap::new(),
                parts: BTreeMap::new(),
                mirror: Some(Box::new(MirrorRead { units, attrs })),
                check: false,
            };
            let job = Job::world_only(self.next_job, target.clone(), work);
            self.jobs.insert(target, job);
        }
    }

    /// A world mirror read went wrong as a whole (Studio gone, timed out): its units wait for the
    /// next quiet spell again. After a timeout (`slow`) the next read takes half as many; a unit
    /// that ran out of time alone is held until the plugin reports it changed again.
    fn mirror_lost(&mut self, j: &Job, why: &str, slow: bool) {
        let Some(mr) = j.world.as_ref().and_then(|w| w.mirror.as_ref()) else { return };
        let mut held = None;
        if let Some(s) = self.sessions.get_mut(&j.target) {
            // (changed while the read ran: it is tried again, held or not)
            let changed = mr.units.iter().any(|u| s.world_dirty.contains_key(&u.id));
            for u in &mr.units {
                s.world_dirty.entry(u.id.clone()).or_insert_with(Instant::now);
            }
            s.world_next = Instant::now() + self.world_quiet.min(MIRROR_PAUSE);
            if slow {
                s.world_batch = (mr.units.len() / 2).max(1);
                if let ([u], Some(place), false) = (&mr.units[..], j.target.place(), changed) {
                    let why = "its read didn't finish in time".to_string();
                    s.world_dirty.remove(&u.id);
                    s.world_held.insert(u.id.clone(), (why.clone(), false));
                    held = Some((place, u.id.clone(), why));
                }
            }
        }
        if let Some((place, id, why)) = held {
            let e = self.stats.entry(place).or_default().world.entry(id).or_default();
            e.state = "failed".into();
            e.why = Some(why);
        }
        self.events().warn_once(format!("world mirror read in {} didn't finish ({why}); it is tried again after the next quiet spell", j.target));
    }

    /// The plugin answered a world mirror read: commit what a land wrote (tagged) and what people
    /// changed, each unit's bytes verbatim in `world/units/<id>.rbxm` on `studio/<placeId>`.
    fn mirror_done(&mut self, mut j: Job) {
        let Target::Place(place) = j.target.clone() else { return };
        let Some(mut w) = j.world.take() else { return };
        let Some(mr) = w.mirror.take() else { return };
        // the session that asked is gone, or the mirror was switched off meanwhile: nothing is kept
        let Some(s) = self.sessions.get_mut(&j.target).filter(|s| s.world_mirror) else { return };
        let label = label(s);
        s.world_next = Instant::now() + self.world_quiet.min(MIRROR_PAUSE);
        let redirty = |s: &mut Session, ids: &mut dyn Iterator<Item = &String>| {
            for id in ids {
                s.world_dirty.entry(id.clone()).or_insert_with(Instant::now);
            }
        };
        // holds a unit until the plugin reports it changed; one it reported while this read ran
        // (the mark is back already) has changed since the plugin looked, so it is read again
        // instead. `sticky`: for the session, whatever changes
        let hold = |s: &mut Session, id: &String, why: &str, sticky: bool| {
            if sticky || !s.world_dirty.contains_key(id) {
                s.world_held.insert(id.clone(), (why.to_string(), sticky));
            }
        };
        // a land ran beside the read (its record or lease moved meanwhile): the bytes may be half
        // of its writes, so they wait for the next quiet spell
        if s.gate_attrs != mr.attrs || crate::world::mirror::lease_held(&s.gate_attrs, unix(SystemTime::now())) {
            redirty(s, &mut mr.units.iter().map(|u| &u.id));
            return;
        }
        let mut land: Vec<MirrorRow> = vec![];
        let mut live: Vec<MirrorRow> = vec![];
        let mut warn = vec![];
        let mut st_updates: Vec<(String, WorldStats)> = vec![];
        for u in &mr.units {
            let r = j.results.iter().find(|r| r["unit"] == u.id.as_str());
            if r.is_some_and(|r| r["leased"] == true) {
                redirty(s, &mut std::iter::once(&u.id));
                continue;
            }
            let blob = w.incoming.remove(&u.id);
            let got = crate::world::live::decode_with(r, &u.id, || blob.ok_or_else(|| format!("the plugin uploaded no bytes for {}", u.id)));
            use crate::world::live::LiveUnit;
            match got {
                // the bytes lack a mesh or image made there and never uploaded: the branch keeps
                // its file until the unit changes again (the upload's swap is such a change)
                LiveUnit::Found(f) if !f.unuploaded.is_empty() => {
                    let why = format!("holds meshes or images made in that Studio that aren't uploaded ({}): the file would have them empty", crate::world::cli::unuploaded_list(&f.unuploaded));
                    hold(s, &u.id, &why, false);
                    warn.push(format!("world mirror: unit {} {why}; left as the branch has it until it changes again", u.id));
                    st_updates.push((u.id.clone(), WorldStats { state: "held".into(), why: Some(why), ..Default::default() }));
                }
                LiveUnit::Found(f) => {
                    let by = crate::world::mirror::landed_as(u, &f.tree);
                    let kept = by.iter().flat_map(|b| b.live.iter().cloned()).collect();
                    let row = MirrorRow { id: u.id.clone(), bytes: f.bytes, fp: f.tree.fingerprint(), kept, by: by.iter().map(|b| format!("{} {}", b.repo, b.sha)).collect(), sure: crate::world::mirror::knows_lands(u) };
                    if by.is_empty() { &mut live } else { &mut land }.push(row);
                }
                LiveUnit::Missing { why, .. } => {
                    let why = format!("not in the place at {}{}", u.path, why.map(|w| format!(" ({w})")).unwrap_or_default());
                    hold(s, &u.id, &why, false);
                    warn.push(format!("world mirror: unit {} is {why}; left as the branch has it", u.id));
                    st_updates.push((u.id.clone(), WorldStats { state: "held".into(), why: Some(why), ..Default::default() }));
                }
                LiveUnit::OverBudget { what, count, limit, .. } => {
                    let sticky = what == "bytes";
                    let why = format!("over the freeze budget ({count} {what}, limit {limit}){}", if sticky { ": not read again until its Studio reconnects" } else { "" });
                    hold(s, &u.id, &why, sticky);
                    warn.push(format!("world mirror: unit {} is {why}; the mirror leaves it out", u.id));
                    st_updates.push((u.id.clone(), WorldStats { state: "held".into(), why: Some(why), ..Default::default() }));
                }
                LiveUnit::Failed { error, .. } => {
                    hold(s, &u.id, &error, false);
                    warn.push(format!("world mirror: reading unit {} failed: {error}", u.id));
                    st_updates.push((u.id.clone(), WorldStats { state: "failed".into(), why: Some(error), ..Default::default() }));
                }
            }
        }
        // (one line and one update per unit above; nothing to say of one that is read again)
        let (st_updates, warn): (Vec<_>, Vec<_>) = st_updates.into_iter().zip(warn).filter(|((id, _), _)| s.world_held.contains_key(id)).unzip();
        let place_id = s.place_id;
        for line in warn {
            self.events().warn_once(line);
        }
        let st = self.stats.entry(place).or_default();
        for (id, upd) in st_updates {
            let e = st.world.entry(id).or_default();
            e.state = upd.state;
            e.why = upd.why;
        }
        for (group, land) in [(land, true), (live, false)] {
            if !group.is_empty() {
                self.mirror_commit(place, place_id, &label, group, land);
            }
        }
    }

    /// Writes one group of units (all land-written: `land`, or all live edits) and commits the
    /// ones the branch doesn't have yet, with the lands that wrote those.
    fn mirror_commit(&mut self, place: u64, place_id: u64, label: &str, group: Vec<MirrorRow>, land: bool) {
        let Some(mirror) = &self.mirror else { return };
        let branch = format!("studio/{place}");
        let mut lines = vec![];
        let mut changed: Vec<String> = vec![];
        // the changed units that bring in a person's edit (all of them, but in a land's write)
        let mut edited: Vec<String> = vec![];
        let mut land_by: BTreeSet<String> = BTreeSet::new();
        // what the branch held for each unit written, put back if the commit fails (else the retry
        // would find the file already there and never commit the edit)
        let mut before: Vec<(String, Option<Vec<u8>>)> = vec![];
        let result = mirror.ensure_branch(&branch).and_then(|_| {
            for MirrorRow { id, bytes, kept, by, sure, .. } in &group {
                let old = mirror.world_file(id);
                if old.as_deref().is_some_and(|o| crate::world::mirror::same(o, bytes)) {
                    continue;
                }
                let theirs = if land { crate::world::mirror::kept_edit(kept, old.as_deref(), bytes) } else { *sure || old.is_some() };
                if theirs {
                    edited.push(id.clone());
                }
                lines.extend(crate::world::mirror::change_lines(id, old.as_deref(), bytes, 40));
                changed.push(id.clone());
                land_by.extend(by.iter().cloned());
            }
            if changed.is_empty() {
                return Ok(None);
            }
            let files: Vec<(String, Vec<u8>)> = group.iter().filter(|g| changed.contains(&g.id)).map(|g| (g.id.clone(), g.bytes.clone())).collect();
            let land_by: Vec<String> = land_by.into_iter().collect();
            before = files.iter().map(|(id, _)| (id.clone(), mirror.world_file(id))).collect();
            mirror.write_world(&files)?;
            mirror.commit(&crate::world::mirror::message(label, place_id, &changed, &edited, &land_by, &lines))
        });
        match result {
            Ok(done) => {
                let st = self.stats.entry(place).or_default();
                st.last_error = None;
                for MirrorRow { id, fp, .. } in &group {
                    let e = st.world.entry(id.clone()).or_default();
                    e.fp = Some(fp.clone());
                    e.why = None;
                    e.state = if !changed.contains(id) { "same" } else if land && !edited.contains(id) { "landed" } else { "mirrored" }.into();
                    if let (Some(sha), true) = (&done, changed.contains(id)) {
                        e.commits += 1;
                        e.last_commit = Some(sha.clone());
                    }
                }
                if let Some(sha) = done {
                    self.commits += 1;
                    st.commits += 1;
                    st.last_commit = Some(sha.clone());
                    let short: String = sha.chars().take(7).collect();
                    // D13 (b), Hearth-free: a person's edit to a landed unit is one event line
                    // (and the commit's Gate-Live-Changed trailer); whoever wants a card watches
                    if land {
                        self.events().info(format!("mirror {short}: world units as gate land wrote them in {label}: {}", changed.join(", ")));
                    }
                    let first: Vec<&str> = if land { vec![] } else { changed.iter().filter(|c| !edited.contains(c)).map(String::as_str).collect() };
                    if !first.is_empty() {
                        self.events().info(format!("mirror {short}: world units read for the first time in {label}: {}", first.join(", ")));
                    }
                    if !edited.is_empty() {
                        self.events().info(format!("live-changed {label}: {} (mirror {short})", edited.join(", ")));
                    }
                    if self.push {
                        self.push_owed.insert(branch);
                    }
                }
                self.last_error = None;
            }
            Err(e) => {
                for (id, old) in &before {
                    mirror.restore_world_file(id, old.as_deref());
                }
                if let Some(s) = self.sessions.get_mut(&Target::Place(place)) {
                    for MirrorRow { id, .. } in &group {
                        s.world_dirty.entry(id.clone()).or_insert_with(Instant::now);
                    }
                }
                self.stats.entry(place).or_default().last_error = Some(e.clone());
                self.events().warn_once(format!("world mirror commit for place {place} failed: {e}"));
                self.last_error = Some(e);
            }
        }
    }

    /// Serve's event log (`GET /gate/events`): the copy supervisor's when this serve runs
    /// copies, so its Studio events and the Gate's share one sequence; else the Gate's own.
    pub fn events(&self) -> &crate::events::Events {
        match &self.studios {
            Some(st) => &st.events,
            None => &self.own_events,
        }
    }

    /// Handles one request. Returns the HTTP status and a JSON body.
    pub fn handle(&mut self, method: &str, url: &str, body: &[u8]) -> (u16, Value) {
        let path = url.split('?').next().unwrap_or(url);
        match (method, path) {
            ("GET", "/gate/hello") => (
                200,
                json!({"gate": env!("CARGO_PKG_VERSION"), "protocol": crate::PROTOCOL, "places": self.places, "features": SERVE_FEATURES}),
            ),
            ("GET", "/gate/status") => (200, self.status()),
            ("GET", "/gate/projects") => (200, self.projects_json()),
            ("GET", "/gate/events") => {
                let since = query(url, "since").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                (200, self.events().json_since(since))
            }
            ("POST", "/gate/begin") => match serde_json::from_slice::<Begin>(body) {
                Ok(b) => self.begin(b),
                Err(e) => (400, json!({"error": format!("bad begin: {e}")})),
            },
            ("POST", "/gate/scripts") => match serde_json::from_slice::<Scripts>(body) {
                Ok(s) => self.scripts(s),
                Err(e) => (400, json!({"error": format!("bad scripts: {e}")})),
            },
            // `serve` routes this to `push`, which plans without the lock; this inline path is
            // for callers that own the Gate outright.
            ("POST", "/gate/push") => {
                let req = match push_request(body) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                let target = match pick_route(&self.push_view(req.copy.as_deref()), &req) {
                    Ok(t) => t,
                    Err(e) => return e,
                };
                let snap = match self.push_snapshot(&target.target, req.dry_run, req.gate.as_deref()) {
                    Ok(s) => s,
                    Err(e) => return e,
                };
                match plan_push(&snap, &target, req.opts, req.dry_run, req.land.as_ref()) {
                    Ok(plan) if req.dry_run => (200, land_dry_report(&target, &plan, req.land.as_ref())),
                    Ok(plan) if plan.refuses_land() && req.land.as_ref().is_some_and(|l| !l.partial) => (200, whole_refusal(&target, &plan)),
                    Ok(plan) => self.install(&snap, target, plan),
                    Err(e) => e,
                }
            }
            ("GET", "/gate/push") => match query(url, "id").and_then(|i| i.parse::<u64>().ok()).and_then(|id| self.find_job(id)) {
                Some(j) => (200, j.report()),
                None => (404, json!({"error": "no such push"})),
            },
            ("POST", "/gate/record") => self.record(body),
            ("POST", "/gate/world") => self.world_job(body),
            ("POST", "/gate/regen") => self.regen_job(body),
            ("POST", "/gate/world/ids") => self.world_ids(body),
            ("POST", "/gate/world/release") => self.world_release(body),
            ("POST", "/gate/world/subtree") => self.copy_read_job(body),
            ("POST", "/gate/world/blob") => self.world_upload(url, body),
            ("GET", "/gate/outbox") => self.outbox(&query(url, "session").unwrap_or_default()),
            ("POST", "/gate/applied") => match serde_json::from_slice::<Value>(body) {
                Ok(v) => self.applied(v),
                Err(e) => (400, json!({"error": format!("bad applied: {e}")})),
            },
            _ => (404, json!({"error": format!("no route {method} {path}")})),
        }
    }

    fn target_of_session(&self, id: &str) -> Option<Target> {
        self.sessions.values().find(|s| s.id == id).map(|s| s.target.clone())
    }

    /// A request from a copy's plugin: tell the supervisor it is alive.
    fn heard(&self, target: &Target) {
        if let (Some(id), Some(st)) = (target.copy(), &self.studios) {
            st.heartbeat(id);
        }
    }

    /// A push or an edit in a copy: not idle.
    fn touched(&self, target: &Target, what: &'static str) {
        self.touched_by(target, what, None);
    }

    /// [`Gate::touched`] noting who asked.
    fn touched_by(&self, target: &Target, what: &'static str, by: Option<&crate::requester::Requester>) {
        if let (Some(id), Some(st)) = (target.copy(), &self.studios) {
            st.touch_by(id, what, by.map(crate::requester::Requester::label));
        }
    }

    /// The plugin's `activity` report from copy `target`: play or edits keep it from idling.
    fn activity(&self, target: &Target, a: &Activity) {
        let (Some(id), Some(st)) = (target.copy(), &self.studios) else { return };
        match a.playing {
            Some(true) => {
                st.playing(id, PLAY_FROM_EDIT);
            }
            // The edit DataModel saw the test end: stop showing `playing` at once.
            Some(false) => st.play_ended(id),
            None => {}
        }
        if a.playing != Some(true) && a.edits > 0 {
            st.touch(id, "edit");
        }
    }

    /// Checks a copy's `begin`; Err is the refusal.
    fn check_copy_begin(&self, b: &Begin, m: &CopyMarker) -> Result<crate::copies::CopyEntry, (u16, Value)> {
        if b.place_id != 0 {
            return Err(refuse(
                409,
                format!(
                    "place {} carries ServerStorage.GateCopy = {:?}, the marker of a local gate copy, so gate won't serve it: either this is a copy pretending to be the place, or a copy was published or saved over the place. If this really is the shared place, remove the GateCopy and GateCopySourcePlace attributes from ServerStorage. Never publish, or save to Roblox, from a copy",
                    b.place_id, m.id
                ),
            ));
        }
        let Some(st) = &self.studios else {
            let why = self.copies_elsewhere.clone().unwrap_or_else(|| "this gate serve runs no copies".into());
            return Err(refuse(409, format!("this Studio has copy {} open, but {why}", m.id)));
        };
        let entry = match st.copies.get(&m.id) {
            Ok(Some(e)) => e,
            Ok(None) => {
                return Err(refuse(
                    409,
                    format!(
                        "this Studio has a file marked as copy {:?}, which gate didn't make (it isn't in ~/.gate/copies.json). Make copies with gate copy new; don't copy gate-*.rbxl files by hand",
                        m.id
                    ),
                ))
            }
            Err(e) => return Err(refuse(500, e)),
        };
        if let Some(src) = m.source_place {
            if src != entry.source_place {
                return Err(refuse(
                    409,
                    format!(
                        "this file says it is copy {} of place {src}, but gate made copy {} of place {}. Remove the copy (gate copy rm {}) and make it again",
                        m.id, m.id, entry.source_place, m.id
                    ),
                ));
            }
        }
        if let Some(s) = self.sessions.get(&Target::Copy(m.id.clone())) {
            if s.live() && s.client != b.client {
                return Err(refuse(
                    409,
                    format!("another Studio is connected as copy {} right now; one Studio per copy (gate copy list shows the one gate runs)", m.id),
                ));
            }
        }
        Ok(entry)
    }

    /// `begin`, and its event: who connected, or why not (once per refusal, not per retry).
    fn begin(&mut self, b: Begin) -> (u16, Value) {
        let (key, what) = match &b.copy {
            Some(m) => (format!("copy:{}", m.id), format!("copy {}", m.id)),
            None if b.place_name.is_empty() => (format!("place:{}", b.place_id), format!("place {}", b.place_id)),
            None => (format!("place:{}", b.place_id), format!("{} ({})", b.place_name, b.place_id)),
        };
        let user = b.user_id.filter(|u| *u != 0);
        let (code, v) = self.begin_session(b);
        if code == 200 {
            self.refusals.remove(&key);
            let by = user.map(|u| format!(" (user {u})")).unwrap_or_default();
            self.events().info(format!("{what} connected{by}"));
        } else {
            let why = v["error"].as_str().unwrap_or("refused").to_string();
            if self.refusals.get(&key) != Some(&why) {
                self.events().warn(format!("refused {what}: {why}"));
                self.refusals.insert(key, why);
            }
        }
        (code, v)
    }

    fn begin_session(&mut self, b: Begin) -> (u16, Value) {
        if b.protocol != crate::PROTOCOL {
            let todo = if b.protocol < crate::PROTOCOL {
                "run `gate plugin install` and restart Studio"
            } else {
                "this gate serve is older than the plugin: stop it and start `gate serve` again with the gate that installed the plugin"
            };
            let msg = format!("plugin speaks protocol {}, gate speaks {}; {todo}", b.protocol, crate::PROTOCOL);
            // A hidden copy's Studio shows this to nobody: keep it for its boot timeout.
            if let (Some(m), Some(st)) = (&b.copy, &self.studios) {
                st.begin_refused(&m.id, &msg);
            }
            return (400, json!({"error": msg}));
        }
        let mut test = false;
        let mut copy_entry = None;
        let (target, source_place) = match &b.copy {
            Some(m) => match self.check_copy_begin(&b, m) {
                // A test place is made of no place: its pushes skip the servePlaceIds check.
                Ok(entry) if crate::testrun::is_test(&entry) => {
                    test = true;
                    (Target::Copy(m.id.clone()), None)
                }
                Ok(entry) => {
                    let source = entry.source_place;
                    copy_entry = Some(entry);
                    (Target::Copy(m.id.clone()), Some(source))
                }
                Err(e) => {
                    if let (Some(st), Some(why)) = (&self.studios, e.1["error"].as_str()) {
                        st.begin_refused(&m.id, why);
                    }
                    return e;
                }
            },
            None => {
                if b.place_id == 0 {
                    return (
                        409,
                        json!({"error": "this place isn't published (PlaceId 0) and isn't a gate copy; gate serves published places and copies made by gate copy new"}),
                    );
                }
                // `any_place`, not an empty list: removing the last project serves no place.
                if !self.any_place && !self.places.contains(&b.place_id) {
                    return (
                        409,
                        json!({"error": format!("this gate serves places {:?}, not {}; add {} to a project's servePlaceIds and run gate serve add <project.json> (no restart needed)", self.places, b.place_id, b.place_id)}),
                    );
                }
                if let Some(s) = self.sessions.get(&Target::Place(b.place_id)) {
                    if s.live() && s.client != b.client {
                        return (
                            409,
                            json!({"error": format!("another Studio is connected to {} through this gate right now; one Studio per place", label(s))}),
                        );
                    }
                }
                (Target::Place(b.place_id), None)
            }
        };
        if let Target::Place(place_id) = target {
            // Don't drop what the old session had waiting.
            if self.sessions.get(&target).is_some_and(|s| s.initial_done && s.dirty) {
                let msg = change_message(&self.sessions[&target]);
                self.commit_now(&target, msg);
            }
            if let Some(m) = &self.mirror {
                // Commits switch branches themselves; switching now shows the place's branch early.
                // A failure here (uncommitted mirror files) is retried by the first commit.
                if let Err(e) = m.ensure_branch(&format!("studio/{place_id}")) {
                    self.stats.entry(place_id).or_default().last_error = Some(e.clone());
                    self.last_error = Some(e);
                }
            }
        }
        // A job sent to the old session may never be reported: close it (a late report from
        // that session is still taken, see `applied`).
        if self.jobs.get(&target).is_some_and(Job::is_mirror) {
            let j = self.jobs.remove(&target).unwrap();
            self.mirror_lost(&j, "Studio reconnected", false);
        }
        if let Some(mut j) = self.jobs.remove(&target) {
            let why = "Studio reconnected before the push was applied; push again";
            j.give_up(why);
            self.events().warn(format!("{} {} to {target} failed: {why}", job_noun(&j), j.id));
            self.archive(j);
        }
        if let Target::Copy(id) = &target {
            // a new Studio: what the old one held is gone, so reclaim looks again
            self.reclaim_kept.remove(id);
        }
        // what the plugin takes its world baseline of (once per Studio launch, before any job):
        // the declared units, boxes and slots of the copy's world
        let world_base = match (&copy_entry, b.features.iter().any(|f| f == crate::world::unpulled::CHECK_FEATURE)) {
            (Some(e), true) => match world_project(e) {
                WorldProject::One(p) => crate::world::unpulled::plan(&p).ok().flatten().map(|plan| plan.base_spec()),
                _ => None,
            },
            _ => None,
        };
        let held = match (&target, &self.studios) {
            (Target::Copy(id), Some(st)) => st.copy_began(id),
            _ => false,
        };
        // the world mirror: what the old session had seen change still waits
        let world_dirty = self.sessions.get(&target).map(|s| s.world_dirty.clone()).unwrap_or_default();
        let world_mirror = target.place().is_some_and(|p| self.world_mirror_on(p));
        let studio_version = b
            .studio_version
            .filter(|_| b.features.iter().any(|f| f == crate::copies::STUDIO_VERSION_FEATURE))
            .map(|v| v.chars().take(64).collect::<String>())
            .filter(|v| !v.is_empty());
        // A copy's Studio version goes into its registry entry (`gate world status --shared`),
        // off the Gate lock: a registry write takes its own file lock.
        if let (Target::Copy(id), Some(st), Some(v)) = (&target, &self.studios, &studio_version) {
            if !test {
                let (copies, id, v) = (crate::copies::Copies::new(&st.copies.home), id.clone(), v.clone());
                std::thread::spawn(move || {
                    if let Err(e) = copies.set_studio_version(&id, &v) {
                        eprintln!("gate: copy {id}: couldn't record its Studio version: {e}");
                    }
                });
            }
        }
        self.sessions_started += 1;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let id = format!("{:x}-{}", nanos, self.sessions_started);
        self.sessions.insert(
            target.clone(),
            Session {
                id: id.clone(),
                client: b.client,
                target: target.clone(),
                place_id: b.place_id,
                source_place,
                place_name: b.place_name,
                user_id: b.user_id,
                place: Place::default(),
                initial_done: false,
                snapshot_pending: false,
                dirty: false,
                last_change: Instant::now(),
                first_dirty: None,
                pending: BTreeMap::new(),
                credits: BTreeSet::new(),
                claims: vec![],
                last_seen: Instant::now(),
                gate_attrs: if source_place.is_none() { record_attrs(b.gate_attrs) } else { BTreeMap::new() },
                features: b.features,
                test,
                studio_version,
                gone_noted: false,
                world_mirror,
                world_dirty,
                world_seen: BTreeSet::new(),
                world_batch: MIRROR_BATCH,
                world_next: Instant::now(),
                world_held: BTreeMap::new(),
            },
        );
        self.note_world_mirror(&target);
        let mut v = json!({"ok": true, "session": id, "target": target.to_string()});
        if target.copy().is_some() {
            v["held"] = json!(held);
        }
        if let Some(base) = world_base {
            v["worldBase"] = base;
        }
        (200, v)
    }

    fn scripts(&mut self, m: Scripts) -> (u16, Value) {
        let Some(target) = self.target_of_session(&m.session) else {
            return (409, json!({"error": "unknown session"}));
        };
        self.heard(&target);
        let s = self.sessions.get_mut(&target).unwrap();
        s.last_seen = Instant::now();
        let back = std::mem::take(&mut s.gone_noted).then(|| session_noun(s));
        // Claims first, so credit goes to whoever held the path when this change arrived.
        if let Some(c) = m.claims {
            s.claims = parse_claims(c);
        }
        if m.gate_attrs.is_some() && s.target.place().is_some() {
            s.gate_attrs = record_attrs(m.gate_attrs);
        }
        // the world mirror: units the plugin saw change (dropped while the mirror is off)
        if s.world_mirror {
            let now = Instant::now();
            for id in m.world_dirty {
                if s.world_held.get(&id).is_some_and(|(_, sticky)| !sticky) {
                    s.world_held.remove(&id);
                }
                s.world_dirty.insert(id, now);
            }
        }
        let mut errors = vec![];
        let mut touched = false;
        for id in m.removed {
            let Some(old) = s.place.remove(id) else {
                // a folder: nothing in the mirror changes
                s.place.remove_folder(id);
                continue;
            };
            touched = true;
            if s.initial_done {
                let path = old.dotted();
                s.credit(&path);
                match s.pending.remove(&id) {
                    Some(Pending::Added(_)) => {} // added and removed since the last commit: nothing to say
                    Some(Pending::Modified(_, Some(was))) => {
                        s.pending.insert(id, Pending::Removed(was));
                    }
                    _ => {
                        s.pending.insert(id, Pending::Removed(path));
                    }
                }
            }
        }
        for script in m.scripts {
            let id = script.id;
            let path = script.dotted();
            let before = s.place.scripts.get(&id).map(|o| (o == &script, o.dotted()));
            if matches!(before, Some((true, _))) {
                continue;
            }
            if let Err(e) = s.place.upsert(script) {
                errors.push(e);
                continue;
            }
            touched = true;
            if !s.initial_done {
                continue;
            }
            s.credit(&path);
            let old_path = before.map(|(_, p)| p);
            if let Some(op) = &old_path {
                if op != &path {
                    s.credit(op);
                }
            }
            let next = match (s.pending.remove(&id), old_path) {
                (Some(Pending::Added(_)), _) => Pending::Added(path),
                (Some(Pending::Modified(_, was)), _) => Pending::Modified(path, was),
                (Some(Pending::Removed(was)), _) => Pending::Modified(path.clone(), Some(was)),
                (None, None) => Pending::Added(path),
                (None, Some(op)) => {
                    let moved = if op != path { Some(op) } else { None };
                    Pending::Modified(path, moved)
                }
            };
            s.pending.insert(id, next);
        }
        for f in m.folders {
            if let Err(e) = s.place.upsert_folder(f) {
                errors.push(e);
            }
        }
        for svc in m.services {
            s.place.upsert_service(svc);
        }
        let count = s.place.scripts.len();
        let mut first_upload = false;
        let edited = touched && s.initial_done;
        if m.initial_done && !s.initial_done {
            s.initial_done = true;
            s.snapshot_pending = true;
            first_upload = true;
            let msg = snapshot_message(s);
            self.commit_now(&target, msg);
        } else if edited {
            s.mark_dirty();
        }
        if let Target::Copy(id) = &target {
            if edited {
                self.touched(&target, "edit");
            }
            if let Some(a) = &m.activity {
                self.activity(&target, a);
            }
            if first_upload {
                self.queue_first_push(id);
            }
        }
        if let Some(what) = back {
            self.events().info(format!("{what} back"));
        }
        let st = target.place().and_then(|p| self.stats.get(&p));
        let mut answer = json!({"ok": errors.is_empty(), "scripts": count, "errors": errors,
                   "lastCommit": st.and_then(|s| s.last_commit.clone()), "lastError": st.and_then(|s| s.last_error.clone())});
        if let Some(w) = self.sessions.get(&target).and_then(world_mirror_answer) {
            answer["worldMirror"] = w;
        }
        (200, answer)
    }

    /// The plugin in copy `id` finished its first upload: once per launch of a Studio serve
    /// holds, queue the push of the copy's project into it.
    fn queue_first_push(&mut self, id: &str) {
        let Some(st) = self.studios.clone() else { return };
        // `gate test` pushes into its places itself, with the test changes.
        if self.sessions.get(&Target::Copy(id.to_string())).is_some_and(|s| s.test) {
            return;
        }
        if !st.take_first_push(id) {
            return;
        }
        match st.copies.get(id).ok().flatten().as_ref().and_then(copy_project) {
            Some(p) => self.first_pushes.push((id.to_string(), p)),
            None => st.set_first_push(
                id,
                json!({"state": "skipped", "error": "the copy records no project and its worktree has no default.project.json: push yourself (gate push --copy <id> --project <file>)"}),
            ),
        }
    }

    /// The first pushes due (see [`Gate::first_pushes`]); `serve` runs them outside the lock.
    pub fn take_first_pushes(&mut self) -> Vec<(String, PathBuf)> {
        std::mem::take(&mut self.first_pushes)
    }

    /// Commits pending snapshots or changes when it's time, and fails pushes Studio dropped.
    pub fn tick(&mut self) {
        let mut expired = vec![];
        for (target, j) in &self.jobs {
            let gone = !self.sessions.get(target).is_some_and(Session::live);
            let why = match j.state {
                JobState::Sent if j.sent_at.is_some_and(|t| t.elapsed() > crate::patience(JOB_TIMEOUT)) => {
                    Some("Studio didn't report back on the push. Check `gate status` (is the place still connected?), then push again")
                }
                // Never sent, so nothing landed: safe to call off.
                JobState::Queued if gone => Some("Studio went away before it took the push; reopen the place in Studio and push again"),
                _ => None,
            };
            if let Some(why) = why {
                expired.push((target.clone(), why));
            }
        }
        for (target, why) in expired {
            let mut j = self.jobs.remove(&target).unwrap();
            if j.is_mirror() {
                self.mirror_lost(&j, why, j.state == JobState::Sent);
                continue;
            }
            j.give_up(why);
            self.events().warn(format!("{} {} to {target} failed: {why}", job_noun(&j), j.id));
            self.archive(j);
        }
        let mut lost = vec![];
        for s in self.sessions.values_mut() {
            if !s.gone_noted && !s.live() {
                s.gone_noted = true;
                lost.push(session_noun(s));
            }
        }
        for what in lost {
            self.events().info(format!("{what} disconnected"));
        }
        let due: Vec<(Target, String)> = self
            .sessions
            .values()
            .filter(|s| s.initial_done && s.dirty)
            .filter(|s| s.last_change.elapsed() >= self.quiet || s.first_dirty.is_some_and(|t| t.elapsed() >= self.max_wait))
            .map(|s| (s.target.clone(), if s.snapshot_pending { snapshot_message(s) } else { change_message(s) }))
            .collect();
        for (target, msg) in due {
            self.commit_now(&target, msg);
        }
        self.mirror_tick();
    }

    /// Writes one place to the mirror on its own branch and commits it. Runs under the
    /// serve's lock, so places take turns with the shared working tree. A copy is never
    /// committed: the mirror is the shared place's history.
    fn commit_now(&mut self, target: &Target, message: String) {
        let Some(s) = self.sessions.get_mut(target) else { return };
        let (Some(mirror), Target::Place(place_id)) = (&self.mirror, target) else {
            s.snapshot_pending = false;
            s.clear_pending();
            return;
        };
        let place_id = *place_id;
        let plan = s.place.plan();
        let place_json = serde_json::to_string_pretty(&json!({
            "placeId": s.place_id,
            "placeName": s.place_name,
            "scripts": plan.files.len(),
        }))
        .unwrap()
            + "\n";
        let branch = format!("studio/{place_id}");
        let result = mirror
            .ensure_branch(&branch)
            .and_then(|_| mirror.write_plan(&plan, &place_json))
            .and_then(|_| mirror.commit(&message));
        let st = self.stats.entry(place_id).or_default();
        match result {
            Ok(done) => {
                if let Some(sha) = done {
                    self.commits += 1;
                    st.commits += 1;
                    let first = message.lines().next().unwrap_or("").to_string();
                    let short: String = sha.chars().take(7).collect();
                    st.last_commit = Some(sha);
                    match &self.studios {
                        Some(x) => x.events.info(format!("mirror {short}: {first}")),
                        None => self.own_events.info(format!("mirror {short}: {first}")),
                    }
                    if self.push {
                        self.push_owed.insert(branch);
                    }
                }
                st.last_error = None;
                self.last_error = None;
                s.snapshot_pending = false;
                s.clear_pending();
            }
            Err(e) => {
                // Stay dirty: tick retries after the next quiet spell.
                s.mark_dirty();
                s.first_dirty = Some(Instant::now());
                st.last_error = Some(e.clone());
                match &self.studios {
                    Some(x) => x.events.warn_once(format!("mirror commit for place {place_id} failed: {e}")),
                    None => self.own_events.warn_once(format!("mirror commit for place {place_id} failed: {e}")),
                }
                self.last_error = Some(e);
            }
        }
    }

    /// A job's report came in: one event saying what it did.
    fn note_done(&self, j: &Job) {
        match done_line(j) {
            Some((true, line)) => self.events().warn(line),
            Some((false, line)) => self.events().info(line),
            None => {}
        }
    }

    fn archive(&mut self, mut job: Job) {
        job.finished_at.get_or_insert_with(SystemTime::now);
        for w in [job.world.as_deref_mut(), job.files.as_deref_mut()].into_iter().flatten() {
            w.outgoing.clear();
            w.parts.clear();
        }
        self.history.insert(job.id, job);
        while self.history.len() > HISTORY {
            self.history.pop_first();
        }
    }

    fn find_job(&self, id: u64) -> Option<&Job> {
        self.jobs.values().find(|j| j.id == id).or_else(|| self.history.get(&id))
    }

    /// A target's in-flight job, else its last finished one.
    /// Record, world and regen jobs (`gate land`'s other work) aren't pushes: left out.
    fn latest_job(&self, target: &Target) -> Option<&Job> {
        self.jobs
            .get(target)
            .filter(|j| j.is_push())
            .or_else(|| self.history.values().rev().find(|j| &j.target == target && j.is_push()))
    }

    /// Why copy `id` has no Studio, when that is because Studio is signed out.
    fn signed_out(&self, id: &str) -> Option<String> {
        self.studios.as_ref().and_then(|st| st.signed_out(id))
    }

    /// The answer for a job in copy `id` with no live plugin: it may be booting, so ask again,
    /// unless it can't start because Studio is signed out.
    fn no_plugin(&self, id: &str) -> (u16, Value) {
        if let Some(why) = self.studios.as_ref().and_then(|st| st.reclaimed(id)) {
            return refuse(409, format!("copy {id} has no Studio connected: it was {why}"));
        }
        match self.signed_out(id) {
            Some(why) => refuse(409, format!("copy {id} has no Studio connected. {why}")),
            None => retry_boot(format!("copy {id} has no live Gate plugin: it is booting, or down (gate studio up {id})"), self.boot_wait(id)),
        }
    }

    /// While copy `id`'s Studio boots: the most seconds serve takes to bring it up or give it up.
    fn boot_wait(&self, id: &str) -> Option<u64> {
        let st = self.studios.as_ref().filter(|st| st.hold(id) == crate::studios::Hold::Booting)?;
        Some(st.cfg.boot_wait().as_secs())
    }

    fn push_view(&self, copy: Option<&str>) -> PushView {
        let copy = copy.map(|id| {
            let t = Target::Copy(id.to_string());
            let s = self.sessions.get(&t).filter(|s| s.live());
            let boot_wait = self.boot_wait(id);
            CopyView {
                source: s.and_then(|s| s.source_place),
                connected: s.is_some_and(|s| s.initial_done),
                starting: boot_wait.is_some() || s.is_some_and(|s| !s.initial_done),
                boot_wait,
                test: s.is_some_and(|s| s.test),
                signed_out: self.signed_out(id),
                reclaimed: self.studios.as_ref().and_then(|st| st.reclaimed(id)),
            }
        });
        PushView {
            served: self.projects.clone(),
            connected: self.sessions.values().filter(|s| s.initial_done && s.live()).filter_map(|s| s.target.place()).collect(),
            copy,
        }
    }

    fn push_snapshot(&self, target: &Target, dry_run: bool, client_gate: Option<&str>) -> Result<PushSnapshot, (u16, Value)> {
        if !dry_run {
            if let Some(r) = self.copy_closed(target) {
                return Err(r);
            }
            // a models read in the slot lets the push plan: `queue_model_read` waits on the same
            // read or refuses, and `install` refuses while the slot is held
            if let Some(j) = self.jobs.get(target).filter(|j| j.world.as_ref().is_none_or(|w| !w.models)) {
                return Err(retry(format!("push {} to {target} is still being applied", j.id)));
            }
        }
        let Some(s) = self.sessions.get(target).filter(|s| s.initial_done && s.live()) else {
            return Err(retry(format!("Studio for {target} disconnected while gate looked; push again")));
        };
        if !dry_run {
            // a push that plans is use: no reclaim takes the copy meanwhile (`mark_reclaim`
            // re-checks the clocks; a claim made before this was refused just above)
            self.touched(target, "push");
        }
        // GateMinGate: a real place can demand a newer gate (a copy is the agent's own). Both
        // this serve and the CLI that asked must be new enough.
        if target.place().is_some() {
            let min = s.gate_attrs.get(crate::record::MIN_GATE_ATTR).map(String::as_str);
            // A CLI that sends no version is older than GateMinGate itself (before 0.4.0).
            for mine in [env!("CARGO_PKG_VERSION"), client_gate.unwrap_or("0.0.0")] {
                if let Some(why) = crate::record::min_gate_refusal(min, mine) {
                    return Err(refuse(409, why));
                }
            }
        }
        Ok(PushSnapshot {
            by: None,
            share: self.share_bases,
            session: s.id.clone(),
            target: target.clone(),
            place: s.place.clone(),
            landed: self.landed.get(target).copied().unwrap_or(0),
            attrs: s.gate_attrs.clone(),
            features: s.features.clone(),
            serve_no: self.serve_no,
        })
    }

    /// Installs a plan made from `snap`, unless Studio reconnected or another push to the same
    /// target was installed while it was being made.
    fn install(&mut self, snap: &PushSnapshot, route: Route, plan: deliver::PlanOut) -> (u16, Value) {
        let target = snap.target.clone();
        if self.sessions.get(&target).is_none_or(|s| s.id != snap.session) {
            return retry("Studio reconnected while gate planned the push; push again");
        }
        if let Some(j) = self.jobs.get(&target) {
            return retry(format!("push {} to {target} is still being applied", j.id));
        }
        if let Some(r) = self.copy_closed(&target) {
            return r;
        }
        if self.landed.get(&target).copied().unwrap_or(0) != snap.landed {
            return retry("another push to this place landed while this one was planned; push again");
        }
        *self.landed.entry(target.clone()).or_default() += 1;
        self.touched_by(&target, "push", snap.by.as_ref());
        self.next_job += 1;
        let state = if plan.ops.is_empty() { JobState::Done } else { JobState::Queued };
        let files = (!plan.files.is_empty()).then(|| {
            Box::new(WorldWork {
                kind: "push".into(),
                models: false,
                spec: Value::Null,
                bases: BTreeMap::new(),
                code: BTreeMap::new(),
                outgoing: plan.files,
                incoming: BTreeMap::new(),
                parts: BTreeMap::new(),
                mirror: None,
                check: false,
            })
        });
        let model_reads = plan.model_reads;
        let job = Job {
            id: self.next_job,
            target: target.clone(),
            ops: plan.ops,
            record: vec![],
            world: None,
            regen: None,
            refused: plan.refused,
            kept: plan.kept,
            pending_roots: plan.pending_roots,
            unchanged: plan.unchanged,
            merged: plan.merged,
            skipped: plan.skipped,
            taken: plan.taken,
            state,
            sent_at: None,
            sent_session: None,
            results: vec![],
            error: None,
            project: route.project,
            late_ok: false,
            late: false,
            files,
            model_reads,
            queued_at: SystemTime::now(),
            finished_at: None,
            by: snap.by.clone(),
        };
        let report = job.report();
        let who = match (&target, &job.by) {
            (Target::Copy(_), Some(b)) => format!(" for {}", b.label()),
            _ => String::new(),
        };
        let from = job.project.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        let parent = job.project.parent().and_then(Path::file_name).map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        let refused = if job.refused.is_empty() { String::new() } else { format!(", {} refused", job.refused.len()) };
        if job.state == JobState::Done {
            self.events().info(format!("push {} to {target}{who} from {parent}/{from}: nothing to change{refused}", job.id));
            self.archive(job);
        } else {
            self.events().info(format!("push {} to {target}{who} from {parent}/{from}: {} ops queued{refused}", job.id, job.ops.len()));
            self.jobs.insert(target, job);
        }
        (200, report)
    }

    /// `POST /gate/record {place, ops}`: queues a record job (`gate land`'s reads and
    /// compare-and-swap writes of `ServerStorage`'s landed record, see `record`) for a real
    /// place's Studio. It shares the push slot, so it waits (409 `retry`) behind a push.
    fn record(&mut self, body: &[u8]) -> (u16, Value) {
        let v: Value = match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => return refuse(400, format!("bad record request: {e}")),
        };
        let Some(place) = v.get("place").and_then(Value::as_u64).filter(|p| *p != 0) else {
            return refuse(400, "a record request names the place (`place`); copies have no landed record");
        };
        let mut ops = match crate::record::parse_ops(v.get("ops").unwrap_or(&Value::Null)) {
            Ok(o) => o,
            Err(e) => return refuse(400, e),
        };
        let target = Target::Place(place);
        let Some(s) = self.sessions.get(&target).filter(|s| s.live()) else {
            return refuse(409, format!("place {place} isn't connected to this gate serve: {NO_STUDIO}"));
        };
        if !s.initial_done {
            return retry(format!("Studio for place {place} is still uploading its scripts"));
        }
        // GateMinGate: only reads are open to a gate the place keeps out.
        if ops.iter().any(|o| !matches!(o, crate::record::RecordOp::LandRead { .. })) {
            let min = s.gate_attrs.get(crate::record::MIN_GATE_ATTR).map(String::as_str);
            let client = v.get("gate").and_then(Value::as_str).unwrap_or("0.0.0");
            for mine in [env!("CARGO_PKG_VERSION"), client] {
                if let Some(why) = crate::record::min_gate_refusal(min, mine) {
                    return refuse(409, why);
                }
            }
        }
        if let Some(j) = self.jobs.get(&target) {
            return retry(format!("job {} to {target} is still being applied", j.id));
        }
        // Who landed: the Roblox user whose Studio writes the record.
        let user = s.user_id.filter(|u| *u != 0);
        for op in &mut ops {
            if let crate::record::RecordOp::LandRecord { value, .. } = op {
                if let Some(by) = value.get_mut("by").and_then(Value::as_object_mut) {
                    by.entry("userId").or_insert(json!(user));
                } else {
                    value["by"] = json!({"userId": user});
                }
            }
        }
        self.next_job += 1;
        let job = Job {
            id: self.next_job,
            target: target.clone(),
            ops: vec![],
            record: ops,
            world: None,
            regen: None,
            refused: vec![],
            kept: vec![],
            pending_roots: vec![],
            unchanged: 0,
            merged: vec![],
            skipped: vec![],
            taken: vec![],
            state: JobState::Queued,
            sent_at: None,
            sent_session: None,
            results: vec![],
            error: None,
            project: PathBuf::new(),
            late_ok: false,
            late: false,
            files: None,
            model_reads: 0,
            queued_at: SystemTime::now(),
            finished_at: None,
            by: None,
        };
        let report = job.report();
        self.jobs.insert(target, job);
        (200, report)
    }

    /// `POST /gate/world {copy | place + shared, kind, units, bases?, blobs?, gate?}` (the CLI's
    /// `gate world`, and `gate land` for owned units): queues a world job in the target's push
    /// slot. `gate world` works in copies; in the real place (`place`, `shared: true`) `gate land`
    /// reads and lands units and terrain (kinds `read` and `apply`, W4a), `gate world adopt
    /// --shared` adopts, `gate world pull --from shared` pulls (kind `pull`, with the land
    /// `lease` it holds, plugin feature `pullShared`), and `world::live::read_shared` reads
    /// (kind `read` with `live: {budget}`, plugin feature `liveRead`). A copy job with
    /// `refresh: true` is `gate copy refresh --paths`'s (plugin feature `refreshPaths`, never
    /// while the copy plays; the answer echoes `refresh`).
    fn world_job(&mut self, body: &[u8]) -> (u16, Value) {
        let v: Value = match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => return refuse(400, format!("bad world request: {e}")),
        };
        let kind = v.get("kind").and_then(Value::as_str).unwrap_or("");
        if !["read", "pull", "apply", "adopt", "assets"].contains(&kind) {
            return refuse(400, format!("unknown world job kind {kind:?}"));
        }
        let Some(units) = v.get("units").and_then(Value::as_array).cloned() else {
            return refuse(400, "a world request lists its `units`");
        };
        let copy = v.get("copy").and_then(Value::as_str).filter(|c| !c.is_empty());
        let place = v.get("place").and_then(Value::as_u64).filter(|p| *p != 0);
        let shared = v.get("shared") == Some(&json!(true));
        // terrain boxes (W7), never with units: in copies (plugin feature `terrain`), and in the
        // real place for gate land and gate world adopt --shared alone (feature `terrainLand`),
        // whose writes name the land lease they hold (the plugin checks it against the place)
        let terrain = v.get("terrain").filter(|t| t.is_object()).cloned();
        if let Some(t) = &terrain {
            if shared && kind != "read" && !(t["lease"]["name"].is_string() && t["lease"]["landId"].is_string()) {
                return refuse(400, "only gate land (and gate world adopt terrain:<range> --shared) writes terrain in the shared place: its job names the land lease it holds");
            }
            if shared && ["stamp", "slotsStamp", "stampSlots"].iter().any(|k| !t[*k].is_null()) {
                return refuse(400, "a land's terrain stamps live in the landed record, not in the place's Stamps");
            }
            if kind == "adopt" && !shared {
                return refuse(400, "terrain isn't adopted from a copy: gate world add terrain:<range> declares and pulls it");
            }
            if !units.is_empty() {
                return refuse(400, "a terrain job lists no units (`units: []`): run units and terrain as separate world jobs");
            }
        }
        let target = match (copy, place, shared) {
            (Some(_), Some(_), _) | (Some(_), None, true) => {
                return refuse(400, "a world request names a copy or (gate land, shared: true) the real place, never both: gate world works in copies, gate land in the shared place");
            }
            (_, _, true) | (None, Some(_), _) if kind == "assets" => {
                return refuse(400, "gate world assets uploads in your copy only (`copy`): the shared place gets the uploaded asset ids through gate land");
            }
            (Some(_), None, false) if kind == "adopt" => {
                return refuse(400, "adopt marks a unit in the shared place (gate world adopt <unit> --shared); in a copy, gate world add adopts");
            }
            (Some(copy), None, false) => {
                if copy.starts_with("test-") {
                    return refuse(409, format!("{copy} is a gate test place; world commands run in your own copy (gate copy new)"));
                }
                Target::Copy(copy.to_string())
            }
            (None, Some(place), true) => {
                // gate world pull --from shared: it writes ids into the place, so only under the
                // land lease the CLI holds (the plugin checks the job's against the place's)
                if kind == "pull" && !(v["lease"]["name"].is_string() && v["lease"]["landId"].is_string()) {
                    return refuse(400, "a pull from the shared place names the land lease it holds (`lease: {name, landId}`): run gate world pull <unit> --from shared, which takes it");
                }
                if kind == "pull" && terrain.is_some() {
                    return refuse(400, "terrain doesn't pull from the shared place: gate world adopt terrain:<range> --shared takes it into git");
                }
                if v.get("live").is_some() && kind != "read" {
                    return refuse(400, "`live` goes only with a shared read (kind read)");
                }
                Target::Place(place)
            }
            _ => {
                return refuse(400, "gate world works in copies only (`copy`): units, terrain boxes and service values reach the shared place through gate land; live world edits there are only for places without a world folder and for hot-fixes the person says yes to, under Coord claims unless the place retired Coord (`gate world coord`)");
            }
        };
        // gate copy refresh --paths: its copy jobs say `refresh`, and the plugin must take them
        let refresh = v.get("refresh") == Some(&json!(true));
        if refresh && target.copy().is_none() {
            return refuse(400, "`refresh` goes only with a copy's job (gate copy refresh --paths); the shared place is only read");
        }
        let Some(s) = self.sessions.get(&target).filter(|s| s.live()) else {
            return match &target {
                Target::Copy(copy) => self.no_plugin(copy),
                _ => refuse(409, format!("{target} isn't connected to this gate serve: {NO_STUDIO}")),
            };
        };
        let feature = if kind == "assets" {
            "assets"
        } else if terrain.is_some() && shared {
            "terrainLand"
        } else if terrain.is_some() {
            "terrain"
        } else if shared {
            "worldLand"
        } else {
            "world"
        };
        // reads through world::live (joints, the budget, byPath) and pulls from the shared place:
        // newer plugin capabilities, each behind its own feature (protocol stays 11)
        let newer = if shared && kind == "pull" {
            Some((crate::world::live::PULL_SHARED_FEATURE, "can't pull units from the shared place (gate world pull --from shared)"))
        } else if shared && v.get("live").is_some() {
            Some((crate::world::live::LIVE_READ_FEATURE, "can't read units live for this gate (the live read)"))
        } else {
            None
        };
        if let (true, Target::Copy(copy)) = (refresh, &target) {
            if !s.features.iter().any(|x| x == crate::world::refresh::REFRESH_PATHS_FEATURE) {
                return refuse(
                    409,
                    format!("the Gate plugin in copy {copy} is older than this gate and can't take units from the shared place (gate copy refresh --paths): run `gate plugin install`, then `gate studio down {copy}` and `gate studio up {copy}`, and run it again (plain gate copy refresh {copy} works with it)"),
                );
            }
            // as plain refresh: never into a copy someone plays in
            if let Some(why) = self.studios.as_ref().and_then(|st| st.in_use(copy)) {
                return (409, json!({"error": format!("copy {copy} is in use: {why}. gate copy refresh --paths changes its edit DataModel, which that play wouldn't see: stop it (EndTest, or start_stop_play), then run it again"), "inUse": true}));
            }
        }
        if let Some((f, what)) = newer {
            if !s.features.iter().any(|x| x == f) {
                return refuse(409, format!("the Gate plugin in {target}'s Studio is older than this gate and {what}: run `gate plugin install` on that PC and restart its Studio, then run it again"));
            }
        }
        if !s.features.iter().any(|f| f == feature) {
            return refuse(
                409,
                match &target {
                    Target::Copy(copy) if kind == "assets" => format!("the Gate plugin in copy {copy} is older than this gate and can't upload meshes or images (gate world assets): run `gate plugin install`, then `gate studio down {copy}` and `gate studio up {copy}`"),
                    Target::Copy(copy) if terrain.is_some() => format!("the Gate plugin in copy {copy} is older than this gate and can't read or write terrain boxes: run `gate plugin install`, then `gate studio down {copy}` and `gate studio up {copy}`"),
                    Target::Copy(copy) => format!("the Gate plugin in copy {copy} is older than this gate and can't run world jobs: run `gate plugin install`, then `gate studio down {copy}` and `gate studio up {copy}`"),
                    _ if terrain.is_some() => format!("the Gate plugin in {target}'s Studio is older than this gate and {}: run `gate plugin install` on that PC and restart its Studio, then land again", crate::world::NO_TERRAIN_LAND),
                    _ => format!("the Gate plugin in {target}'s Studio is older than this gate and can't land world units: run `gate plugin install` on that PC and restart its Studio, then land again (`gate land --code-only` lands just the code meanwhile)"),
                },
            );
        }
        // merged voxels (W8): a plugin that can only paste whole boxes gets no merge to write
        let merges = terrain.as_ref().is_some_and(|t| t["boxes"].as_array().is_some_and(|l| l.iter().any(|b| b["merge"] == true)));
        if merges && !s.features.iter().any(|f| f == crate::world::terrain_land::MERGE_FEATURE) {
            return refuse(409, format!("the Gate plugin in {target}'s Studio is older than this gate and can't merge terrain voxels: run `gate plugin install` on that PC and restart its Studio, then land again"));
        }
        if !s.initial_done {
            return retry(format!("{target}'s Studio is still uploading its scripts"));
        }
        if let Some(r) = self.copy_closed(&target) {
            return r;
        }
        // GateMinGate: a gate the place keeps out writes nothing into it.
        if shared && (kind == "apply" || kind == "adopt" || kind == "pull") {
            let min = s.gate_attrs.get(crate::record::MIN_GATE_ATTR).map(String::as_str);
            let client = v.get("gate").and_then(Value::as_str).unwrap_or("0.0.0");
            for mine in [env!("CARGO_PKG_VERSION"), client] {
                if let Some(why) = crate::record::min_gate_refusal(min, mine) {
                    return refuse(409, why);
                }
            }
        }
        if let Some(j) = self.jobs.get(&target) {
            return retry(format!("job {} to {target} is still being applied", j.id));
        }
        let mut bases = BTreeMap::new();
        if let Some(b) = v.get("bases").and_then(Value::as_object) {
            for (unit, list) in b {
                match serde_json::from_value::<Vec<crate::world::ids::BaseNode>>(list.clone()) {
                    Ok(l) => {
                        bases.insert(unit.clone(), l);
                    }
                    Err(e) => return refuse(400, format!("bad base ids for {unit}: {e}")),
                }
            }
        }
        let code: BTreeMap<String, String> = v.get("code").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, f)| Some((k.clone(), f.as_str()?.to_string()))).collect()).unwrap_or_default();
        let mut outgoing = BTreeMap::new();
        if let Some(b) = v.get("blobs").and_then(Value::as_object) {
            use base64::Engine;
            for (unit, text) in b {
                match text.as_str().map(|t| base64::engine::general_purpose::STANDARD.decode(t)) {
                    Some(Ok(bytes)) => {
                        outgoing.insert(unit.clone(), bytes);
                    }
                    _ => return refuse(400, format!("the unit file for {unit} isn't base64")),
                }
            }
        }
        let by = crate::requester::Requester::of(&v);
        self.touched_by(&target, "world", by.as_ref());
        if let Target::Copy(copy) = &target {
            self.world_worked.insert(copy.clone());
            if kind != "read" {
                // a pull, push or upload may have put the copy's edits on disk: reclaim looks again
                self.reclaim_kept.remove(copy);
            }
        }
        self.next_job += 1;
        let job = Job {
            id: self.next_job,
            target: target.clone(),
            ops: vec![],
            record: vec![],
            world: Some(Box::new(WorldWork {
                kind: kind.into(),
                models: false,
                spec: match (&terrain, shared) {
                    (Some(t), true) => json!({"kind": kind, "units": units, "terrain": t, "shared": true}),
                    (Some(t), false) => json!({"kind": kind, "units": units, "terrain": t}),
                    (None, true) => {
                        let mut spec = json!({"kind": kind, "units": units, "shared": true});
                        for k in ["live", "lease"] {
                            if let Some(x) = v.get(k).filter(|x| !x.is_null()) {
                                spec[k] = x.clone();
                            }
                        }
                        spec
                    }
                    (None, false) => json!({"kind": kind, "units": units}),
                },
                bases,
                code,
                outgoing,
                incoming: BTreeMap::new(),
                parts: BTreeMap::new(),
                mirror: None,
                check: false,
            })),
            regen: None,
            refused: vec![],
            kept: vec![],
            pending_roots: vec![],
            unchanged: 0,
            merged: vec![],
            skipped: vec![],
            taken: vec![],
            state: JobState::Queued,
            sent_at: None,
            sent_session: None,
            results: vec![],
            error: None,
            project: PathBuf::new(),
            late_ok: false,
            late: false,
            files: None,
            model_reads: 0,
            queued_at: SystemTime::now(),
            finished_at: None,
            by: by.clone(),
        };
        let mut report = job.report();
        // the CLI of copy refresh --paths checks this serve took `refresh` (an older one ignores it)
        if refresh {
            report["refresh"] = json!(true);
        }
        // one gate world command's jobs keep the copy theirs in between (see `world_release`)
        if let (Target::Copy(copy), Some(hold)) = (&target, v.get("hold").and_then(Value::as_str).filter(|h| !h.is_empty())) {
            self.world_holds.insert(copy.clone(), (hold.to_string(), Instant::now()));
        }
        self.jobs.insert(target, job);
        (200, report)
    }

    /// `POST /gate/world/subtree {copy, path}` (the CLI's `gate view --copy`): queues a read of
    /// the subtree at the dotted `path` of an agent's own copy, a world job `{kind: "read",
    /// copyRead: true, units: [{id: "view", path}]}` in its push slot (`worldKind` `subtree`).
    /// The plugin uploads the subtree's serialization as unit `view` and writes nothing. Refused:
    /// no copy, a `place` or `shared` (the real place is never read this way), a `test-*` copy,
    /// a plugin without `copyRead` (409); the usual `retry`s while the copy boots or is busy.
    fn copy_read_job(&mut self, body: &[u8]) -> (u16, Value) {
        let v: Value = match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => return refuse(400, format!("bad subtree request: {e}")),
        };
        if v.get("place").is_some_and(|p| !p.is_null()) || v.get("shared") == Some(&json!(true)) {
            return refuse(400, "gate view --copy reads only an agent's own copy, never the shared place: build or copy the thing into your copy, or download the place (gate place download) and view that");
        }
        let Some(copy) = v.get("copy").and_then(Value::as_str).filter(|c| !c.is_empty()) else {
            return refuse(400, "a subtree request names the copy (`copy`): gate view --copy reads only an agent's own copy");
        };
        let path = v.get("path").and_then(Value::as_str).unwrap_or("");
        if path.is_empty() || path.split('.').any(str::is_empty) {
            return refuse(400, format!("{path:?} isn't an instance path: give it dotted from the service, like Workspace.Foo.Bar"));
        }
        if copy.starts_with("test-") {
            return refuse(409, format!("{copy} is a gate test place; gate view --copy reads your own copy (gate copy list)"));
        }
        let target = Target::Copy(copy.to_string());
        let Some(s) = self.sessions.get(&target).filter(|s| s.live()) else {
            return self.no_plugin(copy);
        };
        if !s.features.iter().any(|f| f == crate::view::COPY_READ_FEATURE) {
            return refuse(
                409,
                format!("the Gate plugin in copy {copy} is older than this gate and can't read a subtree for gate view --copy: run `gate plugin install`, then `gate studio down {copy}` and `gate studio up {copy}`"),
            );
        }
        if !s.initial_done {
            return retry(format!("{target}'s Studio is still uploading its scripts"));
        }
        if let Some(r) = self.copy_closed(&target) {
            return r;
        }
        if let Some(j) = self.jobs.get(&target) {
            return retry(format!("job {} to {target} is still being applied", j.id));
        }
        let by = crate::requester::Requester::of(&v);
        self.touched_by(&target, "world", by.as_ref());
        self.next_job += 1;
        let job = Job {
            id: self.next_job,
            target: target.clone(),
            ops: vec![],
            record: vec![],
            world: Some(Box::new(WorldWork {
                kind: "subtree".into(),
                models: false,
                spec: json!({"kind": "read", "copyRead": true, "units": [{"id": crate::view::COPY_READ_UNIT, "path": path}]}),
                bases: BTreeMap::new(),
                code: BTreeMap::new(),
                outgoing: BTreeMap::new(),
                incoming: BTreeMap::new(),
                parts: BTreeMap::new(),
                mirror: None,
                check: false,
            })),
            regen: None,
            refused: vec![],
            kept: vec![],
            pending_roots: vec![],
            unchanged: 0,
            merged: vec![],
            skipped: vec![],
            taken: vec![],
            state: JobState::Queued,
            sent_at: None,
            sent_session: None,
            results: vec![],
            error: None,
            project: PathBuf::new(),
            late_ok: false,
            late: false,
            files: None,
            model_reads: 0,
            queued_at: SystemTime::now(),
            finished_at: None,
            by: by.clone(),
        };
        let report = job.report();
        self.jobs.insert(target, job);
        (200, report)
    }

    /// `POST /gate/world/release {copy, hold}` (the CLI, when a `gate world` command ends): the
    /// copy is no longer in that command, so `gate test --copy` may start in it. Another
    /// command's hold stays. `{released}`.
    fn world_release(&mut self, body: &[u8]) -> (u16, Value) {
        let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let (Some(copy), Some(hold)) = (v["copy"].as_str(), v["hold"].as_str()) else {
            return refuse(400, "a world release names the copy and the hold its jobs carried");
        };
        let released = self.world_holds.get(copy).is_some_and(|(h, _)| h == hold);
        if released {
            self.world_holds.remove(copy);
        }
        (200, json!({"released": released}))
    }

    /// The `gate world` command copy `id` is in the middle of (its hold), if any: a mark older
    /// than [`WORLD_HOLD`] (a CLI killed before it released) no longer counts.
    fn world_command(&self, id: &str) -> Option<&str> {
        self.world_holds.get(id).filter(|(_, at)| at.elapsed() < crate::patience(WORLD_HOLD)).map(|(h, _)| h.as_str())
    }

    /// `POST /gate/regen {place, settle?, gate?}` (the CLI's `gate land`, after it wrote): queues
    /// a regen job in the real place's push slot. The plugin finds every `ProceduralModel` whose
    /// generated parts are doubled (two Team Create Studios both regenerated it) and points its
    /// `Generator` at the same module again, which regenerates it once. Needs the plugin feature
    /// `regen`; refused for a copy, and by the place's `GateMinGate` like any write.
    fn regen_job(&mut self, body: &[u8]) -> (u16, Value) {
        let v: Value = match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => return refuse(400, format!("bad regen request: {e}")),
        };
        let Some(place) = v.get("place").and_then(Value::as_u64).filter(|p| *p != 0) else {
            return refuse(400, "a regen request names the real place (`place`); copies don't get one");
        };
        let target = Target::Place(place);
        let Some(s) = self.sessions.get(&target).filter(|s| s.live()) else {
            return refuse(409, format!("place {place} isn't connected to this gate serve: {NO_STUDIO}"));
        };
        if !s.features.iter().any(|f| f == "regen") {
            return refuse(
                409,
                format!("the Gate plugin in {target}'s Studio is older than this gate and can't repair doubled ProceduralModels: run `gate plugin install` on that PC and restart its Studio"),
            );
        }
        if !s.initial_done {
            return retry(format!("{target}'s Studio is still uploading its scripts"));
        }
        let min = s.gate_attrs.get(crate::record::MIN_GATE_ATTR).map(String::as_str);
        let client = v.get("gate").and_then(Value::as_str).unwrap_or("0.0.0");
        for mine in [env!("CARGO_PKG_VERSION"), client] {
            if let Some(why) = crate::record::min_gate_refusal(min, mine) {
                return refuse(409, why);
            }
        }
        if let Some(j) = self.jobs.get(&target) {
            return retry(format!("job {} to {target} is still being applied", j.id));
        }
        // the plugin's wait for Studio to regenerate before it checks again, at most 30 s
        let settle = v.get("settle").and_then(Value::as_f64).unwrap_or(5.0).clamp(0.0, 15.0);
        self.next_job += 1;
        let job = Job {
            id: self.next_job,
            target: target.clone(),
            ops: vec![],
            record: vec![],
            world: None,
            regen: Some(json!({"settle": settle})),
            refused: vec![],
            kept: vec![],
            pending_roots: vec![],
            unchanged: 0,
            merged: vec![],
            skipped: vec![],
            taken: vec![],
            state: JobState::Queued,
            sent_at: None,
            sent_session: None,
            results: vec![],
            error: None,
            project: PathBuf::new(),
            late_ok: false,
            late: false,
            files: None,
            model_reads: 0,
            queued_at: SystemTime::now(),
            finished_at: None,
            by: None,
        };
        let report = job.report();
        self.jobs.insert(target, job);
        (200, report)
    }

    /// The world job `job` that `session`'s plugin is working on (or a push's model files).
    fn world_work(&mut self, session: &str, job: u64) -> Option<&mut WorldWork> {
        self.jobs
            .values_mut()
            .find(|j| j.id == job && j.state == JobState::Sent && j.sent_session.as_deref() == Some(session))
            .and_then(|j| match j.world.as_deref_mut() {
                Some(w) => Some(w),
                None => j.files.as_deref_mut(),
            })
    }

    /// Queues a push's read of the live models at `paths` (design 4.4): a world job (`read`,
    /// `models: true`) in the target's push slot. It moves no push counter and logs no event.
    fn queue_model_read(&mut self, snap: &PushSnapshot, paths: &[Vec<String>]) -> Result<u64, (u16, Value)> {
        let target = snap.target.clone();
        if self.sessions.get(&target).is_none_or(|s| s.id != snap.session || !s.live()) {
            return Err(retry("Studio reconnected while gate planned the push; push again"));
        }
        if let Some(r) = self.copy_closed(&target) {
            return Err(r);
        }
        let units: Vec<Value> = paths.iter().enumerate().map(|(k, p)| json!({"id": format!("m{k}"), "modelPath": p})).collect();
        if let Some(j) = self.jobs.get(&target) {
            // The same read, still running for this session (an earlier push gave up waiting on
            // it and the CLI pushed again): wait on it rather than start over, so a read longer
            // than one push's wait still finishes.
            let same = j.state != JobState::Failed
                && j.sent_session.as_deref().is_none_or(|s| s == snap.session)
                && j.world.as_ref().is_some_and(|w| w.models && w.spec["units"].as_array() == Some(&units));
            if same {
                return Ok(j.id);
            }
            return Err(retry(format!("job {} to {target} is still being applied", j.id)));
        }
        self.next_job += 1;
        let job = Job {
            id: self.next_job,
            target: target.clone(),
            ops: vec![],
            record: vec![],
            world: Some(Box::new(WorldWork {
                kind: "read".into(),
                models: true,
                spec: json!({"kind": "read", "models": true, "units": units}),
                bases: BTreeMap::new(),
                code: BTreeMap::new(),
                outgoing: BTreeMap::new(),
                incoming: BTreeMap::new(),
                parts: BTreeMap::new(),
                mirror: None,
                check: false,
            })),
            regen: None,
            refused: vec![],
            kept: vec![],
            pending_roots: vec![],
            unchanged: 0,
            merged: vec![],
            skipped: vec![],
            taken: vec![],
            state: JobState::Queued,
            sent_at: None,
            sent_session: None,
            results: vec![],
            error: None,
            project: PathBuf::new(),
            late_ok: false,
            late: false,
            files: None,
            model_reads: 0,
            queued_at: SystemTime::now(),
            finished_at: None,
            by: None,
        };
        let id = job.id;
        self.jobs.insert(target, job);
        Ok(id)
    }

    /// `POST /gate/world/ids {session, job, unit, nodes, path?}` (plugin, during a pull): which
    /// `GateId` each instance gets (see `world::ids`). Answers `{set: [[index, id]],
    /// refused: [[index, why]]}`, indexes into `nodes` from 0. A script at a path the job's
    /// `code` delivers is refused too (design world.md 9, "code belongs to the project"), placed
    /// from `path`, the unit root's path in the copy (else the path the job asked for).
    fn world_ids(&mut self, body: &[u8]) -> (u16, Value) {
        let v: Value = match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => return refuse(400, format!("bad ids request: {e}")),
        };
        let session = v["session"].as_str().unwrap_or("").to_string();
        let unit = v["unit"].as_str().unwrap_or("").to_string();
        let nodes: Vec<crate::world::ids::ScanNode> = match serde_json::from_value(v["nodes"].clone()) {
            Ok(n) => n,
            Err(e) => return refuse(400, format!("bad ids request nodes: {e}")),
        };
        let Some(w) = v["job"].as_u64().and_then(|j| self.world_work(&session, j)) else {
            return refuse(404, "no such world job in flight for this session");
        };
        let base = w.bases.get(&unit).cloned().unwrap_or_default();
        // a pull from the shared place (D15): a duplicated GateId (a person's copy-paste) refuses
        // the unit instead of being re-given, as a land does (no write gate can't prove right)
        let shared_pull = w.kind == "pull" && w.spec["shared"] == true;
        let dups = if shared_pull { crate::world::ids::duplicates(&nodes) } else { vec![] };
        let mut a = if dups.is_empty() { crate::world::ids::assign(&nodes, &base, &mut crate::world::ids::fresh_id) } else { crate::world::ids::Assignment { set: vec![], refused: dups } };
        if !w.code.is_empty() {
            let asked = w.spec["units"].as_array().into_iter().flatten().find(|u| u["id"] == unit.as_str()).and_then(|u| u["path"].as_str());
            if let Some(root) = v["path"].as_str().or(asked) {
                let more: Vec<(usize, String)> = code_refusals(&nodes, root, &w.code).into_iter().filter(|(i, _)| !a.refused.iter().any(|(k, _)| k == i)).collect();
                a.refused.extend(more);
            }
        }
        if shared_pull && !a.refused.is_empty() {
            // nothing is written into the shared place for a unit the pull refuses
            a.set.clear();
        }
        (200, json!({"set": a.set, "refused": a.refused}))
    }

    /// `POST /gate/world/blob?session=&job=&unit=&part=&parts=` (plugin): one part of a unit's
    /// serialization, the raw bytes as the body (parts of up to 1 MB, from 0).
    fn world_upload(&mut self, url: &str, body: &[u8]) -> (u16, Value) {
        let q = |k: &str| query(url, k).unwrap_or_default();
        let (session, unit) = (q("session"), q("unit"));
        let (Ok(job), Ok(part), Ok(parts)) = (q("job").parse::<u64>(), q("part").parse::<u64>(), q("parts").parse::<u64>()) else {
            return refuse(400, "a blob upload names job, unit, part and parts");
        };
        let Some(w) = self.world_work(&session, job) else {
            return refuse(404, "no such world job in flight for this session");
        };
        let push = w.kind == "push";
        let got = w.parts.entry(unit.clone()).or_default();
        got.insert(part, body.to_vec());
        if got.len() as u64 >= parts && (0..parts).all(|k| got.contains_key(&k)) {
            let whole: Vec<u8> = got.values().flat_map(|b| b.iter().copied()).collect();
            w.parts.remove(&unit);
            // a push's model just written: its fingerprint is the stamp the plugin sets now
            let answer = if push && unit.ends_with("~written") {
                match crate::models::fingerprint(&whole) {
                    Ok(fp) => json!({"ok": true, "fp": fp}),
                    Err(e) => json!({"ok": true, "fpError": e}),
                }
            } else {
                json!({"ok": true})
            };
            w.incoming.insert(unit, whole);
            return (200, answer);
        }
        (200, json!({"ok": true}))
    }

    /// `GET /gate/world/blob?job=&unit=[&session=]`: with `session` (the plugin, during the job)
    /// ours' rbxm the job carries; without (the CLI, after it) the serialization the plugin
    /// uploaded. Raw bytes.
    ///
    /// A terrain job's blob is handed out once, then dropped: every `.vox` is 295 KB and the
    /// last `HISTORY` jobs stay (a box a pull wrote is in the worktree by then).
    pub fn world_download(&mut self, url: &str) -> Result<Vec<u8>, (u16, Value)> {
        let unit = query(url, "unit").unwrap_or_default();
        let job = query(url, "job").and_then(|j| j.parse::<u64>().ok()).unwrap_or(0);
        let missing = || refuse(404, format!("job {job} holds no unit file for {unit}"));
        match query(url, "session") {
            Some(session) => {
                let j = self.jobs.values().find(|j| j.id == job && j.sent_session.as_deref() == Some(session.as_str())).ok_or_else(missing)?;
                j.world.as_ref().or(j.files.as_ref()).and_then(|w| w.outgoing.get(&unit)).cloned().ok_or_else(missing)
            }
            None => {
                if let Some(w) = self.history.get_mut(&job).and_then(|j| j.world.as_mut()).filter(|w| w.spec["terrain"].is_object()) {
                    return w.incoming.remove(&unit).ok_or_else(missing);
                }
                let j = self.find_job(job).ok_or_else(missing)?;
                j.world.as_ref().or(j.files.as_ref()).and_then(|w| w.incoming.get(&unit)).cloned().ok_or_else(missing)
            }
        }
    }

    fn outbox(&mut self, session: &str) -> (u16, Value) {
        let Some(target) = self.target_of_session(session) else {
            return (409, json!({"error": "unknown session"}));
        };
        self.heard(&target);
        let s = self.sessions.get_mut(&target).unwrap();
        s.last_seen = Instant::now();
        if std::mem::take(&mut s.gone_noted) {
            let what = session_noun(s);
            self.events().info(format!("{what} back"));
        }
        // The play guard at the hand-out: a push or world job queued before the copy started
        // playing is given up unsent (design shared-studios.md part 5).
        if let (Some(id), Some(st)) = (target.copy(), &self.studios) {
            let queued = self.jobs.get(&target).is_some_and(|j| j.state == JobState::Queued && j.regen.is_none() && j.record.is_empty());
            if let Some(why) = queued.then(|| st.in_use(id)).flatten() {
                let mut j = self.jobs.remove(&target).unwrap();
                let noun = job_noun(&j);
                j.give_up(&format!("copy {id} started playing ({why}) before the {noun} was sent: nothing was applied; run it again once the play ends"));
                let label = crate::requester::label_of(j.by.as_ref());
                self.events().record("warn", "playRefuse", format!("refused {noun} {} into copy {id} for {label}: it is playing", j.id), json!({"id": id, "job": j.id, "requester": j.by.as_ref().map(crate::requester::Requester::json), "why": why}), None);
                self.archive(j);
                return (200, json!({"job": null}));
            }
        }
        match self.jobs.get_mut(&target).filter(|j| j.state == JobState::Queued) {
            Some(j) => {
                j.state = JobState::Sent;
                j.sent_at = Some(Instant::now());
                j.sent_session = Some(session.to_string());
                if let Some(w) = &j.world {
                    (200, json!({"job": j.id, "world": w.spec}))
                } else if let Some(r) = &j.regen {
                    (200, json!({"job": j.id, "regen": r}))
                } else if j.record.is_empty() {
                    (200, json!({"job": j.id, "ops": j.ops}))
                } else {
                    (200, json!({"job": j.id, "ops": j.record, "record": true}))
                }
            }
            None => match self.take_test(&target) {
                // only ever for the session of the copy the run is in, and only once
                Some(op) => (200, json!({"job": null, "test": op})),
                None => (200, json!({"job": null})),
            },
        }
    }

    /// The report of push `id`, in flight or finished.
    pub fn job_report(&self, id: u64) -> Option<Value> {
        self.find_job(id).map(Job::report)
    }

    /// Queues the `test` op for copy `id`'s plugin.
    pub fn queue_test(&mut self, id: &str, op: Value) {
        self.test_ops.insert(id.to_string(), op);
    }

    /// Whether copy `id`'s `test` op still waits for its plugin to take it.
    pub fn test_queued(&self, id: &str) -> bool {
        self.test_ops.contains_key(id)
    }

    /// Takes the `test` op queued for `target`, if any.
    pub fn take_test(&mut self, target: &Target) -> Option<Value> {
        self.test_ops.remove(target.copy()?)
    }

    /// `gate test --copy` run `run` begins in copy `id`: Err when the copy isn't up and free
    /// (`retry`: it will be in a moment). Until [`Gate::end_copy_test`] no push, world job,
    /// refresh or second run starts in it; the check and the mark are one hold of the Gate lock.
    pub fn begin_copy_test(&mut self, id: &str, run: &str) -> Result<(), (u16, Value)> {
        use crate::studios::Hold;
        let target = Target::Copy(id.to_string());
        if let Some(other) = self.copy_tests.get(id) {
            return Err(refuse(409, format!("copy {id} is already running gate test --copy ({other}); one at a time in a copy. Run it again once that is done, or run gate test without --copy")));
        }
        if self.world_command(id).is_some() {
            return Err(retry(format!(
                "copy {id} is in the middle of a gate world command (its next job comes in a moment); the test starts once that command ends. If none is running, it frees itself within {} s",
                crate::patience(WORLD_HOLD).as_secs()
            )));
        }
        let (hold, refusal) = self.studios.as_ref().map_or((Hold::NotHeld, None), |st| (st.hold(id), st.test_refusal(id)));
        if hold == Hold::Booting {
            return Err(retry_boot(format!("copy {id}'s Studio is still starting"), self.boot_wait(id)));
        }
        let Some(s) = self.sessions.get(&target).filter(|s| s.live() && hold == Hold::Running) else {
            if let Some(why) = self.signed_out(id) {
                return Err(refuse(409, format!("copy {id} has no Studio connected. {why}")));
            }
            return Err(refuse(409, format!("copy {id} has no Studio connected: start it with gate studio up {id} (gate copy list shows its state), or run gate test without --copy")));
        };
        if !s.features.iter().any(|f| f == crate::copytest::FEATURE) {
            return Err(refuse(
                409,
                format!("the Gate plugin in copy {id} is older than this gate and can't run tests there: run `gate plugin install`, then `gate studio down {id}` and `gate studio up {id}`; or run gate test without --copy"),
            ));
        }
        if let Some(r) = refusal {
            return Err(r);
        }
        if !s.initial_done {
            return Err(retry(format!("copy {id}'s Studio is still uploading its scripts")));
        }
        if let Some(r) = self.copy_closed(&target) {
            return Err(r);
        }
        if let Some(j) = self.jobs.get(&target) {
            return Err(retry(format!("{} {} to {target} is still being applied", job_noun(j), j.id)));
        }
        self.copy_tests.insert(id.to_string(), run.to_string());
        Ok(())
    }

    /// The `gate test --copy` run in copy `id` is over.
    pub fn end_copy_test(&mut self, id: &str) {
        self.copy_tests.remove(id);
    }

    /// Why copy `id` can't be restarted now: a job (push, world, test) still running in it.
    pub fn copy_job(&self, id: &str) -> Option<String> {
        if let Some(run) = self.copy_tests.get(id) {
            return Some(format!(
                "copy {id} is in use: gate test --copy ({run}) is still running in it. Refreshing restarts its Studio, which would end that. Run gate copy refresh {id} again once it is done"
            ));
        }
        let j = self.jobs.get(&Target::Copy(id.to_string())).filter(|j| matches!(j.state, JobState::Queued | JobState::Sent))?;
        Some(format!(
            "copy {id} is in use: {} {} is still running in it. Refreshing restarts its Studio, which would end that. Run gate copy refresh {id} again once it is done",
            job_noun(j),
            j.id
        ))
    }

    /// `gate copy refresh <id>` begins: refused (why) while a job runs in the copy, else the copy
    /// is marked so that no push or world job starts in it until [`Gate::end_refresh`], since its
    /// Studio is about to be stopped. The check and the mark are one hold of the Gate lock.
    pub fn begin_refresh(&mut self, id: &str) -> Result<(), String> {
        if let Some(why) = self.copy_job(id) {
            return Err(why);
        }
        if self.reclaiming.contains(id) {
            self.touched(&Target::Copy(id.to_string()), "request during a reclaim");
            return Err(reclaiming_words(id));
        }
        if !self.refreshing.insert(id.to_string()) {
            return Err(format!("copy {id} is in use: another gate copy refresh of it is running. Run gate copy refresh {id} again once it is done"));
        }
        Ok(())
    }

    /// The refresh of copy `id` is over: jobs may start in it again. `stopped`: its Studio was
    /// stopped, so its old session ends too, in the same hold (a push let in before that would
    /// be sent to the dead Studio's session).
    pub fn end_refresh(&mut self, id: &str, stopped: bool) {
        if stopped {
            self.end_copy_session(id);
        }
        self.refreshing.remove(id);
    }

    /// The refusal of a push or world job into `target`, in this order: `gate test --copy` runs
    /// in it (first: the run puts the copy in run mode, which its plugin reports as playing, and
    /// the agent must be told to wait for its run, not to stop a play), `gate copy refresh`
    /// restarts it, a reclaim stops it (all `retry`: the CLI and the first push on connect try
    /// again), or it plays (design shared-studios.md part 5: 409 `playing`, no `retry` unless the
    /// last play report is over [`PLAY_SETTLE`] old; the CLI exits 2). Lock order Gate -> Studios.
    pub fn copy_closed(&self, target: &Target) -> Option<(u16, Value)> {
        let id = target.copy()?;
        if let Some(run) = self.copy_tests.get(id) {
            return Some(retry(format!("gate test --copy ({run}) is running in copy {id}")));
        }
        if self.refreshing.contains(id) {
            return Some(retry(format!("copy {id} is being refreshed (gate copy refresh restarts its Studio); push again once it is back up")));
        }
        if self.reclaiming.contains(id) {
            // the attempt counts as use: unless the round has already begun to stop the copy, its
            // mark sees the copy busy and leaves it up (a world check takes seconds)
            self.touched(target, "request during a reclaim");
            return Some(retry(reclaiming_words(id)));
        }
        let st = self.studios.as_ref()?;
        let why = st.in_use(id)?;
        let mut v = json!({"error": format!("copy {id} is playing ({why}): gate doesn't push or run world jobs into a copy while it plays. Stop the play (start_stop_play, or EndTest), then run it again"), "playing": true});
        // the last play report is old enough that the play may just have ended (the edit plugin
        // says so on its next sweep, and a late report from Play's server can come after): ask
        // again; a play that goes on reports again within its heartbeat, and then it's final
        if st.play_age(id).is_some_and(|a| a > PLAY_SETTLE) {
            v["retry"] = json!(true);
        }
        Some((409, v))
    }

    /// Copies a reclaim round is stopping ([`crate::studios::ReclaimGate`]).
    pub fn reclaiming(&self) -> &BTreeSet<String> {
        &self.reclaiming
    }

    /// Ends copy `id`'s session (its Studio was stopped, or a new one is starting), so the next
    /// Studio for it can begin without waiting for the old session to go quiet.
    pub fn end_copy_session(&mut self, id: &str) {
        self.reclaim_kept.remove(id);
        self.sessions.remove(&Target::Copy(id.to_string()));
    }

    /// Drops everything serve holds for copy `id` (a finished test place).
    pub fn forget_copy(&mut self, id: &str) {
        let t = Target::Copy(id.to_string());
        self.sessions.remove(&t);
        self.test_ops.remove(id);
        self.world_holds.remove(id);
        let _ = std::fs::remove_dir_all(test_objects(self.serve_no, id));
        if let Some(mut j) = self.jobs.remove(&t) {
            let why = "the test place was stopped";
            j.give_up(why);
            self.events().warn(format!("{} {} to {t} failed: {why}", job_noun(&j), j.id));
            self.archive(j);
        }
    }

    fn applied(&mut self, v: Value) -> (u16, Value) {
        let session = v.get("session").and_then(Value::as_str).unwrap_or("");
        let current = self.target_of_session(session);
        if let Some(t) = &current {
            self.heard(t);
        }
        let id = v.get("job").and_then(Value::as_u64);
        let from_ok = |j: &Job| current.as_ref() == Some(&j.target) || j.sent_session.as_deref() == Some(session);
        let results = v.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
        // A record job's report carries the attributes as they are now (protocol 6).
        if let (Some(t @ Target::Place(_)), Some(attrs)) = (&current, v.get("gateAttrs").filter(|a| a.is_object() || a.is_array())) {
            let attrs = record_attrs(Some(attrs.clone()));
            if let Some(s) = self.sessions.get_mut(t) {
                s.gate_attrs = attrs;
            }
        }
        let live = self.jobs.iter().find(|(_, j)| Some(j.id) == id && j.state == JobState::Sent && from_ok(j)).map(|(t, _)| t.clone());
        if let Some(target) = live {
            let mut j = self.jobs.remove(&target).unwrap();
            j.results = results;
            j.state = JobState::Done;
            if j.is_mirror() {
                self.mirror_done(j);
                return (200, json!({"ok": true}));
            }
            self.note_done(&j);
            self.archive(j);
            return (200, json!({"ok": true}));
        }
        // Gate gave up on it (timeout or reconnect), but the ops did land: take the real results.
        if let Some(j) = id.and_then(|id| self.history.get_mut(&id)).filter(|j| j.late_ok && from_ok(j)) {
            j.results = results;
            j.state = JobState::Done;
            j.late = true;
            j.late_ok = false;
            j.error = None;
            j.finished_at = Some(SystemTime::now());
            match done_line(j) {
                Some((true, line)) => self.events().warn(format!("{line} (late)")),
                Some((false, line)) => self.events().info(format!("{line} (late)")),
                None => {}
            }
            return (200, json!({"ok": true, "late": true}));
        }
        if current.is_none() {
            return (409, json!({"error": "unknown session"}));
        }
        (404, json!({"error": "no such push in flight"}))
    }

    /// The served project a place is bound to.
    fn project_of(&self, place: u64) -> Option<&PathBuf> {
        self.projects.iter().find(|p| p.places.contains(&place)).map(|p| &p.project)
    }

    pub fn status(&self) -> Value {
        let mut ids: BTreeSet<u64> = self.sessions.keys().filter_map(Target::place).collect();
        ids.extend(self.projects.iter().flat_map(|p| p.places.iter().copied()));
        let places: Vec<Value> = ids
            .into_iter()
            .map(|id| {
                let st = self.stats.get(&id);
                let t = Target::Place(id);
                let mut v = json!({
                    "placeId": id,
                    "project": self.project_of(id),
                    "connected": false,
                    "commits": st.map(|s| s.commits).unwrap_or(0),
                    "lastCommit": st.and_then(|s| s.last_commit.clone()),
                    "lastError": st.and_then(|s| s.last_error.clone()),
                    "push": self.latest_job(&t).map(Job::report),
                });
                if let Some(s) = self.sessions.get(&t) {
                    for (k, x) in session_json(s).as_object().unwrap() {
                        v[k] = x.clone();
                    }
                    v["claims"] = json!(s.claims.len());
                }
                // the world mirror (W9): only for a place it is on for, or has run in
                let on = self.sessions.get(&t).is_some_and(|s| s.world_mirror);
                if on || st.is_some_and(|s| !s.world.is_empty()) {
                    let mut units = json!({});
                    if let Some(st) = st {
                        for (id, u) in &st.world {
                            units[id] = json!(u);
                        }
                    }
                    if let Some(s) = self.sessions.get(&t) {
                        for (id, at) in &s.world_dirty {
                            if units.get(id).is_none() {
                                units[id] = json!({"state": "waiting"});
                            }
                            units[id]["dirtySecs"] = json!(at.elapsed().as_secs());
                        }
                    }
                    v["worldMirror"] = json!({"on": on, "units": units, "notes": st.map(|s| s.world_notes.clone()).unwrap_or_default()});
                }
                v
            })
            .collect();
        let mut v = json!({
            "gate": env!("CARGO_PKG_VERSION"),
            "protocol": crate::PROTOCOL,
            "connected": self.sessions.values().any(Session::live),
            "projects": self.projects,
            "mirror": self.mirror.as_ref().map(|m| m.dir.clone()),
            "commits": self.commits,
            "lastError": self.last_error,
            "places": places,
        });
        if let Some(st) = &self.studios {
            let (_, list) = st.list();
            let mut copies = list.get("copies").cloned().unwrap_or(json!([]));
            for c in copies.as_array_mut().into_iter().flatten() {
                let t = Target::Copy(c["id"].as_str().unwrap_or("").to_string());
                c["session"] = self.sessions.get(&t).map(session_json).unwrap_or(Value::Null);
                c["push"] = self.latest_job(&t).map(Job::report).unwrap_or(Value::Null);
            }
            v["copies"] = copies;
            v["budget"] = list.get("budget").cloned().unwrap_or(Value::Null);
            v["queue"] = list.get("queue").cloned().unwrap_or(json!([]));
            v["audible"] = list.get("audible").cloned().unwrap_or(json!([]));
            if let Some(out) = list.get("signedOut") {
                v["signedOut"] = out.clone();
            }
        }
        v
    }
}

/// A session as `gate status` shows it.
fn session_json(s: &Session) -> Value {
    json!({
        "connected": s.live(),
        "secondsSinceSeen": s.last_seen.elapsed().as_secs(),
        "placeName": s.place_name,
        "userId": s.user_id,
        "scripts": s.place.scripts.len(),
        "folders": s.place.folders.len(),
        "initialDone": s.initial_done,
        "pending": s.pending.len(),
        // The landed record attributes (`GateLanded_*`, `GateLandLease_*`, `GateMinGate`).
        "gateAttrs": s.gate_attrs,
        // Studio's version() (plugin feature `studioVersion`; null from an older plugin).
        "studioVersion": s.studio_version,
    })
}

/// Words for a plugin too old for the world mirror (in the note `gate status` shows).
const WORLD_MIRROR_OLD: &str = "the Gate plugin in its Studio is older than this gate";

/// The plugin feature the world mirror needs that `s`'s plugin lacks, if any.
fn world_mirror_lacks(s: &Session) -> Option<&'static str> {
    [crate::world::live::MIRROR_FEATURE, crate::world::live::LIVE_READ_FEATURE].into_iter().find(|f| !s.features.iter().any(|x| x == f))
}

/// What a `scripts` answer tells the plugin about the world mirror: the landed units to watch
/// (and the instance budget, so it doesn't hang signals on units the mirror never reads). None
/// while the mirror is off, or for a plugin that can't take part: the plugin then tracks nothing.
fn world_mirror_answer(s: &Session) -> Option<Value> {
    if !s.world_mirror || world_mirror_lacks(s).is_some() {
        return None;
    }
    let (units, _) = crate::world::mirror::units_of(&s.gate_attrs);
    let list: Vec<Value> = units.iter().map(|u| json!({"id": u.id, "path": u.path})).collect();
    Some(json!({"units": list, "budget": {"instances": crate::world::live::BUDGET.instances}}))
}

/// A session's place or copy, as the event log names it.
fn session_noun(s: &Session) -> String {
    match &s.target {
        Target::Copy(id) => format!("copy {id}"),
        Target::Place(_) => label(s),
    }
}

fn label(s: &Session) -> String {
    if s.place_name.is_empty() { format!("place {}", s.place_id) } else { format!("{} ({})", s.place_name, s.place_id) }
}

fn snapshot_message(s: &Session) -> String {
    format!("Snapshot of {} from Studio: {} scripts\n\nGate-Place: {}\n", label(s), s.place.scripts.len(), s.place_id)
}

fn change_message(s: &Session) -> String {
    let n = s.pending.len();
    let mut msg = format!("Studio: {n} script{} changed in {}\n\n", if n == 1 { "" } else { "s" }, label(s));
    let mut lines: Vec<String> = s.pending.values().map(Pending::line).collect();
    lines.sort_by(|a, b| a[2..].cmp(&b[2..]));
    for l in lines.iter().take(40) {
        msg.push_str(l);
        msg.push('\n');
    }
    if lines.len() > 40 {
        msg.push_str(&format!("...and {} more\n", lines.len() - 40));
    }
    msg.push('\n');
    for t in &s.credits {
        msg.push_str(t);
        msg.push('\n');
    }
    msg.push_str(&format!("Gate-Place: {}\n", s.place_id));
    msg
}

/// `git push` of one branch with no prompts and a time limit, run without holding the Gate lock.
fn git_push(dir: &PathBuf, branch: &str) -> Result<(), String> {
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["push", "-q", "-u", "origin", branch])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run git push: {e}"))?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if status.success() {
                return Ok(());
            }
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = e.read_to_string(&mut err);
            }
            return Err(format!("git push {branch}: {}", err.trim()));
        }
        if started.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            return Err("git push took over 120 s and was stopped".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

const MAX_BODY: usize = 64 * 1024 * 1024;

/// How long the first push into a copy keeps retrying a busy target.
const FIRST_PUSH_PATIENCE: Duration = Duration::from_secs(120);

/// Sets its flag back to false when dropped, a panic included (serve's one reclaim round start
/// in flight).
struct Clear(Arc<AtomicBool>);

impl Drop for Clear {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Serve's [`crate::studios::ReclaimGate`]: the Gate side of a reclaim round. `claim` drops the
/// copies with gate work in them (a job queued or sent, a `gate test --copy` run, a `gate world`
/// hold, a refresh, a reclaim already) and marks the chosen ones in `Gate.reclaiming`, check and
/// mark in one hold (as `begin_refresh` does); from then on every job into them is refused with
/// `retry` ([`Gate::copy_closed`]). Never called under the Studios lock.
pub struct GateReclaim(pub Arc<Mutex<Gate>>);

impl crate::studios::ReclaimGate for GateReclaim {
    fn claim(&self, candidates: &[String], pick: &mut dyn FnMut(&[String]) -> Vec<String>) -> Vec<String> {
        let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let free: Vec<String> = candidates
            .iter()
            .filter(|id| g.copy_job(id).is_none() && g.world_command(id).is_none() && !g.refreshing.contains(*id) && !g.reclaiming.contains(*id) && !g.reclaim_kept_now(id))
            .cloned()
            .collect();
        let chosen = pick(&free);
        g.reclaiming.extend(chosen.iter().cloned());
        chosen
    }

    fn release(&self, ids: &[String], stopped: &[String]) {
        let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
        for id in stopped {
            g.end_copy_session(id);
        }
        for id in ids {
            g.reclaiming.remove(id);
        }
    }

    fn world_check(&self, id: &str, wait: Duration) -> crate::studios::WorldCheck {
        use crate::studios::WorldCheck;
        let verdict = self.check_world(id, wait);
        let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let keep = match &verdict {
            WorldCheck::Clean => None,
            WorldCheck::Unpulled(_) => Some(KEPT_UNPULLED),
            WorldCheck::Unknown(_) => Some(KEPT_UNKNOWN),
        };
        match (keep, verdict.why()) {
            (Some(k), Some(why)) => {
                g.reclaim_kept.insert(id.to_string(), (why, Instant::now() + k));
            }
            _ => {
                g.reclaim_kept.remove(id);
            }
        }
        verdict
    }
}

/// How long reclaim passes over a copy its world check kept: one with unpulled edits (a world job
/// that writes into it, or a new Studio, ends this sooner), and one it couldn't tell about.
const KEPT_UNPULLED: Duration = Duration::from_secs(300);
const KEPT_UNKNOWN: Duration = Duration::from_secs(60);

/// What a reclaim world check's read job brought back: results, and uploads by unit.
type CheckAnswer = (Vec<Value>, BTreeMap<String, Vec<u8>>);

/// The project whose world reclaim's check (and the plugin's baseline) reads for a copy.
#[derive(Debug, PartialEq, Eq)]
enum WorldProject {
    One(PathBuf),
    /// No project with a world folder for the copy's place.
    None,
    /// More than one: which is the copy's can't be told.
    Several(Vec<PathBuf>),
    /// A project that could be the copy's didn't read (merge-conflict markers mid-merge, a
    /// half-written file), or the project `gate copy new` recorded is gone from a worktree that
    /// is still there: whether it has a world folder can't be told.
    Unreadable(String),
}

/// [`WorldProject`] of copy `c`: the project `gate copy new` recorded (or the worktree's
/// `default.project.json`) when it has a world folder, else the one project file under the
/// worktree (three folders down at most) that serves the copy's place and has one. A candidate
/// that doesn't read is never taken as "no world folder".
fn world_project(c: &crate::copies::CopyEntry) -> WorldProject {
    let wt = c.worktree.as_ref().filter(|w| w.is_dir());
    if let (Some(p), Some(_)) = (&c.project, wt) {
        if !p.is_file() {
            return WorldProject::Unreadable(format!("its project file {} is gone from its worktree", p.display()));
        }
    }
    if let Some(p) = copy_project(c) {
        match crate::world::unpulled::has_world(&p) {
            Ok(true) => return WorldProject::One(p),
            Ok(false) => {}
            Err(e) => return WorldProject::Unreadable(e),
        }
    }
    let Some(wt) = wt else { return WorldProject::None };
    let mut found = vec![];
    let mut dirs = vec![(wt.clone(), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if depth < 3 && !name.starts_with('.') && !matches!(name.as_str(), "node_modules" | "target" | "out" | "dist") {
                    dirs.push((path, depth + 1));
                }
            } else if ft.is_file() && name.ends_with(".project.json") {
                match crate::world::unpulled::has_world(&path) {
                    Ok(true) if crate::project::serve_place_ids(&path).is_ok_and(|ids| ids.contains(&c.source_place)) => found.push(path),
                    Ok(_) => {}
                    Err(e) => return WorldProject::Unreadable(e),
                }
            }
        }
    }
    match found.len() {
        0 => WorldProject::None,
        1 => WorldProject::One(found.remove(0)),
        _ => {
            found.sort();
            WorldProject::Several(found)
        }
    }
}

impl GateReclaim {
    /// Reclaim's world check of copy `id` (design shared-studios.md, "After review"): the
    /// worktree's declared units and terrain, read by the copy's plugin (copy reads: they write,
    /// mark and stamp nothing, and touch none of the copy's clocks) and judged by
    /// `world::unpulled`. No lock is held while it waits.
    fn check_world(&self, id: &str, wait: Duration) -> crate::studios::WorldCheck {
        use crate::studios::WorldCheck;
        let (studios, worked) = {
            let g = self.0.lock().unwrap_or_else(|p| p.into_inner());
            (g.studios.clone(), g.world_worked.contains(id))
        };
        let Some(st) = studios else { return WorldCheck::Clean };
        let entry = match st.copies.get(id) {
            Ok(Some(e)) => e,
            Ok(None) => return WorldCheck::Clean,
            Err(e) => return WorldCheck::Unknown(format!("the copy registry didn't read ({e})")),
        };
        let project = match world_project(&entry) {
            WorldProject::One(p) => p,
            // no world folder to look at (the timer still guards), unless world jobs ran in it
            WorldProject::None if !worked => return WorldCheck::Clean,
            WorldProject::None => return WorldCheck::Unknown("world jobs ran in it, but gate finds no project with a world folder (gate.world) serving its place in its worktree".into()),
            WorldProject::Several(list) => {
                let names: Vec<String> = list.iter().map(|p| p.display().to_string()).collect();
                return WorldCheck::Unknown(format!("several projects with a world folder serve its place ({}), so gate can't tell which is its", names.join(", ")));
            }
            WorldProject::Unreadable(e) => return WorldCheck::Unknown(format!("gate can't tell whether it has a world folder: {e}")),
        };
        let plan = match crate::world::unpulled::plan(&project) {
            Ok(Some(p)) if !p.is_empty() => p,
            Ok(_) => return WorldCheck::Clean,
            Err(e) => return WorldCheck::Unknown(e),
        };
        let started = Instant::now();
        let clock = st.world_clock(id);
        // a copy that plays isn't read (the outbox would give the read up): clean only when it was
        // found clean in this Studio and nobody worked in it since (world job, edit, push, touch)
        if let Some(why) = st.in_use(id) {
            let g = self.0.lock().unwrap_or_else(|p| p.into_inner());
            let reuse = match (g.reclaim_clean.get(id), clock) {
                (Some((seq, at)), Some((now_seq, seen))) => *seq == now_seq && seen.is_none_or(|s| s < *at),
                _ => false,
            };
            return if reuse { WorldCheck::Clean } else { WorldCheck::Unknown(format!("it is playing ({why}), gate reads nothing from a copy while it plays, and it wasn't found clean before")) };
        }
        let trust_stamp = {
            let g = self.0.lock().unwrap_or_else(|p| p.into_inner());
            let s = g.sessions.get(&Target::Copy(id.to_string())).filter(|s| s.live());
            if s.is_some_and(|s| !s.features.iter().any(|f| f == crate::world::unpulled::CHECK_FEATURE)) {
                return WorldCheck::Unknown(format!("its Gate plugin is older than this gate (no `{}` feature), so it can't say what is unpulled: run gate plugin install, then gate studio down {id} and gate studio up {id}", crate::world::unpulled::CHECK_FEATURE));
            }
            s.is_some_and(|s| s.features.iter().any(|f| f == crate::world::unpulled::STAMP_AFTER_FEATURE))
        };
        let until = started + wait;
        let run = || -> Result<Vec<String>, String> {
            let mut out = vec![];
            if let Some(spec) = plan.check_spec() {
                let (rs, _) = self.check_read(id, spec, until, wait)?;
                let (unpulled, settle) = plan.units_checked(&rs, trust_stamp)?;
                out.extend(unpulled);
                if !settle.is_empty() {
                    // a settled read waits at least 0.5 s a unit: its own time on top
                    let more = wait + Duration::from_secs(settle.len() as u64);
                    let (rs, blobs) = self.check_read(id, plan.settled_spec(&settle), Instant::now() + more, more)?;
                    out.extend(plan.units_settled(&settle, &rs, &blobs)?);
                }
            }
            let mut terrain = vec![];
            for spec in plan.terrain_specs() {
                let (rs, _) = self.check_read(id, spec, until, wait)?;
                terrain.extend(rs);
            }
            out.extend(plan.terrain_unpulled(&terrain, trust_stamp)?);
            Ok(out)
        };
        let verdict = match run() {
            Ok(u) if u.is_empty() => WorldCheck::Clean,
            Ok(u) => WorldCheck::Unpulled(u),
            Err(e) => WorldCheck::Unknown(e),
        };
        let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
        match (&verdict, clock) {
            (WorldCheck::Clean, Some((seq, _))) => {
                g.reclaim_clean.insert(id.to_string(), (seq, started));
            }
            _ => {
                g.reclaim_clean.remove(id);
            }
        }
        verdict
    }

    /// Queues one read job `spec` for copy `id`'s plugin and waits for its answer until `until`; a
    /// job still in the slot then is taken out.
    fn check_read(&self, id: &str, spec: Value, until: Instant, wait: Duration) -> Result<CheckAnswer, String> {
        let target = Target::Copy(id.to_string());
        let job = {
            let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
            g.queue_check(&target, spec)?
        };
        loop {
            {
                let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(mut j) = g.history.remove(&job) {
                    if j.state != JobState::Done {
                        return Err(format!("its plugin's read failed: {}", j.error.unwrap_or_default()));
                    }
                    let mut w = j.world.take().ok_or("the read came back without its world part")?;
                    return Ok((j.results, std::mem::take(&mut w.incoming)));
                }
                if Instant::now() >= until {
                    if g.jobs.get(&target).is_some_and(|j| j.id == job) {
                        g.jobs.remove(&target);
                    }
                    return Err(format!("its plugin didn't answer the read within {} s", wait.as_secs_f64()));
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Gate {
    /// Whether reclaim's world check kept copy `id` lately ([`Gate::reclaim_kept`]).
    fn reclaim_kept_now(&self, id: &str) -> bool {
        self.reclaim_kept.get(id).is_some_and(|(_, until)| Instant::now() < *until)
    }

    /// Queues one of reclaim's world checks, a copy read job `spec`, in `target`'s push slot. It
    /// touches nothing: no activity, no hold. Err: why it can't be asked.
    fn queue_check(&mut self, target: &Target, spec: Value) -> Result<u64, String> {
        let s = self.sessions.get(target).filter(|s| s.live()).ok_or("its Studio's Gate plugin isn't connected")?;
        let feature = crate::world::unpulled::CHECK_FEATURE;
        if !s.features.iter().any(|f| f == feature) {
            return Err(format!("its Gate plugin is older than this gate (no `{feature}` feature), so it can't say what is unpulled: run gate plugin install, then restart its Studio"));
        }
        if !s.initial_done {
            return Err("its plugin is still uploading its scripts".into());
        }
        if let Some(j) = self.jobs.get(target) {
            return Err(format!("job {} is still in its slot", j.id));
        }
        // gate reads nothing from a copy that plays (the outbox would give the read up)
        if let Some(why) = target.copy().and_then(|id| self.studios.as_ref()?.in_use(id)) {
            return Err(format!("it is playing ({why}), and gate reads nothing from a copy while it plays"));
        }
        self.next_job += 1;
        let work = WorldWork {
            kind: "read".into(),
            models: false,
            spec,
            bases: BTreeMap::new(),
            code: BTreeMap::new(),
            outgoing: BTreeMap::new(),
            incoming: BTreeMap::new(),
            parts: BTreeMap::new(),
            mirror: None,
            check: true,
        };
        self.jobs.insert(target.clone(), Job::world_only(self.next_job, target.clone(), work));
        Ok(self.next_job)
    }
}

/// A `gate copy refresh` in flight ([`Gate::begin_refresh`]): dropped, even by a panicking
/// handler, it ends the refresh ([`Gate::end_refresh`]) so the copy never stays closed to jobs.
struct RefreshMark<'a> {
    gate: &'a Mutex<Gate>,
    id: &'a str,
    stopped: bool,
}

impl Drop for RefreshMark<'_> {
    fn drop(&mut self) {
        self.gate.lock().unwrap_or_else(|p| p.into_inner()).end_refresh(self.id, self.stopped);
    }
}

/// Pushes copy `id`'s project into it (its plugin just finished the first upload), retrying
/// while another push to it is in flight, and records the outcome for `gate copy list`.
fn first_push(gate: &Mutex<Gate>, studios: &crate::studios::Studios, id: &str, project: &Path) {
    let body = json!({"project": project.to_string_lossy(), "copy": id}).to_string();
    let started = Instant::now();
    let mut wait = Duration::from_millis(250);
    let outcome = loop {
        let (code, v) = push(gate, body.as_bytes());
        if code == 409 && v["retry"] == true && started.elapsed() < crate::patience(FIRST_PUSH_PATIENCE) {
            std::thread::sleep(wait);
            wait = (wait * 2).min(Duration::from_secs(4));
            continue;
        }
        break if code == 200 {
            json!({"state": "pushed", "job": v["job"], "ops": v["ops"], "refused": v["refused"], "project": project})
        } else {
            json!({"state": "failed", "error": v["error"], "project": project})
        };
    };
    studios.set_first_push(id, outcome);
}

fn respond(req: tiny_http::Request, status: u16, value: Value) {
    let header = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
    let resp = tiny_http::Response::from_string(value.to_string()).with_status_code(status).with_header(header).with_chunked_threshold(usize::MAX);
    let _ = req.respond(resp);
}

/// `POST /gate/projects {add, places?} | {remove}`: the project is loaded and checked without the
/// Gate lock (it reads files), then swapped in under it.
pub fn projects_request(gate: &Arc<Mutex<Gate>>, body: &[u8]) -> (u16, Value) {
    let v: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error": format!("bad request: {e}")})),
    };
    if let Some(p) = v["remove"].as_str() {
        return gate.lock().unwrap().remove_project(Path::new(p));
    }
    let Some(p) = v["add"].as_str() else {
        return (400, json!({"error": "the request names no project: {\"add\": <project file>} or {\"remove\": <project file>}"}));
    };
    let mut pins: Vec<u64> = v["places"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
    if pins.is_empty() {
        // a re-add (to re-read servePlaceIds) keeps the pins it was added with
        pins = gate.lock().unwrap().pins_for(&canonical(Path::new(p)).unwrap_or_else(|_| PathBuf::from(p)));
    }
    match served_project(Path::new(p), &pins) {
        Ok(s) => gate.lock().unwrap().add_project(s, pins),
        Err(e) => (400, json!({"error": e})),
    }
}

/// Serves requests until `stop` is set. Binds nothing itself: pass a server on 127.0.0.1.
pub fn serve(server: tiny_http::Server, gate: Arc<Mutex<Gate>>, stop: Arc<AtomicBool>) {
    let (studios, copies_elsewhere) = {
        let g = gate.lock().unwrap();
        (g.studios.clone(), g.copies_elsewhere.clone())
    };
    // The copy watchdog: its own thread, so a slow process query never stalls the plugins.
    let watchdog = studios.clone().map(|st| {
        let stop = stop.clone();
        let reclaim: Arc<dyn crate::studios::ReclaimGate> = Arc::new(GateReclaim(gate.clone()));
        // one reclaim round's start at a time, off this thread: it takes the Gate lock (mirror
        // commits run git under it), which must never hold up low-RAM stops and boot timeouts
        let starting = Arc::new(AtomicBool::new(false));
        std::thread::spawn(move || {
            let mut last = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
                if st.pass_due(last) {
                    last = Instant::now();
                    st.tick();
                    if !starting.swap(true, Ordering::SeqCst) {
                        let (st, reclaim, flag) = (st.clone(), reclaim.clone(), Clear(starting.clone()));
                        // its stops run on a thread of their own too: never a sleep here
                        std::thread::spawn(move || {
                            let _flag = flag;
                            let _ = st.reclaim_round(reclaim);
                        });
                    }
                }
            }
        })
    });
    // The copies' mute (Windows, design "Sound"): its own thread and COM apartment, only when
    // copies start from gate's own Studio folder (never for a stand-in Studio, so tests make no
    // audio calls).
    #[cfg(windows)]
    let mute = studios.clone().filter(|st| st.cfg.studio_root.is_some()).map(|st| {
        let stop = stop.clone();
        std::thread::spawn(move || crate::studios::mute_loop(&st, &stop))
    });
    let ticker = {
        let gate = gate.clone();
        let stop = stop.clone();
        let studios = studios.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(250));
                let (owed, firsts) = {
                    let mut g = gate.lock().unwrap();
                    g.tick();
                    let branches = std::mem::take(&mut g.push_owed);
                    (g.mirror.as_ref().map(|m| (m.dir.clone(), branches)), g.take_first_pushes())
                };
                if let Some(st) = &studios {
                    for (id, project) in firsts {
                        let (gate, st) = (gate.clone(), st.clone());
                        std::thread::spawn(move || first_push(&gate, &st, &id, &project));
                    }
                }
                if let Some((dir, branches)) = owed {
                    for branch in branches {
                        let result = git_push(&dir, &branch);
                        if let Err(e) = result {
                            let mut g = gate.lock().unwrap();
                            g.events().warn_once(format!("git push of {branch} failed: {e}"));
                            g.last_error = Some(e);
                        }
                    }
                }
            }
        })
    };
    while !stop.load(Ordering::Relaxed) {
        let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(250)) else { continue };
        let mut body = Vec::new();
        let read = req.as_reader().take(MAX_BODY as u64 + 1).read_to_end(&mut body);
        if read.is_err() {
            respond(req, 400, json!({"error": "could not read body"}));
            continue;
        }
        if body.len() > MAX_BODY {
            respond(req, 413, json!({"error": "body too large"}));
            continue;
        }
        let method = req.method().as_str().to_string();
        let url = req.url().to_string();
        let path = url.split('?').next().unwrap_or(&url).to_string();
        // A web page open in the person's browser can POST here without asking first; the CLI
        // never sends Origin, a browser always does. Guards the routes that change what serve
        // serves or stop it (the plugin never calls these).
        if method == "POST" && (path == "/gate/projects" || path == "/gate/serve/stop") && req.headers().iter().any(|h| h.field.equiv("Origin")) {
            respond(req, 403, json!({"error": "gate serve takes this only from the gate CLI on this computer, never from a web page"}));
            continue;
        }
        if method == "GET" && (path == "/gate/world/blob" || path == "/gate/test/files") {
            let got = if path == "/gate/test/files" {
                let runs = gate.lock().unwrap().tests.clone();
                let q = |k: &str| query(&url, k).unwrap_or_default();
                runs.files(&q("id"), &q("nonce")).map(|f| f.as_bytes().to_vec())
            } else {
                gate.lock().unwrap().world_download(&url)
            };
            match got {
                Ok(bytes) => {
                    let header = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/octet-stream"[..]).unwrap();
                    let _ = req.respond(tiny_http::Response::from_data(bytes).with_header(header).with_chunked_threshold(usize::MAX));
                }
                Err((status, value)) => respond(req, status, value),
            }
            continue;
        }
        if method == "POST" && path == "/gate/projects" {
            let (status, value) = projects_request(&gate, &body);
            respond(req, status, value);
            continue;
        }
        if method == "POST" && path == "/gate/serve/stop" {
            let handover = serde_json::from_slice::<Value>(&body).ok().is_some_and(|v| v["handover"] == json!(true));
            let mut reply = json!({"pid": std::process::id(), "handover": handover, "handedOver": [], "killedTests": [], "failed": []});
            if let (true, Some(st)) = (handover, &studios) {
                match st.hand_over() {
                    Ok(v) => {
                        for (k, x) in v.as_object().into_iter().flatten() {
                            reply[k] = x.clone();
                        }
                    }
                    Err(e) => {
                        respond(req, 500, json!({"error": e}));
                        continue;
                    }
                }
            }
            if let (true, Some(why)) = (handover, &copies_elsewhere) {
                reply["note"] = json!(format!("this serve runs no copies ({why}), so there was nothing to hand over"));
            }
            gate.lock().unwrap().events().info(if handover { "serve stopping (handover)" } else { "serve stopping" });
            respond(req, 200, reply);
            stop.store(true, Ordering::Relaxed);
            break;
        }
        if method == "POST" && path == "/gate/test/copy" {
            // Its own thread: it runs git and reads the project, and the plugins must keep talking.
            let gate = gate.clone();
            std::thread::spawn(move || {
                let (status, value) = crate::copytest::start(&gate, &body);
                respond(req, status, value);
            });
        } else if path == "/gate/test" || path == "/gate/test/result" || path == "/gate/test/started" {
            let (status, value) = match (method.as_str(), path.as_str()) {
                ("POST", "/gate/test") => crate::testrun::start(&gate, &body),
                ("GET", "/gate/test") => {
                    let runs = gate.lock().unwrap().tests.clone();
                    match query(&url, "id").and_then(|id| runs.get(&id)) {
                        Some(v) => (200, v),
                        None => (404, json!({"error": "no such test run"})),
                    }
                }
                ("POST", "/gate/test/result") => {
                    let runs = gate.lock().unwrap().tests.clone();
                    runs.post_result(&body)
                }
                ("POST", "/gate/test/started") => {
                    let runs = gate.lock().unwrap().tests.clone();
                    runs.post_started(&body)
                }
                _ => (404, json!({"error": format!("no route {method} {path}")})),
            };
            respond(req, status, value);
        } else if method == "POST" && path == "/gate/push" {
            // Its own thread, planning without the lock: git can be slow, and the plugins must
            // keep talking meanwhile.
            let gate = gate.clone();
            std::thread::spawn(move || {
                let (status, value) = push(&gate, &body);
                respond(req, status, value);
            });
        } else if let (Some(st), true) = (&studios, crate::studios::is_route(&method, &path)) {
            // Copy Studios start and stop outside the Gate lock, on their own thread: a stop
            // waits for the copy's plugin, whose outbox poll this loop has to answer.
            let st = st.clone();
            let gate = gate.clone();
            std::thread::spawn(move || {
                // A refresh restarts the copy's Studio: never under a job still running there,
                // and no job may start in the copy until it is over (`Gate::begin_refresh`, in
                // the same Gate lock hold as the check).
                let refresh = (path == "/gate/copy/refresh")
                    .then(|| serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["id"].as_str().map(String::from)))
                    .flatten();
                let busy = refresh.as_deref().and_then(|id| gate.lock().unwrap().begin_refresh(id).err());
                let (status, value) = match busy {
                    Some(why) => (409, json!({"error": why, "inUse": true})),
                    None => {
                        let mut mark = refresh.as_deref().map(|id| RefreshMark { gate: &gate, id, stopped: false });
                        let (status, value) = st.handle(&method, &path, &body).unwrap_or((404, json!({"error": "no route"})));
                        // A stopped Studio's session ends now, so the next Studio for that copy
                        // (`gate studio down` then `up`, or the one a refresh starts) may begin
                        // at once instead of being refused until the old session goes quiet.
                        let stopped = value["stopped"] == json!(true);
                        match (&mut mark, value["id"].as_str()) {
                            (Some(m), _) => m.stopped = stopped,
                            (None, Some(id)) if path == "/gate/studio/down" && stopped => gate.lock().unwrap().end_copy_session(id),
                            _ => {}
                        }
                        drop(mark);
                        (status, value)
                    }
                };
                respond(req, status, value);
            });
        } else if let (Some(why), true) = (&copies_elsewhere, crate::studios::is_route(&method, &path)) {
            respond(req, 409, json!({"error": why}));
        } else {
            let (status, value) = gate.lock().unwrap().handle(&method, &url, &body);
            respond(req, status, value);
        }
    }
    let _ = ticker.join();
    if let Some(w) = watchdog {
        let _ = w.join();
    }
    // Copies die with serve.
    if let Some(st) = &studios {
        st.stop_all();
    }
    // After the copies are down: an audio call that hangs must not keep them up or serve from
    // exiting, so the mute thread gets a short while and is then left behind.
    #[cfg(windows)]
    if let Some(m) = mute {
        if !join_within(m, Duration::from_secs(2)) {
            eprintln!("gate: the mute thread didn't stop (a Windows audio call hangs); serve exits without it");
        }
    }
}

/// Joins `h` if it ends within `wait`; false (and the thread left running) if it doesn't.
pub fn join_within(h: std::thread::JoinHandle<()>, wait: Duration) -> bool {
    let start = Instant::now();
    while !h.is_finished() {
        if start.elapsed() >= wait {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = h.join();
    true
}

#[cfg(test)]
mod join_tests {
    use super::*;

    /// A thread that hangs (an audio call that never returns) is left behind after the wait;
    /// one that ends is joined.
    #[test]
    fn a_hung_thread_is_left_behind_after_a_short_wait() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let hung = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        let start = Instant::now();
        assert!(!join_within(hung, Duration::from_millis(200)));
        assert!(start.elapsed() < Duration::from_secs(5));
        drop(tx); // lets it end
        assert!(join_within(std::thread::spawn(|| {}), Duration::from_secs(5)));
    }
}

#[cfg(test)]
mod model_read_tests {
    use super::*;

    pub(super) fn session(target: &Target, id: &str) -> Session {
        Session {
            id: id.into(),
            client: String::new(),
            target: target.clone(),
            place_id: 7,
            source_place: None,
            place_name: String::new(),
            user_id: None,
            place: Place::default(),
            initial_done: true,
            snapshot_pending: false,
            dirty: false,
            last_change: Instant::now(),
            first_dirty: None,
            pending: BTreeMap::new(),
            credits: BTreeSet::new(),
            claims: vec![],
            last_seen: Instant::now(),
            gate_attrs: BTreeMap::new(),
            features: vec![],
            test: false,
            studio_version: None,
            gone_noted: false,
            world_mirror: false,
            world_dirty: BTreeMap::new(),
            world_seen: BTreeSet::new(),
            world_batch: MIRROR_BATCH,
            world_next: Instant::now(),
            world_held: BTreeMap::new(),
        }
    }

    /// `gate copy refresh` restarts a copy's Studio: refused while a job runs in that copy.
    #[test]
    fn copy_job_names_a_job_in_flight_in_that_copy_only() {
        let mut g = Gate::new(None, vec![], vec![], Duration::from_secs(1), false);
        let t = Target::Copy("c".into());
        g.sessions.insert(t.clone(), session(&t, "s1"));
        assert_eq!(g.copy_job("c"), None);
        let snap = PushSnapshot { by: None, share: false, session: "s1".into(), target: t.clone(), place: Place::default(), landed: 0, attrs: BTreeMap::new(), features: vec![], serve_no: 0 };
        let job = g.queue_model_read(&snap, &[vec!["ReplicatedStorage".to_string(), "A".to_string()]]).unwrap();
        let why = g.copy_job("c").expect("a job in flight in copy c");
        assert!(why.contains(&format!(" {job} is still running in it")) && why.contains("gate copy refresh c again"), "{why}");
        assert_eq!(g.copy_job("other"), None, "another copy's job doesn't count");
        g.jobs.get_mut(&t).unwrap().state = JobState::Failed;
        assert_eq!(g.copy_job("c"), None, "a finished job doesn't count");
    }

    /// `gate copy refresh` marks the copy in the same Gate lock hold as its job check: until the
    /// refresh ends no push, models read or world job starts in it (a retry, so the CLI and the
    /// first push on connect try again), and a second refresh of it is refused.
    #[test]
    fn a_copy_being_refreshed_takes_no_job_until_the_refresh_ends() {
        let mut g = Gate::new(None, vec![], vec![], Duration::from_secs(1), false);
        let t = Target::Copy("c".into());
        let mut s = session(&t, "s1");
        s.features = vec!["world".into()];
        g.sessions.insert(t.clone(), s);
        let snap = g.push_snapshot(&t, false, None).unwrap();
        g.begin_refresh("c").unwrap();
        let refused = |r: (u16, Value)| {
            assert_eq!((r.0, &r.1["retry"]), (409, &json!(true)), "{}", r.1);
            assert!(r.1["error"].as_str().unwrap().contains("copy c is being refreshed"), "{}", r.1);
        };
        refused(g.push_snapshot(&t, false, None).err().expect("a push snapshot of a copy being refreshed"));
        // a push planned before the refresh began isn't installed either
        refused(g.install(&snap, Route { target: t.clone(), project: PathBuf::new(), test: false }, deliver::PlanOut::default()));
        refused(g.queue_model_read(&snap, &[vec!["ReplicatedStorage".to_string(), "A".to_string()]]).unwrap_err());
        let world = json!({"copy": "c", "kind": "read", "units": []}).to_string();
        refused(g.world_job(world.as_bytes()));
        assert!(g.begin_refresh("c").unwrap_err().contains("another gate copy refresh of it is running"));
        let other = Target::Copy("other".into());
        g.sessions.insert(other.clone(), session(&other, "s9"));
        assert!(g.push_snapshot(&other, false, None).is_ok(), "another copy isn't marked");
        // a refresh that stopped the Studio ends its session in the same hold
        g.end_refresh("c", true);
        assert!(!g.sessions.contains_key(&t), "the stopped Studio's session lives on");
        g.sessions.insert(t.clone(), {
            let mut s = session(&t, "s2");
            s.features = vec!["world".into()];
            s
        });
        let (code, v) = g.world_job(world.as_bytes());
        assert_eq!(code, 200, "{v}");
        // and a job in flight refuses the next refresh, marking nothing
        assert!(g.begin_refresh("c").unwrap_err().contains("is still running in it"));
        assert!(!g.refreshing.contains("c"));
    }

    /// `gate world assets` jobs (W9-assets): copies only, and only into a plugin with `assets`
    /// (an older one is refused with words, never sent the job).
    #[test]
    fn assets_jobs_go_only_into_copies_whose_plugin_uploads() {
        let mut g = Gate::new(None, vec![], vec![], Duration::from_secs(1), false);
        let t = Target::Copy("c".into());
        let mut s = session(&t, "s1");
        s.features = vec!["world".into()];
        g.sessions.insert(t.clone(), s);
        let job = json!({"copy": "c", "kind": "assets", "units": [{"id": "hut", "path": "Workspace.Hut", "creator": {"type": "Group", "id": 5}, "max": 40}]}).to_string();
        let (code, v) = g.world_job(job.as_bytes());
        assert_eq!(code, 409, "{v}");
        assert!(v["error"].as_str().unwrap().contains("can't upload meshes or images (gate world assets): run `gate plugin install`"), "{v}");
        let shared = json!({"place": 1, "shared": true, "kind": "assets", "units": []}).to_string();
        let (code, v) = g.world_job(shared.as_bytes());
        assert_eq!(code, 400, "{v}");
        assert!(v["error"].as_str().unwrap().contains("uploads in your copy only"), "{v}");
        g.sessions.get_mut(&t).unwrap().features.push("assets".into());
        let (code, v) = g.world_job(job.as_bytes());
        assert_eq!(code, 200, "{v}");
        assert_eq!(g.jobs[&t].world.as_ref().unwrap().spec["kind"], "assets");
    }

    /// One gate world command's jobs keep the copy between them: `gate test --copy` waits (a
    /// retry, with words) from its first job until the command releases the copy, or until the
    /// mark lapses after a CLI that never released it; another command's release doesn't count.
    #[test]
    fn a_world_command_keeps_its_copy_from_copy_tests_between_its_jobs() {
        let mut g = Gate::new(None, vec![], vec![], Duration::from_secs(1), false);
        let t = Target::Copy("c".into());
        let mut s = session(&t, "s1");
        s.features = vec!["world".into(), "terrain".into()];
        g.sessions.insert(t.clone(), s);
        let waits = |g: &mut Gate| {
            let (code, v) = g.begin_copy_test("c", "run-1").expect_err("a test between two jobs of a world command");
            assert_eq!((code, &v["retry"]), (409, &json!(true)), "{v}");
            assert!(v["error"].as_str().unwrap().contains("copy c is in the middle of a gate world command"), "{v}");
        };
        // no hold: the run gets past it (and stops at the missing Studio)
        let (_, v) = g.begin_copy_test("c", "run-1").unwrap_err();
        assert!(v["error"].as_str().unwrap().contains("has no Studio connected"), "{v}");
        // the slots job of a push goes in and is done; the box jobs aren't queued yet
        let job = json!({"copy": "c", "kind": "apply", "units": [], "terrain": {"boxes": []}, "hold": "cmd-1"}).to_string();
        assert_eq!(g.world_job(job.as_bytes()).0, 200);
        g.jobs.remove(&t);
        waits(&mut g);
        assert_eq!(g.world_release(json!({"copy": "c", "hold": "cmd-2"}).to_string().as_bytes()), (200, json!({"released": false})));
        waits(&mut g);
        // the next job of the same command keeps it, then the command ends
        assert_eq!(g.world_job(job.as_bytes()).0, 200);
        g.jobs.remove(&t);
        waits(&mut g);
        assert_eq!(g.world_release(json!({"copy": "c", "hold": "cmd-1"}).to_string().as_bytes()), (200, json!({"released": true})));
        let (_, v) = g.begin_copy_test("c", "run-1").unwrap_err();
        assert!(v["error"].as_str().unwrap().contains("has no Studio connected"), "{v}");
        // a CLI killed before it released: the mark lapses
        assert_eq!(g.world_job(job.as_bytes()).0, 200);
        g.jobs.remove(&t);
        waits(&mut g);
        g.world_holds.get_mut("c").unwrap().1 = Instant::now().checked_sub(crate::patience(WORLD_HOLD) + Duration::from_secs(1)).unwrap();
        let (_, v) = g.begin_copy_test("c", "run-1").unwrap_err();
        assert!(v["error"].as_str().unwrap().contains("has no Studio connected"), "{v}");
        // a job without a hold (an older CLI) marks nothing
        let plain = json!({"copy": "c", "kind": "read", "units": []}).to_string();
        g.world_holds.clear();
        assert_eq!(g.world_job(plain.as_bytes()).0, 200);
        g.jobs.remove(&t);
        assert!(g.world_holds.is_empty());
    }

    #[test]
    fn a_retried_push_waits_on_the_same_models_read_still_running() {
        let mut g = Gate::new(None, vec![], vec![], Duration::from_secs(1), false);
        let t = Target::Place(7);
        g.sessions.insert(t.clone(), session(&t, "s1"));
        let snap = PushSnapshot { by: None, share: false, session: "s1".into(), target: t.clone(), place: Place::default(), landed: 0, attrs: BTreeMap::new(), features: vec![], serve_no: 0 };
        let p = |n: &str| vec!["ReplicatedStorage".to_string(), n.to_string()];
        let paths = vec![p("A"), p("B")];
        let first = g.queue_model_read(&snap, &paths).unwrap();
        // the push that gave up on it pushes again: its snapshot isn't refused, it gets the same
        // job, sent or not
        let again = g.push_snapshot(&t, false, None).unwrap();
        assert_eq!(g.queue_model_read(&again, &paths).unwrap(), first);
        g.jobs.get_mut(&t).unwrap().sent_session = Some("s1".into());
        assert_eq!(g.queue_model_read(&snap, &paths).unwrap(), first);
        // another read, or one sent to another Studio session: the slot is busy
        let busy = |r: Result<u64, (u16, Value)>| r.unwrap_err().1["error"].as_str().unwrap_or("").to_string();
        assert_eq!(busy(g.queue_model_read(&snap, &[p("A")])), format!("job {first} to {t} is still being applied"));
        assert_eq!(busy(g.queue_model_read(&snap, &[p("B"), p("A")])), format!("job {first} to {t} is still being applied"));
        g.jobs.get_mut(&t).unwrap().sent_session = Some("s0".into());
        assert!(busy(g.queue_model_read(&snap, &paths)).contains("still being applied"));
        // a push that needs no read plans, but isn't installed while the read holds the slot
        let plan = deliver::PlanOut::default();
        let route = Route { target: t.clone(), project: PathBuf::new(), test: false };
        let (code, v) = g.install(&again, route, plan);
        assert_eq!((code, v["error"].as_str().unwrap_or("")), (409, format!("push {first} to {t} is still being applied").as_str()));
        // a failed one is never waited on
        g.jobs.get_mut(&t).unwrap().sent_session = None;
        g.jobs.get_mut(&t).unwrap().state = JobState::Failed;
        assert!(g.queue_model_read(&snap, &paths).is_err());
    }
}

#[cfg(test)]
mod world_project_tests {
    use super::*;

    fn entry(wt: &Path, project: Option<&Path>) -> crate::copies::CopyEntry {
        serde_json::from_value(json!({
            "id": "c1", "file": wt.join("c1.rbxl"), "sourcePlace": 7, "base": "x", "worktree": wt,
            "commit": null, "project": project, "created": "2026-12-18T00:00:00Z",
        }))
        .unwrap()
    }

    /// A project mid-merge (conflict markers) or gone from a live worktree is never "no world
    /// folder": reclaim would stop a copy with unpulled unit edits on the timers alone.
    #[test]
    fn a_project_that_doesnt_read_is_unreadable_not_none() {
        let wt = std::env::temp_dir().join(format!("gate-worldproject-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wt);
        std::fs::create_dir_all(&wt).unwrap();
        let p = wt.join("default.project.json");
        std::fs::write(&p, r#"{"name": "x", "servePlaceIds": [7], "tree": {"$className": "DataModel"}}"#).unwrap();
        assert_eq!(world_project(&entry(&wt, Some(&p))), WorldProject::None);
        std::fs::write(&p, "<<<<<<< HEAD\n{\"name\": \"x\"}\n=======\n{}\n>>>>>>> main\n").unwrap();
        assert!(matches!(world_project(&entry(&wt, Some(&p))), WorldProject::Unreadable(_)));
        assert!(matches!(world_project(&entry(&wt, None)), WorldProject::Unreadable(_)));
        // the recorded project gone while its worktree is still there
        std::fs::remove_file(&p).unwrap();
        assert!(matches!(world_project(&entry(&wt, Some(&wt.join("game.project.json")))), WorldProject::Unreadable(_)));
        assert_eq!(world_project(&entry(&wt, None)), WorldProject::None);
        // a project with a world folder still reads as the copy's
        std::fs::write(&p, r#"{"name": "x", "servePlaceIds": [7], "gate": {"world": "world"}, "tree": {"$className": "DataModel"}}"#).unwrap();
        assert_eq!(world_project(&entry(&wt, Some(&p))), WorldProject::One(p.clone()));
        let _ = std::fs::remove_dir_all(&wt);
    }
}

#[cfg(test)]
mod query_tests {
    use super::query;
    #[test]
    fn decodes_roblox_url_encoding() {
        assert_eq!(query("/gate/outbox?session=19a%2D3", "session").as_deref(), Some("19a-3"));
        assert_eq!(query("/gate/push?id=4&x=1", "id").as_deref(), Some("4"));
        assert_eq!(query("/gate/outbox?session=bad%2", "session").as_deref(), Some("bad%2"));
        assert_eq!(query("/gate/outbox", "session"), None);
    }
}

#[cfg(test)]
mod remote_tests {
    use super::norm_remote;
    #[test]
    fn one_hosted_repo_in_every_url_form_is_one_remote() {
        let want = "github.com/someone/game";
        for url in [
            "https://github.com/Someone/Game.git",
            "https://github.com/someone/game/",
            "git@github.com:someone/game.git",
            "ssh://git@github.com/someone/game",
            "https://user@github.com/someone/game",
        ] {
            assert_eq!(norm_remote(url), want, "{url}");
        }
        assert_ne!(norm_remote("https://github.com/someone/other-game"), want);
        assert_eq!(norm_remote(r"C:\Users\x\Game\"), "c:/users/x/game");
    }
}

#[cfg(test)]
mod project_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_gone_projects_path_matches_however_it_is_spelled() {
        let saved = Path::new(r"C:\Users\x\gone\default.project.json");
        for spelling in [r"C:/Users/x/gone/default.project.json", r"c:\users\x\other\..\gone\.\default.project.json", r"\\?\C:\Users\x\gone\default.project.json"] {
            assert!(same_file(saved, Path::new(spelling)), "{spelling}");
        }
        assert!(!same_file(saved, Path::new(r"C:\Users\x\gone2\default.project.json")));
        assert_eq!(lexical_abs(Path::new("../gone/default.project.json"), Path::new(r"C:\Users\x\wt")), PathBuf::from(r"C:\Users\x\gone\default.project.json"));
    }

    #[test]
    fn the_implicit_project_is_served_but_not_saved_until_added() {
        let dir = std::env::temp_dir().join(format!("gate-transient-{}", std::process::id()));
        let a = dir.join("a").join("default.project.json");
        let b = dir.join("b").join("default.project.json");
        let mut g = Gate::new(None, vec![Served { project: a.clone(), places: vec![1] }, Served { project: b.clone(), places: vec![2] }], vec![], Duration::from_secs(1), false);
        g.transient = vec![a.clone()];
        g.pins.insert(b.clone(), vec![7]);
        let saved: Vec<PathBuf> = g.serve_state().projects.into_iter().map(|p| p.project).collect();
        assert_eq!(saved, vec![b.clone()]);
        // a re-add without --place keeps the pins; an add of the implicit one saves it
        assert_eq!(g.pins_for(&b), vec![7]);
        let (code, v) = g.add_project(Served { project: a.clone(), places: vec![1] }, vec![]);
        assert_eq!(code, 200, "{v}");
        assert_eq!(g.serve_state().projects.len(), 2);
        // a saved state that named projects never makes an any-place serve
        let mut m = Gate::new(None, vec![], vec![], Duration::from_secs(1), false);
        assert!(m.any_place);
        m.places_named();
        assert!(!m.any_place && m.places.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A props op's "already set" failure gains the land's take-over flag for the properties
    /// among its keys, on instances the flag would take keys over on (`takeable`), and says the
    /// attributes among them still block; attributes alone, scripts, a file's instance (a `.txt`
    /// StringValue) and other failures keep the plugin's words.
    #[test]
    fn take_hint_names_the_flag_only_for_properties_off_scripts() {
        let op = |class: &str, takeable: bool| Op::Props { path: vec!["Lighting".into(), "Sky".into()], class: class.into(), set: vec![], unset: vec![], stamp: "{}".into(), adopt: false, takeable };
        let one = "SunAngularSize is already set in Studio and gate didn't set it (gate push --adopt sets it)";
        let h = take_hint(&op("Sky", true), one);
        assert!(h.starts_with(one) && h.contains("of SunAngularSize there") && h.contains("with --take-values added to the same gate land command") && !h.contains("still block"), "{h}");
        let mixed = "@Look, Density are already set in Studio and gate didn't set them (gate push --adopt sets them)";
        let h = take_hint(&op("Atmosphere", true), mixed);
        assert!(h.contains("of Density there") && h.contains("--take-values") && h.contains("(@Look still blocks it: the flag never takes attributes"), "{h}");
        for (class, takeable, why) in [
            ("Atmosphere", true, "@Look is already set in Studio and gate didn't set it (gate push --adopt sets it)"),
            ("Script", false, "Disabled is already set in Studio and gate didn't set it (gate push --adopt sets it)"),
            ("StringValue", false, "Value is already set in Studio and gate didn't set it (gate push --adopt sets it)"),
            ("Sky", true, "SunAngularSize changed in Studio since gate looked"),
        ] {
            assert_eq!(take_hint(&op(class, takeable), why), why);
        }
    }

    /// A job's `taken` lists only what was taken: not the keys of a props op that failed (an
    /// attribute blocked it, nothing written) nor of an instance the push's own `dir` made.
    #[test]
    fn a_jobs_taken_leaves_out_failed_props_and_instances_it_made() {
        let path = |p: &str| p.split('.').map(String::from).collect::<Vec<_>>();
        let props = |p: &str| Op::Props { path: path(p), class: "Atmosphere".into(), set: vec![], unset: vec![], stamp: "{}".into(), adopt: false, takeable: true };
        let dir = |p: &str| Op::Dir { path: path(p), class: "Sky".into() };
        let line = |p: &str| format!("{p} ($properties Density: gate never set it here; ...)");
        let mut job = Job::world_only(1, Target::Place(7), WorldWork {
            kind: "push".into(),
            models: false,
            spec: Value::Null,
            bases: BTreeMap::new(),
            code: BTreeMap::new(),
            outgoing: BTreeMap::new(),
            incoming: BTreeMap::new(),
            parts: BTreeMap::new(),
            mirror: None,
            check: false,
        });
        job.world = None;
        job.ops = vec![dir("Lighting.Atmosphere"), props("Lighting.Atmosphere"), dir("Lighting.Sky"), props("Lighting.Sky"), dir("Lighting.Bloom"), props("Lighting.Bloom")];
        job.taken = vec![line("Lighting.Atmosphere"), line("Lighting.Sky"), line("Lighting.Bloom")];
        assert_eq!(job.report_body()["taken"], json!(job.taken), "before results: the plan's");
        job.results = vec![
            json!({"ok": true, "existed": true}),
            json!({"ok": true}),
            json!({"ok": true, "existed": true}),
            json!({"ok": false, "reason": "@Look, Density are already set in Studio and gate didn't set them"}),
            json!({"ok": true}),
            json!({"ok": true}),
        ];
        assert_eq!(job.report_body()["taken"], json!([line("Lighting.Atmosphere")]));
    }

    /// A land refused whole wrote nothing, so it took nothing over.
    #[test]
    fn a_whole_refusal_takes_nothing_over() {
        let route = Route { target: Target::Place(7), project: PathBuf::new(), test: false };
        let plan = deliver::PlanOut { taken: vec!["Lighting.Sky ($properties SunAngularSize: ...)".into()], ..Default::default() };
        assert_eq!(dry_report(&route, &plan)["taken"], json!(plan.taken));
        let v = whole_refusal(&route, &plan);
        assert_eq!((v["state"].as_str(), v["taken"].clone()), (Some("refused"), json!([])));
    }

    /// Hello says this serve takes template instances' values over (`gate land --take-values`
    /// refuses a serve that doesn't).
    /// `takeValues` (a 1.10.0 CLI's `--take-values`) is the wide scope; `takeServiceValues`
    /// alone (a 1.9.0 `--take-service-values`) keeps its services-only meaning.
    #[test]
    fn take_service_values_alone_stays_services_only() {
        let land = |extra: Value| {
            let mut l = json!({"repoId": "0123456789abcdef", "sha": "0123456789abcdef0123456789abcdef01234567"});
            l.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            land_push(Some(&l)).unwrap().unwrap()
        };
        let old = land(json!({"takeServiceValues": true}));
        assert_eq!((old.take_values, old.take_service_values), (false, true));
        let new = land(json!({"takeValues": true, "takeServiceValues": true}));
        assert!(new.take_values);
        let none = land(json!({}));
        assert_eq!((none.take_values, none.take_service_values), (false, false));
    }

    #[test]
    fn hello_says_take_values() {
        assert!(SERVE_FEATURES.contains(&"takeValues"));
    }

    /// Serve's Studios with copy `c` up in the fake Studio (`examples/gate-fake-studio`), on a
    /// private desktop and a temporary home; never Studio.
    #[cfg(windows)]
    fn studios_with_c(name: &str) -> (Arc<crate::studios::Studios>, PathBuf) {
        let fake = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("examples").join("gate-fake-studio.exe");
        assert!(fake.is_file(), "{} is missing: build the examples (cargo test builds them)", fake.display());
        let root = std::env::temp_dir().join(format!("gate-{name}-{}", std::process::id()));
        let home = root.join(".gate");
        let copies = crate::copies::Copies::new(&home);
        let file = copies.file("c");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"").unwrap();
        let e: crate::copies::CopyEntry = serde_json::from_value(json!({"id": "c", "file": file, "sourcePlace": 1, "version": 7, "base": "00", "worktree": null, "commit": null, "created": "2026-12-03T00:00:00Z"})).unwrap();
        copies
            .update(move |reg| {
                reg.copies.push(e);
                Ok(())
            })
            .unwrap();
        let mut cfg = crate::studios::Config::new(crate::runner::Budget { min_free_after_launch_mb: 0, ..crate::runner::Budget::default() }, Arc::new(|| Ok(64 * 1024)));
        cfg.exe = Some(fake);
        cfg.desktop = "gate-studios-unit-test".into();
        cfg.log_dir = Some(home.join("logs"));
        let st = Arc::new(crate::studios::Studios::new(crate::copies::Copies::new(&home), cfg));
        let (code, v) = st.up("c");
        assert_eq!(code, 200, "{v}");
        (st, root)
    }

    /// The play guard: a copy that plays refuses pushes and world jobs (409 `playing`, no
    /// `retry`), one a reclaim is stopping says `retry` and how to bring it back, a dry run is
    /// never refused for play, and the real place never.
    #[cfg(windows)]
    #[test]
    fn copy_closed_refuses_a_playing_or_reclaiming_copy_and_lets_dry_runs_plan() {
        let (st, root) = studios_with_c("closed-playing");
        let mut g = Gate::new(None, vec![], vec![], Duration::from_millis(100), false);
        g.studios = Some(st.clone());
        let t = Target::Copy("c".into());
        assert!(g.copy_closed(&t).is_none(), "an idle copy is open");
        g.reclaiming.insert("c".into());
        let (code, v) = g.copy_closed(&t).unwrap();
        assert_eq!((code, &v["retry"]), (409, &json!(true)), "{v}");
        assert!(v["error"].as_str().unwrap().contains("being checked by a reclaim") && v["error"].as_str().unwrap().contains("gate studio up c --wait"), "{v}");
        // the refused attempt counts as use, so the round's mark finds the copy busy
        let (_, l) = st.list();
        let c = l["copies"].as_array().unwrap().iter().find(|c| c["id"] == "c").unwrap().clone();
        assert_eq!(c["lastActivity"].as_str(), Some("request during a reclaim"), "{c}");
        g.reclaiming.clear();
        assert!(st.playing("c", "edit"));
        let (code, v) = g.copy_closed(&t).unwrap();
        assert_eq!((code, &v["playing"], &v["retry"]), (409, &json!(true), &Value::Null), "{v}");
        assert!(v["error"].as_str().unwrap().starts_with("copy c is playing ("), "{v}");
        assert!(v["error"].as_str().unwrap().contains("start_stop_play"), "{v}");
        // a last report a few seconds old: the play may just have ended, so the CLI asks again
        // (a play that goes on reports again and the refusal is final)
        st.play_seen_ago("c", Duration::from_secs(5));
        let (code, v) = g.copy_closed(&t).unwrap();
        assert_eq!((code, &v["playing"], &v["retry"]), (409, &json!(true), &json!(true)), "{v}");
        assert!(st.playing("c", "edit"));
        // a push is refused for play; a dry run plans (here: refused only because no plugin is connected)
        let real = g.push_snapshot(&t, false, None).err().unwrap();
        assert_eq!(real.1["playing"], json!(true), "{}", real.1);
        let dry = g.push_snapshot(&t, true, None).err().unwrap();
        assert!(dry.1["playing"].is_null() && dry.1["error"].as_str().unwrap().contains("disconnected"), "{}", dry.1);
        assert!(g.copy_closed(&Target::Place(1)).is_none(), "the real place has no play guard");
        g.studios = None;
        drop(st);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// While `gate test --copy` runs in a copy, its plugin reports play (run mode): a push is told
    /// to wait for the run (`retry`), never to stop a play; a refresh says `retry` before play too.
    #[cfg(windows)]
    #[test]
    fn copy_closed_says_wait_for_the_copy_test_before_it_says_playing() {
        let (st, root) = studios_with_c("closed-copytest");
        let mut g = Gate::new(None, vec![], vec![], Duration::from_millis(100), false);
        g.studios = Some(st.clone());
        let t = Target::Copy("c".into());
        assert!(st.playing("c", "edit"));
        g.copy_tests.insert("c".into(), "run-1".into());
        let (code, v) = g.copy_closed(&t).unwrap();
        assert_eq!((code, &v["retry"], &v["playing"]), (409, &json!(true), &Value::Null), "{v}");
        assert!(v["error"].as_str().unwrap().contains("gate test --copy (run-1) is running in copy c"), "{v}");
        g.copy_tests.clear();
        g.refreshing.insert("c".into());
        let (_, v) = g.copy_closed(&t).unwrap();
        assert!(v["retry"] == true && v["error"].as_str().unwrap().contains("being refreshed"), "{v}");
        g.refreshing.clear();
        assert_eq!(g.copy_closed(&t).unwrap().1["playing"], json!(true));
        g.studios = None;
        drop(st);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A push that plans into a copy is use: reclaim's idle clock starts again then, not only
    /// once the plan is installed (a reclaim mid-plan cost the push). A dry run is no use.
    #[cfg(windows)]
    #[test]
    fn a_push_that_plans_into_a_copy_counts_as_use() {
        let (st, root) = studios_with_c("plan-touch");
        let mut g = Gate::new(None, vec![], vec![], Duration::from_millis(100), false);
        g.studios = Some(st.clone());
        let t = Target::Copy("c".into());
        g.sessions.insert(t.clone(), crate::server::model_read_tests::session(&t, "s1"));
        let activity = || st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == "c").unwrap()["lastActivity"].clone();
        assert!(g.push_snapshot(&t, true, None).is_ok());
        assert_ne!(activity(), json!("push"), "a dry run touches nothing");
        assert!(g.push_snapshot(&t, false, None).is_ok());
        assert_eq!(activity(), json!("push"));
        g.studios = None;
        drop(st);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A reclaim round marks only copies with no gate work in them, and the mark comes off when
    /// the round ends, also when it ends before any stop (the mark is dropped).
    #[test]
    fn a_reclaim_mark_comes_off_when_the_round_ends_early() {
        use crate::studios::ReclaimGate;
        let gate = Arc::new(Mutex::new(Gate::new(None, vec![], vec![], Duration::from_millis(100), false)));
        {
            let mut g = gate.lock().unwrap();
            g.refreshing.insert("b".into());
            g.copy_tests.insert("t".into(), "run-1".into());
            g.world_holds.insert("h".into(), ("cmd-1".into(), Instant::now()));
        }
        let rg: Arc<dyn ReclaimGate> = Arc::new(GateReclaim(gate.clone()));
        let mut offered = vec![];
        let all: Vec<String> = ["a", "b", "c", "t", "h"].iter().map(|s| s.to_string()).collect();
        let got = rg.claim(&all, &mut |free: &[String]| {
            offered = free.to_vec();
            vec!["a".to_string()]
        });
        assert_eq!(offered, vec!["a".to_string(), "c".to_string()], "a copy being refreshed, running gate test --copy or held by gate world is never offered");
        assert_eq!(got, vec!["a".to_string()]);
        assert!(gate.lock().unwrap().reclaiming.contains("a"));
        let (code, v) = gate.lock().unwrap().copy_closed(&Target::Copy("a".into())).unwrap();
        assert_eq!((code, &v["retry"]), (409, &json!(true)), "{v}");
        // a second round offers nothing already marked
        let again = rg.claim(&["a".to_string()], &mut |free: &[String]| free.to_vec());
        assert!(again.is_empty());
        // the round ends before stopping anything: the mark is dropped and comes off
        let mark = crate::studios::ReclaimMark { gate: rg.clone(), ids: got, stopped: vec![] };
        let t = std::thread::spawn(move || {
            let _m = mark;
            panic!("the round's thread failed");
        });
        assert!(t.join().is_err());
        assert!(gate.lock().unwrap().reclaiming.is_empty(), "the mark came off");
        assert!(gate.lock().unwrap().copy_closed(&Target::Copy("a".into())).is_none());
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).stdin(std::process::Stdio::null()).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A project folder git can't read is an error carrying git's own words and exit status,
    /// not a quiet "not in git"; a folder with no `.git` anywhere above it is still None.
    #[test]
    fn common_dir_reports_git_failure() {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("gate-common-dir-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("default.project.json");
        std::fs::write(&file, "{}").unwrap();
        // outside git: no error, just no repo
        assert_eq!(common_dir(&file), Ok(None));
        assert_eq!(repo_key(&file), Ok(None));
        git(&dir, &["init", "-q"]);
        let healthy = common_dir(&file).unwrap().expect("a repo");
        assert_eq!(healthy, canonical(&dir.join(".git")).unwrap());
        // a repo format this git doesn't know: git refuses to read the folder
        git(&dir, &["config", "core.repositoryformatversion", "99"]);
        let e = common_dir(&file).unwrap_err();
        assert!(e.starts_with("git couldn't read ") && e.contains(&dir.display().to_string()), "{e}");
        assert!(e.contains("99") && e.contains("exit 128"), "{e}");
        assert_eq!(repo_key(&file).unwrap_err(), e, "the same failure, said the same way");
        assert_eq!(linked_clones(&file, &file).unwrap_err(), e);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pull's ids refuse a script at a path the project delivers (placed from the unit root's
    /// path), never a non-script there or a script elsewhere.
    #[test]
    fn code_refusals_refuse_scripts_at_the_projects_paths_from_the_root() {
        let n = |name: &str, class: &str, parent: i64| crate::world::ids::ScanNode { name: name.into(), class: class.into(), gid: None, parent };
        // Plinth > Code > (Script Door, Folder Lib), Base > Script Glow
        let nodes = [n("Plinth", "Model", -1), n("Code", "Folder", 0), n("Door", "Script", 1), n("Lib", "Folder", 1), n("Base", "Part", 0), n("Glow", "Script", 4)];
        let code: BTreeMap<String, String> = [("Workspace.Plinth.Code.Door", "src/Door.server.luau"), ("Workspace.Plinth.Code.Lib", "src/Lib.luau")].into_iter().map(|(k, f)| (k.to_string(), f.to_string())).collect();
        let r = code_refusals(&nodes, "Workspace.Plinth", &code);
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!(r[0].0, 2);
        assert!(r[0].1.starts_with(crate::world::cli::CODE_WHY) && r[0].1.contains("src/Door.server.luau delivers Workspace.Plinth.Code.Door"), "{r:?}");
        // the same unit moved in the copy: nothing at the project's paths
        assert!(code_refusals(&nodes, "Workspace.Moved.Plinth", &code).is_empty());
    }
}

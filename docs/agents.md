# gate for AI agents

gate puts code from git into live Team Create places without overwriting anyone's edits, and (with `--mirror`) records what Studio holds in git. This page is what an agent needs to drive it. How agents work on a gate place day to day (branch, copy, push, playtest, test, land) is the `roblox-gate` skill: `skill/SKILL.md`, installed with `gate skill install`.

## Commands

| Command | What it does |
|---|---|
| `gate serve [--project <file>]... [--mirror <repo>] [--place <id>]... [--quiet 15] [--git-push] [--share-bases] [--port 34880]` | The one long-running process per computer. Give one `--project` per place's project (lobby + game = two). Each project is bound to the places in its `servePlaceIds`; `--place` adds to it only when there is exactly one `--project`. Also serves what the last serve on that port served (`~/.gate/serve-<port>.json`; a saved project that is gone, broken or clashes is skipped with a line), and adopts the copy Studios a `gate serve stop --handover` left running. Only an explicit `--project` (or `gate serve add`) is saved: the `./default.project.json` picked up without `--project` is served but not saved, unless the saved file already lists it. `--mirror`: commit what Studio holds to that repo (see "Several places"); `--quiet`: seconds of quiet before a mirror commit; `--git-push`: push each mirror branch to `origin` after a commit; `--share-bases`: push `refs/gate/bases` (the texts gate merges against) to the project repo's `origin` after each push, so pushes from other clones can merge too (worktrees of one repo share them without it). |
| `gate serve add <project.json> [--place <id>]... [--json] [--port]` | Serve one more project on the running serve, no restart: its places' Studios connect by themselves. Already served: re-reads its `servePlaceIds` and keeps its `--place` pins unless new ones are given (remove + add clears them). Refused (exit 1): no places, or a place another served project holds (`gate serve remove` that one first). Saved for the next `gate serve`. JSON: `{projects, places, anyPlace, unloaded, saved, added: {project, places}, again, warnings?}`. |
| `gate serve remove <project.json> [--json] [--port]` | Stop serving a project; its places' live sessions end and their Studios are refused from then on. Also forgets a saved project that didn't load (`unloaded`; its file may be gone: any spelling of the path works). JSON: `{projects, places, anyPlace, unloaded, saved, removed, warnings?}`. Exit 1 when it isn't served (the error lists the served and the unloaded paths). |
| `gate serve stop [--handover] [--json] [--port]` | Stop the running serve and wait until its process has exited. Without `--handover` its copy Studios die with it. With `--handover` (for an upgrade: stop, install the new gate, `gate serve`) they keep running and the next serve adopts them: same pid, state kept, plugins reconnect by themselves; `gate test` runs end (`killedTests`). JSON: `{pid, handover, handedOver: [ids], killedTests: [ids], failed: [{id, error}], file?, note?, ms}` (`note`: a serve that runs no copies had nothing to hand over). After a handover the old serve starts no Studio (`studio up` gets a retryable refusal until the new serve is up). |
| `gate push [--project <file>] [--place <id>] [--shared] [--copy <id>] [--dry-run] [--json] [--adopt] [--force] [--port]` | Deliver a built project now: into this worktree's copy when it has one, else into its place. `--shared` (or `--place`) pushes into the shared place instead; `--copy` names a copy. Default project `./default.project.json`, else (no such file) the project this worktree's copy was made with (`gate copy new --project`). See "Push targets". |
| `gate land [--project <file>] [--place <id>] [--branch main] [--build <cmd>] [--dry-run] [--force] [--partial] [--init] [--wait <s>] [--again] [--min-gate <version>] [--replace [units]] [--take-ours <unit/GateId.prop>] [--code-only] [--take-service-values] [--json] [--port]` | Build `main`'s tip in `.gate/land`, plan `main`'s world units against the shared place, push the code into it (never a copy, even from a worktree that has one), then merge the world units that changed into it, and record it in the place (`ServerStorage.GateLanded_<repoId>`, cached in `refs/gate/landed/<placeId>`). A `main` the place's record already names, with no world unit waiting, pushes nothing (`alreadyLanded`, exit 0) unless `--again`. A world clash (main and a person changed the same thing) refuses the whole land before anything is written; `--partial` lands the rest. `--take-ours` settles one clash main's way, `--replace` lands the named units whole over live edits (none named: all), `--code-only` leaves the world alone, `--take-service-values` takes over service property keys gate never set in the place (see "Service properties"). Any refusal of something the land wants to write (a script clash, a property clash, a script gate didn't write) also refuses the whole land before anything is written (`wholeRefused`); `--partial` lands the rest, and the scripts another land doesn't hold (see "Provenance"). Deletions left in place don't block: they are listed under `kept`, and the land records. A place landed from another repo is refused before anything is pushed, `--init` too. See "Landing" and "World lands". |
| `gate test [paths...] [-t <regex>] [--project <file>] [--timeout 300] [--wait] [--json] [--port]` | Run the project's Jest specs in a fresh test place in a hidden Studio that the running serve starts and stops. Build first. Replaces jest-roblox. Default project `./test.project.json`, else `./default.project.json`. See "Testing". |
| `gate status [--json] [--port]` | Every place: connected or not, scripts, mirror commits, last push. |
| `gate sourcemap [--project <file>] [-o sourcemap.json]` | Rojo-format sourcemap for luau-lsp. |
| `gate plugin install [--path <dir>]` | Write the Gate Studio plugin into Studio's Plugins folder. Studio loads it on its next start. |
| `gate login [--client-id <id>] [--port 34881] [--json]` | Sign the person in with Roblox in their browser (OAuth + PKCE). Needs the person: they click Allow. Waits up to five minutes. |
| `gate logout [--json]` | Revoke the sign-in at Roblox and delete the stored tokens. |
| `gate whoami [--json]` | Who gate acts as: signed-in user, token expiry, any API key found (never the key itself). No network. |
| `gate doctor [--fix] [--json] [--port]` | Is this computer ready for gate: Studio, Studio's sign-in, the Gate plugin, gate's sign-in or API key, the hidden-Studio budget and free RAM, the serve, other plugins. Without `--fix` read-only; reports presence of a sign-in or key, never a value (`~/.gate/.env` isn't opened). `--fix` first moves the plugins in the way (Rojo's, JestRobloxRunner) into `~/.gate/plugins-moved/<time>/` (never deletes; prints how to move each back) and installs the Gate plugin when it is missing or stale (a newer gate's plugin, one with a higher protocol, is left alone and the fix fails); agents may run it. Exit 1 when a check or a fix step fails; warnings exit 0. See "`gate doctor --json`". |
| `gate place download <placeId> [--version <n>] [-o <file>] [--json]` | Download the place file: the latest Team Create save (about every 4 minutes), or a saved version. Default file `<placeId>.rbxl`. |
| `gate copy new [--id <id>] [--place <id>] [--project <file>] [--version <n>] [--no-live] [--json]` | Make a local copy of the place for this worktree: `~/.gate/copies/<id>/gate-<id>.rbxl`, marked as a copy. See "Copies". |
| `gate copy list [--json] [--port]` | Every copy: id, state, pid, RAM, idle seconds, place, version, worktree, file, `stale`; plus the hidden-Studio budget. Asks the running serve; without one every copy is `down`. |
| `gate copy rm <id> [--json] [--port]` | Stop the copy's Studio (through serve), delete its files and unregister it. Refused while a Studio gate didn't start has it open. |
| `gate copy refresh <id> [--json] [--port]` | Rebuild the copy from the place's newest save (downloaded, or the cached one when Roblox lists that version): its file is rewritten from it (marker kept) and, when serve runs its Studio, that Studio is stopped and started again, so the first push on connect puts the branch back (`firstPush` in `gate copy list`). World edits made only in the copy are lost: `gate world pull` them first. Refused (exit 1, `inUse: true` in the `--json` error) while the copy plays, runs a multiplayer test or a push or world job into it runs; also for a `gate test` place. The same save again changes nothing (`changed: false`). Without a serve the file is rewritten unless another Studio has it open. See `gate copy refresh --json`. |
| `gate copy prune [--json] [--port]` | Remove every stale copy: down copies whose worktree is gone, and `gate test` places whose run has ended (known only while serve runs). |
| `gate studio up <id> [--wait] [--wait-secs 600] [--json] [--port]` | Start the copy's Studio hidden (gate's hidden desktop on Windows, hidden from gate's copy of Studio's app on a Mac), held by the running serve. `--wait` waits for a free slot or enough free memory instead of failing, and says on stderr what it waits for (`waiting for memory: ...` with the numbers, again every 30 s, or `waiting for slot: ...`) (not for the boot: `gate copy list` shows `up` once its plugin connected). |
| `gate studio down <id> [--json] [--port]` | Stop the copy's Studio: serve kills it at once and saves nothing (a plugin can't close Studio). The copy's file stays. |
| `gate world add <path> [--id <id>] [--class <Class>] [--owned] [--copy <id>] [--project <file>] [--json] [--port]` | Declare a world unit at an instance path (`Workspace.Map.Harbor`) in `world/units.json` and, when your copy has it, mark it, give its instances ids and pull it. `--class` declares only when the copy doesn't have it yet. `--owned`: the code builds it (see "World lands"). A unit holding a script the project also delivers as code is refused and nothing is declared (exit 2, see "Scripts in units"). See "World". |
| `gate world pull [units...] [--copy <id>] [--json] [--port]` | Serialize units in your copy into `world/units/<id>.rbxm`: the bytes Studio wrote, ids for new instances, plus the `refs` and `joints` sidecars. A unit holding a script the project also delivers as code is `refused` (exit 2), scripts the project doesn't deliver are warned about (see "Scripts in units"). (`--from shared` isn't built: it refuses and says what to do instead.) |
| `gate world push [units...] [--dry-run] [--force] [--copy <id>] [--json] [--port]` | Make your copy's units match the worktree's files, by per-instance ops (each a compare-and-swap) or whole units. Copies only. |
| `gate world status [units...]` / `gate world diff [units...]` / `gate world diff <a.rbxm> <b.rbxm>` | Per unit, the file against the copy (`clean`, `ahead`, `editedInCopy`, ...); what changed, in words, keyed by `GateId`. Read-only. |
| `gate world adopt <unit> --shared [--place <id>] [--project <file>] [--json] [--port]` | Take over a declared unit that is already in the shared place but no land of this repo put there (a land refuses it, naming this command): under the land lease, mark it there and give it ids, write what the place holds into `world/units/<id>.rbxm` and its sidecars, commit that (the world folder only) on the current branch and stamp it in the place's landed record, so the next land merges from it. Needs a landed record (`gate land --init --code-only` first) and a world folder with nothing uncommitted, and refuses a unit already stamped. Merge the adopt commit into `main` before the next land: until then that land refuses the unit. Writes ids into the shared place: with the person's yes. JSON: `{placeId, unit, stamp, commit, warnings, exitCode}`. |
| `gate world merge <unit> [--ours \| --theirs] [--take <GateId>.<prop>=ours\|theirs]... [--dry-run] [--copy <id>] [--project <file>] [--json] [--port]` | Resolve a git conflict on a unit file (`git merge` left `world/units/<unit>.rbxm` unmerged) in your copy: base, ours and theirs from git, ours into the copy, theirs' changes applied per property, Studio's bytes pulled and the unit's files `git add`ed (you commit). Same-property clashes refuse until named. See "Unit file conflicts". |
| `gate world textconv <file>` | A unit file as text: git's diff driver for `world/**/*.rbxm` (set up by `add`/`pull`). |
| `gate skill install [--path <dir>] [--json]` | Write the `roblox-gate` agent skill (`SKILL.md` and `scripts/`) into `~/.claude/skills/roblox-gate` (or `--path`). Files already current are left alone; other files in the folder are kept. |
| `gate view <file> --shots <dir> \| --shot <out.png> \| --info [--json]` | Render a model or place file to PNGs without a window, or just count it; read-only, no serve. See "Seeing what you built". (`gate view <file>` opens a window for a person; `--register`/`--unregister`/`--status` are the person's file association, never an agent's.) |

Rules of thumb:

- **One serve per computer.** It listens on 127.0.0.1:34880, and every Studio's plugin talks to it. Several places at once are fine; don't start a second serve, `gate serve add` the project to the one serve instead (no restart).
- **One Studio per place.** A second Studio for a place that already has a live connection is refused. Team Create brings everyone's edits to that one Studio anyway.
- **Never touch the person's Studio to test.** Read `gate status` instead.
- **Commands find their project** in `./default.project.json`, else (no such file in the folder) in the project the worktree's copy was made with (`gate copy new --project`, kept in `~/.gate/copies.json`). With neither, the error says to pass `--project <file>`. This covers `push`, `land`, `sourcemap` and `gate world ...`.
- **Give gate time.** A push waits up to 2 minutes for a busy or still-booting copy (`waiting: ...` on stderr), then for Studio to apply. Run gate with a shell timeout of 5 minutes or more: a gate killed by its caller's timeout prints nothing, and whether the push happened is then unknown (`gate status` says).

## Exit codes

| Code | Meaning | What to do |
|---|---|---|
| 0 | ok | nothing |
| 1 | error: no serve, no Studio connected, bad or foreign project, Studio never applied the push, not signed in and no API key, sign-in failed or timed out, place not found, network | read the message: each says what to do next |
| 2 | push: some scripts were refused or not applied; place download or copy new: Roblox refused this sign-in or key for the place (401/403/409); land: refused by the guard (also: the place's record names a commit this clone lacks, another land holds the lease), or a world unit clashes with the shared place (nothing written, code included, unless `--partial`), or the push had refusals, or a world unit was refused, not applied or contended (the code landed) | push: see "Refusals" below; download: see "Signing in and downloads"; land: see "What to do when land refuses" |

`gate test` has its own meaning for 2: **0** every test passed, **2** a test failed or a spec file failed to load, **1** the tests couldn't run (no serve, no specs, no Jest, RuntimeLib changed, not enough free RAM for the test Studio, Studio didn't start, the push into the test place failed, `--timeout`, or no test ran at all).

`gate world`: **0** ok, **1** an error (no serve, no copy for this worktree, the copy's Studio not up or the job never finished, a bad project or unit file), **2** refused or not applied (a unit missing in the copy, duplicate ids, a unit edited in the copy since its last pull or push and no `--force`, ops whose compare-and-swap failed, or a push that still serializes differently: `drift`).

`gate doctor`: **0** every check is ok or only warns (no gate serve is a warning, not a failure), **1** a check failed, a `--fix` step failed (or your home folder can't be found). It never exits 2.

`gate copy` and `gate studio` errors (no such copy, an id that is taken or invalid, no place given, a copy still open in a Studio gate didn't start, no gate serve, no free slot or RAM, Studio failed to start) are exit 1.

## JSON

With `--json`, stdout holds exactly one JSON object and nothing else (progress such as "waiting: push 4 is still being applied" goes to stderr), on every path: usage errors (an unknown flag: exit 2, as without `--json`), a reply from serve gate can't read (exit 1, "whether the push happened is unknown"), giving up on a busy copy (exit 1, "nothing was pushed. Push again") and a crash of gate itself (`"gate crashed ..."`, exit 101) are JSON too. Errors look like this:

```json
{"error": "no Studio is connected to this gate serve. Open the place in Studio; ...", "exitCode": 1}
```

### `gate push --json`

```json
{
  "dryRun": false,
  "job": 7,
  "state": "done",
  "placeId": 1234567,
  "project": "C:/work/game/default.project.json",
  "ops": 12,
  "applied": 10,
  "unchanged": 240,
  "merged": ["ReplicatedStorage.TS.Shop"],
  "skipped": ["src/Notes.toml"],
  "refused": [
    {"path": "ServerScriptService.TS.Main", "reason": "edited in Studio and in the project: 1 conflicting change",
     "conflicts": [{"line": 12, "base": "local speed = 16\n", "studio": "local speed = 20\n", "git": "local speed = 24\n"}]},
    {"path": "ServerScriptService.TS.Other", "reason": "..."}
  ],
  "failed": [{"path": "ReplicatedStorage.TS.Util", "reason": "changed in Studio since gate looked"}],
  "error": null,
  "late": false,
  "queuedAt": 1764850000.2,
  "finishedAt": 1764850001.0,
  "target": "place:1234567",
  "copy": null,
  "warnings": [],
  "modelReads": 0,
  "exitCode": 2,
  "ms": 840
}
```

- `target`: where it went: `"place:<placeId>"` (the shared place) or `"copy:<id>"`. For a copy, `copy` is the id and `placeId` is null.
- `warnings`: always there, usually `[]`. Only pushes into the shared place ever warn; a push into a copy never does. The push still happened either way. Seven warnings exist: a push into a place that has been landed (the place holds a landed record for the project's repo, or `refs/gate/landed/<placeId>` exists in it) gets `"this place is landed from main through gate land; scripts this push changes that main lacks will be overwritten by the next land of a new main (or gate land --again) ..."`, and `--shared`/`--place` from a worktree that has a copy gets one naming the copy; `gate land` into a place without `GateMinGate` gets the third, and `gate land` of a project with properties or data files into a place whose `GateMinGate` is below 0.6.0 the fourth (see "Landing"), a land with world units into a place whose `GateMinGate` is below 0.6.0 the fifth (see "World lands"), and a land of a project with model files or `.csv` into a place whose `GateMinGate` is below 1.1.0 the sixth (see "Model files"), and a land (or `gate world adopt --shared`) into a place whose record holds terrain stamps and whose `GateMinGate` is below 1.4.0 the seventh (see "World lands"). Text mode prints each on stderr as `gate: WARNING: ...`; with `--json` they are only in `warnings`, never on stderr too.
- `state`: `done` or `failed` (`failed` comes with `error`, exit 1). A dry run says `planned`.
- `ops`: how many writes were sent. `applied` of them landed; `failed` lists the ones Studio didn't take.
- `merged`: scripts where a Studio edit and the project's change were merged line by line.
- `refused`: scripts gate would not write (Studio keeps its text) and instances whose properties it would not set (Studio keeps its values). Exit 2.
- `kept`: what the project dropped that gate left in place (edited in Studio, holding something that isn't gate's, kept with a sibling), each with `path` and `reason`. Reported, not a failure: it doesn't change the exit code, and a land still records. Deal with it when convenient (bring the edit into the project, or ask the person to delete it).
- `conflicts` (only on a script refused because Studio and the project changed the same lines; absent otherwise): each clash of the three-way merge, from `git merge-file --diff3`. `line`: the 1-based line in Studio's current text where it starts (for lines Studio deleted, the line now after them). `base`: what gate last wrote there; `studio`: what Studio has; `git`: what the project's build has. Each is the clash's lines, each ending in a newline (`""`: that side has none). At most 12 lines per side and 200 characters per line are kept; `trimmed: true` (else absent) says something was cut. At most 10 clashes per script are listed; `moreConflicts` (else absent) counts the rest. The text output prints the same under the `refused` line (`clash at Studio line N:` then `base   |`, `studio |`, `git    |` lines). `gate land` reports them the same way.
- `skipped`: project files gate doesn't deliver (`.toml`, ...), relative to the project folder, and services whose `$properties` the target's Gate plugin is too old for (`"Lighting ($properties: the Gate plugin in this Studio is older than this gate; run gate plugin install and restart that Studio, then push again)"`; in a land the words end `then land again with gate land --again (...)`: the land records main without them, so a plain `gate land` of the same main is `alreadyLanded` and pushes nothing; see "Service properties"). Nothing in Studio changes for them; the rest of the push goes on.
- `modelReads`: how many delivered models the plan read from Studio first (see "Model files"). Results may also add `"<path>: <warning>"` lines to `warnings` (a model the plugin delivered but couldn't fingerprint, for example); the push still happened.
- `late`: Studio reported after gate had given up on it; the results are real.
- `queuedAt`, `finishedAt`: when gate made the job and when it finished, unix seconds (`finishedAt` null while in flight).
- `pendingRoots` (always there, usually `[]`): instance paths (each a list of names) a land delivered earlier that the project dropped and that still hold something after this push; a land keeps them in its record so a later land finishes them.

`--dry-run` gives the same shape with `"dryRun": true`, `"job": null`, `"state": "planned"`, and `plan`, every write it would make:

```json
"plan": [{"op": "dir", "path": "ReplicatedStorage.TS"}, {"op": "create", "path": "ReplicatedStorage.TS.A"},
         {"op": "update", "path": "ReplicatedStorage.TS.B"}, {"op": "delete", "path": "ReplicatedStorage.TS.Old"},
         {"op": "rmdir", "path": "ReplicatedStorage.TS.OldPackage"},
         {"op": "swap", "path": "ReplicatedStorage.TS.Lib", "from": "Folder", "to": "ModuleScript"},
         {"op": "props", "path": "ReplicatedStorage.TS.Lamp", "keys": ["@Lit", "Anchored"]}]
```

- `dir`: a container the project wants that Studio hasn't reported. It is created, or, when it's already there, counted in `unchanged` (and adopted, see "Folders" below).
- `delete`: a script gate wrote that the project no longer has. `rmdir`: a container gate created (a Folder, or any class: a `RemoteEvent` from `$className`, a `.txt`'s `StringValue`) that the project no longer has, once everything in it goes too.
- `props` (with `keys`): properties, attributes (`@Name`) and tags (`Tags`) set on the instance at `path` (see "Properties" below).
- `model` (with `file` and `replace`): a model file delivered whole, new (`replace: false`) or replacing the one Studio has; `modelDel`: a delivered model whose file the project dropped; `table` (with `file` and `entries`, how many): a `.csv`'s LocalizationTable entries (see "Model files" below).
- `swap` (with `from` and `to` classes): the instance at `path` is replaced by one of another class, and everything in it moves into the new one (see "Swaps" below). The text output says `swap Folder -> ModuleScript ReplicatedStorage.TS.Lib`.

A dry run queues nothing and changes nothing in Studio. Its exit code is 2 when the plan has refusals.

With Studio up to date and nothing changed in the project, the plan is empty: `"ops": 0, "plan": []`. The plugin reports every folder gate created, even ones with no scripts in them, so they don't show up as `dir` again.

### `gate land --json`

The push report of the land (as `gate push --json`, `plan` included on a dry run), plus:

```json
{"placeId": 1234567, "branch": "main", "main": "9eae6d8...", "previous": "4c1f0a2...", "previousFrom": "place", "landed": "9eae6d8...",
 "repoId": "a448953e75ff", "repoIdFrom": "root", "minGate": "0.6.0",
 "record": {"sha": "9eae6d8...", "prev": "4c1f0a2...", "branch": "main", "by": {"userId": 7, "machine": "PC-A"}, "at": 1764806400.5, "gate": "0.6.0", "landId": "0e88..."},
 "ancestry": "fastForward", "worktree": "C:/work/game/.gate/land", "project": "C:/work/game/.gate/land/default.project.json",
 "build": "bun install && bun run build", "buildFrom": "package.json", "buildMs": 5210, "warnings": [],
 "regenerated": {"doubled": 2, "repaired": ["Workspace.Boxes.Box1"], "stillDoubled": ["Workspace.Boxes.Box7"], "skipped": [], "empty": []},
 "dryRun": false, "state": "done", "applied": 3, "refused": [], "failed": [], "...": "as gate push", "exitCode": 0, "ms": 7400}
```

- `main`: the commit built and pushed. `previous`: the commit last landed (null on a first land); `previousFrom`: `place` (the place's record) or `localRef` (the place had no record yet, so this repo's `refs/gate/landed/<placeId>`). `landed`: where the record is now, or null when it didn't move (dry run, refusal, failure).
- `fetched` (only when the place's record named a commit this clone lacked): true when gate fetched the repo's remotes before deciding (false: no remote). `wholeRefused: true`: the push was refused whole before anything was queued (on a dry run: would be), because of what is listed under `refused` (a clash with Studio, or scripts landed from history `main` lacks: `provenanceRefused` counts those, see "Provenance"); `state` is `refused`, `job` null.
- `repoId`: names the record (`GateLanded_<repoId>`); `repoIdFrom`: `root` (first 12 hex of the root commit) or `project` (`gate.repoId` in the project file). `record`: the record as written (null unless landed; on `alreadyLanded` the record the place holds). `minGate`: the place's `GateMinGate`, or null.
- `refPush`: null when the repo has no remote to share the ref with, on a dry run, and on every land that stopped before recording (refusals included: they make no network call); else `{remote, before, state}`, plus `note` when gate skipped and `retried: true` when a refused push was tried once more. The remote is `origin`, or the repo's only remote. Once the land is recorded (or found `alreadyLanded`), gate shares `refs/gate/landed/<placeId>` there, but **never publishes a commit nobody pushed**: only when one of the remote's remote-tracking refs (`refs/remotes/<remote>/*`, moved by your fetch or push) already contains the landed commit. Then one `git ls-remote` of that ref (`before`, null = no such ref) and of the branches those tracking refs name (one must still hold the landed commit, or a commit this clone has that contains it: a tracking ref can be stale; a branch that moved on to commits this clone lacks is fetched, that branch only, once), and a push of the landed commit with `--force-with-lease` against `before`, only when `before` is absent, the commit this land's record replaced (an `alreadyLanded` land: the record's `prev`), or an ancestor of the landed commit (never backwards, never over a later land). `state`: `pushed`; `inStep` (the remote already holds it); `notOnRemote` (the landed commit isn't on the remote yet: no network call, one `gate: note:` line and `note`; push the branch and the next land shares it, even an `alreadyLanded` one. Also after the `ls-remote` when the remote's branches moved since this clone's last fetch and no longer hold it as far as it knows: the note says to fetch); `leftAsIs` (the remote holds a commit this land doesn't supersede, a later land or one this clone lacks: a note, left as it is); `refused` (the ref changed between the read and the push twice: a warning); `failed` (a warning says why; the next land tries again). gate notes what it last saw on the remote in `refs/gate/landed-remote/<placeId>`: an `alreadyLanded` land goes to the network only when that disagrees with the record. None of these changes the land's exit code: the place's record is what counts.
- `ancestry`: `fastForward` (`main` contains `previous`, or equals it), `init` (`--init`, no earlier land), `forced` (`--force` skipped the check; `warnings` says what it reverts), `refused`.
- `build`: the command run, or null; `buildFrom`: `flag`, `project` (`gate.land.build`), `package.json`, or `none`.
- `state: "alreadyLanded"` (exit 0, no push fields, `build` null): the place's own record already names `main`'s tip, so nothing was built or pushed and the record didn't move (`landed` and `previous` are that commit). Only when the record came from the place (`previousFrom: "place"`) and names the same project file (`record.project`; a record from before 0.4.0 has none, so its first land runs), and not with `--again` (build and push anyway, as after a hand edit in the shared Studio) or `--min-gate` (which needs the land to run). A `--dry-run` of such a `main` says `alreadyLanded` too; `--dry-run --again` plans the push.
- `state` is in every land's JSON (a usage error, caught before the land starts, is the plain `{error, exitCode}`): the push's own `state` once the land pushed (`done`, `failed`, or `planned` on a dry run; a push with refusals is `done` with exit 2, as for `gate push`), `alreadyLanded` (below), and for a land that pushed no code: `done` (with `codeAlreadyLanded: true`: the record moved and Studio reported every world unit; `exitCode`, `error` and `world.units` say how each world unit fared), `planned` (dry run), `refused` (exit 2 before anything was pushed: a guard refusal, a world clash, the lease or the record raced) or `failed` (exit 1 or 101: a world write the shared Studio never reported (also when code was pushed and `landed` is set: see `unknown` under `world`), a failed build, no serve or Studio, a record gate can't read, a crash, ...; `error` says why).
- A guard refusal is exit 2 with `error`, `state: "refused"`, the fields above, and no push fields (nothing was built or pushed). A world clash without `--partial` is the same (`state: "refused"`, exit 2, nothing built or pushed, the world units listed with their `conflicts`). A failed build is exit 1 with `error` and `state: "failed"`. A push with refusals or ops not applied is exit 2, `landed: null`, and `error` saying the ref stays (no world unit is landed then).
- `world`: `{declared: [unit ids main declares], owned: [the owned ones], pending: [ids this land had work for], codeOnly, units: [...]}`, one entry per pending unit: `{id, path, owned, blob, refs, state, fp?, error?, changes?, conflicts?, kept?, ops?, applied?, contended?, drift?, overEdits?, action?}`. `state`: `inserted` (nothing was at the path), `merged` (main's changes since the last land went in as ops, per property, around live edits: `ops` in words, `kept` the live edits main didn't touch), `replaced` (`--replace`, whole: `overEdits: true` when it threw live edits away), `alreadyThere` (the place already held `main`'s version: stamped, nothing written), `planned` (dry run, with `action` `insert`, `replace` or `merge`, and `ops`), `refused` (with `error`; `conflicts`: `[{gid, path, prop, base, ours, live, text, needsReplace?}]`, each clash with the value the last land left, main's and the place's now (`prop` null for an instance-level clash: deleted, moved or replaced in one, edited in the other; `needsReplace: true`: no clash, only `--replace` lands it); `changes` the clashes in words), `notApplied` (nothing of the unit was written, or with `failed` some of its ops weren't; land again), `unknown` (Studio never reported the write, so all, some or none of it may be in, and it may still come: `error` says why; exit 1, top-level `state` `failed`; the old stamp stays), `unstamped` (written, but gate couldn't read it back, so the old stamp stays; land again), `contended` (written, but a value gate wrote read back otherwise after the settle wait, or a reference out of the unit gate was about to point or clear had been re-pointed since the plan read it (left as the person set it): someone wrote the same property at the same moment; `contended: [{gid, prop, path, ours, now}]`; the old stamp stays, so the next land shows the clash), `changedDuringLand` (a whole write, then edited in the shared place while gate read it back: `landed` says what was done, `changes` the edit). `codeAlreadyLanded: true`: `main`'s code was in the place already, so this land built and pushed nothing and only landed world units (no push fields; `state` `done` once the record moved, `planned` on a dry run). `record.world.units` holds each landed unit's stamp `{path, blob, fp, sha, refs}`.
- `regenerated` (null unless the land wrote: no dry run, and code ops applied or world units written; also on a land that wrote and then failed or was refused): Team Create can leave a `ProceduralModel` whose `Generator` module the land changed with every generated part twice (more than one Studio regenerated it). After writing (and after the record, on a land that recorded), gate waits a few seconds (`GATE_LAND_REGEN_WAIT_MS`, default 5000), then the landing Studio finds every `ProceduralModel` whose `GeneratedFolder`s hold two parts with the same class, name, CFrame and size, sets its `Generator` to none and back to the same module (an undo step "Gate regen" per model; the restore is a compare-and-swap: if someone set `Generator` meanwhile, or the module went away, gate leaves the model), waits that long again (at most 15 s), and looks again. Never while Studio plays a test (a warning instead). `doubled`: how many it found; `repaired`, `stillDoubled`, `skipped` (doubled but not re-pointed, each with why in brackets: no `Generator`, it changed meanwhile, Gate was turned off, Studio started playing) and `empty` (re-pointed, then nothing generated at all): their full names. `stillDoubled`, `skipped` and `empty` are warnings; nothing here changes the exit code or `state` (the land already went in). A Gate plugin from before this (no `regen` feature) or an older serve gives a warning instead (`gate plugin install`, restart Studio), and `regenerated` stays null. Generated content is derived, so none of this shows in world diffs.
- The world plan runs before the code push: a unit that can't be read, or a clash, stops the land before anything is written (code included; `--code-only` lands just the code). With `--partial`, refused units stay as they are and keep their stamps while the rest land. After the code push, a not-applied, unstamped, contended or changed-during-land unit is exit 2 after the code landed and the record moved (`landed` is `main`); the other units still land and are stamped. The record keeps such a unit's last stamp, so the next `gate land` retries just it (without building). An apply job the shared Studio never reported (Studio stuck, or its plugin stopped) is exit 1 after the code landed, with `state: "failed"` and the units it was writing `unknown`: they may be half written. Check Studio is back (`gate status`), look at the unit there, then land again: that reads them and merges from the old stamps. `landed` says whether the record still moved for the code.

### `gate status --json`

```json
{
  "gate": "0.6.0",
  "protocol": 10,
  "connected": true,
  "projects": [{"project": "C:/work/game/lobby.project.json", "places": [111]},
               {"project": "C:/work/game/game.project.json", "places": [222]}],
  "mirror": "C:/work/game-studio",
  "commits": 14,
  "lastError": null,
  "copies": [{"id": "boxes-7", "state": "booting", "pid": 4242, "ramMb": 1830, "...": "as gate copy list"}],
  "budget": {"studios": 1, "maxStudios": 3, "freeRamMb": 41200, "...": "as gate copy list"},
  "places": [
    {"placeId": 111, "project": "C:/work/game/lobby.project.json", "connected": true, "placeName": "Lobby",
     "userId": 1, "secondsSinceSeen": 0, "scripts": 80, "folders": 12, "initialDone": true, "pending": 0, "claims": 0,
     "gateAttrs": {"GateLanded_a448953e75ff": "{\"sha\":\"9eae6d8...\",...}", "GateMinGate": "0.6.0"},
     "commits": 6, "lastCommit": "a1b2c3d", "lastError": null, "push": {"job": 7, "state": "done", "...": "..."}},
    {"placeId": 222, "project": "C:/work/game/game.project.json", "connected": false,
     "commits": 0, "lastCommit": null, "lastError": null, "push": null}
  ]
}
```

Serve also keeps an event log for the Gate panel in Studio: `GET /gate/events?since=<seq>` answers `{events: [{seq, at, level, text}], next, serve}` (last 500; `level` `info` or `warn`; ask again with `since=<next>`; `serve` names the serve process, and when it changes ask again from 0). It is for people; agents read `gate status` and the `--json` answers.

`copies` and `budget` are as in `gate copy list --json`; each copy also has `session` (its plugin's connection, like a place's: `connected`, `secondsSinceSeen`, `scripts`, `initialDone`, ...; null before its plugin began) and `push` (its last push report). A place is listed when it's bound to a served project or a Studio has connected for it. `connected: true` with `initialDone: true` means the plugin is connected and has sent everything: pushes to it will work. A place with no `placeName` never connected. `gateAttrs` (a connected place; `{}` in a copy) is the place's landed record as its plugin last reported it: every `GateLanded_<repoId>` (who landed what, JSON as in `gate land --json`'s `record`), any `GateLandLease_<repoId>` (a land in progress: `{holder, landId, until}`, server time) and `GateMinGate`.

### `gate login --json`

```json
{"signedIn": true, "userId": "123456", "name": "builderman", "displayName": "Builder", "scope": "openid profile legacy-asset:manage asset:read",
 "expiresAt": "2026-12-03T22:15:00Z", "store": "Windows Credential Manager", "exitCode": 0}
```

`expiresAt` is the access token's (15 minutes); gate renews it by itself. `store` is `Windows Credential Manager`, `macOS Keychain`, or the path of `~/.gate/token.json` when the credential store failed.

### `gate logout --json`

```json
{"signedOut": true, "revoked": true, "revokeError": null, "exitCode": 0}
```

`signedOut` false means nobody was signed in (`revoked` is then null). The stored tokens are deleted even when the revoke fails (`revoked: false`, `revokeError` says why).

### `gate whoami --json`

```json
{"signedIn": true, "uses": "oauth", "userId": "123456", "name": "builderman", "displayName": "Builder",
 "scope": "openid profile legacy-asset:manage asset:read", "clientId": "...",
 "accessTokenExpiresAt": "2026-12-03T22:15:00Z", "refreshTokenExpiresAt": "2027-03-03T22:00:00Z",
 "store": "Windows Credential Manager", "apiKey": {"source": "dotenv", "path": "C:/Users/me/.gate/.env"}, "exitCode": 0}
```

- `uses`: what a download would use: `oauth`, `apiKey`, or null (then exit 1 with `error`).
- `apiKey.source`: `env` (`ROBLOX_API_KEY`), `dotenv` (`~/.gate/.env`, with `path`), `credentialManager` (credential `gate-opencloud`), or `apiKey` is null.
- Not signed in: `{"signedIn": false, "uses": "apiKey", "apiKey": {...}, "exitCode": 0}`.

### `gate doctor --json`

```json
{"ok": true, "exitCode": 0, "checks": [
 {"name": "studio", "ok": true, "level": "ok", "detail": "C:\\...\\RobloxStudioBeta.exe", "fix": null},
 {"name": "plugins", "ok": true, "level": "warn", "detail": "JestRobloxRunner...rbxm: these poll ports and slow every hidden Studio's boot",
  "fix": "if you don't use them: gate doctor --fix moves ... out of ... into ~/.gate/plugins-moved (nothing is deleted; ...)",
  "data": {"folder": "...", "plugins": ["Gate.lua", "JestRobloxRunner...rbxm"], "inTheWay": ["JestRobloxRunner...rbxm"], "unknown": []}}]}
```

- `level`: `ok`, `warn` (worth knowing, gate still works: `ok` stays true) or `fail` (`ok` false; the command exits 1). `fix` says what to do when the level isn't `ok`; it is usually for the person.
- Checks, in order: `studio` (the Studio gate would start: `GATE_STUDIO_EXE`, else the newest installed; on a Mac also gate's own copies of the app in `~/.gate/studio-apps` from their notes, `data.appCopies`: none yet is fine, gate makes one at the first launch; a copy the guard refused warns with the folder to delete; the installed version isn't compared, so a stale copy isn't flagged: gate replaces it at the next launch), `studioSignIn` (the newest Studio log's last `Authenticated :` line; the login dialog after it fails; no log or no line yet warns; `data.log`, `data.ageSecs`), `gatePlugin` (Studio's `Plugins\Gate.lua` is this gate's plugin byte for byte, else fail: `gate plugin install`), `signIn` (a stored gate sign-in, `ROBLOX_API_KEY` in the environment or credential `gate-opencloud`, by presence only; not checked with Roblox, `gate whoami` does; with only `~/.gate/.env` present it warns, since doctor never reads that file; `data` has booleans and the `.env` path), `budget` (`~/.gate/budget.json` valid; with a serve, its numbers, failing on `ramAlarm` and warning when RAM fits no more hidden Studio; without, free RAM against `minFreeAfterLaunchMb` and `launchEstimateMb`; `data` is the budget as `gate copy list` shows it), `serve` (a gate serve on `--port`; none, another version or protocol, or something else on the port warns), `plugins` (Studio's Plugins folder: the Rojo managed plugin and JestRobloxRunner are flagged as in the way, anything gate doesn't know as unknown; both warn).
- `GATE_STUDIO_LOGS` and `GATE_STUDIO_EXE` move what it looks at, as for serve. `gatePlugin` and `plugins` read the folder `gate plugin install` writes to (`%LOCALAPPDATA%\Roblox\Plugins`, on a Mac `~/Documents/Roblox/Plugins`); `GATE_ROBLOX_DIR` doesn't move it (it is serve's settings folder); `GATE_PLUGINS_DIR` does (for tests, or where Studio's Plugins folder can't be found; `gate plugin install` too).
- `--fix` (roadmap D20 (b)) runs before the checks, so they show the computer after it. It moves every entry of the Plugins folder the `plugins` check lists in `inTheWay` (and nothing else: unknown plugins stay) into a new `~/.gate/plugins-moved/<UTC time>/` (`20261211T233425Z`, `-2` if that exists), with a `moved.json` there listing `{name, from, to, restore}`; nothing is deleted or overwritten, and no folder is made when nothing moves. When `gatePlugin` isn't ok (missing or another gate's) it writes the Gate plugin, as `gate plugin install`. Open Studios keep the plugins they loaded until they restart. The JSON gains `fixed`:

```json
"fixed": {"moved": [{"name": "RojoManagedPlugin.rbxm", "from": "C:\\...\\Plugins\\RojoManagedPlugin.rbxm",
  "to": "C:\\Users\\...\\.gate\\plugins-moved\\20261211T233425Z\\RojoManagedPlugin.rbxm",
  "restore": "Move-Item -LiteralPath '...' -Destination '...'"}],
 "backup": "C:\\Users\\...\\.gate\\plugins-moved\\20261211T233425Z", "plugin": "updated", "errors": []}
```

  `restore` is a PowerShell command on Windows, `mv -n` on a Mac. `plugin` is `new`, `updated` (it was stale: an older protocol, or this protocol with other bytes) or null (it already was this gate's, or is a newer gate's: a higher protocol, left alone, with an entry in `errors`). `errors` lists steps that didn't work (a plugin Studio holds open stays where it was: close Studio and run it again); any makes the exit code 1.

### `gate place download --json`

```json
{"placeId": 96587548194166, "version": null, "file": "C:/work/96587548194166.rbxl", "bytes": 246460, "format": "binary",
 "auth": "oauth", "as": "signed in as builderman",
 "latest": {"version": 18, "createTime": "2026-12-04T04:04:53.450Z"}, "exitCode": 0, "ms": 710}
```

- `version`: the one asked for with `--version`, else null (the latest save).
- `format`: `binary` (`<roblox!`) or `xml`. Anything else is refused as not a place file (exit 1).
- `auth`: `oauth` or `apiKey`; `as` says which user or which key source.
- `latest`: the newest saved version, or null when Roblox doesn't list versions for this credential (no `asset:read`).

### `gate copy new --json`

```json
{"id": "boxes-7", "file": "C:\\Users\\me\\.gate\\copies\\boxes-7\\gate-boxes-7.rbxl", "studioName": "gate-boxes-7.rbxl",
 "sourcePlace": 96587548194166, "version": 18, "base": "2eb6bf9e...", "baseFile": "C:\\Users\\me\\.gate\\bases\\96587548194166\\2eb6bf9e....rbxl",
 "cached": true, "live": false, "fidelity": "full", "worktree": "C:/work/game-boxes-7", "commit": "9eae6d8...",
 "created": "2026-12-04T06:23:33Z", "state": "down", "pid": null, "auth": "oauth", "exitCode": 0, "ms": 944}
```

- `version`: the saved version the copy was made from; null when Roblox didn't list versions for the credential, or a new save landed during the download.
- `cached`: true when the base was already in `~/.gate/bases` (no download).
- `live`: always false for now (no live snapshot from the shared Studio yet); `--no-live` is accepted and changes nothing.
- `worktree`/`commit`: the git toplevel and HEAD where the command ran; null outside git.

### `gate copy list --json`

```json
{"copies": [{"id": "boxes-7", "file": "...", "studioName": "gate-boxes-7.rbxl", "sourcePlace": 96587548194166, "version": 18,
             "base": "2eb6bf9e...", "worktree": "C:/work/game-boxes-7", "commit": "9eae6d8...", "created": "2026-12-04T06:23:33Z",
             "state": "booting", "pid": 4242, "ramMb": 1830, "workingSetMb": 1610, "processes": 1, "idleSecs": 40, "upSecs": 40,
             "lastKill": null, "stale": false, "note": "booting: gate can't tell when Studio has loaded the copy ..."}],
 "budget": {"studios": 1, "testStudios": 0, "maxStudios": 3, "freeRamMb": 41200, "perStudioMb": 4608, "measuredMb": null,
            "reserveMb": 2998, "fits": 2, "fitsTests": 6, "minFreeAfterLaunchMb": 8192, "launchEstimateMb": 4608,
            "processMemoryCapMb": 12288, "watchdogFloorMb": 6144, "hardFloorMb": 4096, "idleAfterSecs": 120, "cpuCapPercent": 12,
            "ramAlarm": null},
 "settingsGuard": {"dir": "C:\Users\me\AppData\Local\Roblox", "holding": true, "last": []},
 "serve": true, "exitCode": 0}
```

- `state`: `down` (no Studio), `booting` (Studio started, its Gate plugin hasn't connected yet; usually about 8 s), `up` (the plugin in it connected), `stuck` (Studio runs but its plugin hasn't been heard from for 30 s: a dialog on the hidden desktop, or a script hanging Studio; it goes back to `up` when the plugin is heard again; `gate studio down` then `up` restarts it), `orphan` (down, and the worktree it was made for is gone: remove it).
- `studioName`: the copy's file name, `gate-<id>.rbxl`. Studio MCP's `list_roblox_studios` row for its Studio has that as `file`, and as `name` once Studio has loaded the place (`name` can be null while it boots): pick the row whose `file` or `name` is `studioName`.
- `stale`: the copy is left over and `gate copy prune` removes it: it is down and its worktree is gone (`orphan`), or it is a `gate test` place whose run has ended (a serve that died mid-run, or a delete Windows refused). A test place whose run is still waiting for RAM is not stale. Without a serve no test place is stale (only a serve knows whether its run is live; serve start removes the ones a dead serve left).
- `budget.studios`: copy Studios running, the ones `maxStudios` limits; `budget.testStudios`: `gate test` Studios running (they take no slot, only RAM).
- Memory (null when free RAM can't be read): `freeRamMb` free physical RAM now; `perStudioMb` what one more Studio is expected to take (the larger of `launchEstimateMb` and `measuredMb`, the biggest working set among Studios that are up); `reserveMb` what the running Studios will still grow into (each up to `perStudioMb`); `fits` how many more copy Studios may start now (slots left under `maxStudios` and RAM), `fitsTests` how many more Studios RAM allows (what a `gate test` needs). Each copy's own size is its `ramMb` / `workingSetMb`.
- `budget.ramAlarm` (serve only; null when clear): free RAM is below the watchdog floor and gate has nothing more it may stop (every Studio left is a copy in use): `{"level": "low" | "critical", "since", "freeRamMb", "message"}`, the numbers as of the last 5 s check. The text output prints `message` (`RAM LOW: ...` / `RAM CRITICALLY LOW: ...`, with what to close). Tell the person at once: the PC is close to running out.
- `bootMs`: launch to the plugin's first connect. `secondsSinceSeen`: since the plugin's last request (it sends one at least every 10 s).
- `firstPush`: the push serve makes into the copy when its plugin first connects: `{"state": "planning"}`, `{"state": "pushed", "job", "ops", "refused", "project"}`, `{"state": "failed", "error", "project"}`, or `{"state": "skipped", "error"}` (no project recorded and no `default.project.json` in its worktree). null until then.
- A copy still `booting` 45 s after launch is killed and started once more, by itself: the first start of a newly updated Studio can spend longer than that loading plugins, and the retry then boots in seconds. The event log says `boot timeout ...; starting it once more`, `lastKill` keeps that first timeout, and the copy stays `booting` (new `pid`). Still `booting` 45 s into the retry (90 s in all), it is killed for good: `lastKill` starts with `boot timeout:`, says it was the retry, and carries the last 15 lines of Studio's newest log since the first launch (`%LOCALAPPDATA%\Roblox\logs`). Usually Studio isn't signed in, a dialog is up, or the plugin isn't installed. When the plugin did connect but serve refused its `begin` (another protocol: run `gate plugin install`; a marker gate didn't make), there is no retry: `lastKill` says `connected ... but gate serve refused it:` and the refusal.
- `pid`, `ramMb` (committed private memory of Studio and everything it started, such as multiplayer test processes; on a Mac, other Studios under it don't count), `processes`, `idleSecs`: null when down.
- Activity (while serve holds the copy's Studio; null or false when down): `playing` true while the copy's plugin reports a play session (Play, Run or a test; cleared when the edit plugin reports it ended, else 25 s after the last report), `lastActivity` what last reset `idleSecs`: `push`, `edit` (Studio's undo history, undo/redo, instances added or removed), `play (edit plugin)`, `play (test server)` (the plugin inside Play's server) or `multiplayer test` (more Studio processes in the copy's job); `testProcesses` how many such processes the last watchdog pass counted (always 0 on a Mac, where gate leaves other Studios under a copy alone). A copy with any of these isn't idle, so the low-RAM watchdog stops it last.
- `cpuCapPercent`: the hard CPU cap Windows holds on the copy's job (the whole Studio with any test processes, in percent of the whole machine; null when none, as while it boots). `cpuSecs`: CPU time the job has used so far. On a Mac always null: there is no cap, only a lower priority.
- `shown` (Mac only): how often the copy's hidden window showed on the screen, and `shownStarting`: how many of those were while Studio started (usual with a real Studio). Gate hides it again, and stops a copy that won't stay hidden; after two such stops it starts no more until `gate serve` is restarted.
- `lastKill`: why gate last stopped something of this copy, e.g. `low RAM: ...` or `Studio exited by itself (exit code 0x80000003)` (that code is a Studio crash, such as `OutOfMemoryGraphics`).
- `settingsGuard` (serve only): copies share your Studio settings files in `%LOCALAPPDATA%\Roblox` (`GlobalSettings_*.xml`, `GlobalBasicSettings_*_Studio.xml`, `frm.cfg`). Serve snapshots them before a copy starts and, when a copy's Studio exits by itself (a crash or close, not a gate stop), puts back any file written within seconds of that exit; a change made at another time (your own Studio) is kept. `holding`: a snapshot is held; `last`: the latest `{copy?, file, action: restored|adopted, error?, at}` (no `copy` when a watchdog pass kept a change of yours).
- `adopted` (while serve holds the copy's Studio): true when this serve took the Studio over from one stopped with `gate serve stop --handover` (same pid, kept running across the upgrade).
- `serve: false`: no gate serve answered, so nothing of gate's runs and every copy is `down`/`orphan`; `budget.studios` is 0.
- Also, when there's something to say: `orphans` (Studios on `gate-*.rbxl` files the serve found at start; `killed` true for ones under `~/.gate/copies`, `onScreen` true for one open on your screen, which is left alone), `lastWatchdog` (the last low-RAM action). On a Mac gate goes by its own records in `~/.gate/studios`: it stops only a Studio a record proves it started, and reports any other one on a `gate-*.rbxl` with `killed` false and a `note` saying what to do.

### `gate copy rm --json`

```json
{"id": "boxes-7", "removed": true, "stoppedStudio": true, "file": "...", "exitCode": 0}
```

### `gate copy prune --json`

```json
{"removed": ["old-card", "test-3"], "kept": [], "exitCode": 0}
```

`kept`: stale copies it couldn't remove, each `{id, error}` (a Studio gate didn't start still has the file open, say); then exit 1.

### `gate copy refresh --json`

```json
{"id": "boxes-7", "changed": true, "stopped": true, "restarted": true, "up": true, "pid": 5150, "state": "booting",
 "base": {"sha256": "...", "version": 412}, "previousBase": {"sha256": "...", "version": 398},
 "file": "...", "studioName": "gate-boxes-7.rbxl", "refreshed": "2026-12-11T10:00:00Z", "cached": false, "auth": "user",
 "exitCode": 0, "ms": 5321}
```

- `changed: false`: the copy already has the newest save (the shared place hasn't autosaved since): nothing was stopped or rewritten. Run it again after the next autosave (about every 4 minutes).
- `stopped`/`restarted`: serve held the copy's Studio, stopped it and started it again on the new file (a new `pid`; pick the new Studio MCP row). `restarted: false` with `stopped: true` comes with a `note` (no room to start it again): `gate studio up <id> --wait`.
- `serve: false`: no gate serve answered, so the file was rewritten by the CLI (no Studio of gate's ran).

### `gate studio up --json`

```json
{"id": "boxes-7", "pid": 4242, "studioName": "gate-boxes-7.rbxl", "state": "booting", "file": "...", "alreadyUp": false,
 "bootMs": null, "desktop": "gate-studio", "note": "booting: ...", "exitCode": 0, "ms": 35}
```

`alreadyUp: true` when serve already runs a Studio for that copy (same pid, nothing started). `bootMs` is null until the plugin connects (see `gate copy list`). `project`: what serve pushes into it once the plugin connects. In Studio MCP, pick the `list_roblox_studios` row whose `file` or `name` is `studioName` (`gate-<id>.rbxl`; it appears once Studio is up, about 7 s, and `name` can be null while it boots). `gate studio up` doesn't wait for the boot: a `gate push` right after waits by itself (up to two minutes) while the copy is `booting`.

### `gate test --json`

```json
{"id": "test-1", "studioName": "gate-test-1.rbxl", "target": "copy:test-1", "state": "done",
 "project": "C:/work/game/test.project.json",
 "numPassed": 6, "numFailed": 1, "numSkipped": 0, "numTotal": 7, "numSuites": 4, "numFailedSuites": 1,
 "tests": [{"file": "TS/ecs/spin.spec", "name": "spin turns entities by speed * dt", "status": "passed", "failureMessages": [], "durationMs": 1}, ...],
 "failures": [{"file": "TS/ecs/spin.spec", "test": "spin stops at zero", "message": "Expected: 0
Received: 1 ..."}],
 "suiteErrors": [],
 "push": {"job": 1, "ops": 1840, "applied": 1840, "failed": [], "refused": []},
 "bootMs": 6100, "pushMs": 9800, "runMs": 2400, "ms": 18900, "error": null, "exitCode": 2}
```

- `file` is Jest's test path: the spec's instance path below its test root (`TS/ecs/spin.spec` is `out/shared/ecs/spin.spec.luau`, from `src/shared/ecs/spin.spec.ts`).
- `status`: `passed`, `failed`, `pending` (skipped) or `todo`; `numSkipped` counts pending and todo.
- `suiteErrors`: spec files that failed before their tests ran (a require error); they count in `numFailedSuites` and make the exit 2.
- On exit 1 `error` says why; the counts are missing when Jest never reported. A test Studio that never connected reports Studio's log tail in `error`.

### `gate skill install --json`

```json
{"skill": "roblox-gate", "dir": "C:\Users\me\.claude\skills\roblox-gate", "changed": true,
 "files": [{"file": "...\SKILL.md", "state": "updated"}, {"file": "...\scripts\AgentCoord.luau", "state": "current"}], "exitCode": 0}
```

`state` is `new`, `updated` or `current` (already this version, not written). `changed`: any file was written. Claude Code picks the skill up in sessions started afterwards.

### `gate studio down --json`

```json
{"id": "boxes-7", "stopped": true, "exitCode": 0}
```

`stopped: false`: serve had no Studio running for it. Serve kills the copy's Studio at once (a plugin can't close Studio) and saves nothing; the copy's file stays. Killing leaves no recovery prompt.

## Copies

A copy is a local `.rbxl` of a shared place, for one agent's worktree: the agent pushes and playtests in it without touching the shared place. gate makes, lists and removes the files, starts and stops a hidden Studio on each, and pushes into it.

**Hidden Studios run on Windows and on a Mac** (gate 1.3.0 and later), on the computer with Studio installed that runs `gate serve`; elsewhere `gate studio up` and `gate test` exit 1 ("hidden copies need Windows ..."). On a Mac gate starts them from its own copy of Studio's app (`~/.gate/studio-apps`, made by itself, one per Studio version), so the places the person opens still go to their own Studio. Two costs on a Mac:
- **Startup flash:** a hidden Studio's window shows for a fraction of a second while it starts (behind the front app; focus never moves) before gate hides it; `shownStarting` in `gate copy list` counts it.
- **Crash dialog:** if a hidden Studio crashes, macOS shows its own "RobloxStudio quit unexpectedly" dialog, which gate can't hide; gate's warning names the copy (Ignore closes the dialog).

- **Make one from the worktree:** `gate copy new --id <card>`. The place is `--place`, else the one place in the project's `servePlaceIds` (`--project`, default `default.project.json`). Without `--id` the id is the worktree folder's name, lowercased, with `-2`, `-3` added when taken. Ids starting with `test-` belong to `gate test` and are refused (a worktree named `test` or `test-*` gets `copy-test...`). The project file is recorded too: serve pushes it into the copy whenever the copy's Studio starts.
- **Then:** `gate studio up <id>`; `gate copy list` shows `up` once the plugin in it connected (and `firstPush`); then `gate push` from the worktree goes into the copy.
- **Ids:** 1-40 lowercase letters, digits and `-`, starting and ending with a letter or digit.
- **What's in it:** the place's latest Team Create save (at most one autosave, about 4 minutes, behind), byte for byte, plus `ServerStorage` attributes `GateCopy` (the id) and `GateCopySourcePlace`. Nothing else in the file is changed. Studio MCP lists its Studio as `gate-<id>.rbxl` (`studioName`).
- **Downloads:** as `gate place download` (sign-in, else API key). The base is cached in `~/.gate/bases/<placeId>/`; when Roblox's newest saved version is already there, nothing is downloaded.
- **Registry:** `~/.gate/copies.json`. Don't edit it by hand while gate runs.
- **Remove it when the card is done:** `gate copy rm <id>`. If a Studio still has the file open it is refused: stop that Studio first. A lock file left by a Studio that is gone doesn't block it. On Windows `gate studio up` and serve start delete such a lock too; one gate can't prove stale (unreadable, another computer, a live Studio that wrote it) makes `studio up` refuse with the reason. gate moves a stale lock aside before it deletes it: if the lock changed while gate checked it (a Studio may have just opened the file), gate puts it back and refuses. Close that Studio, or delete the lock by hand if you are sure no Studio has the file. `gate copy prune` removes every stale copy at once (`stale: true` in `gate copy list`: down with its worktree gone, or a `gate test` place whose run ended).
- **Its Studio:** `gate studio up <id>` asks the running `gate serve` to start Studio on the copy, hidden (on Windows a hidden desktop, never on the person's screen, in a job object that holds it and everything it starts; on a Mac from gate's copy of the app, kept hidden by a holder process, with the startup flash above), below normal priority. Serve owns it: `gate studio down <id>`, `gate copy rm <id>`, or serve stopping ends it (except `gate serve stop --handover`, after which the next serve adopts it; `adopted: true` in `gate copy list`). Only `gate serve` can start one; there is no way to start a copy Studio without serve.
- **Budget:** free memory decides how many hidden Studios run; `maxStudios` (3) is only a ceiling on copy Studios (`gate test` Studios don't count, see "Testing"). A start is refused (exit 1, or `--wait` queues until memory frees) unless 8 GB (`minFreeAfterLaunchMb`) stays free after it, once every running Studio has grown to the size measured from the running ones (`perStudioMb`: their biggest working set, at least 4.5 GB, `launchEstimateMb`; a copy measured about 3.8 GB in edit mode and 4.5 GB in Play, a test Studio 5 GB, plus about 1.3 GB of GPU memory). `gate copy list` / `gate status` show free RAM, each copy's MB and how many more fit (`fits`). Each Studio process may commit up to 12 GB (`processMemoryCapMb`; at 4 GB Play crashed). Every 5 s serve checks free RAM. Below 6 GB (`watchdogFloorMb`) it stops idle copies first (no use for 2 minutes), then kills the multiplayer-test processes of the newest copy; below 4 GB (`hardFloorMb`) it also stops `gate test` Studios, newest first (that run fails with the reason). It never stops a copy's own Studio while it's in use: when RAM stays below the floor with only those left, serve warns loudly in its event log (`RAM LOW` / `RAM CRITICALLY LOW`, once a minute) and `gate copy list` / `gate status` show it (`budget.ramAlarm`, and the message in the text) so someone closes something. `gate copy list` shows why in `lastKill`. Once its Gate plugin has connected (Studio boots uncapped), each copy's job is hard-capped at `cpuCapPercent` (12) percent of the whole machine, about 2 of 16 logical processors, shared by its Studio and any multiplayer-test processes, so one copy can't take the machine from the person's own apps; with `maxStudios` (3) copies running that is up to 36% together (0 = no cap; a copy playing a heavy scene runs slower rather than faster). Limits can be changed in `~/.gate/budget.json`, e.g. `{"maxStudios": 2}` (fields as in `budget`; the floors must keep `hardFloorMb` <= `watchdogFloorMb` <= `minFreeAfterLaunchMb`, else serve refuses the file, with `minFreeAfterLaunchMb` 0 meaning no headroom; plus `bootTimeoutSecs` 45 and `stuckAfterSecs` 30; `quitWaitSecs` is accepted and ignored). A copy boots in about 5-6 s.
- **Orphans:** when serve starts, it stops Studios still running a `gate-*.rbxl` under `~/.gate/copies` (an earlier serve's), and only reports ones elsewhere and ones with a window on your screen (a copy you opened yourself).
- **One serve runs copies.** The first `gate serve` on the PC holds `~/.gate/copies-serve.lock`; a second one (another `--port`) runs without copies, and its `gate studio`/`gate copy list`/`copy rm` routes answer exit 1 naming the serve that has them (`another gate serve (127.0.0.1:<port>) runs the copy Studios`). Use that serve's `--port`.
- **Never publish a copy** or save it over a real place: the marker would go with it, and serve then refuses that place's own Studio ("carries ServerStorage.GateCopy"). If that happened, someone removes the `GateCopy` and `GateCopySourcePlace` attributes from the real place's `ServerStorage`. A file marked as a copy gate didn't make (not in `copies.json`) is refused too.
- **A copy's pushes stay in the copy.** Its plugin uploads its scripts so pushes can plan against them, but serve never commits a copy to the mirror (`studio/<placeId>` is the shared place's history), and nothing in a copy reaches the shared place.

### Push targets

| From | `gate push` goes into |
|---|---|
| a git worktree with one registered copy (`copies.json` `worktree` is the worktree's toplevel) | that copy |
| a worktree with several copies | nothing: exit 1, pass `--copy <id>` or `--shared` |
| anywhere else | the shared place, as before |
| `--copy <id>` | that copy (its project must list the copy's place in `servePlaceIds`) |
| `--shared`, or `--place <id>` | the shared place; from a worktree with a copy `warnings` names the copy (plus the landed-place warning when the place is landed). A push into a copy never warns |

- A copy whose Studio isn't running is exit 1 (`gate studio up <id>`); one still `booting` makes the push wait (up to two minutes).
- A push into a copy first asks the serve its protocol: a serve older than protocol 5 would ignore the copy and push into the shared place, so gate pushes nothing and exits 1 ("too old to push into copy ..."): restart `gate serve` with this gate.
- **Pushing into the shared place directly is allowed, but warned about.** Once a place is landed through `gate land`, each land delivers `main`, so code that reached the shared place without being in `main` gets overwritten by the next land of a new `main` (an unchanged `main` is `alreadyLanded` and pushes nothing unless `--again`). Get such a change into `main` too.
- **Cloud services don't work in a copy** (DataStores, Teleports, MessagingService: `PlaceId` is 0). Games use an in-memory fallback when a DataStore call fails; that's the game's code, not gate's.

## World

Parts, models and other instances (not scripts, terrain or lighting yet) live in git as **units**: an instance tree at a declared path, one file `world/units/<id>.rbxm` each, listed in `world/units.json`. The project file names the folder: `"gate": {"world": "world"}`. Every instance in a unit carries a `GateId` attribute; its root carries attribute and tag `GateUnit = <id>`. `gate world` works **in your copy**; every declared unit reaches the shared place through `gate land`, merged per property with what people changed there (W4, "World lands" below). World edits outside units are still made live in the shared Studio under Coord claims.

- **Build in the copy, then `gate world add <path>`** (first time) or **`gate world pull`**. The file is the exact bytes Studio's `SerializeInstancesAsync` wrote (taken once two serializations in a row agree), so `git cat-file` gives back what Studio wrote. gate sets git up itself on `add`/`pull`: it adds `<world folder>/**/*.rbxm -text diff=gate-world -merge` (the folder's path from the repo's top, `world/**/*.rbxm` when the project sits at the top) to the `.gitattributes` **at the top of the repo** (not next to the project file), and sets `diff.gate-world.textconv` in the repo's git config (shared by its worktrees; a shell function that falls back to the file's git hash when no gate that knows `world textconv` is reachable, so a stale config never makes git fail), so `git diff` and `git show` print units as text: one block per instance (`Harbor.P0  [Part]  id <GateId>`, then `  Prop = value` lines, `@attr`, `tags`), and `gate world diff` says it in words ("Harbor.Top: CFrame moved 2 studs (0, 1.5, 0) -> (0, 3.5, 0)").
- **Ids at pull:** an instance without a `GateId` inherits one from the unit's last file by ordinal (same parent, same Name + ClassName, k-th to k-th), so a builder script that rebuilds a model keeps its ids; past that, a fresh id. A duplicated part keeps the id where parent and name match the file (parents resolved first, so a duplicated model renamed as told hands fresh ids to its whole subtree); the other copy gets a fresh one. `units.json` ids and paths are checked on every command.
- **Child order at pull:** a pull whose only change is that some children sit in another order (`changes` says "children in another order") keeps the file and says `unchanged`. The order most likely came from the place the copy was made from (a land's `replace` or `insert` puts the instance last), not from you. The refs and joints sidecars are still saved, and a warning names the parents. `gate world push` puts the copy back in the file's order. The downside: a reorder you made on purpose in a copy doesn't reach git, unless that unit has another change too.
- **`gate world push`** makes the copy's units match the worktree's files (after a merge, a checkout, a new copy): a missing unit is inserted whole; otherwise ops in this order: `insert`, `move`, `replace` (a property ops can't set differs), `set`/`attr`/`tags`, `delete`, each checking the value it expects. Every `set`/`attr`/`tags` expect (the `CFrame` group's too) is checked before any of them is written, so a value Studio changes by itself after one of gate's writes (`TextWrapped` after `TextScaled`) isn't taken for an edit. A `set` or `attr` whose value already reads as the file's is ok and not written again. `CFrame`/`C0`/`C1`/`PivotOffset` sets are written together. The joints the ops can drag are off from before the first op until the end: each joint whose part or attachment a `replace`, `move` or `CFrame`-group op changes (or anything under one), or that such an op changes itself, plus every joint an `insert` or `replace` brings in. Other joints are never toggled. A `set` of such a joint's `Enabled` checks the value it had before gate turned it off. A joint a `set` turns on goes on at the end. If the copy then still serializes differently (sibling order after an insert), the unit is replaced whole once. Each unit's apply first checks the copy still serializes as it did when push read it (else `failed`: run it again). Ops that fail are made good by the whole-unit pass (`failed` still lists them). After a refused pull the copy's stamp stays where it was, so the next push still refuses the copy's edits. A unit edited in the copy since its last pull or push is refused (`refused`, with the edits under `changes`): pull them, or `--force`. A push of what the copy already holds is `unchanged` with 0 ops.
- **Hashes** are sha256 over the unit's chunks unpacked, so a change of compression isn't a change. Values compare exactly (no tolerance), with one exception in `gate land`'s merge: compared against what the shared place holds, an assembly `CFrame` (`CFrame`, `C0`, `C1`, `PivotOffset`, `WorldPivotData`, `CFrame0`/`CFrame1`) within 1e-3 studs per position component and 1e-5 per rotation entry counts as the same value, so Studio settling a welded part isn't read as a person's edit (main's own small edits still land; design `world.md` "What counts as a change"). Properties gate can't decode compare by their chunk's bytes. A model's mesh caches, which the engine keeps for itself (`ModelMeshCFrame`, `ModelMeshData`, `ModelMeshSize`, `SlimHash`, `SlimNormalizationData`), are never a change: a pull that differs only there leaves the file alone.
- `--json` of `pull`/`push`: `{copy, units: [{id, state, ...}], warnings, exitCode}`. `state`: pull `pulled`, `unchanged`, `missing`, `refused`, `failed` (with `bytes`, `hash`, `instances`, `idsSet`, `changes`); push `pushed`, `unchanged`, `planned` (dry run), `refused`, `missing`, `drift`, `notApplied`, `failed` (with `ops`, `plan`, `applied`, `failed`, `exact`, `replacedWhole`, `whole`). Pull units also carry `refs` (the outside references recorded), `joints` (welds to outside parts, below) and `derived` (instances in derived subtrees); push has `warnings` for references it couldn't point again. A push unit's `applied` counts the ops Studio took plus one for each whole-unit write that went in (a missing unit inserted, a unit replaced whole as planned, or the whole-unit pass after a drift), so a unit put in whole is never `applied: 0`. `status`: `{copy, units: [{id, path, class, owned, refs, state, file: {bytes, hash, fingerprint, instances, derived}, copy, changes}]}`, `diff` units carry `owned` and `refs` too; states `clean`, `ahead`, `editedInCopy`, `differs`, `notPulled`, `missingInCopy`, `nowhere`, `noCopy`.
- Keep units small: above 5000 instances or 4 MB, pull warns (serializing freezes a Studio).
- **Scripts in units:** code belongs to the project. `gate world add` and `gate world pull` refuse a unit that holds a `Script`, `LocalScript` or `ModuleScript` at a path where the project also delivers a script (exit 2, unit `state: "refused"`, nothing of it written and, for `add`, nothing declared; `refused: [{path, class, file, why}]`, `file` the project's source file, `why` "code belongs to the project: ..."). The copy's stamp stays as it was (serve refuses the script while it gives ids, before the plugin stamps), so a `gate world push` after it still refuses edits made in the copy. Deleting the script from the copy doesn't last: `gate push` (and the first push on connect) delivers it there again. Move the project's mapping out of the unit's path, or the unit away from it, then pull again. A script in a unit that the project doesn't deliver is pulled, with one warning per unit naming up to five of them (`<unit>: N script(s) in the unit that the project doesn't deliver: ...`): it lands as world, without code provenance (no `GateLand` stamp, so Layer 3 doesn't guard it against another repo's land). Scripts in derived subtrees aren't checked. `gate world adopt --shared` doesn't check scripts yet.
- Units don't nest; names containing dots can't be on a unit's path yet.
- **Derived subtrees:** a `GeneratedFolder` right under a `ProceduralModel` is what Studio regenerates from the model's generator. It stays in the unit's bytes, but gets no `GateId`s, is never diffed or merged, and the text dump shows it as one line, `Shelf.Generated  [GeneratedFolder]  derived: N instances`. For `gate land` a change only there is never a person's edit. In a copy it still is: the copy's stamp is over the raw bytes, so a regeneration there makes `status` say `editedInCopy` and `push` refuse until you `pull` (or `--force`).
- **References out of the unit** (`ProceduralModel.Generator` to a module in `ReplicatedStorage`, an `ObjectValue`, a weld to a part in another unit) serialize as nil. `pull` records each in `units/<id>.refs.json` (`{instance, property, target}`: the `GateId` holding it, else `path:<path from the unit's root>`, and the target's path from the DataModel), and every insert or replace (world push into a copy, land into the shared place) points it again by that path, once every unit of that push or land is written (so references between units hold). A target missing there is a warning (`warnings`); the reference stays empty, and a later `pull` keeps it in the sidecar (with a warning) as long as the target is still missing; clearing a reference whose target exists drops it. A reference whose target or holder no dot path names alone (a name with a dot, two siblings with the same name) isn't recorded: the pull warns, rename. `status` and `diff` list them (`refs`), as do `file.derived` counts.

- **Joints to outside the unit** (a `Weld` or `Motor6D` whose other part is in another unit or nowhere in one): Studio's serialization drops such a joint whole, so `pull` records each in `units/<id>.joints.json` (`{class, name, parent, part0, part1, c0, c1, enabled}`; parts as `gid:<GateId>` inside, a path outside) and warns. After a land or push writes the unit, a recorded joint whose parent lacks one of that name and class is made again, so a weld across units survives inserts, replaces and merges, and a land makes the joints `main` added since the last land. A joint `main` changed (other parts, `C0`/`C1`) or removed is not changed or removed in the shared place: do that live, with the person's yes. (`WeldConstraint` serializes with nil and travels as a reference instead.)

### Unit file conflicts

`.gitattributes` says `-merge` for units, so when two branches changed one unit, `git merge` keeps ours in the worktree and leaves the file unmerged. `gate world merge <unit>` resolves it in your copy (design `world.md` 4.4); nothing is written until the plan has no open clash:

1. **The three sides come from git**, never from the worktree's file: the rbxm from the index (`:1:` base, `:2:` ours = the branch you merge into, `:3:` theirs = the branch you merge in, usually `main`); the `refs.json` and `joints.json` sidecars from the merge base, `HEAD` and `MERGE_HEAD` (git may have merged those as text or left markers in them).
2. **Plan:** what theirs changed since base, per instance and property, written over ours as compare-and-swaps (the same op engine as a land, with theirs in main's place and ours in live's). All three are git files, so every compare is **exact**: unlike a land's compare against the shared place, an assembly `CFrame` 1e-4 studs away is a change, so a small deliberate move on either branch is never taken for Studio's settle noise. References out of the unit merge three ways the same way; joints theirs added are made where missing.
3. **Clashes** (a property both changed to different values, theirs deleting what ours changed or the other way round, a reference both re-pointed) refuse (exit 2) with `conflicts`, writing nothing (not the copy, not the worktree, not the index). Each conflict: `{gid, path, prop, base, ours, theirs, text, take}` (values in words, as `git diff` shows them; `prop` is `Color`, `@attr`, `Tags`, `Name`, `Parent`, `ClassName`, or a reference's property; absent for the instance as a whole); `needsReplace: true` where theirs changed what can't be written in place (the unit's root), which only ours settles. Name a side per clash with `--take <take>=ours|theirs` (repeatable; `<GateId>=side` for every clash of the instance), or `--ours`/`--theirs` for all; a `--take` beats the flag. `ours` leaves what your copy holds; `theirs` writes theirs' value. A clash theirs can't settle (bringing back what ours deleted) stays, with `error`; so does one no side settles per property (theirs moved an instance into a model new on theirs: grouping), whose `error` says to take one side's files with git. `resolved` lists every clash a side settled, `took: "ours"` or `"theirs"`. Clashes over the unit as a whole (another root, duplicated ids) have only `gid`, `path`, `text`: take one side's files with git instead. A `--take` that matched no clash is a warning.
4. **The copy:** refused (`state: "editedInCopy"`, the edits under `changes`) when the copy holds edits of the unit made since its last pull or push, since the merge replaces the copy's unit. Keep them: `git merge --abort`, `gate world pull <unit>`, commit, merge again; drop them: `gate world push --force <unit>`. A copy that doesn't hold ours gets ours whole first (`pushedOurs: true`), then theirs' ops in a second job.
5. **Then** the unit is pulled (Studio's bytes into `world/units/<unit>.rbxm`, the sidecars from what the copy reports; children theirs reordered are written in theirs' order, unlike a plain `gate world pull`, which keeps the file's order when order is all that differs) and `git add -A` runs on the unit's file and the sidecars that exist (`staged`). The pull refuses as `gate world pull` does: a script theirs brought that the project also delivers as code leaves the merge applied in the copy and not staged (`state: "failed"`, the scripts under `refused`). Finish with `git commit`.

Refused also (exit 2): no merge in progress (no `MERGE_HEAD`; in a rebase or cherry-pick, abort and merge instead), the unit isn't unmerged, or a stage is missing (added on both branches, deleted on one): pick one side's files with git, `gate world push <unit>`, and redo the other side's change. `--dry-run` plans from git alone (no copy needed) and stops before the copy. If an op isn't applied (`notApplied`, under `failed`), nothing is staged: run the merge again; the copy's unit is gate's own write, so it puts ours back first. If an apply job fails after writing part of the unit (`error`, state `notApplied`, or `failed` while putting ours in), the copy didn't stamp it, so gate puts ours back itself and `error` says to run the merge again; if that fails too, `error` says so: the copy's unit is half written and a rerun refuses it as `editedInCopy`, so `git checkout HEAD --` the unit's sidecars if git left markers in them, `gate world push --force <unit>` (the worktree holds ours during the merge), then merge again.

`--json`: `{unit, dryRun, state, base, ours, theirs, ops, conflicts?, resolved?, copy?, pushedOurs?, applied?, failed?, refused?, changes?, bytes?, hash?, staged?, error?, warnings, exitCode}`. `base`/`ours`/`theirs` are commits (merge base, `HEAD`, `MERGE_HEAD`); `ops` the plan in words; `resolved` the clashes a side settled (each with `took`); `changes` what the merge changed against ours, in words. `state`: `merged` (0), `planned` (dry run, 0), `refused`, `editedInCopy`, `notApplied` (2), `failed` (1).

### World lands

After the guard, `gate land` reads every declared unit whose file, path or references sidecar in `main` changed since the last land (or that never landed) in the shared Studio, and plans each before any code is pushed. Then, after the code push, under the same lease and record, it writes them:

- **Per property, three ways.** The base is the file the last land delivered (the record stamps each landed unit: `record.world.units.<id>` = `{path, blob, fp, sha, refs}`), ours is `main`'s file, live is what the shared Studio holds now. What only `main` changed is written as ops (each a compare-and-swap: `set`, `attr`, `tags`, `insert`, `move`, `replace` for what ops can't set, `delete`); all the `set`/`attr`/`tags` checks come before their writes, so Studio's own reaction to one write (setting `TextScaled` turns `TextWrapped` on) isn't a clash; a `set` or `attr` a person already changed to main's value is ok and not written again; what only a person changed stays (`kept`; a warning says the result is a combination nobody tested in a copy); the same property changed both ways to different values is a **clash**. References out of the unit merge the same way (base: the sidecar at the stamp's commit). Every instance keeps its identity: a builder script that destroys and rebuilds a model in your copy pulls with the same ids (ordinal inheritance) and lands as property changes, so references to it elsewhere in the place still hold.
- **A clash refuses the whole land, code included, before anything is written** (exit 2, `state: "refused"`, `conflicts` with base, main and live per clash). Don't overwrite a person's edit on your own: ask who changed it. If live's value is right, build it into the unit in your copy (`gate world pull`, commit, merge to `main`), and land again. If main's is right, with their yes, `gate land --take-ours <unit>/<GateId>.<property>` (or `<unit>/<GateId>` for every clash of that instance). `--partial` (their yes too) lands everything else and leaves the clashing units as they are. `--replace <unit>` lands a unit whole over every live edit.
- **Refused too:** deleting (in `main`) an instance someone edited live or added under, or one something elsewhere in the place still points at (the land scans the place for references into what it deletes); a unit something else sits at the path of, or one no land of this repo put there (`gate world adopt <unit> --shared` takes it over, with the person's yes); a live unit at another path than `main` declares; two live instances with the same `GateId`; a unit whose stamp comes from a commit `main` doesn't contain (an adopt committed on a branch not merged yet: merge it, then land).
- **Moved models:** a unit (or a model in one) moved in your copy with `PivotTo` lands in place, no `--replace`: its pivot as a set of `WorldPivot`, its parts as their `CFrame`s. A `ProceduralModel` takes what it generated along (`pivot` op). A person who moved the same model live clashes on `WorldPivotData` (that property's name in the file). A Gate plugin from before this can't move what a `ProceduralModel` generated, so the unit is refused: `gate plugin install` on that PC, restart its Studio, land again.
- **What can't be written to a unit's root in place** (a property no plugin can set, or a pivot unset again) refuses the land with `needsReplace: true` on that conflict. It is no clash with a person, and `--take-ours` doesn't settle it: undo it in `main`, or `gate land --replace <unit>` with the person's yes (it takes main's file over every live edit in the unit).
- **Hand-added instances:** an instance a person added live that also reached your copy (and so `main`, with an id) is given `main`'s id in place (`pair` op), never inserted a second time.
- **Child order:** a `replace` or `insert` puts its instance last among its siblings, so the land then puts `main`'s child order back (`order` op, last). It is three-way too. If nobody reordered the children live, `main`'s order goes. If a person did, their order stays, and `main`'s new instances go next to their neighbours in `main`; when `main` reordered them as well, `kept` says so. It is never a clash. Children without a `GateId` (a person's) stay in their slots. If a child that would move (or anything in it) is welded by an enabled joint to an unanchored part, or is that part, the order stays as it is: moving it could let Studio shift the part a little. The unit still lands, and a warning names the parent. If the children moved again between the plan and the write, the op fails and the unit is `notApplied`: land again. A Gate plugin from before this gets no `order` op. If a unit has nothing else to land, it is refused and keeps its stamp: run `gate plugin install` on that PC, restart its Studio, and land again. Otherwise the rest lands, a replaced or inserted instance stays last, and a warning (in `warnings` and the unit's `warnings`) names the parents whose order wasn't applied. Order the place already drifted into looks like a person's reorder, so a land keeps it. A child an earlier land's `replace` left last (live holds main's version of it) doesn't count as a reorder, so main's order goes back.
- **The write:** the plugin checks the whole unit still serializes as gate read it (else gate reads and plans it once more), runs the ops in one undo step ("Gate land world"), serializes it right after (the stamp; a replaced instance keeps the references to it from the rest of the place), waits a moment, reads it back: a value gate wrote that reads otherwise lost a race with someone's write (`contended`, the old stamp stays). Then joints and references are pointed again; a reference main changed or cleared is written only if it still points where the plan read it (else `contended`), and one main left alone keeps a person's re-point, even on an instance a land replaces.
- **Deletes never take what main keeps:** an instance main keeps that a person moved into one main deletes refuses the land (a `Parent` clash on it, whatever `--take-ours` says): move it out in Studio, or delete it in main too.
- **A land that half went in** (`contended`, `unstamped`, `notApplied`) lands again from the same base: what it already wrote (a class change, a property gate can't set) reads as there, not as a person's edit.
- **Owned units** (`"owned": true`) are ones the code builds (builder scripts, procedural models); people's edits inside them are merged the same way, and reach git only when someone builds them into the unit in a copy. Every instance in a unit carries a `GateId`.
- Derived subtrees (`GeneratedFolder` under `ProceduralModel`) never count.
- **Warnings from the plan** (in `warnings`, a `--dry-run` too, before anything is written): `<id>: lands merged with N live edit(s) your copy didn't have` (the merge keeps live edits, listed under `kept`: a combination nobody ran in a copy; re-test it in a fresh copy once it lands, or land as is); `<id>: unit is N instances, B bytes` (over 5000 instances or 4 MB, the same limits as `pull`: serializing it freezes the shared Studio; split it in a copy); `<id>: holds a package (PackageLink under <path>, ...)` (whether a package survives a land is unproven: check it is still a package in the shared Studio after the land). None of them refuses.
- **A generator's own attributes:** when a landed change to a generator adds or drops attributes, Studio does the same on its `ProceduralModel`s. Where `main` deletes or replaces such a model, that isn't a person's edit, and where `main` sets such an attribute itself, `main`'s value lands over the generator's; an attribute's changed value still is a person's edit. gate tells by the module's source in git (one file of the module's name in the repo, `.ts`, `.tsx`, `.lua` or `.luau`), and a new attribute's value must be a number, boolean or string written there (mentions in comments don't count; a land that brings the generator's change itself judges by `main`'s source once its code is in); anything else clashes as before. When `main` switches a model's `Generator` and drops an attribute only the old generator had, the land removes it after the switch, in the same land (else Studio puts it back). If a person switched the `Generator` in Studio and the old value stayed, that still clashes.
- `gate world status`/`diff` show `owned` per unit.
- **Raise `GateMinGate` to 0.6.0 in a place whose project has properties or data files** (`$properties`, `$attributes`, meta `properties`/`attributes`, `.txt`, `.json`, `.model.json`; `gate land --min-gate 0.6.0`, once every PC that pushes or lands there runs 0.6.0 or newer; the person's call). A gate before 0.6.0 doesn't know those files: it deletes the scripts gate made for `.json` files and leaves properties alone, and the next newer land puts them back. Until then `gate land` warns ("the project delivers properties or data files ...").
- **Raise `GateMinGate` to 0.6.0 in a place that uses world lands** (`gate land --min-gate 0.6.0`, once every PC that pushes or lands there runs 0.6.0 or newer; the person's call, as below). The stamps live in the record's `world` field, which gate 0.4.0 doesn't know: a land with 0.4.0 rewrites the record without them, and the next land of a newer gate then refuses every unit as not gate's. Gate 0.5.0 (owned units landed whole) reads a merged unit's stamp as "nobody edited it" and lands it whole over the live edits the merge kept, and drops other units' stamps. `GateMinGate` 0.6.0 keeps both out; while a place's `GateMinGate` is lower, a land with world units warns (`warnings`).
- **A land keeps the record's fields it doesn't know** (1.4.0 on): it starts from the record as read and sets only its own keys (`sha`, `prev`, `branch`, `by`, `gate`, `landId`, `project`, `roots`, `rootMounts`, `world.units`), so what a newer gate writes there (terrain stamps in `world.terrain`, anything else) passes through; `gate world adopt --shared` patches only its unit's stamp. Older gates rebuild the record and drop such fields: **raise `GateMinGate` to 1.4.0 in a place whose record holds terrain stamps** (`gate land --min-gate 1.4.0`, once every PC that lands there runs 1.4.0 or newer; the person's call). Until then a land or `gate world adopt --shared` in a place whose GateMinGate is set below 1.4.0 warns ("... holds terrain stamps (world.terrain) and its GateMinGate is ..."); a place with no GateMinGate gets only `gate land`'s general "has no ServerStorage.GateMinGate" warning, and adopt says nothing about it.

## Seeing what you built

`gate view` renders a model or place file to PNGs without a window (design `docs/design/viewer.md`), so you can look at what you built. Needs `gate-view` next to `gate` (it is in the release zip). It only reads the file: it never talks to serve, Studio or a place.

The usual loop, for a world unit you built in your copy:

```
gate world pull harbor && gate view world/units/harbor.rbxm --shots out --json
```

Then read `out/iso.png`, `out/front.png` and `out/top.png`. `gate place download` output (`<placeId>.rbxl`) works the same way.

| Command | What it does |
|---|---|
| `gate view <file> --shots <dir> [--views iso,front,top,...] [--size 1024x768] [--focus <path>] [--hide <path>]... [--adapter auto\|hardware\|software] [--json]` | One load, several views, `<dir>/<view>.png` each (default views `iso,front,top`). Use this for more than one picture: each process start costs seconds on a busy PC. |
| `gate view <file> --shot <out.png> [--camera <cam>] [--size ...] [--focus/--hide/--adapter as --shots] [--json]` | One PNG. |
| `gate view <file> --info [--focus <path>] [--hide <path>]... [--json]` | No picture and no GPU: counts, bounds, what would be approximated. |

- `<file>`: `.rbxm`, `.rbxmx`, `.rbxl`, `.rbxlx`; the format is read from the file, not the name. A model draws every part in it; a place draws its `Workspace`.
- **Views:** `iso` (front-right-above), `front`, `back`, `left`, `right`, `top`, `bottom`, each framed to what is drawn. Roblox axes: Y up, a part's front is -Z, so `front` looks from the -Z side toward +Z and shows world +X on the picture's left; `top` has +Z (the back) at the top of the picture.
- `--camera` (`--shot` only): a view name, `fit` (= `iso`), or `pos=x,y,z;look=x,y,z[;fov=70]` in studs, world space. The JSON gives back every camera it used in that form's numbers, so nudge one and pass it back.
- **Places:** a place frames its whole `Workspace`, baseplate included, so shoot it with `--focus` on what you built (`--focus Workspace.Map.Harbor`), or everything else is specks on a huge floor.
- `--focus Harbor.Crane`: frame only what is drawn at or under that dot path (from the file's root; in a place `Workspace.Map.Harbor`). Nothing drawn there is exit 1. `--hide <path>` (repeatable) leaves a subtree out of the picture and the bounds; a path that matches nothing is a warning.
- `--adapter`: `auto` (default; the GPU, else the software adapter), `hardware`, `software` (Windows' WARP: slower on big scenes, uses no VRAM; use it when VRAM is short). Also `GATE_VIEW_ADAPTER`; the flag wins.

**Read `approximated` before you trust the picture.** Until assets are loaded, MeshParts and unions are drawn as their bounding boxes (`meshAsBox`, `unionAsBox`), trusses as solid boxes, and materials and textures aren't drawn. A model made of MeshParts is a set of boxes of the right size in the right places: check layout, size and placement from it, not looks. Not drawn at all: anything with `Transparency` 1, terrain, and everything that isn't a part (scripts, attachments, GUIs, effects).

### `gate view --json`

`--shot`, `--shots` and `--info` give the same keys (`--info`: `shots` is `[]`, `adapter` null):

```json
{
  "file": "world/units/harbor.rbxm",
  "kind": "model",
  "shots": [{"path": "out/iso.png", "view": "iso", "width": 1024, "height": 768,
             "camera": {"pos": [41.2, 30.5, -38.0], "look": [0.0, 4.0, 0.0], "fov": 70.0}}],
  "bounds": {"min": [-20.0, 0.0, -14.0], "max": [20.0, 8.0, 14.0], "size": [40.0, 8.0, 28.0]},
  "counts": {"instances": 812, "parts": 640, "drawn": 601, "approximated": 39, "notDrawn": 172},
  "approximated": [{"path": "Harbor.Crane.Hook", "class": "MeshPart", "why": "meshAsBox", "detail": "drawn as its bounding box: meshes aren't loaded yet"}],
  "approximatedTotals": {"meshAsBox": 31, "unionAsBox": 8},
  "notDrawnTotals": {"Model": 42, "Script": 40, "Attachment": 90},
  "adapter": {"name": "NVIDIA GeForce RTX 5080", "backend": "dx12", "software": false},
  "warnings": [],
  "exitCode": 0
}
```

- `shots[].path`: where the PNG was written (`<dir>/<view>.png`, joined with the platform's separator, so `out\iso.png` in JSON on Windows; or `--shot`'s path as given). `view`: the view's name, or null for an explicit `--camera`.
- `bounds`: of everything drawn, in studs, world space (null when nothing is drawn).
- `counts`: `drawn + approximated + notDrawn == instances`. `parts` are the parts in scope, drawn or not (a hidden or fully transparent part counts in `parts` and `notDrawn`).
- `approximated`: at most 50 entries; `approximatedTotals` counts all of them by `why`: `meshAsBox`, `unionAsBox`, `materialApprox` (a truss as a box), `unsupportedShape` (a part class or shape drawn as a block), `specialMeshApprox` (a `SpecialMesh`, `BlockMesh`, `CylinderMesh` or `FileMesh` child isn't applied: the part's own shape is drawn at its `Size`), `decalMissing` / `textureMissing` (a `Decal` / `Texture` child isn't drawn; `detail` names the face); one entry per part, the first that applies in that order (class, mesh child, decal, texture). A `NegateOperation` is `unionAsBox`, drawn see-through as Studio shows it; later phases add `terrainSkipped`.
- `notDrawnTotals`: instances not drawn, by class.
- `focus` (with `--focus`): `{path, bounds}` of what was framed.
- `warnings`: properties the file holds that the decoder couldn't read (skipped, the file still loads), `--hide` paths that matched nothing, and `associationStale: ...` when the double-click association points at a gate-view that is gone or another copy (re-run `gate view --register`; the person's call).

Exit codes: **0** ok (approximations are not failures), **1** error (the file can't be read or isn't a Roblox file, no GPU adapter at all: try `--adapter software`, a `--focus` with nothing drawn, the PNG can't be written, `gate-view` missing, or `gate view`'s time limit: a piped run, everything but the window, that takes longer than `GATE_VIEW_TIMEOUT_SECS` seconds (default 300) is stopped with "gate-view didn't finish in N s"; set it higher for a large place on `--adapter software`), **2** usage error (unknown flag, flags that don't go together such as `--camera` with `--shots`). With `--json` every path, errors included, prints one object: `{"error": "...", "exitCode": 1}`. Without `--json` it prints a short summary (what it wrote, the counts, the approximation totals) to stdout.

## Landing

`main` is what goes into the shared place; `gate land` is how. It works the same from any worktree of the repo, and always lands `main`'s tip into the shared place: never your branch, and never your copy (even from a worktree that has one).

1. Bring your branch up to date: `git merge main`, build, test (push and playtest in your copy).
2. Fast-forward `main` to your branch: `git -C <main worktree> merge --ff-only <branch>` (where `main` is checked out). `git push . HEAD:main` from your worktree fails while `main` is checked out in the main worktree.
3. `gate land`. It takes the repo's land lock (`.git/gate/land.lock`; a second land waits, saying `waiting: another gate land in this repo is running`), then the place's land lease (`ServerStorage.GateLandLease_<repoId>`; a land from another PC holding it makes this one wait, saying `waiting: another land into place <id> holds the lease: <PC>`), reads the place's landed record (`ServerStorage.GateLanded_<repoId>`) and checks `main`'s tip against it, checks the tip out in `<main worktree>/.gate/land`, cleans it (keeping `node_modules`), builds, pushes the project at the same path, and on a fully applied push writes the record, gives the lease back and moves the local cache `refs/gate/landed/<placeId>` to the tip. With a remote (`origin`, else the only one), last (after the lease is back, `GateMinGate` is set and the place repaired) it also shares `refs/gate/landed/<placeId>` there, but only when `main`'s landed commit is already on that remote (push `main` first; else a `gate: note:` line and the next land shares it): one `git ls-remote` of the ref, then a push with `--force-with-lease` against that read, never over a later land (`refPush` under "Output"). It never uploads commits nobody pushed, and never changes the exit code.

The record lives in the place, so every PC in the Team Create session sees the same one: a land from another clone of the repo is checked against what this one landed. `repoId` is the first 12 hex of the repo's root commit (every clone of one history computes the same one), or the project file's `"gate": {"repoId": "<letters, digits, _>"}` for a history that was rewritten. A place with no record yet falls back to the local ref once, then gets a record.

- **The place:** `--place`, else the one place in `main`'s project `servePlaceIds`. The shared place has to be open in Studio with the Gate plugin connected, as for `gate push` (exit 1 otherwise: hand in without landing and say so).
- **The build:** `--build "<cmd>"` (`""` for none), else the project file's `"gate": {"land": {"build": "<cmd>"}}`, else `bun install && bun run build` (`npm install && npm run build` without `bun.lock`) when the nearest `package.json` (from the project file's folder up to the repo root, so a multi-place repo's root one counts) has a `build` script, run in that `package.json`'s folder, else none (Luau). Its output goes to stderr.
- **First land of a place:** `gate land` exits 2 with "has never been landed ... Run `gate land --init` once" (only when the place has no record and the repo no local ref). `--init` treats what the place holds now as landed and lands `main`. No yes is needed for an empty place (only Roblox's defaults) the person gave this project; ask before the first `--init` into a place that holds someone's work or isn't yours to use. A second PC never needs `--init`: the place's record is there.
- **Direct pushes:** `gate push` into a landed place still works but warns (`warnings`, stderr), naming the last land and who made it: anything it changes that `main` lacks, the next land of a new `main` (or `gate land --again`) overwrites. For a hotfix, put it in `main` and land.
- **Provenance (Layer 3):** every script a land writes gets `GateLand = <repoId>:<main sha>` beside `GateHash` (plain and copy pushes never set it). Before writing, a land checks each script it would replace, swap or delete: if its `GateLand` is from another repo, from a commit this clone lacks (after one `git fetch` of its remotes), or from a commit `main` doesn't contain (a land that went in while this one read a stale record, or a forced one), that script is refused unless Studio already holds `main`'s text (then it is only restamped as this land's), and the whole land is refused before anything is written (`wholeRefused`). `--partial` (the person's yes) lands the other scripts; the record still doesn't move. `--force` stamps but skips this check, as it skips the guard. A `GateLand` that isn't `<repoId>:<40 hex>` (edited by hand) refuses too. World units don't carry `GateLand`: they merge against the record's stamp instead.
- **Not built yet:** merging another land's script against a common base (gate keeps no per-script base from this branch's own history, so it refuses instead). (The place's record is what lands check; `refs/gate/landed/<placeId>` on the remote is a log of lands, pushed with `--force-with-lease` once the landed commit is on the remote: see `refPush`.)
- **`GateMinGate`:** a place's `ServerStorage.GateMinGate` (a version) is the oldest gate allowed to push or land there; an older gate exits 1 with "... update gate". A land into a place without one warns. Once everyone who pushes to the place has updated, `gate land --min-gate <version>` sets it (never above this gate's own version). Ask the person first: it locks out everyone who hasn't updated.
- `--dry-run` takes the lock, reads the record (no lease), checks, builds and plans (`plan`), pushes nothing and moves nothing.
- **Already landed:** when the place's record already names `main`'s tip, `gate land` builds and pushes nothing and exits 0 with `state: "alreadyLanded"` ("Already landed: ..." in text mode). `--again` builds and pushes it anyway (to put back a hand edit in the shared Studio, say).
- **Build tools** come from the PATH of whoever runs `gate land`: in a roblox-ts project install the toolchain with rokit (`rokit install` in the repo) so `blink`, `rojo` and the like are on it. A build that fails with "not recognized" / "command not found" is a missing tool, not a code error.
- `--wait <seconds>` (default 900): how long to wait for another PC's lease. A lease from a land that died expires by itself (5 min, 15 min once its push started).

### What to do when land refuses

| Message | Why | What to do |
|---|---|---|
| `main moved since the last land: main <sha> doesn't contain <sha>, ...` (exit 2) | Someone landed a `main` your `main` doesn't contain (it was rewound, or reset to an older branch). Landing would revert their change. | `git merge main` into your branch (fetch first if `main` comes from elsewhere), re-test, fast-forward `main`, `gate land` again. Never `--force` without the person's yes: it reverts what the last land delivered. |
| `place <id> has never been landed from this repo ...` (exit 2) | The place has no record for this repo, and there's no `refs/gate/landed/<placeId>` either. | `gate land --init` (ask the person first if the place holds someone's work or isn't yours to use). |
| `... says <sha> was landed into place <id>, and this clone doesn't have that commit ...` (exit 2) | Someone landed from another clone (another PC) a commit you never fetched. Landing would revert it. gate already fetched this clone's remotes once (`fetched`); when it says it still didn't find it, the commit isn't on any of them. | Get it from where they push (`git fetch <their remote>`, or ask them to push), merge their `main` into yours, re-test, fast-forward `main`, land again. |
| `not landed, and nothing written: N script(s) listed under refused were landed from history main <sha> lacks ...` (exit 2, `wholeRefused`) | Those scripts carry another land's `GateLand`: one from a commit `main` doesn't contain (it lost the lease race, or was forced), one this clone doesn't have, or one from another repo. Each `refused[].reason` says which, and who landed it when the place's record knows. | Same repo: fetch and merge that commit into `main`, re-test, land again. Another repo: two repos land the same script; take it out of one project. With the person's yes, `--partial` lands the rest. |
| `another land into place <id> holds the lease ...` (exit 2) | Another PC is landing (`--wait` ran out). | Wait for it, then land again; it re-checks against that land. |
| `another land ... took the lease at the same moment` / `the land lease ran out during the build` / `another land recorded itself ... during this land's build` (exit 2) | Two lands raced; nothing was pushed. | `gate land` again. |
| `this place needs gate <v> or newer ... update gate ...` (exit 1) | The place's `GateMinGate` is newer than this gate. | Update gate on this PC: `gate serve stop --handover`, install the newer gate, `gate plugin install`, `gate serve` (copy Studios are adopted and reconnect, but keep the old plugin until they restart: after a protocol change they stay `stuck`, so `gate studio down` and `up` them; the person restarts their own Studio so it loads the new plugin). Land again. |
| `place <id> is already landed ...` (exit 2) | `--init` on a landed place. | `gate land` without `--init`. |
| `not landed: Studio kept some scripts ...` (exit 2) | The push had refusals or ops not applied; the ref did not move. | As for a push: "What to do about a refusal" below, then land again. |
| `the build ... failed` (exit 1) | `main`'s build fails in a clean checkout. | Fix it on a branch, fast-forward `main`, land again. |
| `pushed, but couldn't record the land ...` (exit 1) | The record or the lease changed during the push (another PC's land after the lease ran out, or an edit by hand). | `gate land` again; it re-checks. |
| `not landed, and nothing written (code included): N item(s) listed under refused clash with Studio or can't be written ...` (exit 2, `wholeRefused`) | Something the land wants to write was refused: a script edited in Studio and in `main` on the same lines (`conflicts`), a value edited in Studio and changed in `main`, a script gate didn't write. | As for a push's refusals (see "What to do about a refusal"): bring the Studio edit into `main` and land again. With the person's yes, `--partial` lands the rest. |
| `place P is landed from another repo (<id>), not from this one ...` (exit 2) | The place's record is another repo's; this repo has none there. Landing (even `--init`) would put this repo's code over it. | Land from a clone of that repo. If this repo really replaces it, the person removes `ServerStorage.GateLanded_<id>` in Studio first. |
| `not landed, and nothing written (code included): N world unit(s) refused ...` (exit 2) | Main and a person in the shared place changed the same thing in those units since the last land (`conflicts`, each with base, main and live), or something else blocks them (`error`). | Ask the person who changed it. Live is right: build it into the unit in your copy, commit, merge, land again. Main is right (their yes): `gate land --take-ours <unit>/<GateId>.<property>`. Their yes to land the rest now: `--partial`. Never hand-place or fix it in the shared Studio. |
| `landed main <sha>, but N world unit(s) didn't land cleanly ...` (exit 2) | The code landed; a unit was edited while gate wrote it (`notApplied`: nothing written; `contended`: a value gate wrote reads otherwise; `changedDuringLand`), or written but not read back (`unstamped`). `world.units[].error` says which. | Land again: it merges from the old stamp. A `contended` clash then shows with three values: ask who edited it. |
| `landed and recorded the code, but not every world unit: ...` (exit 1, `state: "failed"`) | Studio never reported the world write (it hung, restarted or its plugin was stopped); units in state `unknown` may be whole, half or not written. | Check Studio is connected (`gate status`), look at those units there, land again: it merges what is missing. |
| `the Gate plugin in place <id>'s Studio is older than this gate and can't land world units ...` (exit 1, nothing written) | That Studio's plugin predates world lands. | Tell the person: `gate plugin install` and restart Studio. Meanwhile `gate land --code-only` lands just the code. |

## Testing

`gate test` replaces jest-roblox (`scripts/test-runtime.ts` and the `.jest-roblox` folder are no longer needed). In a roblox-ts project: `bun run build && gate test` (the templates define it as `bun run test`). The test project maps `rbxts_include` to the real `include` folder: one still pointing at `.jest-roblox/include` fails in a fresh worktree, where only the old jest-roblox prep made that folder.

- **Needs the running `gate serve`** (the one that runs copies): serve starts the test Studio, holds it and kills it. Without one, exit 1 "gate test needs a running gate serve". It does not need the place open, a served project, a copy or a sign-in.
- **What happens:** gate reads the project here (default `test.project.json`) and checks it first: it must have spec modules (`*.spec`/`*.test` ModuleScripts outside packages), Jest (`@rbxts/jest`, or `jestPath` in `jest.config.json`) and, in roblox-ts projects, a RuntimeLib it can patch. Serve then makes a fresh test place `gate-test-<n>` from gate's blank template (no world, no cloud download), starts a hidden Studio on it, pushes the project into it, runs Jest there in run mode (`StudioTestService:ExecuteRunModeAsync`), and kills the Studio and deletes the place when it's done, failed or timed out.
- **Test-only changes, never in your files or any real place:** the roblox-ts#3011 RuntimeLib patch (`if _G[module] then` becomes `if false then`, so Jest can load several spec files), and a `jest.config` module (`testMatch` `**/*.spec`, `**/*.test`) under each test root that has none. A project still pointing at jest-roblox's patched `.jest-roblox/include` works too, but only where that folder was made; map the real `include` instead.
- **Test roots:** every `$path` mount holding a spec module (`ServerScriptService/TS`, `ReplicatedStorage/TS`, ...). Server scripts in the project run in the test place like in a playtest; DataStores and other cloud services fail there (`PlaceId` 0), as with jest-roblox.
- **Paths:** `gate test src/shared/ecs` or `gate test src/shared/ecs/spin.spec.ts` (TypeScript under `src/`, or the compiled files under `out/`) runs just those specs, and only loads their roots. A TypeScript path is mapped to its compiled file through the project folder's `tsconfig.build.json` (else `tsconfig.json`, following `extends`): `outDir` plus the path below `rootDir`, or with `rootDirs` below the folder holding all of them, as rbxtsc does (multi-place template: `places/game/src/x.spec.ts` -> `places/game/out/game/src/x.spec.luau`, `places/common/src/...` -> `out/common/src/...`). A path that exists on disk but maps to no spec the test project delivers is exit 1, naming the compiled spec files of that name to give instead (or: build first). Anything else is passed to Jest as a path regex (`gate test spin`).
- **`-t <regex>`:** only tests whose full name (describe blocks + test name) matches.
- **Timeouts:** the Studio has `bootTimeoutSecs` (45) to connect (after a boot timeout serve starts it once more, so up to 90 s), the push about 2 minutes to be applied (serve's push job timeout), the tests `--timeout` seconds (300). Any of them ends the run with exit 1 and the Studio killed.
- **Budget:** a test Studio takes no copy slot (`maxStudios` counts copies only; `budget.testStudios` shows test Studios), so it runs with every copy up. It still needs the RAM check (8 GB free after a launch of the measured Studio size, counting what running Studios will still grow into): not enough is exit 1, or `--wait` to wait up to 10 minutes for memory (the run's `state` is `waiting` and `waiting` says what for, with the numbers). It gets the same CPU cap (`cpuCapPercent`) and is never stopped as idle, only below the hard floor (`hardFloorMb`, 4 GB free), newest test first, before the PC runs out.
- **While it runs** `gate copy list` shows the test place (`kind: "test"`, `gate-test-<n>.rbxl`). Leave it alone: never drive it through Studio MCP. Its run removes it from the registry and disk when it ends (retrying while Windows still holds the file a killed Studio had open); serve removes test places a dead serve left when it starts, and `gate copy prune` (with serve running) any that are left (`stale: true`).
- **Not supported yet:** snapshot files (`toMatchSnapshot` can't write `.snap` files), coverage, and running in an existing copy (`--copy`, later).
- **The Gate plugin must be current** in copy Studios (`gate plugin install`): an older plugin can't run tests, and the run says so.

## Signing in and downloads

- **What gets used:** the signed-in user (`gate login`) first, else an API key: `ROBLOX_API_KEY` in the environment, else `ROBLOX_API_KEY=` in `~/.gate/.env`, else the Windows credential `gate-opencloud`. A sign-in that can't be renewed falls back to the key with a note on stderr.
- **Not signed in, no key (exit 1):** ask the person to run `gate login` (it needs them in the browser), or for a user API key. Don't run `gate login` yourself while they're away: it waits five minutes for a click.
- **Denied (exit 2):** Roblox refused the place to this user or key. 409: the user (or the key's owner) can't reach the experience; for a group's place they need a role that can edit it ("Create and edit community experiences", or legacy Admin). 403: the sign-in wasn't granted the place's owner on the consent page (sign in again and allow it), or the key lacks Legacy Assets or its IP allowlist excludes this computer. 401: sign in again, or the key is wrong or expired. Group API keys can't download places at all.
- **Never print, log or commit** a token or key. `gate whoami` shows where they are, not what they are.

## Is the plugin connected?

Run `gate status`. If the place shows `no Studio connected`:

1. Is the place open in Studio? Gate only sees places that are open.
2. Is the plugin installed? `gate plugin install`, then the person restarts Studio.
3. Is Gate on? The switch is in the Gate panel (the Gate button on the Plugins tab opens it; in a copy the button itself is the switch). It's on by default and remembered per place.
4. Is the place's id in a served project's `servePlaceIds`? Otherwise the serve refuses it; Studio's Output says `gate serve refused this place`.

Ask the person for steps 1 to 3; don't click in their Studio.

## The safety model

Every write is a compare-and-swap per script: it lands only if the script's text is still what gate last saw.

- **Merged:** Studio edited a script since gate last wrote it, and the project changed other lines. Both edits are kept.
- **Refused:** Studio and the project changed the same lines, or Studio has a script gate didn't write where the project wants one (needs `--adopt`), or a script edited in Studio stands where the project wants a folder or another class of script, or a container gate can't swap stands where the project wants a script. Studio keeps its text.
- **Not applied (`failed`):** someone typed into the script between the plan and the write, or it was open in an editor. Push again.
- **Never deleted:** scripts gate didn't write, scripts edited in Studio since gate wrote them, folders gate didn't create, and folders that hold or carry anything gate didn't write.

### Folders

- Every container gate creates carries a `GateFolder` attribute. The plugin reports those (`folders` in `gate status`), so a push knows they exist even with no scripts in them.
- When the project drops a folder (a removed package, say), gate deletes it (`rmdir`) once nothing is left in it: its scripts go in the same push, deepest first. Deletes happen only inside `$path` mounts; a land lists what it delivered outside one and the project dropped under `kept` (see Properties below).
- A gate folder the project dropped that holds something gate didn't write (a Part, a hand-made folder) or carries attributes or tags stays, listed under `kept` (not a failure): "removed from the project but holds or carries things gate didn't write; left in place". Move or delete that content in Studio (ask the person), then push again. A folder that stays only because a script in it stays isn't listed again.
- Places pushed by gate 0.2.x have folders without the attribute. The first push after updating plans a `dir` for each folder the project has: the plugin adopts it (sets `GateFolder`) when it carries no attributes or tags and holds only scripts gate wrote and plain folders; otherwise it stays someone else's, and its `dir` comes back once per Studio session. Folders 0.2.x left behind that the project no longer has are not gate's as far as it can tell: delete them in Studio by hand.

### Properties

A push delivers what Rojo would give the instances, not only scripts (design `docs/design/models.md`): `$properties` and `$attributes` on project nodes below the services, `properties`/`attributes` in `init.meta.json` and `<name>.meta.json`, `.txt` files (a `StringValue`), `.json` files (a ModuleScript returning the table) and `.model.json` files (their instance tree). Values are typed by Roblox's API like Rojo's (`"Size": [4, 1, 2]`, `"Material": "Neon"`, or explicit `{"Vector3": [4, 1, 2]}`); a value gate can't deliver (a property that doesn't exist or plugins can't set, a reference) fails the push with the file and property named. `$properties`/`$attributes` on a service node are owned service values (below, "Service properties"). Model files and `.csv` are below ("Model files").

- Each instance gate set anything on carries a `GateProps` attribute: what gate last delivered. The plugin reports which of those values Studio now holds differently, and each push works per property, like a script's lines:
  - Studio didn't change it: the project's value is set (each one a compare-and-swap).
  - Studio changed it and the project didn't: Studio's value stays.
  - Both changed it: that instance is **refused** before anything is written ("Value edited in Studio and changed in the project"); in a push everything else still goes, a land refuses whole (below). `--force` sets the project's value (ask the person first).
  - Both changed it to the same value (the person's edit was built into the project): no clash; the value becomes the base. Strings, numbers and bools are compared (the plugin reports Studio's value); other types still refuse.
  - Gate never set it before (a new instance, a `$properties` added later, a place an earlier Rojo sync filled): set if Studio holds the project's value or the class default; otherwise `failed` with "already set in Studio and gate didn't set it" unless `--adopt`.
- An attribute the project drops is removed when Studio still holds gate's value; a dropped property or tag set is only forgotten (its value stays).
- `GateProps`, the attributes it lists and the tags it set are gate's own: they don't make a folder hold "things gate didn't write" and don't stop a swap.
- A swap refuses an instance whose delivered values were edited in Studio ("Disabled edited in Studio on the Script; a swap to a LocalScript would drop that"); `--force` swaps anyway. A script the project dropped whose values were edited stays, listed under `kept` ("removed from the project but @Kind edited in Studio; left in place (gate push --force deletes it)"; outside a `$path`, `--force` doesn't reach it: bring the edit into the project or ask the person to delete it). `--force` only drops the edits serve saw when it planned: one made since still comes back as `failed`.
- A script the project dropped stays while anything under it stays: an edited or foreign gate container, or a script that stays (listed under `kept`: "removed from the project but <path> under it stays; left in place"); deal with that one first.
- A `dir` that finds an unmarked instance of another class than Folder there (a person's `RemoteEvent`) uses it but never marks it, so gate never deletes it.
- **Service properties** (owned service values: lighting, gravity): `$properties` and `$attributes` on a service node of the project, `"Lighting": {"$className": "Lighting", "$properties": {"ClockTime": 14.5, "Brightness": 2}}`, are delivered with the code by every push and land, by the same per-key rules on the service itself (it carries `GateProps` too, visible in its Properties). Only the keys named are gate's: everything else on the service stays whoever's it is. One difference: a property key gate never set in that place (a new key, or every key again if someone deleted `GateProps`) can't be checked against a default (every service property already holds the template's or a person's value), so it is **taken over** only when asked: always in your copy; in a real place a push or land refuses the service, naming the keys ("ClockTime isn't gate's yet, and this place holds its own value there ..."; a land refuses whole), until `gate push --adopt` or `gate land --take-service-values`. Read the shared place's value first and get the person's yes before either. From then on a Studio edit of it is kept or refused like any delivered value ("ClockTime edited in Studio and changed in the project"; a land refuses whole). Attributes keep the normal rule (one a person set refuses without `--adopt`). Values the project drops: a service it still names (`"Lighting": {"$className": "Lighting"}`) loses gate's unedited attributes and its `GateProps` (properties keep their values, as on any instance); a service the project no longer names at all is left as it is and listed under `kept` ("carries GateProps but the project doesn't name Lighting ..."). Only keys a plugin can set: one the API marks not scriptable (`Lighting.Technology`) fails the push or land before anything is written, naming it; a key the API allows but Studio still refuses fails when it is applied ("couldn't set ..."). Needs the Gate plugin from this gate (feature `serviceProps`): an older one gets nothing on the service and the service under `skipped`. Gates older than this one leave service values alone (they list the service under `skipped`), so no `GateMinGate` raise is needed.
- A `.json` file is a script from there on (stamped and merged by lines). A malformed `.json` under a mapped folder fails the push (exit 1, file named). A gate-made container the project dropped is deleted only when nobody edited its delivered values; otherwise "removed from the project but Value edited in Studio; left in place".
- What gets deleted: only inside a `$path`, by a push or a land. A dropped folder there goes whole or not at all: while anything in it stays (edited in Studio, a person's own script, anything not gate's), nothing else in it is deleted either ("kept with <path>, which stays"); the rest still goes. What a land delivered outside a `$path` (a `$properties` node, a whole `$path` folder the project dropped) is never deleted: each land records its `roots` (every `$path` and every project node outside one), and the next lands list a dropped one that still stands under `kept` ("removed from the project; gate deletes only inside a $path, so delete it in Studio") until a person deletes it. Only what gate made is listed (stamped scripts, gate-made folders and values), never a Roblox container or a person's instance gate only set values on; a `$path` that became a plain node is reported the same way. Gate can't yet tell an instance it created from one gate 0.5.0 adopted, so it doesn't guess.
- roblox-ts: a `package.json` under a mapped `node_modules` now delivers as a ModuleScript, as in Rojo. Check one `--dry-run` after updating gate; add `globIgnorePaths` if you don't want them.


### Model files

`.rbxm` and `.rbxmx` files in a project are delivered **whole** (design `docs/design/models.md` section 4): Studio decodes the file's exact bytes and the result replaces the model, named after the file. `.csv` files become a `LocalizationTable` (`init.csv` makes its folder one). Needs gate 1.1.0 (`gate land` warns until the place's `GateMinGate` is 1.1.0; land once with `--min-gate 1.1.0` when every PC that lands there has it, asking the person first).

- A model file holds exactly one root and no `Gate*` attribute; it takes no meta file, and nothing in the project can go inside it (no `$properties`, no children). The push fails naming the file otherwise.
- Each delivered root carries `GateModel` (`{blob, fp}`: the file's git blob and a fingerprint of what Studio made of it); a table carries `GateTable`. Before planning, gate reads the models that may change from Studio (`modelReads`; a dry run reads too, writing nothing).
- An unchanged file writes nothing. A changed one replaces the model whole (plan op `model`, dry run `file` and `replace`), unless someone edited it in Studio: then it is **refused** ("edited in Studio and changed in the project (gate push --force replaces it with <file>, losing the edit)"); in a land that refuses the whole land. Bring the edit into the file (build it in your copy, save the model to the file) or, with the person's yes, `--force`.
- A model gate didn't put there is refused ("already in Studio and gate didn't put it there (gate push --adopt replaces it whole)").
- "Studio has <Q>, which gate tracks, inside the <class> at P; replacing it with the model from <file> would destroy that too ...": what stands at P holds gate's own scripts or folders (a Rojo-migrated or old unmarked Folder). No flag overrides it. A push deletes the unedited ones in the same run (a land refused whole doesn't: use `gate land --partial`, or land once with the model file left out of main), then push the model again. Whatever is listed under `kept` (a person's edit) needs the person: ask them to delete it or move it out.
- "Studio has a person's <class> at P that gate set values on from the project ...": gate never replaces it; ask the person to delete or move it in Studio.
- "gate couldn't read it in Studio (...); push again": the read failed; push again. "Studio didn't answer gate's read of N model(s) in time; push again (the read goes on in Studio, and the next push waits on it)": push again with the same flags; the next push waits on the same read.
- "is at P / is inside P, where Studio has the model gate delivered from a file ...": the project wants something at or inside a delivered model. Nothing is written into a model: change the model file instead, or push once without anything at P.
- A dropped file deletes its model (`modelDel`) unless edited in Studio (then `kept`). A dropped `.csv` whose table gate made but never stamped (its `table` op failed) is kept when it holds entries ("removed from the project but holds entries gate didn't set; left in place ..."). A `.csv` works the same per table (`table` op; "entries edited in Studio and changed in the project (gate push --force sets the csv's)").
- Studio checks again as it writes; these come back under `failed` (that op only, the rest of the push goes in): "changed in Studio since gate read it; push again" (the model changed between the read and the write), "something is already at <path> in Studio (gate didn't put it there); push again", "edited in Studio since gate read it; left in place" and "changed in Studio since gate looked" (a `modelDel`), "couldn't serialize it: <why>", "couldn't read its entries: <why>", "a table op came without an expect gate knows" (an older or newer serve: update gate and the plugin), "entries edited in Studio since gate looked" (a `table`, or the `rmdir` of a dropped `.csv`), "holds entries gate didn't set" (the `rmdir` of a dropped `.csv` whose table gate made but never stamped, and a person filled in: ask them before deleting it), "already has entries gate didn't set (gate push --adopt replaces them)" (a new table over a person's entries), "Studio refused the entries: <why>" (the old entries stay), "is inside the model gate delivered from a file at <P>" (a write that would step into a model), and "<path> is open in an editor in Studio; close it there, then push again" (a `model` replace or `modelDel` while the model's root or a script in it is open in a script editor of the Studio gate writes to: in your copy close it; in the shared place ask the person; then push again. No flag overrides it. A Gate plugin from before this check doesn't make it: `gate plugin install`, restart Studio). Push again, or act on the text. The push report (`GET /gate/push?id=`) has no per-op results: a failed `model`, `modelDel` or `table` op is a `failed` entry `{path, reason}`, and a model written but not fingerprinted gives the warning "<path>: written, but not fingerprinted (<why>): the next change to it is refused until --force" in `warnings`.
- Scripts inside a model are part of the model, not mirrored as files. To change a model, edit it in your copy and save it back to the file, or have an agent write the file.

### Swaps

When a project folder gains an index file (`init.luau`, or roblox-ts `index.ts`), the place's Folder there has to become a ModuleScript; when the index file goes, the script has to become a Folder; and a renamed `foo.server.luau` -> `foo.client.luau` changes a script's class. gate does these with a `swap` op: it makes the new instance, moves every child of the old one into it (the children keep their identity, so their stamps and anyone else's content in there survive), and destroys the old one, all in one step nobody can type into.

- **Folder -> script:** only a Folder gate created (`GateFolder`) that carries no attributes or tags of its own. What it holds doesn't matter: it all moves. An unmarked Folder, or a Model, Configuration or other container, is refused: "is a container in Studio but the project wants a ModuleScript (...)". Ask the person to delete or replace it in Studio, then push again.
- **Script -> Folder, or a script changing class (Script, LocalScript, ModuleScript):** like a write. A script gate wrote and nobody edited is swapped; one edited in Studio is refused ("... and it was edited in Studio since gate wrote it") unless Studio already holds the project's text, or `--force`; one gate didn't write needs `--adopt`. Studio also won't swap a script that is open in an editor or carries attributes or tags besides `GateHash`: that comes back as `failed`; close the script or move them off it, then push again.
- Swaps happen before anything the push writes inside the swapped instance (paths don't change, since names don't). The next push plans nothing for it.

### What to do about a refusal

1. See what Studio has. A same-line clash lists each clashing spot under the refusal (`conflicts`: Studio's line, and the base, Studio and git text there), which is usually all you need; for more context, with `--mirror`, the mirror repo's branch `studio/<placeId>` holds every script as Studio has it (`git show studio/<placeId>:src/...`).
2. Bring Studio's edit into the project source (for roblox-ts, into the `.ts` file, not the built `.luau`), rebuild, and `gate push` again. The merge then has nothing left to clash on.
3. `--force` replaces Studio's text and loses the edit. Only use it when the person has said yes to losing that edit.
4. `--adopt` takes over scripts gate didn't write (such as ones an earlier Rojo sync left). Ask first too: those scripts get replaced.

## Several places

- One serve: `gate serve --project lobby.project.json --project game.project.json --mirror ../game-studio`. Each project lists its own `"servePlaceIds"`; a place may be bound to only one served project.
- `gate push --project game.project.json` goes to the connected place listed in that project's `servePlaceIds`. A project in the same git repo as a served one works too (another worktree, say). So does the same project file in another clone of a served project's repo (same `repoId` as the land record: root commit or `gate.repoId`, the same path in the repo, and the two repos share a remote or one's remote is the other's folder; a shared root commit alone isn't enough, games started from one template share it), but only into the places that served project is bound to and the clone's own `servePlaceIds` list; serve plans from the pushing clone's files. That is how a second clone on one PC can `gate land` into a place a running serve delivers. When git can't read a project's folder (say "detected dubious ownership", or a broken `.git`), serve can't tell which repo it is in, so it refuses the push and quotes git: `git couldn't read <folder>: <git's message> (exit N)`. Fix what git says and push again.
- If the project could go to several connected places, the place bound to that same served project file wins; otherwise gate refuses and asks for `--place <id>`.
- Pushes to different places can be in flight at once; pushes to one place wait for each other (the CLI waits up to two minutes by itself).
- The mirror is one repo with one branch per place. Commits take turns on its working tree, each switching to its place's branch, so don't edit or stage files in the mirror repo while the serve runs: staged files there stop gate's commits until they're unstaged.

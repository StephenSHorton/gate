# Built units: which world units are out of date with the code they were built from

Status: 2026-12-18. Stage B1 (declared inputs, `gate world stale`, the land check) is built and tested with fakes only; nothing has run live yet. Where the build differs from this text, section 12 says so. Stage B2 (`gate world build`, which tracks inputs by itself) is designed in section 9 and needs the live spikes in 9.6 first.

## 1. The problem

Many world units (`world/units/<id>.rbxm`) are not edited by hand. A builder script makes them in a copy (`tools/**`, delivered by `gate push` as ModuleScripts, e.g. `tools/gym` -> `ServerStorage.GymBuilders`, `tools/surface` -> `ServerStorage.SurfaceBuilders`), and `gate world pull` writes the result. Those builders require shared game code. When that code changes, the units built from it stay old in every place until someone rebuilds them by hand. Nothing tells anyone.

The case that prompted this, in Gateway Extraction (`places/base`, `places/surface`, `places/command`, each with its own `default.project.json` and `world/`):

- `places/surface/world/units/people.rbxm` is built by `tools/surface/People.luau`.
- `People.luau` requires `tools/surface/PeopleBodies.luau` (through `ServerStorage.SurfaceBuilders`) and two compiled roblox-ts modules (`ReplicatedStorage.TS.people.who`, `ReplicatedStorage.TS.layout`).
- `PeopleBodies.luau` requires `tools/gym/soldierbodies.luau` (through `ServerStorage.GymBuilders`) and compiled `common/drills/bake` and `baked`.
- `who.ts` takes its looks from `places/base/src/shared/bodyLooks.ts`, which surface's project delivers as `ReplicatedStorage.base` (compiled into `places/surface/out/base/src/shared/`).

`bodyLooks.ts` changed and `people.rbxm` stayed old. The edit was in another place's source folder, under `out/` in this one, and two require hops away from the builder.

## 2. Stages

- **B1 (this design, to build now): declared inputs.** Each place's project file declares, per built unit, its builder and the repo files it depends on. `gate world pull <unit>` and `gate world add` record the blob ids of those files next to the unit. `gate world stale` compares. `gate land` refuses to land a place whose built units are stale, and warns about other places' stale units.
- **B2 (designed in section 9, built after its spikes): tracked inputs.** `gate world build <unit>` runs the declared builder in the agent's copy. The plugin records every ModuleScript it requires, gate maps them back to repo files, pulls the unit and writes the record. Then nobody keeps input lists by hand. B2 writes the same record file, so `stale` and `land` need no change for it.

## 3. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | Builds are declared in the project file as `"gate": {"builds": {...}}`, a **sibling** of `"world"`, not inside it. | `gate.world` is a string (the folder name) everywhere it is read: `World::find`, `coord_retired`, `world::land::world_dir_at` (so `units_at` and `terrain_land::tip_at`), and the viewer's `viewer/src/world.rs` and `viewer/src/run/outside.rs`. Turning it into an object would make every older gate (the Mac, other PCs, 1.8.0 and older) fail every world command and every land. Unknown keys under `gate` are already ignored, so a sibling key needs no `GateMinGate` change and no reader change. |
| D2 | Named input sets live in **one repo-level file, `gate-inputs.json` at the top of the git worktree**. | Shared code such as bodyLooks or soldierbodies is an input to units in several places. One file means one edit covers every place. Sets inside one project file would make other places read a sibling's project file, and nobody would know which one owns the sets. The hyphenated name matches `gate-uploads.json`. The file is optional: with none, there are no sets. |
| D3 | Every path and glob is **repo-relative** (from the worktree top, `/` separators, case-sensitive). The builder files are always inputs. | Builders and shared code live outside the place folder (`tools/`, `places/base/src/`). One spelling works in every project file and in `gate-inputs.json`. |
| D4 | Inputs are **files git can carry**: tracked, or untracked and not ignored. A glob that matches only ignored files (`out/**`, `include/**`, Blink's `net.luau`) counts as matching nothing, which is an error. | `gate land` checks main's tree, which never holds ignored files. A recorded `out/...` path would read as "removed" on every land. The error names the glob and says to name the source instead (`places/base/src/shared/bodyLooks.ts`, not `out/base/src/shared/bodyLooks.luau`). |
| D5 | A glob never matches the unit's own files (`units/<id>.rbxm`, `.refs.json`, `.joints.json`, `.built.json`) or any `*.built.json`. Other units' `.rbxm` files may be inputs. | Without the first rule, a unit would make itself stale. Allowing other units covers builders that read other units: `People.luau` raycasts the floor that `yard` and others lay, so it can declare `places/surface/world/units/yard.rbxm`. |
| D6 | One declaration form: either `"builder": "<path>"` (one step, no globals) or `"steps": [{"builder", "globals"?}, ...]`. Giving both is an error. The record always stores the `steps` form. | Without this, `builder` plus `steps` is ambiguous: is the builder a step before the others, or the only one? With one canonical form, "the declaration changed" is a plain compare. |
| D7 | The record (`world/units/<id>.built.json`) is written **only for units named on the command line** (`gate world pull <unit>...`, `gate world add`), whenever the pull leaves the unit `pulled` **or `unchanged`**. A bare `gate world pull` (everything) records nothing and warns, listing the declared builds it skipped. | A bare pull would stamp units nobody rebuilt as fresh. A rebuild that gives the same bytes must still be able to clear staleness: new inputs, same output, new record. |
| D8 | `gate world pull --from shared`, `gate world adopt --shared`, `gate world merge` and `gate world push` never write or delete a record. | None of them is a build. `merge` leaves the record as git merged it (D9). |
| D9 | `.built.json` is marked `-merge` in `.gitattributes`, through the line `World::ensure_git` adds. It keeps git's normal text diff. | Units are `-merge` already. A text merge of two records could combine branch A's new input X with branch B's new input Y into a record that matches neither build, and call a stale unit fresh. With `-merge`, any change on both sides conflicts. An unreadable or conflicted record reads as `badRecord`, which is stale. |
| D10 | Hashes alone decide staleness. `dirty` (an input differed from `HEAD` at pull) is reported, warns at land, and never refuses. | What matters at land is whether main's blobs equal the recorded ones. A record made from uncommitted files whose content was later committed unchanged is a correct record. |
| D11 | The land check reads **git objects at main's tip** (one `ls-tree`, one `cat-file --batch`), not the `.gate/land-<placeId>` worktree. | `prepare_worktree` runs only at step 4, after the units are planned, and is skipped when only units wait (`world_only`). The `alreadyLanded` exit comes before both. The tree at the tip is the same content and needs no checkout; the land asks for it once. |
| D12 | The land check runs **after the `alreadyLanded` exit and before world planning** (step 3b in `land()`), under the lease. `land_end` gives the lease back. | It needs no Studio, but an already-landed main writes nothing, so it must not be refused for staleness. Checking after the record read costs one lease round trip, which is already paid. |
| D13 | Stale or never-built units **of the place being landed** refuse the whole land (exit 2, nothing written, code included) unless each one is named by `--allow-stale <unit>` (repeatable or comma-separated). The allowed names go in the land JSON (`built.allowedStale`). Stale units of **other places** in main only warn (Stephen's decision). | A unit that is about to land should never be quietly older than the code landing beside it. Other places are not being written, and refusing a land because of them would block unrelated work. |
| D14 | `--partial` and `--force` do **not** override staleness. `--code-only` writes no units, so stale units become warnings. `alreadyLanded` never reaches the check (D12). | `--partial` and `--force` answer clashes and ancestry, which are other questions. Only `--allow-stale` says "land this old build". |
| D15 | `--dry-run` reports `built` and exits 2 with `dry run: a land would refuse: ...`, the same way the existing dry-run refusals do (`main.rs`: `wholeRefused` / `refused.any()` / `terrain_unavailable`). | A dry run should match what the real land would do. |
| D16 | `gate world stale --all-places` finds project files in **the same `git ls-files` listing it uses for globbing** (`*.project.json`, outside any `node_modules/`), keeps those whose `gate.world` is a non-empty string, and dedupes them by world folder. Within a folder, `default.project.json` comes first; another project file that also declares `gate.builds` for the same folder is a warning, and its builds are ignored. The land check does the same over main's `ls-tree`. | It costs no extra git run. Gateway has 8 project files, and only the four `default.project.json` name a world (`test.project.json` don't). gate has no other repo-wide project discovery to reuse. |
| D17 | A `gate.builds` entry for a unit not in `units.json` is a warning (`undeclared`). A malformed `gate.builds` or `gate-inputs.json`, an unknown set, a missing builder file or an empty glob is an **error** (exit 1) for the current place. At land, the place being landed gets exit 1, and other places get a warning. | Declaring a build before `gate world add` is a natural order. A typo in another place's project file should not block this place's land. |
| D18 | `gate world stale` needs no copy, no serve and no Studio. It is git and files only, and runs in any worktree, the main one included. | Leads and hooks can run it anywhere. |

## 4. File formats

### 4.1 Project file (per place)

```json
{
  "name": "surface",
  "gate": {
    "world": "world",
    "builds": {
      "people": {
        "builder": "tools/surface/People.luau",
        "inputs": [
          "tools/surface/PeopleBodies.luau",
          "places/surface/src/shared/people/**",
          "places/surface/src/shared/layout.ts",
          "places/common/src/client/drills/bake.ts",
          "places/common/src/shared/drills/baked.ts",
          "places/surface/world/units/yard.rbxm"
        ],
        "sets": ["bodies"]
      },
      "lifts": {
        "steps": [
          {"builder": "tools/surface/Parts.luau", "globals": {"ONLY": "lifts"}},
          {"builder": "tools/surface/Welding.luau"}
        ],
        "inputs": ["tools/generators/**"]
      }
    }
  }
}
```

- Keys of `builds` are unit ids (`files::valid_unit_id`).
- `builder` or `steps` is required, never both (D6). `steps` is non-empty. Each `globals` is a JSON object (string keys, any JSON values). B1 only records globals; in B2 they become globals in the step's chunk (9.2).
- `inputs` (optional) and `sets` (optional) add to the builder files. An entry with neither still tracks its builder files.
- Glob syntax: `globset` with `literal_separator(true)`. `*` and `?` stay inside one path segment, `**` crosses segments, and `{a,b}` and `[...]` work. A path with no glob characters is a glob that must match that one file.

### 4.2 `gate-inputs.json` (repo top, optional)

```json
{
  "sets": {
    "bodies": [
      "tools/gym/soldierbodies.luau",
      "places/base/src/shared/bodyLooks.ts",
      "places/base/src/shared/body/**"
    ]
  }
}
```

Only `sets` is read now. A set is a list of globs; sets don't name other sets. An unknown key at the top is a warning, so later stages can add keys (B2's `generated` map, 9.4).

### 4.3 The record: `world/units/<id>.built.json`

```json
{
  "version": 1,
  "steps": [
    {"builder": "tools/surface/People.luau"}
  ],
  "inputs": {
    "places/base/src/shared/body/hair.ts": "5f0c6e2c1d6a2c4b9e2d0b7d3a4f1e8c9b0a1d2e",
    "places/base/src/shared/bodyLooks.ts": "0d3b1f8a9c2e7d6b5a4f3e2d1c0b9a8f7e6d5c4b",
    "tools/gym/soldierbodies.luau": "8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d2e1f0a9b",
    "tools/surface/People.luau": "1e2d3c4b5a69788796a5b4c3d2e1f0a9b8c7d6e5"
  },
  "commit": "ab6a7f3e3b6c1d2e0f9a8b7c6d5e4f3a2b1c0d9e",
  "dirty": false
}
```

Exact bytes, made by `built::record_bytes` and never by a generic serializer:

- Keys come in this order: `version`, `steps`, then `tracked` (B2 only, absent in B1), `inputs`, `commit`, `dirty`, then `stamped` (only when true: a record `gate world stamp` wrote, section 12).
- Two-space indent. Each step is on one line, written by `serde_json::to_string` of `{"builder", "globals"?}`; `globals` keys are sorted, since serde_json's map is a `BTreeMap` here and `preserve_order` is off.
- Each input is on one line, sorted by path in byte order. An empty map is written `{}`.
- `inputs` maps each path to the 40-hex git blob id of the **worktree** file at pull time. That is the blob a commit of that file stores (as built: `git add` into a scratch copy of the index, section 12, since `hash-object` doesn't read the index). This is the same id `GateHash` carries for delivered scripts.
- `commit` is `HEAD` at pull time. `dirty` is true when any input's worktree blob differs from `HEAD`'s, or the input isn't in `HEAD`.
- LF line ends and one trailing newline. `version` is 1. A newer `version` reads as `badRecord` with words saying to update gate.

Undeclared units get no record. A record whose unit has no `gate.builds` entry, or isn't in `units.json`, is an **orphan**: a warning only, never deleted by gate.

### 4.4 `.gitattributes`

`World::ensure_git` adds one more line beside the unit lines:

```
<world>/units/*.built.json -merge
```

## 5. Staleness, exactly

For a unit with a build entry:

1. **Expected inputs** = the builder files of every step, plus every file matched by `inputs` and by the globs of each named set, minus D5's exclusions, taken from the file listing (worktree, or main's tree at land).
2. No record: **`neverBuilt`**.
3. A record that doesn't parse, has merge markers, or has a newer `version`: **`badRecord`**.
4. Otherwise compare:
   - `changed`: in both, and the blob differs.
   - `added`: expected, not in the record.
   - `removed`: in the record, not expected (deleted, renamed, or no longer matched).
   - `stepsChanged`: the record's `steps` differs from the declaration's steps in canonical form.
   
   If any of these is non-empty or true, the unit is **`stale`**. Otherwise it is **`fresh`**.
5. `dirty` is copied from the record (D10). It is listed but doesn't change the state.

Exit codes: 0 when every declared build is `fresh`; 2 when any is `stale`, `neverBuilt` or `badRecord`; 1 on an error (D17).

Each non-fresh unit carries `fix`, a whole command line to follow:

- `rebuild people in your copy (run tools/surface/People.luau there), then gate world pull people`
- With `steps`, the builders are listed in order, with their globals.
- When the unit's project isn't the current one, `--project <file>` is added.
- `badRecord` adds: `the record doesn't read (<why>): rebuild and pull to write it again`.

## 6. Git runs (design `test-speed.md`: spawns are the cost)

A fixed number of git runs per command, whatever the number of units or places:

**Worktree side** (`gate world stale`, and the record write in pull/add):

1. `git ls-files -s -z`: every tracked path with its index blob id.
2. `git status --porcelain=v2 -z --untracked-files=all --branch`: `HEAD`'s id (`# branch.oid`), paths modified against the index or `HEAD`, deleted paths and untracked paths (ignored files are not listed).
3. `git hash-object --stdin-paths` (through `deliver::git`, which already writes stdin on its own thread), **only** for matched paths that run 2 listed as modified or untracked. Clean tracked files take their index id, so a CRLF checkout can't make a unit look stale. This run is skipped when no matched file is dirty.

The candidate list is (1) ∪ untracked from (2), minus deleted. With `--all-places`, project files come from the same list (D16). The worktree top is `copies::worktree_of` (already used by `ensure_git`).

**Land side** (main's tip):

1. `git ls-tree -r -z --full-tree <tip>`: every path and blob. (It is in `land::pure`, but the memo keeps only answers under 64 KB, so a real repo's listing isn't kept; the land asks once anyway.)
2. `git cat-file --batch` over stdin (through `deliver::git`) for every `*.project.json` that names a world, `gate-inputs.json`, and each declared unit's `.built.json`. The project files go first; their `builds` decide which records to ask for in the same run, because the paths `units/<id>.built.json` can be found in run 1's listing without reading anything.

`world_dir_at`'s own `git show` of the landed project is already memoized and stays as it is.

## 7. Code changes, by file

**`src/world/built.rs` (new, pure except the git helpers):**

- `struct Build { steps: Vec<Step>, inputs: Vec<String>, sets: Vec<String> }`, `struct Step { builder: String, globals: BTreeMap<String, Value> }`.
- `fn parse_builds(project: &Value, label: &str) -> Result<(BTreeMap<String, Build>, Vec<String>), String>`: reads `gate.builds`, checks D6, the unit ids and the types, and returns warnings.
- `fn parse_sets(text: &str, label: &str) -> Result<(BTreeMap<String, Vec<String>>, Vec<String>), String>`: reads `gate-inputs.json`.
- `struct Listing { files: BTreeMap<String, Blob>, head: Option<String>, dirty: BTreeSet<String> }`, where `Blob` is a 40-hex id, plus:
  - `fn Listing::worktree(top: &Path) -> Result<Listing, String>`: section 6's three runs.
  - `fn Listing::at(repo: &Repo, tip: &str) -> Result<Listing, String>`: one `ls-tree`.
- `fn expand(build: &Build, sets: &Sets, unit: &UnitPaths, listing: &Listing) -> Result<BTreeMap<String, Blob>, String>`: globs, D4/D5, and the empty-glob error, which names the glob and its unit or set. When a glob's matches are all ignored files, the error says so; that check is one `git check-ignore --stdin` run, made only on the error path.
- `struct Record { version, steps, tracked: Option<..>, inputs, commit, dirty }`, with:
  - `fn record_bytes(&Record) -> Vec<u8>` (section 4.3).
  - `fn parse_record(bytes) -> Result<Record, String>`.
- `enum State { Fresh, Stale, NeverBuilt, BadRecord }` and `fn compare(expected, record: Option<Result<Record, String>>, steps) -> UnitStale`, which holds `changed`, `added`, `removed`, `steps_changed`, `dirty`, `built_at` and `fix`.
- `struct Place { project_rel, world_rel, builds, units: Vec<UnitDecl> }`:
  - `fn places_in(listing, read: &dyn Fn(&str) -> Option<Vec<u8>>) -> (Vec<Place>, Vec<String>)` (D16).
- `fn stale_worktree(project: &Path, all_places: bool) -> Result<Report, String>` (`gate world stale`).
- `fn stale_at(repo: &Repo, tip: &str, landing_rel: &str) -> Result<LandBuilt, String>` (the land check: this place's units plus other places' warnings).
- `fn record_for(world: &World, ids: &[String]) -> Result<Prepared, String>`: validation and hashes before a pull; then `Prepared::write(&self, world, pulled_ids)`.
- `Report::json()` and `Report::text()` (section 8).

**`src/world/mod.rs`:** `pub mod built;`.

**`src/world/files.rs`:**

- `World::built_file(id)`.
- `ensure_git` adds the `-merge` line (4.4).
- The module doc's folder listing gains `units/<id>.built.json`.

**`src/world/cli.rs`:**

- `pull(ctx, ids)`:
  - Before `pull_units`, when `ids` names units with build entries, call `built::record_for`. An error returns exit 1 before any copy job.
  - After the pull, for named units in state `pulled` or `unchanged` (and only if no unit `failed`, matching the units.json save), call `Prepared::write`. Each unit's JSON gains `"built": {"written": true, "inputs": n, "dirty": b}`.
  - A bare pull adds the D7 warning.
- `add(...)`: the same around its `pull_units` call, for the one unit, when it has a build entry.
- New `pub fn stale(ctx: &Ctx, all_places: bool) -> Out`, which never calls `copy_for`.
- `pull_from`, `pull_shared`, `adopt_shared` and `gitmerge` are untouched (D8).

**`src/main.rs`:**

- `WorldCmd::Stale { #[arg(long)] all_places: bool, common: WorldCommon }` dispatches to `cli::stale`, with `after_help = WORLD_EXIT_CODES`.
- `Cmd::Land` gains `#[arg(long, value_delimiter = ',', value_name = "UNIT")] allow_stale: Vec<String>`, and `LandArgs` gains `allow_stale`.
- In `land()`, after the `alreadyLanded` block and before `plan_world` (3b):
  1. Call `built::stale_at(&repo, &main, &rel_s)`.
  2. An `--allow-stale` name that isn't a build of this place exits 1, naming the builds.
  3. Set `out["built"]`.
  4. Push other places' stale units and dirty records to `warnings`.
  5. If this place has non-fresh units that aren't allowed and `!a.code_only`:
     - a dry run ends with exit 2 and `dry run: a land would refuse: ...` (D15);
     - otherwise `land_end(jm, out, 2, Some(why))`, where `why` is:

       > not landed, and nothing written (code included): N built unit(s) are stale (built from inputs main has changed since, listed under built.stale with what changed): rebuild each in your copy with its builder, gate world pull <unit>, commit, merge to main and land again; --allow-stale <unit> lands one as it is
  6. With `--code-only`, they go to `warnings`.

**`src/land.rs`:**

- `pure()` adds `["ls-tree", "-r", "-z", "--full-tree", x] if full(x)`.
- `pub fn git_stdin(dir, args, input) -> Result<Vec<u8>, String>`: a thin wrapper over `deliver::git`, so built.rs uses one place for git with stdin, traced like the others.

**Docs (in the same change):**

- `README.md`: a short paragraph under world.
- `docs/agents.md`:
  - `gate world stale` in Commands.
  - A `### gate world stale --json` section (section 8).
  - `built` under `gate land --json`.
  - A refusal row in "What to do when land refuses".
  - `--allow-stale` under Landing.
  - A "Built units" subsection under World (declare, rebuild, pull).
- `skill/SKILL.md`: agents declare `gate.builds` for every unit a builder makes; run `gate world stale` before handing in and before `gate land`; when stale, rebuild with the builder in their copy and `gate world pull <unit>` (named); never `--allow-stale` without the person's yes.
- `src/lib.rs`'s `skill_uses_only_commands_gate_has` gains `"gate world stale"` and `"--allow-stale"`.
- `CLAUDE.md`: one bullet, **Built units** (B1), naming `src/world/built.rs`, the record, the land check, D13, and the tests below.

## 8. JSON shapes

### `gate world stale [--all-places] --json`

```json
{
  "places": [
    {
      "project": "places/surface/default.project.json",
      "world": "places/surface/world",
      "units": [
        {
          "id": "people",
          "state": "stale",
          "builtAt": "ab6a7f3e3b6c1d2e0f9a8b7c6d5e4f3a2b1c0d9e",
          "dirty": false,
          "steps": [{"builder": "tools/surface/People.luau"}],
          "stepsChanged": false,
          "changed": [{"path": "places/base/src/shared/bodyLooks.ts", "was": "0d3b1f8...", "now": "7c2e9a1..."}],
          "added": [],
          "removed": [],
          "fix": "rebuild people in your copy (run tools/surface/People.luau there), then gate world pull people"
        },
        {"id": "yard", "state": "fresh", "builtAt": "...", "dirty": false, "steps": [...], "stepsChanged": false, "changed": [], "added": [], "removed": []}
      ],
      "orphans": ["oldhall"],
      "undeclared": []
    }
  ],
  "counts": {"fresh": 16, "stale": 1, "neverBuilt": 0, "badRecord": 0},
  "warnings": ["places/surface/world/units/oldhall.built.json has no build declared (gate.builds) ..."],
  "exitCode": 2
}
```

- `places` holds one entry, or one per world with `--all-places`, in path order.
- `units` holds every declared build, sorted by id. `builtAt` is null for `neverBuilt` and `badRecord`; `badRecord` adds `error`. Ids are full 40-hex in JSON, short in text.
- Text mode prints one line per non-fresh unit with its first three changes, then a `fix:` line. It ends with `N stale, M never built, K fresh`; a run with nothing stale prints `all N built units are fresh`.

### `gate land --json` additions

```json
"built": {
  "stale": [ { "...": "unit entries as above, non-fresh units of this place only" } ],
  "allowedStale": ["people"],
  "otherPlaces": [ {"project": "places/base/default.project.json", "units": [ "...non-fresh..." ]} ]
}
```

- `built` is null when main declares no builds anywhere.
- `stamped` (as built, section 12): ids of this place's built units whose record `gate world stamp` wrote.
- A refusal is `state: "refused"`, exit 2, through `land_state`.
- Allowed units keep their entries in `stale`, and their ids are also in `allowedStale`.

## 9. Stage B2: `gate world build <unit>` with tracked requires

### 9.1 What it does

`gate world build <unit>... [--json]` works in the worktree's copy (serve required):

1. **Code in step.** It refuses (exit 2) unless the copy holds this worktree's code. The CLI runs the same plan as `gate push` into the copy and pushes if anything differs. A roblox-ts project needs its build first (the same command `gate land` would run, in the worktree). This closes B1's trust gap: B1 records the files as they are at pull time, not what the copy ran.
2. **Run the steps.** A world job `{kind: "build", unit, steps: [{builder, source, globals}]}`, copies only, plugin feature `build`. Each step's source is read from the worktree by the CLI; the delivered ModuleScript isn't used, so the text and its hash are known exactly. The plugin runs the steps in order through the tracking loader (9.2), in one ChangeHistory recording, and reports `requires` plus each step's return value (builders return a `problems` list by convention; non-empty means the step failed, and nothing is pulled).
3. **Map and pull.** Gate maps each recorded module to repo files (9.3 and 9.4), pulls the unit exactly as `gate world pull <unit>` does, and writes `.built.json` with `"tracked": true` and `inputs` = tracked files ∪ declared `inputs`/`sets` ∪ builders.
4. **Exit codes.** It exits 2 when a step reports problems, a module can't be mapped (unless `--allow-untracked`, which is listed in the record's `untracked`), or the pull refuses.

`inputs` in `gate.builds` becomes optional once B2 exists; it stays for what `require` can't see (9.5).

### 9.2 Recording requires: options

The plugin can't hook `require` inside other modules. Each module gets its own environment, and Studio caches results per instance. The options:

| Option | How | Verdict |
|---|---|---|
| **A. Tracking loader** | `loadstring(step.source, "=" .. builder)`, then `setfenv` to an env whose `require` is ours. Our `require(m)`, for a ModuleScript: record it, then `loadstring(m.Source, "=" .. m:GetFullName())`, `setfenv` with an env where `script = m` and the same tracking `require`, call it, check that it returns one value, and cache the result by instance for this run only. That keeps once-per-instance semantics, while every run starts fresh, which is what builders want ("Edit keeps what it required before"). A number (asset id) goes to the real `require` and is recorded as `asset:<id>`, which warns that it isn't reproducible. Globals from `step.globals` go into the step's env only. | **Chosen.** It sees every require made through the global `require`, including roblox-ts's: `RuntimeLib` is itself loaded through our loader, so the `require` its `TS.import` calls is ours. Costs: it needs `loadstring` in the plugin (spike S1), and `setfenv` turns off Luau's fast paths for these chunks (builders aren't hot code). A module that captured the real `require` before the run (impossible for freshly loaded chunks) would escape. |
| B. Rewrite sources | Push a variant of each module with `local require = _G.gateRequire or require` prepended. | Rejected. It changes the delivered text, so `GateHash` stamps and copy-push compare-and-swaps break, and the copy is no longer what main delivers. |
| C. Static analysis | Parse `require(...)` in Luau and `import` in TS, resolve the paths. | Rejected as the main method: builders `require(x:Clone())`, build paths at run time, and pick modules by data. It could be kept as a cross-check, or as a fallback where `loadstring` is off. |
| D. Engine hooks | `ScriptContext`, `debug` or profiler APIs listing required modules. | None exists for edit-mode plugins (as far as known; S1 checks `ScriptProfilerService` quickly). |

**`LoadStringEnabled`.** Copies made with `gate copy new --tests` already have it (`rbxl::set_load_string`). `gate world build` refuses in a copy without it, with words: `gate copy new --id <card> --tests`, or (if S1 shows it can be set at run time) the plugin turns it on in the copy's edit DataModel only, never in a shared place.

### 9.3 From a recorded module to a file

Each record is `{name, path, gateHash, cloned}`:

- `path` is `GetFullName()`. A clone has no parent (`require(x:Clone())`), so `path` is just its name. Parented clones (`freshBeside`) report a real path.
- `gateHash` is the module's `GateHash` attribute. `Clone()` copies attributes, so clones keep it (S3 checks). This is the **key**: `GateHash` is the git blob id of the text gate delivered (`deliver.rs` module doc).

Mapping, in order:

1. **By hash.** `project::load` builds `Desired` for the copy's project (what `gate push` delivered). Each delivered script's `DInst` has its source file and its blob id, which is the same function as the stamp, `deliver::stamp_matches`. Index by blob id. A hit names the delivered file. Two files with identical text both count (conservative).
2. **By path**, when there is no `GateHash` (a module gate didn't deliver): the `Desired` instance at that path, if any. If that fails, it is **untracked**: made in the copy by hand, or by a builder. The step's report names it, and step 4 of 9.1 applies.
3. **Delivered file to repo source:**
   - A tracked Luau file (`tools/surface/PeopleBodies.luau`) is itself.
   - An **ignored** file is compiled output and is mapped back:
     - **roblox-ts:** read the project folder's `tsconfig.build.json` (else `tsconfig.json`, following `extends`). Its `outDir` and `rootDir` (else the common ancestor of `rootDirs`, which is `places/` for Gateway's surface: `rootDirs: ["src", "../common/src", "../base/src"]`) give `out/<rel>.luau` -> `<root>/<rel>.ts`, then `.tsx`, and `init.luau` -> `index.ts`/`index.tsx`. So `places/surface/out/base/src/shared/bodyLooks.luau` -> `places/base/src/shared/bodyLooks.ts`. The candidate must be a tracked file.
     - `include/RuntimeLib.lua`, `include/Promise.lua` and anything under `node_modules/` map to the repo's lockfile (`bun.lock`, else `package-lock.json`, else `pnpm-lock.yaml`) plus the nearest `package.json`. A package update then stales the units that use it.
     - Other generated files (Blink's `src/server/net.luau` from `net/net.blink`, `constants/build.ts`) map through `gate-inputs.json`'s new `"generated": {"<glob of generated file>": ["<source globs>"]}`, where `*` captures carry over (`places/*/src/server/net.luau` -> `places/*/net/net.blink`). With no rule, the module is untracked, and the words name the rule to add.
   - The recorded input is the **source** path and its blob, so B1's `stale` and `land` need nothing new. The record's `tracked` lists `{module, file, via: "hash"|"path", from: "<delivered file>"}`, for review.

### 9.4 What tracking can't see, and why declared `inputs` stay

- **TypeScript-only dependencies.** roblox-ts inlines `const enum` values and drops type-only imports. A `.ts` file whose const enums a builder's module uses is not required at run time. Declare it, or put it in a set.
- **Data read from the place:** other units (People's floor raycasts), attributes, assets, terrain. Declare the unit files (D5 allows other units).
- **Real `require` before the run.** A module the builder gets from a `_G` table some other script filled isn't seen.
- **Non-determinism:** `math.random` with no seed, time, and catalog lookups (People asks Roblox for each body). Tracking can't help; the record says what went in, not that the output is reproducible.

### 9.5 Changes B2 needs (for planning; not built now)

- **Plugin:** `Build` (the loader, the job, the report). Feature `build`, protocol bump only if serve must refuse old plugins differently; probably not (feature flag, like `regen`).
- **Serve:** route the `build` world job like a copy apply. It writes, so it takes `with_hold`.
- **CLI:** `cli::build`, which does the push-check, the job, `built::map_requires`, the pull, and `Prepared::write` with `tracked`.
- **`built.rs`:** `map_requires(desired, project_dir, inputs_file, listing)` with the tsconfig and `generated` rules.
- **Record:** `tracked`, `untracked` (only with `--allow-untracked`). `version` stays 1: both keys are optional, and B1 readers ignore them.
- **Tests:** a fake copy plugin answering `build` jobs with a canned `requires` list. `tests/plugin/build.luau` runs the real loader under `~/tools/luau/luau.exe`, with a stand-in `loadstring`/`setfenv`, on modules that require each other by instance, by clone and through a stand-in `RuntimeLib`.

### 9.6 Live spikes B2 needs (one short run in one `--tests` copy of Gateway surface)

- **S1 `loadstring` in the plugin.** In a `--tests` copy's edit DataModel, can the Gate plugin call `loadstring` and `setfenv` on the result? Does a copy without `LoadStringEnabled` refuse it in plugin context? Can the plugin set `ServerScriptService.LoadStringEnabled` at run time? Check whether `ScriptProfilerService` or anything else lists required modules (option D).
- **S2 Same bytes.** Run `People.luau` through the tracking loader, then through today's way (`execute_luau` of its source, real `require`), each followed by a settled serialization of `Workspace.Surface.People`. The two must be equal, up to what People's own randomness or catalog answers change. Run it twice each to see that noise.
- **S3 What gets recorded.** People's list should hold `PeopleBodies`, `soldierbodies`, the compiled `who`/`layout`/`bake`/`baked`, `RuntimeLib`, and what they import. Check that `Clone()`d modules keep `GateHash`, that `freshBeside` clones resolve `script.Parent` siblings, and that `TS.import` goes through the tracked `require`.
- **S4 Yields and time.** People yields on catalog calls. Measure the job's time against serve's job timeout and the plugin's heartbeat (the poll loop must keep beating while a step yields). Measure the size of the recording.
- **S5 Mapping.** Run 9.3 on S3's list against the surface project. Every module should map to a tracked `.ts`/`.luau` or to the lockfile; list what doesn't.

## 10. Tests for B1 (fakes only; CLI tests pass a dead `--port`; nothing binds outside 127.0.0.1)

**Unit tests, `src/world/built.rs`** (`cargo test --lib world::built::`):

- `world::built::tests::builds_read_builder_steps_inputs_and_sets`
- `world::built::tests::builder_and_steps_together_is_an_error`
- `world::built::tests::a_glob_matching_nothing_is_an_error_naming_it_and_its_unit`
- `world::built::tests::a_glob_matching_only_ignored_files_says_to_name_the_source`
- `world::built::tests::globs_skip_the_units_own_files_and_every_record`
- `world::built::tests::an_unknown_set_is_an_error_and_sets_come_from_the_repo_file`
- `world::built::tests::record_bytes_are_exact_and_sorted`
- `world::built::tests::records_round_trip_and_a_newer_version_is_a_bad_record`
- `world::built::tests::stale_lists_changed_added_removed_and_steps_changed`
- `world::built::tests::never_built_bad_record_and_orphans`
- `world::built::tests::a_dirty_record_is_listed_but_not_stale`
- `world::built::tests::places_come_from_one_listing_and_dedupe_by_world_folder`
- `world::built::tests::worktree_listing_takes_a_fixed_number_of_git_runs_whatever_the_unit_count` (counts spawns; a scratch repo with a CRLF file committed as such, which must read clean)
- `world::built::tests::a_dirty_input_committed_with_crlf_hashes_as_a_commit_stores_it`, `a_pulls_deletes_and_new_files_in_the_world_folder_are_read_again`, `a_path_differing_only_in_case_says_so`, `places_without_builds_skip_units_json_and_fresh_dirty_records_stay_quiet`, `the_land_check_reads_a_landed_project_file_of_any_name`, `the_land_check_keeps_default_project_json_as_owner_of_its_world_folder`, `dirty_inputs_hash_in_a_linked_worktree` (review fixes)
- `world::files::tests::ensure_git_marks_build_records_no_merge`
- `land::tests::ls_tree_of_a_full_id_is_memoized`
- `skill_tests::skill_uses_only_commands_gate_has` (extended, 7)

**Integration tests, fake copy plugin, `tests/world.rs`:**

- `world_pull_named_writes_a_build_record_and_a_bare_pull_only_warns`
- `world_pull_of_an_unchanged_rebuild_still_writes_its_record`
- `world_pull_refuses_a_bad_build_declaration_before_the_copy_job`
- `world_add_of_a_declared_build_writes_its_record`
- `world_add_of_a_build_reading_the_world_folder_records_units_json_as_written`
- `land_allow_stale_lands_it_and_lists_it` (also a fresh unit landing with no `--allow-stale` while an input is edited and uncommitted in the worktree; here, not in `tests/land.rs`: it lands a unit, which needs the world-capable fake shared plugin; it also checks that `pull --from shared` leaves the record alone)

**CLI tests, no serve, `tests/cli_json.rs`:**

- `world_stale_reports_changed_inputs_and_exits_2`
- `world_stale_is_0_when_every_build_is_fresh`
- `world_stale_all_places_reads_every_project_with_a_world`

**Land tests, fake shared plugin, `tests/land.rs`:**

- `land_refuses_a_stale_built_unit_and_writes_nothing`
- `land_warns_of_stale_units_in_other_places`
- `land_dry_run_says_it_would_refuse_a_stale_unit`
- `land_code_only_warns_of_stale_units_without_refusing`
- `land_reads_mains_record_not_an_uncommitted_fix_in_the_worktree`
- `land_of_a_place_whose_builds_cant_be_checked`
- `land_warns_of_another_place_whose_builds_cant_be_checked`
- `land_partial_and_force_dont_override_a_stale_unit`

Checks: `cargo clippy --all-targets` and the tests named above. B1 doesn't touch the plugin, so neither `luau-compile` nor `tests/plugin_luau.rs` runs.

## 11. Limits of B1, said plainly

- The record says which files were in the worktree when the unit was pulled. It doesn't prove the copy ran them: someone could edit an input after `gate push`, or skip the roblox-ts build. B2's push-check closes this gap. Until then, the skill tells agents to `gate push` (after the build) right before running a builder.
- Hand-kept input lists can miss a dependency. A missed input means a unit that looks fresh and isn't, which is the failure B1 exists to stop. B2 removes most of these misses. The skill tells agents to declare generously: whole folders and the shared sets.
- Hand-edited units without a builder have no build entry, and are never stale.

## 12. As built (B1), where it differs from the text above

- **One `cat-file --batch` at land, not a two-phase read.** `stale_at` asks in one run for every `*.project.json`, `gate-inputs.json`, every `units.json` and every `*.built.json` main's tree lists; the project files then decide which of them count. Every land pays one `ls-tree` and one `cat-file` run; nothing of it is memoized in practice (Gateway's `ls-tree` is about 400 KB, past the memo's 64 KB, and the land asks once).
- **Inputs are hashed after the pull writes,** not before (`record_for` validates and expands before the copy job; `Prepared::write` hashes, and always re-hashes `units.json` and the files under the world's `units/` folder), so another unit pulled in the same command (D5's `yard.rbxm`) is recorded as written. `dirty` is also true when such a file differs from the index after the pull. `gate world add` saves `units.json` before it writes the record. `write` lists the `units/` folder on disk again: a file the command deleted (another unit's sidecar left with no refs or joints) is dropped from the inputs (it reads as `removed` later), and a file it made (a unit file, `.refs.json` or `.joints.json`; never an ignored `.DS_Store`) joins the unit whose globs match it. A record that can't be written after the pull saved its files is a warning (`built.written: false`), never an error hiding the pull.
- **Dirty inputs are hashed as a commit stores them,** not with `hash-object --stdin-paths` (review finding 1): `hash-object` doesn't read the index, so it misses git's rule that a file the index holds with CRLF keeps its CRLF under `core.autocrlf`, and a record made while such an input was dirty never matched main. `commit_blobs` copies the index file beside it, `git add`s the dirty paths into the copy (`GIT_INDEX_FILE`, `--pathspec-from-file`, `--literal-pathspecs`, `core.safecrlf=false`) and reads their ids back with one `ls-files -s`: two runs instead of one, still a fixed number. `git status` runs with `--no-optional-locks` and `--ignore-submodules=all`.
- **The landed project file counts whatever its name** (`gate land --project` takes any file): `stale_at` reads it, and it owns its world folder unless a `default.project.json` there does (D16's order otherwise).
- **`--code-only` with a declaration of this place that can't be checked** warns and lands (D14: no unit is written); without it exit 1 with `built.error`, said before a wrong `--allow-stale` name, with `dry run: ` first in a dry run. Another place that can't be checked is listed under `otherPlaces` with its `error`.
- **`units.json` is read only for a place with builds or records**, so a place without builds is never held up by it. A record made from uncommitted files warns only when the unit isn't fresh (D10).
- **Case:** a builder or input that differs only in case from a path git carries is an error naming git's path, before the ignored-file hint (Windows and macOS disks open it either way).
- **Glob matching only ignored files** is found by walking the glob's literal folder on disk (at most 50,000 entries), not by `git check-ignore`: no git run, on the error path only, worktree side only.
- **Place errors** are per place (`error` in the place's JSON, joined), not per unit; any place with one makes `gate world stale` exit 1. With `--all-places` that is every place listed.
- **`gate world stale --all-places` at a repo top with no project file** works (the current project is then none, so every fix names `--project`).
- **A bad `gate.builds` stops any named pull or add of that project** (exit 1 before the copy job), not only pulls of built units: the declaration is read whole.
- **Tests:** `land_allow_stale_lands_it_and_lists_it` is in `tests/world.rs` (see section 10). `world_pull_from_shared_and_merge_leave_build_records_alone` became the shared-pull half of that test; `gate world merge` has no test of its own here (it goes through `pull_units_with_order`, which never reaches the record code).
- **`gate world stamp` (a one-time baseline when adopting builds).** Once a game declares `gate.builds`, every unit reads `neverBuilt` and land refuses the place until each is rebuilt in Studio and pulled by name. A game that has just checked its units as current says so with `gate world stamp <unit>... | --all | --all-places [--force]` (`built::stamp`; `--project` as for the other world commands; `--all-places` finds places as `stale --all-places` does, but in `HEAD`'s tree). It writes each record from `HEAD`'s tree (`Listing::at` and one `cat-file --batch`: blob ids from git, never the worktree's bytes), with the declared steps, `commit` = `HEAD`, `dirty: false` and `"stamped": true`, written after `dirty` and only when true, so every other record's bytes are as before. It refuses whole, nothing written (exit 2), when a file it reads differs from `HEAD` in the worktree or index (modified, staged, deleted or untracked in status, or a `HEAD` file whose index blob isn't `HEAD`'s, as a staged move's origin is in no status record; named, and checked before `HEAD`'s tree is expanded, so an input only the worktree has is named as uncommitted, not as missing or ignored): every builder and input, a file only the worktree has that an input glob matches (`Reads`, globs compiled once per unit), the unit's own `.rbxm`/`.refs.json`/`.joints.json`, the project file, `units.json` and `gate-inputs.json`, and with `--all-places` a project file only the worktree has (or has changed) that names a world folder and declares builds (it would be left out); when `units.json` at `HEAD` doesn't declare the unit or its `.rbxm` isn't at `HEAD`; over a record a pull wrote (a real build) or one that doesn't read, at `HEAD` or in the worktree (record files are never inputs, so a record deleted or changed in the worktree still counts as `HEAD`'s), unless `--force` (a forced replace of one that doesn't read warns why); and over a newer gate's record (its `version` above ours) even with `--force`. `--all` and `--all-places` (not both) skip a unit `units.json` doesn't declare or that has such a record, listed in `skipped` with why plus a warning, so one unit can't block every other unit's baseline; named units refuse. Re-stamping a stamped record is fine; when that stamp is stale against `HEAD` (inputs or steps differ) it warns that the new stamp vouches for those changes. Declaration errors are exit 1 in the words `stale` and pull use (`parse_builds`, `sets_from`, `expand`). Every unit is checked before any record is written; then `ensure_git` marks records `-merge` as a pull does. Readers: a stamped record is fresh while its hashes match, and is shown: `stamped: true` on the unit in `gate world stale --json`, a top-level `stamped` count and a text line, and `built.stamped` (ids) plus a warning naming them in `gate land` (by state: fresh ones count as fresh, stale ones are listed under `built.stale` too). A real `gate world pull <unit>` or `add` writes a normal record over it. `parse_record` has always ignored keys it doesn't know, so an older gate reads a stamped record as an ordinary one (fresh while it matches) and can't show that nobody built it; that is accepted, since the stamp only says what the person already vouched for, and `version` stays 1 (a 2 would read as `badRecord` everywhere older). It needs the person's yes (docs/agents.md, the skill).
- **A builder is any one file git carries** (`builder_path` refuses only globs and paths that aren't repo-relative; `expand` asks only that git carries it): a `.luau` script, or a `.ts` module whose compiled output does the build. B1 never runs or reads it, only hashes it, so the source git carries is the right file, not the ignored `out/` file.
- **Tests (stamp):** `world::built::tests::a_stamped_record_writes_stamped_last_and_reads_back`, `stamp_records_heads_blobs_and_reads_fresh`, `stamp_refuses_dirty_or_missing_files_and_real_records_and_writes_nothing`, `stamp_all_places_takes_every_place_with_builds`, `stamp_records_what_a_later_pull_of_unchanged_inputs_records`, `stamp_refuses_a_staged_change_and_a_real_record_at_head_and_reads_newer_ones_as_untouchable`, `stamp_all_skips_undeclared_units_and_real_records_that_named_ones_refuse`, `restamping_a_stale_stamp_warns`; `tests/cli_json.rs` `world_stamp_writes_a_stamped_record_from_head_and_stale_shows_it`; `tests/world.rs` `world_pull_replaces_a_stamped_record_with_a_real_one`, `land_of_a_stamped_unit_lands_it_and_lists_it`; `tests/land.rs` `land_passes_a_stamped_fresh_unit_and_lists_it`.

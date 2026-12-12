# Models and `$properties` in code pushes

Status: part 1 (properties, meta files, `.json`, `.txt`, `.model.json`) built and tested with fakes (protocol 8), and proven live in the Boxes Inc Gym on 0.6.0. Part 2 (`.rbxm`, `.rbxmx`, `.csv`; protocol 11, gate 1.1.0) is built to the contract in section 4 (12-06), Rust and plugin, and tested with fakes (Rust fakes in `tests/world.rs`, the real plugin under luau in `tests/plugin/models.luau`), and ran live in a Test Gate copy 12-06 (.rbxmx and binary .rbxm delivered whole and stamped, .csv to a LocalizationTable, a changed file replaces, Studio edits kept and a clash refused until --force, a dropped file goes unless edited; a land of models into a shared place not yet run live). Decision D29 (12-11): a `model` replace or `modelDel` refuses while the model's root or a script inside it is open in an editor, like scripts (4.6 step 4, plugin feature `modelOpen`, gate 1.5.0); tested under luau (`tests/plugin/model_open.luau`) and with the Rust fakes (`a_model_with_an_open_script_is_neither_replaced_nor_deleted_until_closed`), not yet run live.

`gate push`, copy pushes and `gate land` deliver a Rojo-format project. Until protocol 8 they delivered scripts and containers only: `$properties`, meta-file properties and attributes, `.txt`, `.json`, `.csv`, `.model.json` and `.rbxm`/`.rbxmx` were skipped (`src/project.rs`). This note says what Rojo 7 gives a project for each of those, and how gate delivers the same without breaking its delivery rules (CLAUDE.md "Writes to the place"): every write is a compare-and-swap against what gate last delivered, a person's Studio edit is kept or refused (never silently overwritten), and gate only deletes what it made.

## 1. What Rojo 7 does (from Rojo 7's sync docs, from memory)

| Source | Instance | Notes |
|---|---|---|
| `$properties` on a project node | sets those properties | implicit values typed by the reflection database (`"Size": [1, 2, 3]`, `"Material": "Neon"`, `"Anchored": true`), or explicit (`{"Vector3": [1, 2, 3]}`). `Tags` (array) and `Attributes` (map) are accepted as pseudo-properties. |
| `$attributes` on a project node | sets attributes | newer Rojo 7 (7.3+?). Values: bool, number, string, or an explicit typed value. |
| `init.meta.json` | the folder's (or `init` script's) `className`, `properties`, `attributes` | |
| `Foo.meta.json` | `properties`, `attributes` of the instance `Foo` made from `Foo.<ext>` | **unsure:** whether a script's meta file is `Foo.meta.json` or `Foo.server.meta.json`. Gate reads the instance-name form first, then the full-stem form. |
| `Foo.txt` | `StringValue` `Foo`, `Value` = the file's text | |
| `Foo.json` | `ModuleScript` `Foo` returning the JSON as a Luau table | **unsure:** Rojo's exact text layout. Gate's text is its own (sorted keys, tabs, LF); only stability matters, since gate stamps and merges it like any script. |
| `Foo.csv` | `LocalizationTable` `Foo` with the CSV's entries | sets the hidden `Contents`; not scriptable, so gate uses `SetEntries`/`GetEntries` (section 4). `init.csv` makes its folder the table. |
| `Foo.model.json` | the instance tree in the file (`className`/`ClassName`, `properties`, `attributes`, `children`, `name`) | the root takes the file's name. |
| `Foo.rbxm` / `Foo.rbxmx` | the model's single root instance, named `Foo` | exactly one root (Rojo errors otherwise); no `init.rbxm` in Rojo; no meta file (section 4). |
| `.toml`, `.jsonc`, `$id`, `ignoreUnknownInstances` | | **unsure** which Rojo 7 versions have them; gate skips the files (counted in `skipped`) and ignores the keys. |

A `node_modules/**/package.json` now delivers as a ModuleScript, as in Rojo. roblox-ts projects usually ignore those through `globIgnorePaths`; check a project's push plan once after updating.

## 2. Properties: one stamp per instance, a three-way per property

**Desired values** (`src/props.rs`): every property value is resolved in Rust through the reflection database to the tagged JSON world ops already use (`src/world/value.rs`): floats are widened from float32 where Studio stores float32 (so `0.1` is compared as what Luau reads back), `BasePart.Color` is quantized to `Color3uint8`, enums carry their item value. A property the plugin can't set (not scriptable, `Contents`, references, unknown types) is a project error naming the file and the property, never a silent skip. `Name`, `Parent`, `ClassName`, a script's `Source` and attributes named `Gate*` or `RBX*` are refused the same way.

**Keys:** a property by its name (`Value`), an attribute as `@Name`, the tag set as `Tags` (one value: the sorted set).

**The stamp:** attribute `GateProps` on the instance, a JSON object `key -> tagged value gate last delivered` (the base). A string over 1024 bytes is stored as `{"t": "hash", "v": <git blob id>}` instead, so a big `.txt` isn't kept twice in the place.

**The report** (protocol 8): every script and reported container carrying `GateProps` also sends `props: {stamp, edited, texts}`: the raw stamp, the keys whose live value is not `sameAs` the stamped base, and for `hash` keys the live text (serve hashes it). The plugin can compare a live value with a tagged one (`sameAs`) but has no encoder from a Luau value back to tagged JSON, so it reports "edited", not the values.

**The plan** per key, in serve, before anything is written (so a clash is in `refused`, never only in `failed`):

| base (stamp) | Studio vs base | project vs base | Result |
|---|---|---|---|
| none | (unknown) | | set, expect `new` (below) |
| present | unedited | equal | nothing |
| present | unedited | changed | set, expect = base |
| present | edited | equal | nothing: the person's value stays, the stamp keeps the old base (like a script edit the project never changed) |
| present | edited | changed | **refuse the instance** ("Value edited in Studio and changed in the project"); `--force` sets it (expect `any`) |
| present, key gone from the project | unedited | | an attribute is removed; a property or `Tags` is only dropped from the stamp |
| (row above "refuse") | edited to exactly the project's new value | changed | still refused: the report says "edited", not the value. `--force` is safe there. A Luau encoder for live values would fix it. |
| present, key gone | edited | | dropped from the stamp, value left |

**`new` (first contact):** a key gate has no base for (a new instance, a `$properties` added later, a place Rojo or a person filled before gate). At write time the plugin takes it when Studio already holds the value (only the stamp changes), or holds the class default (read from a fresh `Instance.new` of the class; nil for an attribute, no tags for `Tags`); else it refuses the instance ("already set in Studio and gate didn't set it") unless the push says `--adopt`. This check is apply-time only (a `failed` entry, not a planned refusal): serve has no live value to plan with. A place first synced by Rojo therefore adopts quietly: its values equal the project's.

**The op:** `props {path, class, set: [{key, value, expect}], unset: [{key, expect}], stamp, adopt}`. The plugin checks every expect first, then writes every key with no yield in between, then writes `GateProps` = `stamp` (computed by serve, so the plugin never re-encodes JSON). If a write fails part-way it puts back the keys it already wrote and refuses the instance. Props ops run after every create, put and swap of the push, before its deletes; a swapped or created instance gets `new` expects.

**Gate's own attributes and tags.** `GateProps`, the attributes it lists (`@Name`) and the tags in its `Tags` are gate's, like `GateHash` and `GateFolder`: they don't make a folder `foreign`, don't stop a swap, an adopt or an `rmdir`. Anything else still does.

**Deleting.** `rmdir` now takes any class gate created (`GateFolder`), not only `Folder` (a `RemoteEvent` from `$className`, a `.txt`'s `StringValue`), with the same rules (empty, nothing foreign) plus: no edited key. An edited one stays ("removed from the project but edited in Studio; left in place"), and so does everything above it: a gate folder above is no longer empty, and a script above it (a `del`) is refused too ("... under it stays"), since destroying a script destroys what is in it. A script whose delivered values were edited is refused like an edited container ("removed from the project but @Kind edited in Studio; left in place"); `--force` deletes it. The plugin's `del` also refuses a script with anything under it but plain Folders carrying no attributes or tags (a `GateFolder` still there was kept by serve or its `rmdir` just failed). Instances gate didn't create are never deleted; their stamp stays. Because of that, a `dir` op that finds an unmarked instance adopts (marks) it only when it is a `Folder`: a person's `StringValue` or `RemoteEvent` where the project wants one is used and reported, never marked, so never deleted. A gate-marked child of any class doesn't make its parent `foreign`.

**Swaps.** A swap makes a new instance, so values a person changed on the old one would be lost: a script or Folder with an edited key is refused (plan and plugin), `--force` swaps anyway: the forced `swap` (and a forced `del`) carries `dropEdited`, the edited keys serve saw, and the plugin still refuses one edited since (a key outside that list), like a put's `expect`. After a swap the props op sets every key with `new` expects. The swap carries a script's `Enabled` across, so a `Disabled` key the project changes in the same push as the class can come back as `failed` ("already set"); the next push sets it.

**Reporting after a restart.** The plugin's first scan reports every container carrying `GateFolder` or `GateProps` (a person's instance a `dir` used carries only `GateProps`), as `track` does for ones added later, so serve keeps the per-key three-way across Studio restarts.

**Older gates.** A gate before 0.6.0 (protocol 7) doesn't know data files: its project has no instance for a `.json`, `.txt` or `.model.json`, so in a mount it deletes the stamped scripts gate made for `.json` files, and it leaves properties alone. Gate 0.6.0 is the first with protocol 8, so `GateMinGate` 0.6.0 keeps the older ones out; `gate land` warns while a project with properties or data files lands into a place whose `GateMinGate` (or the one it sets) is lower (`project::props_gate_warning`). Raising it is the person's call.

**Clashes.** Two containers of different classes at one path, either with properties (`Foo.txt` beside `Foo/`), are a clash like a script beside a folder: the first stays, the second is refused.

**Services.** `$properties`/`$attributes` on a service node are owned service values (world W6, path A, decided 12-11 instead of world.md section 7's `services.json`): the same `props` op on the service itself, stamped `GateProps` there; a property key with no base is taken over (`any`) in copies, and in a real place only with `gate push --adopt` or `gate land --take-service-values` (else left alone and listed in `skipped`: the plugin can't make a service to read a default). Plugin feature `serviceProps`; an older plugin gets the service under `skipped`. Contract: docs/agents.md "Service properties".

## 3. Files

- **`.txt`** -> a `StringValue` container (`dir`, then `props` with `Value`). CRLF is kept (a string value holds what it's given).
- **`.json`** -> a ModuleScript whose source gate generates; from there it is a script (stamp, merge, swap).
- **`.model.json`** -> its tree: each instance a `dir` (any class) plus `props`; a script inside it (`ClassName` a script class with a `Source` property) is a script `put`. Children take their `name` (`Name`), default the class name.
- **Meta files** add `properties`/`attributes` to the instance their file makes; `init.meta.json` to the folder or the `init` script.
- **Sourcemap:** an instance's `filePaths` list its file and its meta file. **Unsure** whether Rojo lists meta files there; luau-lsp only needs the first.

## 4. Part 2: `.rbxm`, `.rbxmx` and `.csv` (protocol 11, gate 1.1.0; built, run live in a copy)

A model file under a `$path` becomes its single root instance, delivered **whole**; a `.csv` becomes a `LocalizationTable` whose entries are delivered whole. Neither is merged per property: a model has no stable instance ids to merge by (world units have `GateId`s, a model file doesn't), and a table's `Contents` isn't scriptable. Both follow one plan table (4.5): unchanged file -> nothing; changed file and Studio unedited -> replace; changed and edited -> refuse (`--force` replaces); dropped and unedited -> delete; dropped and edited -> left. The rules of section 2 still hold: a write is a compare-and-swap, an edit is kept or refused, gate deletes only what it made.

Rust never writes rbxm into a place (CLAUDE.md "World"): the file's bytes go to the plugin verbatim and Studio's `DeserializeInstancesAsync` makes the instances. Every fingerprint is taken from what Studio serializes, reusing the world path: `SerializeInstancesAsync`, the plugin's settle (`serializeSettled`), the world blob upload in 1 MB parts, the plugin's FNV `fingerprint` for compare-and-swaps, and `world::tree::Tree::fingerprint` for stamps.

### 4.1 What the project gives (`src/project.rs`, new `src/models.rs`)

Rojo 7 (checked against its source, `src/snapshot_middleware/{mod,rbxm,rbxmx,csv}.rs`, 12-06):

- `*.rbxm` and `*.rbxmx` -> the file's one top-level instance, named after the file's stem (`Shelf.rbxm` -> `Shelf`). Rojo refuses any other count: "Rojo currently only supports model files with one top-level instance. Check the model file at path ...". Gate does the same at project load, naming the file (4.8). Rojo has no `init.rbxm`: its directory init list is `init.luau`, `init.lua`, `init.server.*`, `init.client.*`, `init.plugin.*`, `init.csv`. So **`init.rbxm` is a model named `init`**, as in Rojo (gate's `dir` skips only `init` scripts already).
- Rojo reads no adjacent meta file for `.rbxm`/`.rbxmx`. Gate makes `Shelf.meta.json` beside `Shelf.rbxm` a project error (never a silent skip), and so are `$properties`/`$attributes` on a project node whose `$path` is a model file, and any project node or file below a model's path ("a model file is delivered whole").
- `*.csv` -> `LocalizationTable` named after the stem. Header row by exact name: `Key`, `Source`, `Context`, `Example`; every other non-empty header is a locale id (a `Values` column); a column with an empty header is ignored; empty cells are not stored; a row with neither `Key` nor `Source` is dropped (Rojo's `convert_localization_csv`). Gate reads RFC 4180 (quoted fields, `""`, line breaks inside quotes), CRLF or LF, a leading UTF-8 BOM. A row with more cells than the header, an unterminated quote, no header row, two rows with the same non-empty `Key`, or two rows with no `Key` and the same `Source` and `Context`, are project errors naming the file and lines (Studio refuses the first and silently merges the second: 4.11).
- **`init.csv`** turns its folder into a `LocalizationTable`, as in Rojo, and only where the folder would otherwise be a `Folder` (Rojo: "init.csv can only be used if the instance produced by the containing directory would be a Folder."; gate says the same, naming the folder, when an init script or an `init.meta.json` `className` other than `Folder` is beside it). Its children are delivered inside it as usual.
- `Loc.meta.json` beside `Loc.csv` applies (Rojo's `snapshot_csv` reads adjacent metadata): its `properties`/`attributes` go through section 2 (`SourceLocaleId`, say). `Entries`/`Contents` there are refused like any unscriptable property.
- **Model file checks at load** (reading only: `rbx_binary::from_reader`, and for `.rbxmx` the `rbx_xml` crate's reader, a new dependency of the version that matches `rbx_dom_weak` 4 / `rbx_binary` 3 in `cargo tree`; never an encoder): exactly one root; the root's class becomes `DInst.class`; **no instance in the file carries an attribute whose name starts with `Gate`** (a `GateHash`, `GateFolder`, `GateUnit`, `GateId`, `GateModel` inside a model would make gate, or an older gate, treat a model's instances as its own: project error naming the file, the instance's path in the file and the attribute; "remove gate's attributes from it in Studio and export it again"). A file that doesn't decode is a project error naming it.
- A model or `.csv` mapped onto a service node (`"ReplicatedStorage": {"$path": "x.rbxm"}`) is a project error.
- **Clashes:** a model or a `.csv` clashes with anything else at its path, like a script: `Foo.rbxm` beside `Foo/`, `Foo.luau` or `Foo.txt`, `Loc.csv` beside `Loc/` or `Loc.luau` (`insert` treats `model.is_some()` and `table.is_some()` like `source.is_some()`). `init.csv` is its folder's own entry, not a second one.
- **`DInst` gains** `model: Option<ModelFile>` and `table: Option<TableFile>`:

```rust
pub struct ModelFile { pub blob: String, pub bytes: Vec<u8>, pub xml: bool }   // blob: git blob id of the raw bytes
pub struct TableFile { pub blob: String, pub entries: serde_json::Value }      // entries: the SetEntries array (4.7)
```

Bytes are read with `fs::read` and delivered unconverted (CRLF and all). The blob is `git hash-object` of those bytes for a binary `.rbxm`; for the text formats (`.rbxmx`, `.csv`) it is of the bytes with CRLF read as LF (`project::file_blob`, `read_table`), because git's `core.autocrlf` checks a text file out with CRLF on one PC and LF on another, and the same commit must stamp the same blob everywhere (else every push from the other PC reads the model as changed). A `.csv`'s entries are parsed from that same LF text. `Desired.skipped` no longer lists `.rbxm`, `.rbxmx` or `.csv`. The sourcemap lists the file under `filePaths` as for any instance.

### 4.2 Stamps

- **`GateModel`** (string attribute on a delivered model's root): `{"blob": "<git blob id of the file>", "fp": "<Tree fingerprint>"}`. `fp` is `models::fingerprint(bytes)` = `world::tree::Tree::read(bytes)`, with every `ScriptGuid` property (decoded, or as an opaque `PROP` chunk) dropped, then `.fingerprint()`, over the plugin's serialization of the root taken right after the write (`<key>~written`, not settled: what gate wrote, before an edit can get in, as a land stamps units). `Tree::read` drops the attribute `GateModel` like it drops `GateId` (a change in `src/world/tree.rs`), so writing the stamp doesn't change the fingerprint it holds. `ScriptGuid` is left out because Studio assigns it when a script is parented (4.11) and whether every Team Create Studio serializes the same one is not proven; a person's change to a script inside the model still changes its `Source`. The root's name is part of the fingerprint (Tree paths start at the root): the plugin names the root before it serializes. `fp: ""` means "written, but gate couldn't fingerprint it": it never equals a live fingerprint, so the next change is refused until `--force` (the safe direction).
- **`GateTable`** (string attribute on a delivered `LocalizationTable`): `{"blob": "<git blob id of the csv>", "fp": "<plugin FNV of the canonical entries>"}` (4.7). A table needs no serialization: the plugin can encode and hash `GetEntries()` itself on every report.
- Either stamp that doesn't parse as that JSON (a person edited it) counts as **edited**, never as absent.
- Both are gate's own attributes (like `GateHash`, `GateFolder`, `GateProps`): `extrasBeyond` doesn't count them, `foreignOf` doesn't count a child carrying `GateModel`.

### 4.3 Report and opacity (plugin)

**A delivered model is opaque**, like a derived subtree (`tree::DERIVED`) is to world diffs: gate never reports, mirrors, plans into, adopts, swaps or deletes anything inside it; only the root is reported, and only as a model.

- `insideModel(i)`: some ancestor of `i` (not `i` itself) carries `GateModel`.
- `track(i)`: an instance inside a model is never tracked. An instance carrying `GateModel` is a reported container (`folders[i] = true`) even when it is a script class (a ModuleScript package root is common), and never a tracked script. A `LocalizationTable` carrying `GateTable` is reported too (it carries `GateFolder` already when gate made it; a person's table a `dir` op found carries only `GateTable`).
- `scanRoot`: skips every model root's descendants (no ids handed out inside a model).
- `sweep`: a tracked script now inside a model (a person moved it in, or the root got `GateModel` after its scripts were tracked) is dropped and sent in `removed`, like a deleted script. The folder pass keeps a reported instance that is a script when it carries `GateModel` (today it drops every script), and drops one now inside a model.
- **The folder entry** (`FolderMsg`, protocol 11) gains two optional fields:
  - `model: "<raw GateModel text>"` on a model root (with `gate: false` unless it also carries `GateFolder`, `foreign: false`, `extras: false`);
  - `table: {"stamp": "<raw GateTable text>", "edited": <bool>}` on a table carrying `GateTable`: `edited` is `canonicalFp(GetEntries()) ~= stamp.fp` (true when the stamp doesn't parse or `GetEntries` errors). The folder key includes both, so a change is sent at the next sweep. (`GetEntries` + encode per table per sweep: fine for the tables code projects hold; a very large table costs a sweep that much more.)
- `foreignOf(f)`: a child carrying `GateModel` doesn't make `f` foreign (serve sees it). `adoptable(i)`: false when anything under `i` carries `GateModel` (unchanged in effect: a model root isn't a Folder).
- `resolve(path, ...)`: never steps into a model root on the way to a deeper path (answers "is inside the model gate delivered from a file at <path>"): a defence; serve never plans such an op.
- The `del` op's "nothing under it but plain Folders" rule stays: a model under a script is deleted first (deletes go deepest first) or keeps the script (serve, 4.5).
- Serve: `layout::FolderMsg` gains `model: Option<String>` and `table: Option<TableMsg { stamp: String, edited: bool }>` (serde `default`, skipped when none). `Place::upsert_folder` accepts any class (it does already). The mirror (`src/mirror.rs`, `Place::plan`) writes files only for scripts, so a model root makes no mirror file and nothing inside a model reaches the mirror: no change there beyond a test.

### 4.4 Plan-time read: serve reads live models before it plans

A land must refuse whole before anything is written, and `--dry-run` must show model refusals, so serve learns the live fingerprint of every model it may write or delete **while planning**, in `push_planned` (it serves `gate push`, copy pushes, the first push into a copy and `gate land`'s code push alike; the CLI changes nothing). Tables need no read: their `edited` comes with every report.

1. **Which models** (`deliver::model_reads(desired, live, opts) -> Vec<Vec<String>>`, pub, so serve and unit tests share it): every path where
   - the project wants a model and no reported model root is there (to see whether something gate didn't put there is: found or not);
   - a reported model root is there whose stamp's `blob` differs from the project's file, whose stamp doesn't parse, or any stamped one with `--force` (force restores an edited model even when the file didn't change);
   - a reported model root inside a `$path` that the project no longer has (a delete needs its fingerprint).

   An unchanged model is never read (no Studio freeze for it); a push with no models reads nothing.
2. **The read job** (`Gate::queue_model_read(snap, units) -> Result<u64, (u16, Value)>`, under the lock briefly): a world job (`WorldWork`, kind `read`, new field `models: true`) in the target's push slot, for a copy (test copies included) or a real place alike. 409 `retry` when the slot is busy (`job N to <target> is still being applied`; a dry run that needs a read waits its turn like a push) or the session is no longer the snapshot's (`Studio reconnected while gate planned the push; push again`). The outbox sends `{job, world: {kind: "read", models: true, units: [{id: "m0", modelPath: ["ReplicatedStorage", "Assets", "Shelf"]}]}}`. It counts as no push (`landed` doesn't move, `gate status` doesn't show it); its event line is skipped like a record read.
3. **The plugin** (`runWorld` with `w.models`): allowed in any place and copy (it only reads; the copy-only and shared-only refusals don't apply; any other kind with `models` is refused). Per unit: `resolve(modelPath, #modelPath, MODEL)` (the sibling carrying `GateModel` wins among same-named ones); none -> `{unit, found: false}`; else the found roots settle together (`Models.settleAll`: each serialized, one shared 0.5 s wait per round, only the ones still changing serialized again, at most 20 rounds), then each is uploaded as unit `m0` (the world blob upload), answer `{unit, found: true, path, class, stamp: <raw GateModel or nil>, fp: fingerprint(bytes), blob: true}`; an error -> `{unit, error}`. No `scan`, `outsideRefs`, `GateWorld` stamps or ids.
4. **Serve waits** for the job outside the lock (the push handler already runs on its own thread; checking `job_report` every 50 ms, at most `MODEL_READ_WAIT` = 40 s stretched by `gate::patience`, which stays under the CLI's 60 s HTTP limit for `/gate/push` (`main.rs` `http`), so serve never installs a push the CLI already gave up on; past that: 409 `retry`, "Studio didn't answer gate's read of N model(s) in time; push again", nothing installed; the read job stays in the slot until the plugin answers or `JOB_TIMEOUT`; the next push for the same session asking the same paths in the same order waits on that job instead of starting over, any other gets `retry` meanwhile), then fetches each upload from the job's `incoming` and builds `deliver::ModelReads = BTreeMap<Vec<String>, ModelRead>`:

```rust
pub struct ModelRead {
    pub found: bool,
    pub stamp: Option<String>,        // raw GateModel, None: the instance there carries none
    pub class: String,
    pub fnv: String,                  // the plugin's FNV of the settled serialization: the op's expect
    pub fp: Result<String, String>,   // models::fingerprint of the upload: compared with the stamp
    pub error: Option<String>,        // the plugin couldn't read it
}
```

5. **Plan** with them: `deliver::plan_with(desired, live, objects, opts, prov, &reads)` (`plan` passes an empty map). A model that needed a read and has none, or whose read failed, is refused ("gate couldn't read it in Studio (<why>); push again"), never treated as unedited. Model and table refusals are pushed to `out.refused` before `out.blocking` is set, so a land refuses whole on them (`wholeRefused`, nothing queued) and a dry run says so.
6. **Staleness:** the read and the write are separate jobs, so the `model` op carries the read's `fnv` as `expect` and the plugin checks it again right before replacing (4.6). An edit between plan and write fails that op (`failed`, "changed in Studio since gate read it; push again"), like a script's `expect`. `install`'s existing `landed` check still refuses a plan another push overtook.

### 4.5 The plan table

**Models** (P: a model's path; "stamp": the `GateModel` on the root reported at P; "live fp": `ModelRead.fp`):

| Project at P | Studio at P | Result |
|---|---|---|
| model | nothing (read: `found: false`) | `model` create (`expect: null`) |
| model | an instance with no `GateModel` (read found it; a Rojo-synced or hand-made one) | refuse "already in Studio and gate didn't put it there (gate push --adopt replaces it whole)"; `--adopt`/`--force` -> `model` replace (`expect` = read's fnv, `adopt: true`) |
| model | a script (in `by_path`) | refuse "is a <class> script in Studio but the project wants the model from <file>; ..." |
| model | a gate container (reported, `GateFolder`, no `GateModel`) | refuse "Studio has a <class> gate made from the project at P, and the project now wants the model from <file> there; push once without anything at P (gate deletes it if unedited), then push the model" |
| model | a person's container gate set values or entries on (reported, `GateProps` or `GateTable`, no `GateFolder`) | refuse "Studio has a person's <class> at P that gate set values on from the project, ...; gate never replaces it: ask the person to delete or move it in Studio, then push again" (no flag overrides) |
| model | any other reported container (a model root whose `GateModel` a person deleted) | read like an unreported instance: the "gate didn't put it there" row |
| model | an instance holding something gate tracks below P (a stamped script, a reported folder: a Rojo-migrated or 0.2.x unmarked Folder) | refuse "Studio has <Q>, which gate tracks, inside the <class> at P; replacing it with the model from <file> would destroy that too. A push deletes what gate wrote there that nobody edited (inside a $path; a land does with --partial, or once main is without the model file), then push the model again. Whatever stays is listed under kept: ...", with every flag (a replace would destroy a person's edit unseen) |
| model, same blob as the stamp | stamped root | nothing (`unchanged`; no read) |
| model, same blob, `--force` | stamped root, live fp != stamp fp | `model` replace (the file over the edit) |
| model, same blob, `--force` | stamped root, live fp == stamp fp | nothing |
| model, blob changed | stamped root, live fp == stamp fp | `model` replace (`expect` = read's fnv) |
| model, blob changed | stamped root, live fp != stamp fp (or stamp unreadable, or fp `""`) | refuse "edited in Studio and changed in the project"; `--force` -> `model` replace |
| model, blob changed | stamped root at P but the read errored | refuse "gate couldn't read it in Studio (<why>); push again" |
| none (P inside a `$path`) | stamped root, live fp == stamp fp | `modelDel` |
| none (P inside a `$path`) | stamped root, edited (or read failed) | kept "removed from the project but edited in Studio; left in place (if the edit isn't wanted, delete it in Studio, asking the person first)" |
| none (P outside every `$path`, under a previous land's root) | stamped root | kept, as section 2's zones: "removed from the project; gate deletes only inside a $path, so delete it in Studio (ask the person first)"; its zone stays in `pendingRoots` |
| a container or script, at P or below P | stamped root at P | refuse it and everything under it ("is at/inside P, where Studio has the model gate delivered from a file; push once without the model's path in the project ... " see 4.8); never written into the model |

`--force` never deletes an edited model (as the table says): the person deletes it.

A model that stays (kept, refused) keeps everything above it, like a script: the folder pass counts it as staying (it is in `live.folders`), `keep_scripts_above` keeps the scripts above it, and the whole-or-nothing group rule (12-05) keeps its dropped group. A model that goes is added to `gone` before the folder pass, so its folder can go in the same push (deepest first: the `modelDel` comes before the `rmdir`). Stamped model roots under a previous land's zones join the `gates` list (kept, `pendingRoots`) like gate's folders.

**Tables** (P: a `.csv`'s path; the table is made by a `dir {class: "LocalizationTable"}` op as today and deleted by `rmdir`; its entries by the `table` op):

| Project at P | Studio's `GateTable` | `edited` | Result |
|---|---|---|---|
| csv | none (new table, or a person's table the `dir` found) | (unknown) | `table`, `expect: {"t": "new"}`: the plugin takes it when the table has no entries or already holds the project's (same canonical fp), else refuses "already has entries gate didn't set (gate push --adopt replaces them)"; `--adopt`/`--force` set it |
| csv, same blob | present | no | nothing |
| csv, same blob | present | yes | nothing: the person's entries stay (like a script edit the project didn't change); `--force` -> `table`, `expect: {"t": "any"}` |
| csv, blob changed | present | no | `table`, `expect: {"fp": <stamp fp>}` |
| csv, blob changed | present | yes (or unreadable stamp) | refuse "entries edited in Studio and changed in the project"; `--force` -> `table`, `expect: {"t": "any"}` |
| none (P inside a `$path`) | present (gate made it: `GateFolder`) | no | `rmdir {class: "LocalizationTable"}` (existing rules: empty, nothing foreign) |
| none | present | yes | kept "removed from the project but its entries were edited in Studio; left in place (if the edit isn't wanted, delete it in Studio, asking the person first)"; the plugin's `rmdir` refuses an edited table too |
| none | none, but gate made it (`GateFolder`: its `table` op failed or never ran) and it holds entries (the plugin reports `unstamped_entries`; unreadable entries count) | | kept "removed from the project but holds entries gate didn't set; left in place (...)"; the plugin's `rmdir` refuses it too ("holds entries gate didn't set"). Gate 1.0.0 deletes such a table (it has no `GateTable` to check); `MODELS_MIN_GATE` keeps 1.0.0 lands out |
| none | a person's table (no `GateFolder`) | | never deleted (as today); its stamp stays |

A class mismatch at P (a `Folder` where the project now wants a table) is the existing refusal. Properties from `Loc.meta.json` are a `props` op as in section 2.

**Order in the push:** `model` ops are creates (with `dir`/`put`/`swap`, shallow to deep), so a model inside a new folder comes after its `dir`; `table` ops run with the `props` ops (after every create and swap); `modelDel` ops are deletes (deepest first, before the `rmdir` of their folder).

### 4.6 Ops and plugin apply steps

```json
{"op": "model", "path": [..], "class": "Model", "key": "m0", "blob": "<git blob id>", "expect": null | {"fp": "<fnv>"}, "adopt": false}
{"op": "modelDel", "path": [..], "blob": "<stamp's blob>", "expect": {"fp": "<fnv>"}}
{"op": "table", "path": [..], "entries": [{"Key": "", "Source": "", "Context": "", "Example": "", "Values": {"es": ".."}}], "blob": "<git blob id>", "expect": {"fp": ".."} | {"t": "new"} | {"t": "any"}, "adopt": false}
```

**The push job carries the files.** `Job` gains `files: Option<Box<WorldWork>>` (a push's model files, `outgoing` keyed by the op's `key`, and the plugin's `<key>~written` uploads in `incoming`); `world_work` and `world_download` look at `world` or `files` (no second upload or download route). When the last part of a `<key>~written` upload into a push job arrives, serve answers `{"ok": true, "fp": "<models::fingerprint>"}` (or `{"ok": true, "fpError": "<why>"}`), so the plugin can stamp in the same job. `dry_report` lists `{"op": "model", "path", "file", "replace": bool}`, `{"op": "modelDel", "path"}`, `{"op": "table", "path", "file", "entries": N}`; `op_kind` names them `model`, `modelDel`, `table`.

**`model`** (plugin, inside the push's recording):
1. `parent = resolve(path, #path - 1)`; missing -> "missing <path>".
2. Fetch the file (`GET world/blob?session&job&unit=<key>`), `DeserializeInstancesAsync`; anything but one root -> "the file holds N root instances, not one" (Rust checked at load; an XML file with no `Item` deserializes to 0 roots without an error, 4.11).
3. Name the new root `path[#path]` and set `GateModel = {"blob": op.blob, "fp": ""}` on it **before parenting**, so nothing inside it is ever tracked.
4. Compare-and-swap, with no yield from the last serialization to the write: `expect == null`: any child of `parent` named `path[#path]` -> destroy the new root, fail "something is already at <path> in Studio (gate didn't put it there); push again". Else `old = resolve(path, #path, MODEL)`; it must exist, carry `GateModel` (or `op.adopt`), and `fingerprint(serializeSettled(old)) == expect.fp`, else fail "changed in Studio since gate read it; push again" (new root destroyed, nothing changed). Then (decision D29, 12-11; plugin feature `modelOpen`, no protocol bump) `old` itself or any script under it open in an editor (`FindScriptDocument`; a throwing call isn't a refusal) fails "<path of the script> is open in an editor in Studio; close it there, then push again" (new root destroyed), like `put`/`del`/`swap`: an open document can hold text `.Source` and the serialization don't show yet. No flag overrides it. Only the editors of the Studio that applies the job are seen (another Team Create Studio's aren't), as for scripts.
5. `new.Parent = parent`; `old:Destroy()`; `folders[new] = true`.
6. `SerializeInstancesAsync({new})` right away, upload as `<key>~written`; from the answer's `fp` set `GateModel = {"blob": op.blob, "fp": fp}`. An upload or fingerprint failure keeps `fp: ""` and the result is `{ok: true, warning: "written, but not fingerprinted (<why>): the next change to it is refused until --force"}`.

Result `{ok: true, fp}`; serve's job report lists every result `warning` under a new `warnings: ["<path>: <warning>"]`.

**`modelDel`**: `inst = resolve(path, #path, MODEL)`; gone -> ok (already gone); no `GateModel`, or its blob isn't `op.blob` -> "changed in Studio since gate looked"; `fingerprint(serializeSettled(inst)) ~= expect.fp` -> "edited in Studio since gate read it; left in place"; `inst` or a script under it open in an editor -> "<path> is open in an editor in Studio; close it there, then push again" (D29, as in `model` step 4); then `inst:Destroy()` (no yield after the check).

**`table`**: `t = resolve(path, #path)`; not a `LocalizationTable` -> "is a <class> in Studio, not a LocalizationTable". Check `expect`: `{fp}`: `canonicalFp(t) == fp`, else "entries edited in Studio since gate looked"; `{"t": "new"}`: the table has no entries, or `canonicalFp` of its entries equals that of `op.entries` (normalized the same way), else (unless `op.adopt`) "already has entries gate didn't set (gate push --adopt replaces them)"; `{"t": "any"}`: no check. Then, with no yield: `old = t:GetEntries()`, `pcall(t.SetEntries, t, op.entries)`; on error `SetEntries(old)` and fail "Studio refused the entries: <why>"; then `GateTable = {"blob": op.blob, "fp": canonicalFp(t)}` (read back after the write, so the stamp is what Studio holds).

**`rmdir`** additionally refuses a table whose `GateTable` is edited ("entries edited in Studio since gate looked").

### 4.7 Table entries and their canonical form

- **Rust -> op** (`models::csv_entries`): one object per kept row, in file order: `Key`, `Source`, `Context`, `Example` (each a string, `""` when the cell is empty) and `Values` (locale -> text, only non-empty cells). That is the shape `SetEntries` takes (live 12-06: `SetEntries({{Key, Source, Context, Example, Values = {es = ...}}})` then `GetEntries()` round-trips).
- **Plugin canonical form** (`canonicalEntries(list)`): per entry `{Key or "", Source or "", Context or "", Example or "", values}` where `values` is the list of `{locale, text}` with non-empty text, sorted by locale; entries sorted by Key, then Context, then Source, then Example; encoded with `HttpService:JSONEncode` (arrays only, so the text is deterministic). `canonicalFp(t) = fingerprint(buffer.fromstring(canonicalEntries(t:GetEntries())))`. The same function normalizes `op.entries` for the `new` check, so `nil` and `""` never differ.

### 4.8 Refusal texts

Every text says what to do next. Paths are dotted instance paths; files are relative to the project folder.

Project errors (load fails, nothing pushed):
- `<file>: a model file must hold exactly one instance at the top (gate delivers it as <Name>); this one holds <N>. Group them under one Model or Folder in Studio and export that` (`N` = 0: "holds none").
- `<file>: <path in file> carries <attribute>, one of gate's own attributes; remove it in Studio and export the model again (gate would take it for something it delivered)`.
- `<file>: didn't decode as a <binary|XML> model (<why>); export it from Studio again`.
- `<meta file>: a model file takes no meta file (gate delivers <file> whole); put its properties in the model in Studio and export it again`.
- `project node <path>: <file> is a model gate delivers whole; nothing can go inside it in the project (move <child> out)` (also for a file in a folder below a model's path, and `$properties` on the node).
- `<path>: a model or .csv can't map onto the service <Service>; map it to a child of the service`.
- `<folder>/init.csv: init.csv can only be used if the instance produced by the containing directory would be a Folder (it has <init script | className X>); move the csv out or drop the other`.
- `<file> line <n>: <row longer than the header | unterminated quote | no header row | Key <k> is on lines <a> and <b> (keys must be unique) | Source <s> with Context <c> and no Key is on lines <a> and <b>>; fix the csv`.

Plan refusals (`refused`, blocking a land) and kept entries: the texts in 4.5's tables, plus
- `is at <P>, where Studio has the model gate delivered from <file>; the project now wants a <class> there. Push once without anything at <P> (gate deletes the model if nobody edited it), then add it; or, with the person's yes, delete the model in Studio` (and for what is below: `is inside <P>, which <that>`).
- `gate couldn't read it in Studio (<why>); push again`.

Apply failures (`failed`): the texts in 4.6.

### 4.9 Reports (`docs/agents.md`)

- Push and land reports: model and table ops appear in `plan` (dry run) as in 4.6; refusals in `refused`, deletions left in `kept`, write failures in `failed`, as today. New fields: `warnings` (array of strings, `"<path>: <warning>"`, from model results; `[]` when none) and `modelReads` (how many models serve read in Studio to plan, `0` when none). `skipped` no longer lists `.rbxm`, `.rbxmx` or `.csv`.
- Op results (the plugin's answers to serve): `model` `{ok, fp?, warning?}`; `modelDel` and `table` `{ok, reason?}`. The push report (`GET /gate/push?id=`) doesn't list them: a failed op is a `failed` entry `{path, reason}`, a `warning` goes into `warnings` as `"<path>: <warning>"`.
- `gate land` warnings gain the min-gate one (4.10).

### 4.10 Old gates, min gate, protocol

**What gate 1.0.0 (protocol 10) does to a place holding delivered models and tables** (traced from its code): its plugin reports the scripts inside a model as unstamped scripts (they reach its mirror; harmless) and never writes, swaps or deletes them (unstamped, and its project has no model); it doesn't report the model root, so a gate Folder holding it is `foreign` and stays (listed under `kept`). A table carries `GateTable`, which 1.0.0's plugin counts as an attribute gate didn't set: the table is `foreign` and its `rmdir` refuses ("has attributes or tags gate didn't set"). A folder `init.csv` made a `LocalizationTable` is refused as a class change ("is a LocalizationTable in Studio but the project wants a Folder"), so its lands refuse whole. So 1.0.0 **skips and leaves** them; nothing is destroyed, and since every model file's instances are free of `Gate*` attributes (4.1), no stamped script hides in one.

The gap is the record: a 1.0.0 land of a `main` with model or `.csv` changes lists them under `skipped`, still records `main` as landed, and a 1.1.0 land of that same `main` then stops at `alreadyLanded` without delivering them (until `--again` or a newer `main`). So, like `PROPS_MIN_GATE`: **`MODELS_MIN_GATE = "1.1.0"`** in `src/lib.rs`, `project::uses_models(d)` and `project::models_gate_warning(d, min)`, and `gate land` warns (never refuses) while a project with `.rbxm`, `.rbxmx` or `.csv` files lands into a place whose `GateMinGate` (or the one this land sets) is below it: "the project delivers model files and localization tables (.rbxm, .rbxmx, .csv), and a gate older than 1.1.0 landing here skips them but still records main as landed, so a later land of the same main says alreadyLanded without delivering them (gate land --again does). Once every PC that lands here runs 1.1.0 or newer, land once with --min-gate 1.1.0 (ask the person first)". Raising it stays the person's call.

**Protocol 11** on both sides (`PROTOCOL` in `src/lib.rs`, `local PROTOCOL` in the plugin), described in `src/server.rs`'s doc comment: `FolderMsg.model`/`.table`, ops `model`/`modelDel`/`table`, world read with `models: true`, the `fp` answer of a `~written` upload into a push job, `rmdir`'s table check, the push report's `warnings` and `modelReads`. Serve already refuses a plugin of another protocol at `begin`, so no feature flag: a 1.1.0 serve only ever talks to a plugin that knows models (`gate plugin install` and a Studio restart after updating). Gate goes to **1.1.0** (`Cargo.toml`).

### 4.11 Live spike (12-06, hidden copy `models-spike` of Test Gate)

Run with Studio MCP `execute_luau` in the copy's own Studio (`gate-models-spike.rbxl`), nothing saved; the copy was removed afterwards.

- **Internal references survive whole.** A `Model` (`PrimaryPart` = its `Base` part) holding a `Script` under `Base`, a `Folder` with a `ModuleScript`, and an `ObjectValue` whose `Value` is `Base`, serialized and deserialized: one root; `Target.Value` and `PrimaryPart` point at the new copy's own `Base`; both sources intact. A hand-written `.rbxmx` with referents (`<Ref name="Value">RBX1</Ref>`, `PrimaryPart`, a `ProtectedString` Source in CDATA) deserializes the same, references intact. So XML needs no conversion in Rust (as checked 12-06), and references inside a model file need no gate code at all.
- **Root counts.** `SerializeInstancesAsync({a, b})` deserializes to 2 roots; `SerializeInstancesAsync({})` errors ("No instances provided for serialization"), so Studio never writes a zero-root binary file, but an XML file with no `Item` deserializes to **0 roots without an error**: the plugin must check `#list == 1` itself (4.6 step 2), besides Rust's load check. Garbage bytes error ("Invalid XML").
- **Fingerprint stability.** After deserializing, naming the root, setting `GateModel` and parenting it: the immediate serialization and the settled one are byte-equal (settled at the first re-check), and two serializations in a row are byte-equal; an edit (`Transparency`) changes the bytes and undoing it restores them exactly; changing `GateModel`'s text changes the bytes (hence `Tree::read` drops it, 4.2). A deserialize -> serialize round trip of an unparented copy is byte-equal.
- **Scripts get a `ScriptGuid` when parented.** The one difference between serializing the model before and after parenting, and between the model and its `Clone()`, is each script's `ScriptGuid` (empty unparented; a fresh GUID once in the DataModel, a new one per clone). It is saved in the place file (the copy's `.rbxl` holds the GUIDs its Studio serializes for the scripts it loaded), so one Studio reads the same GUID across sessions and copies; **not proven:** that a second Studio in the same Team Create session (another PC's) serializes the same GUID. So the model fingerprint drops `ScriptGuid` (4.2), and a replace's fresh GUIDs don't matter. Live check still owed: two Team Create Studios serializing one script compare `ScriptGuid` (cheap; then the exclusion could go). Either way the stamp comes from a serialization taken after parenting (4.6 step 6), and live is compared with the stamp, never with the file.
- **`GetEntries`.** Returns every entry with all four fields as strings (`""` where none was given) and `Values` without empty texts; entries come back **in the order `SetEntries` got them** (not sorted): hence the sorted canonical form (4.7). `SetEntries` replaces all entries; a failing call (a non-string `Key`, two entries with the same `Key`: "Entry at index 2 has the same (key) or (key,source,context) tuple as another entry") changes nothing (the old entries stay), so the plugin's restore is only a defence. Two entries with an empty `Key` and the same `Source` and `Context` are **silently merged into one**. `.Contents` isn't readable from a plugin. A `LocalizationTable` takes attributes (`GateTable`).
- Hence the `.csv` duplicate rule (4.1): two rows with the same non-empty `Key` are a project error (Studio refuses them, whatever the context); two rows with no `Key` and the same `Source` and `Context` are a project error too (Studio would quietly keep one).

### 4.12 Tests

Run only these, by name (CLAUDE.md "Checks"); the full suite runs once before the release, alone.

**Rust unit tests**

- `models::tests::csv_columns_follow_rojo`: Key/Source/Context/Example and locale columns by header name; empty cells left out; a row with neither Key nor Source dropped; an empty header ignored; BOM, CRLF, quoted commas, `""` and line breaks inside quotes; entries in file order with all four fields as strings.
- `models::tests::csv_errors_name_the_file_and_line`: a row longer than the header, an unterminated quote, no header, a duplicate non-empty Key (even with different Contexts), a duplicate Source+Context with no Key.
- `models::tests::model_files_need_exactly_one_root`: rbxm (built in the test with `rbx_binary::to_writer`, a test fixture only) with 0, 1, 2 roots: errors name the file and count; 1 root gives its class.
- `models::tests::rbxmx_roots_are_counted_too`: the same for XML text.
- `models::tests::gate_attributes_inside_a_model_file_are_refused`: a `GateHash` two levels down is named with its path and the attribute.
- `models::tests::stamps_parse_strictly`: `GateModel`/`GateTable` JSON; missing fields or garbage -> unreadable (edited), never absent.
- `models::tests::the_model_stamp_is_not_part_of_the_fingerprint`: the same tree with and without `GateModel` on the root fingerprints alike; with another attribute it doesn't; `GateId` still read as the gid.
- `models::tests::script_guids_are_not_part_of_the_fingerprint`: two serializations differing only in a script's `ScriptGuid` fingerprint alike; differing in its `Source` don't.
- `project::tests::models_and_tables_load_like_rojo`: `Shelf.rbxm` -> `Shelf` (root's class, `model.blob` = git blob of the raw bytes; an `.rbxmx`'s and a `.csv`'s with CRLF read as LF: `model_and_csv_blobs_ignore_checkout_line_endings`), `Sign.rbxmx`, `Loc.csv` -> `LocalizationTable` with entries, `init.rbxm` -> a child named `init`, `init.csv` -> its folder is a `LocalizationTable`, `Loc.meta.json` applies; none in `skipped`. (Also update `properties_meta_and_data_files_follow_rojo`: `Map.csv` is no longer skipped.)
- `project::tests::nothing_goes_inside_a_model_in_the_project`: a project node under a `$path` model node, `$properties` on it, and `Shelf.meta.json` are errors naming the file.
- `project::tests::init_csv_needs_a_folder`: `init.csv` beside `init.server.luau` (and with `init.meta.json` `className: "Configuration"`) is the Rojo error.
- `project::tests::a_model_or_csv_beside_its_namesake_is_a_clash`: `Foo.rbxm` + `Foo/`, `Loc.csv` + `Loc.luau`.
- `project::tests::a_land_warns_while_older_gates_skip_models`: `models_gate_warning` for `GateMinGate` none, 1.0.0 (warns), 1.1.0 (doesn't), a project without models (doesn't).
- `deliver::tests::model_reads_are_only_the_models_that_may_change`: new, blob-changed, unreadable-stamp, dropped-in-a-mount, and with `--force` every stamped one; unchanged ones and dropped ones outside a mount are not read.
- `deliver::tests::a_new_model_is_created_and_one_gate_did_not_put_there_needs_adopt`: `found: false` -> `model` with `expect: null`; found unstamped -> refused (blocking); with `--adopt` -> `model` with the read's fnv and `adopt: true`.
- `deliver::tests::a_changed_model_replaces_whole_unless_edited_in_studio`: blob changed + live fp == stamp fp -> `model` with `expect.fp` = read's fnv; live fp differs -> refused with the text; `fp: ""` stamp -> refused; `--force` -> replaced.
- `deliver::tests::an_unchanged_model_is_never_written_and_force_restores_an_edit`: same blob -> `unchanged`, no op; `--force` with an edited live -> `model`; `--force` unedited -> nothing.
- `deliver::tests::a_dropped_model_goes_unless_edited_and_takes_its_folder_along`: unedited -> `modelDel` before the `rmdir` of its gate folder; edited -> kept with the text, folder and scripts above kept, group rule holds.
- `deliver::tests::a_model_gate_could_not_read_is_refused_and_blocks_a_land`: needed read missing or errored -> refused, `refuses_land()`.
- `deliver::tests::nothing_is_planned_into_or_over_a_delivered_model`: a project script or folder at or under a stamped model's path -> refused with everything under it; a model where a gate folder or a script stands -> refused with its text.
- `deliver::tests::tables_follow_the_models_plan_table`: new (`expect: new`), unchanged, changed unedited (`expect.fp`), changed edited (refused; `--force` -> `any`), same blob edited (nothing; `--force` -> `any`).
- `deliver::tests::a_dropped_table_goes_by_rmdir_unless_edited`.
- `deliver::tests::model_and_table_ops_take_their_place_in_the_push`: `model` among creates by depth (after its `dir`), `table` with the `props` ops, `modelDel` among deletes before the `rmdir`.
- `deliver::tests::stamped_models_outside_every_path_are_listed_for_a_person`: under a previous land's root -> kept with the zone text and in `pendingRoots`.
- `this_gate_passes_the_models_floor_and_older_ones_do_not` (in `src/lib.rs`'s test module; run with `cargo test --lib this_gate_passes_the_models_floor`): `min_gate_refusal(Some(MODELS_MIN_GATE), CARGO_PKG_VERSION)` is None, 1.0.0 refused.
- `the_plugin_speaks_this_gates_protocol` (existing, `src/lib.rs`): passes only once both parts bumped to 11; run it after the two parts are merged.

**Rust integration tests** (fakes in `tests/`, Rust side)

`tests/world.rs` (its `WeakDom` `Place` and fake copy and shared plugins grow models and tables: `models: true` read jobs resolve `modelPath` (the `GateModel` sibling first), answer `found`/`stamp`/`class`/`fp` (the file's existing fake FNV `fingerprint`) and upload the fake `serialize` of the root; push ops `dir`, `rmdir` (with the edited-table check), `model` (download, decode with `rbx_binary`, name, provisional stamp, the expect check against the fake FNV, replace, upload `<key>~written`, set `GateModel` from the answer's `fp`), `modelDel`, `table` (entries kept per instance in the fake, canonical fp computed the plugin's way); a test can edit a model (set a property) or a table's entries "in Studio"; **and the fakes report**: after every job they post `/gate/scripts` with a `folders` entry for each model root (`model`: the raw `GateModel`) and each table (`table: {stamp, edited}`), and the ids of removed ones in `removed`, as the plugin's sweep does, or serve never sees a stamp):

- `models_reach_a_copy_whole_and_an_unchanged_file_writes_nothing`: a copy push creates `Shelf` from `Shelf.rbxm` and `Sign` from `Sign.rbxmx` (the fake decodes XML with `rbx_xml`) at their paths; `GateModel.blob` = the file's blob, `GateModel.fp` = `models::fingerprint` of what the fake wrote; a second push reads nothing (`modelReads: 0`) and plans nothing.
- `a_changed_model_replaces_whole_and_an_edited_one_waits_for_force`: file changed -> replaced (new root, old gone, stamp moved on); edit in the copy + file changed -> `refused` with the text, exit 2; `gate push --force` replaces it.
- `a_dropped_model_goes_unless_edited`: unedited -> deleted with its now-empty gate folder; edited -> `kept`, folder stays.
- `a_model_with_an_open_script_is_neither_replaced_nor_deleted_until_closed` (D29; the fake `Place` keeps an `open` set of script paths, and its `model` replace and `modelDel` refuse after the expect check with the plugin's words): the file changed while `Shelf.Spin` is open -> a `failed` entry "<...>.Shelf.Spin is open in an editor in Studio; close it there, then push again", exit 2, the old root, colour and stamp unchanged; closed -> the same push replaces it; the file dropped while open -> the same `failed` text, the model and its folder stay; closed -> the next push deletes both.
- `a_land_refuses_whole_on_an_edited_model_before_anything_is_written`: shared place, `gate land` of a `main` changing a script and an edited model: exit 2, `wholeRefused`, the script untouched, record unmoved; `--dry-run` lists the model under `refused` with `wholeRefused`; `--partial` lands the script and leaves the model.
- `localization_tables_deliver_from_csv_and_keep_studio_edits`: `Loc.csv` -> `LocalizationTable` with the entries and `GateTable`; a csv change lands; an entry edited "in Studio" + csv change -> refused, `--force` sets it; csv dropped and unedited -> `rmdir`.
- `a_dry_run_reads_models_but_writes_nothing`: `modelReads` counted, `plan` lists `model`, nothing applied.
- `a_land_of_models_warns_while_older_gates_can_land_here`: the `MODELS_MIN_GATE` warning in `warnings` with no `GateMinGate`, gone with `--min-gate 1.1.0`.

`tests/mirror.rs`:

- `delivered_models_make_no_mirror_files`: a scripts post with a folder entry carrying `model` (class `ModuleScript`) and one carrying `table` is accepted (no "already known as a script"), makes no mirror file and no commit.

**Existing tests this changes** (update them, then run them by name): `project::tests::properties_meta_and_data_files_follow_rojo` (`Map.csv` is delivered now; its `skipped` assertion), and `tests/mirror.rs` `properties_meta_and_data_files_deliver_and_keep_studio_edits` (it writes `Old.rbxm` with the text "not delivered yet", now a project error: make it `Old.toml`, and expect `out/Old.toml` under `skipped`).

**Plugin tests** (`tests/plugin/models.luau`, run by a new `#[test] fn plugin_models_and_tables_apply_whole_and_stay_opaque` in `tests/plugin_luau.rs`; the prelude grows `SerializationService` (serialize: a deterministic text dump of the subtree as a buffer; deserialize: its inverse), `LocalizationTable` with `GetEntries`/`SetEntries` (and a way to make `SetEntries` fail), and `HttpService.RequestAsync` answers for `world/blob` GET (a queued file) and POST (`{"ok": true, "fp": ...}` or a failure)):

1. The first scan reports a `GateModel` root holding a `Script` as a folder entry with `model`, never the script; a ModuleScript root is a model, not a script; its parent gate Folder isn't `foreign`; `GateModel`/`GateTable` aren't `extras`.
2. A script moved into a model (or whose ancestor gets `GateModel`) is dropped at the next sweep and sent in `removed`.
3. `model` create: the root takes the path's name, carries `GateModel` with `fp: ""` before it is parented, then `{blob, fp}` from the upload answer; something already named so at the path -> refused, nothing added.
4. `model` replace: wrong `expect.fp` -> "changed in Studio since gate read it; push again" and nothing changes; right one -> the old root destroyed, the new one in its place; `adopt` takes an unstamped one.
5. A failed `~written` upload -> `{ok: true, warning}` and `fp: ""`.
6. `modelDel`: blob or fp mismatch refuses; a match destroys; gone is ok.
7. A `models: true` read job runs in a copy and in a real place: `found: false`; found unstamped (`stamp` nil); stamped (`stamp` = raw text, `fp`, upload sent); a non-read kind with `models` is refused.
8. `table`: `new` on an empty table sets entries and `GateTable`; `new` on a table holding other entries refused, with `adopt` set; `expect.fp` mismatch refused; a failing `SetEntries` puts the old entries back and fails.
9. The report's `table.edited` follows `GetEntries` (order of entries and of locales doesn't matter); an unreadable `GateTable` is edited.
10. `rmdir` refuses a table with edited entries.
11. `put` and `dir` never step into a model root ("is inside the model ...").

D29 (plugin feature `modelOpen`): `tests/plugin/model_open.luau`, run by `plugin_model_replace_and_delete_refuse_open_scripts` in `tests/plugin_luau.rs`: an open script deep inside -> replace refused, nothing changed, stamp kept, then the same op replaces once closed; an open ModuleScript root; `adopt`; an edit is named before open (replace and `modelDel`); `modelDel` refused while open, deleted once closed; an open script outside the model changes nothing; a throwing `FindScriptDocument` isn't a refusal.

### 4.13 Build split

Two builders, in parallel, against this contract; neither touches the other's files.

- **Rust:** `Cargo.toml` (1.1.0, `rbx_xml`), new `src/models.rs`, `src/lib.rs` (`PROTOCOL = 11`, `MODELS_MIN_GATE`, `mod models`), `src/project.rs`, `src/deliver.rs`, `src/layout.rs`, `src/server.rs` (read step, `Job.files`, upload `fp` answer, dry report, `warnings`/`modelReads`, doc comment), `src/world/tree.rs` (drop `GateModel`), `src/main.rs` (land warning), `src/mirror.rs` (only if needed), `tests/world.rs`, `tests/mirror.rs`, and the docs: `README.md`, `docs/agents.md`, `skill/SKILL.md`, `CLAUDE.md`, this file's status lines once built.
- **Plugin:** `plugin/Gate.server.luau` (`local PROTOCOL = 11`), `tests/plugin/prelude.luau`, new `tests/plugin/models.luau`, `tests/plugin_luau.rs` (the one new `#[test]`).

## 5. Not built yet

Changed behaviour to know about: a malformed `.json` under a mount now fails the whole push (it used to be skipped as an unknown file), and `package.json` files under a mapped folder deliver as ModuleScripts. Since part 2, `.rbxm`, `.rbxmx` and `.csv` files under a mount deliver too, and a malformed one fails the whole push the same way.

- Part 2 live proof: copy pushes ran live 12-06 (see Status); a land of models into a shared place is still owed.
- Reference-typed properties (`PrimaryPart`, `ObjectValue.Value`) in `$properties`/`.model.json`: Rojo 7.4's `$id`/`Ref` paths. (References inside a `.rbxm` are the file's own and survive whole: 4.11.)
- A model merged per property (like a world unit): a code model has no `GateId`s. Whole replacement is the design; a model people edit live belongs in world units.
- A land that refuses as a whole when anything is refused (world.md 17.5): code lands, props included, still deliver what isn't refused and exit 2.
- Live proof: the plugin side of part 1 (`props` op, report, default compare) ran live in the Boxes Inc Gym on 0.6.0; part 2's Studio facts are in 4.11.

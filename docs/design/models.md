# Models and `$properties` in code pushes

Status: design, with part 1 (properties, meta files, `.json`, `.txt`, `.model.json`) built and tested with fakes only (protocol 8). Part 2 (`.rbxm`) and `.csv` are designed here and not built.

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
| `Foo.csv` | `LocalizationTable` `Foo` with the CSV's entries | sets the hidden `Contents`; not scriptable. |
| `Foo.model.json` | the instance tree in the file (`className`/`ClassName`, `properties`, `attributes`, `children`, `name`) | the root takes the file's name. |
| `Foo.rbxm` / `Foo.rbxmx` | the model's single root instance, named `Foo` | |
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

**Services.** `$properties` on a service node are not delivered: world.md section 7 makes service properties opt-in world (`services.json`, W6). Gate warns and lists them in `skipped`.

## 3. Files

- **`.txt`** -> a `StringValue` container (`dir`, then `props` with `Value`). CRLF is kept (a string value holds what it's given).
- **`.json`** -> a ModuleScript whose source gate generates; from there it is a script (stamp, merge, swap).
- **`.model.json`** -> its tree: each instance a `dir` (any class) plus `props`; a script inside it (`ClassName` a script class with a `Source` property) is a script `put`. Children take their `name` (`Name`), default the class name.
- **Meta files** add `properties`/`attributes` to the instance their file makes; `init.meta.json` to the folder or the `init` script.
- **Sourcemap:** an instance's `filePaths` list its file and its meta file. **Unsure** whether Rojo lists meta files there; luau-lsp only needs the first.

## 4. Part 2, not built: `.rbxm` models

Rust never writes rbxm into a place, and the bytes in git are kept verbatim. So a `.rbxm` under a `$path` is delivered the way W4a delivers an owned unit, whole:

- The push sends the file's bytes in a world-style upload; the plugin `DeserializeInstancesAsync`es them, takes the single root, names it after the file and parents it (refuses a file with several roots or none).
- The stamp is the plugin's settled serialization fingerprint right after the write (`<id>~written`, `rbxm::hash` over unpacked chunks) plus the file's git blob id, kept in an attribute `GateModel = {blob, fp}` on the root (a code model has no unit record; a land puts the same pair in its report).
- Next push: file blob unchanged -> nothing. Changed and live fingerprint == stamp -> replace whole (the `swap` pattern: children that aren't in the model don't exist, so nothing is moved; the old root is destroyed). Changed and live edited -> refuse, `--force` replaces. Gone from the project and unedited -> delete; edited -> left.
- Serializing in the shared Studio costs a freeze per changed model (world.md 5.4b); models in code projects are small.
- `.rbxmx`: Studio's `DeserializeInstancesAsync` takes binary only (unsure; it has to be checked live). Until then `.rbxmx` stays skipped, since converting XML to binary in Rust would be writing rbxm.

## 5. Not built yet

Changed behaviour to know about: a malformed `.json` under a mount now fails the whole push (it used to be skipped as an unknown file), and `package.json` files under a mapped folder deliver as ModuleScripts.

- `.rbxm` (section 4) and `.rbxmx`.
- `.csv`: `LocalizationTable.Contents` isn't scriptable; it needs a `SetEntries`/`GetEntries` pseudo-property with its own compare.
- `$properties` on services (world W6).
- Reference-typed properties (`PrimaryPart`, `ObjectValue.Value`) in `$properties`/`.model.json`: Rojo 7.4's `$id`/`Ref` paths.
- A land that refuses as a whole when anything is refused (world.md 17.5): code lands, props included, still deliver what isn't refused and exit 2.
- Live proof: the plugin side (`props` op, report, default compare) is compile-checked, not run in Studio.

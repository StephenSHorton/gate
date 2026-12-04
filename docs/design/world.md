# Design: world edits built in copies and landed (`gate world`)

Status: design only. Nothing here is built. It builds on `docs/design/place-copies.md`: copies (steps 1-3), `gate land` (step 5) and the live overlay (step 7). This document replaces that doc's section 7 ("What stays in the shared place") and its step 9 (`gate models push`). The evidence comes from three read-only spikes in Test Gate (Studio 0.749.0.7491426, Edit mode, nothing parented, saved or played), summed up in section 13.

## 1. Goal

Many agents (Hearth cards) and several people (each on their own Windows PC, with their own `gate serve` and their own Roblox account) build **one** Team Create place together:

- Every change, code **and world**, is built and tested in a private copy first.
- It reaches the shared place only through `gate land`.
- A land never overwrites anyone's work silently. Where the shared place changed underneath, gate merges what doesn't clash, and refuses (exit 2, naming the instance and property) what does.
- The shared place keeps its own record of what has landed, so two PCs can't revert each other either.

Today only code works this way. World edits (parts, models, terrain, lighting, UI, attributes and tags) are still made live in the shared place under Coord claims, with one Studio per place. This design moves them into copies.

**Rules gate follows here (all of them from the constraints):**
- No tool starts a Studio on the shared place.
- Everything listens on 127.0.0.1.
- One Roblox session per account per place.
- Warn rather than block wherever a warning is enough; refuse only where going ahead would silently lose someone's work.

## 2. What counts as "world"

**World** is every instance and value in the place that isn't script source delivered by the project. gate splits it into four kinds, and each kind lands differently:

| Kind | Examples | How it lands |
|---|---|---|
| **Units**: instance subtrees under a declared root | a building Model, a `Workspace.Map.Harbor` Folder, a ScreenGui in StarterGui, a template Model in ServerStorage or ReplicatedStorage, a Lighting child (`Atmosphere`, `Sky`, `ColorCorrection`), a Tool in StarterPack, MaterialVariants under MaterialService | rbxm in git; per-property three-way merge into the live instances (section 5) |
| **Service properties** (scriptable ones) | `Lighting.ClockTime`, `Lighting.Ambient`, `Workspace.Gravity`, `SoundService.AmbientReverb`, `StarterPlayer.CharacterWalkSpeed` | `world/services.json`; compare-and-swap per property (section 7) |
| **Terrain** | voxels, water, material colours, material slots 2-63 | region boxes, rbxm of a `TerrainRegion` per box (section 6) |
| **Code-owned values** | attributes and properties on scripts the project delivers, and `$properties` in the project file | stays with `gate push`/`gate land` code delivery, not world |

Not world, and never delivered by gate (section 11): non-scriptable service properties (`Workspace.SignalBehavior2`, streaming flags and the like), game settings, places, packages' cloud versions, DataStore contents, anything under a copy's `PlaceId 0` cloud services.

## 3. Identity and granularity

### 3.1 The facts that decide it (section 13 has the tests)

- Roblox's own instance identity, `UniqueId`, is stable across saves in the file, but **a plugin can't read it** ("lacking capability RobloxScript"; `UniqueIdLookupService` needs RemoteCommand), and `SerializeInstancesAsync` leaves it out.
- `GetDebugId()` lasts one session. Paths aren't identities: 593 of 8,368 children in Test Gate share a name and class with a sibling.
- `SerializeInstancesAsync` is deterministic and carries no identity. The same tree serializes to the same bytes, a `Clone()` too, and `ser(deser(ser(x))) == ser(x)`. Attributes are sorted, and a 1e-7 pivot move changes the bytes.
- Attributes and tags survive serialization, the base download and copies.
- Team Create has no instance-level merge: last writer wins per property, and a reconnect silently takes the server's side. gate has to bring its own compare-and-swap.

### 3.2 Decision: declared units, `GateId` per instance, the property as the conflict unit

- **A unit** is a subtree root that the repo declares in `world/units.json` (section 4.1). The root carries the attribute `GateUnit = <unitId>` and the tag `GateUnit`, so the plugin finds every unit with `CollectionService:GetTagged("GateUnit")` without walking the place.
- **Units don't nest.** A unit's serialization holds every descendant, so a unit inside a unit would be landed twice. Containers above units are plain Folders that gate creates and marks `GateFolder`, as it does for code. `gate world add` refuses a root inside or above another unit, and says which one.
- **Identity inside a unit** is the attribute `GateId` (a 12-character random id) on every instance of the unit. It is set when gate first takes the unit over (`gate world adopt`, 4.2), and from then on it travels through the cloud base, copies and rbxm files with no one reading `UniqueId`.
  - Leaner later option: put `GateId` only on instances that share name and class with a sibling, and match the rest by path. That gives less clutter in the Properties panel, but a rename turns into a delete plus an add, which is refused. That direction is safe. Not in v1.
- **Duplicated ids.** `Clone()`, Ctrl+D and copy-paste copy attributes. The Gate plugin, in the shared Studio and in every copy, watches `DescendantAdded` under units: a newcomer whose `GateId` a live instance already holds loses it, and gets a fresh id on the next pull or land. Duplicates made while no plugin ran (a file edited offline) are ambiguous, so that unit is refused until someone fixes it. `gate world status` names the instances.
- **The conflict unit is one property (or one attribute, or the tag set) of one instance.** Two people moving different parts of one building both land. Two people setting the same part's colour to different values conflict on that one part. The rest of the unit still lands unless the land asks for all-or-nothing (`--atomic`).
- **Granularity guidance** (warnings, not rules):
  - A unit is the smallest thing one card owns: a building, a zone folder, one screen, one template.
  - A map is many units, never one.
  - `gate world add` warns above 5,000 instances or 4 MB of rbxm. Those are the S4/W-S6 numbers to set (section 12), because serializing a unit freezes the shared Studio for the land.

### 3.3 Where the stamps live

Stamps must not sit inside the bytes they hash. So the hash of a unit is **not** an attribute on its root:

- `ServerStorage.GateWorld` is a `Configuration` that gate creates (marked `GateFolder`). It carries one attribute per unit, `U_<unitId>` = `"<blob>:<landedSha>"`:
  - `<blob>` is the git blob id of the rbxm the last land made the unit equal to, the same kind of stamp as a script's `GateHash`;
  - `<landedSha>` is the commit that land came from, which is where serve finds that blob as the merge base.
- Terrain boxes and service properties get stamps there too (`T_<box>`, `S_<Service>`).
- **Fast-path test:** the shared plugin serializes the unit, serve takes its blob id, and compares it with the stamp. If they are equal, nobody touched the unit since it landed.
- **Hash drift** is safe in one direction only, so the fast path hashes the full serialization rather than a hand-picked property list:
  - A false "changed" (a Studio update re-encodes bytes; floating-point jitter) only sends the unit down the merge path. The merge finds no real difference and re-stamps.
  - A false "unchanged" would clobber someone's edit silently. Hashing everything rules it out.

## 4. How an agent builds world in a copy and lands it

### 4.1 Files in git

```
world/
  units.json                 # [{id, path, class, note?}] declared units, path = where it lives in the place
  units/<unitId>.rbxm        # SerializeInstancesAsync({root}) from the copy, bytes exactly as Studio wrote them
  services.json              # {"Lighting": {"ClockTime": 14, ...}, ...} only properties the repo owns
  terrain/slots.json         # material slots 2-63 + MaterialColors
  terrain/<x>_<y>_<z>.rbxm   # one TerrainRegion per 128-stud box the repo owns (section 6)
  assets.json                # meshes/images uploaded for this repo: {localName: assetId, owner}
```

**Why rbxm and not rbxmx or JSON:**
- Only the engine writes a faithful snapshot. Unions, MeshParts, `AttributesSerialize`, `SerializedOverrides`, `PhysicsData` and `ModelMeshData` are properties a plugin can't read but the rbxm carries.
- rbx_dom round trips lose data (S2: `VoxelGridAssetContentMap` dropped, `Tags` rewritten, CFrames re-encoded).
- So gate keeps the bytes Studio wrote and **never writes an rbxm from Rust**. Rust only reads them (rbx_binary, to diff) and moves them.

**Diffability without giving that up:**
- `.gitattributes` gets `world/**/*.rbxm diff=gate-world -merge`.
- `gate world textconv <file>` is the diff driver. It prints a stable text dump (one line per instance: GateId, path, class; then sorted `prop = value` lines, with non-scriptable or unknown properties shown as `prop = <bytes sha>`). `git diff`, `git log -p` and Hearth hand-ins can then show "Harbor.Crane.Arm: CFrame moved 4 studs, Color changed".
- `-merge` stops git from making a textual merge of binary files. World merges happen in Studio (4.4).

**Where the `world/` folder lives:** the project file gains `"gate": {"world": "world"}` (path relative to the project file). With no such key the repo has no world, and every `gate world` command says how to add it.

### 4.2 CLI

All commands take `--json` and `--port` and keep gate's exit codes: 0 ok, 1 error (says what to do next), 2 refused or not applied.

| Command | Does |
|---|---|
| `gate world add <path> [--id ID]` | Declare a unit: adds `{id, path, class}` to `units.json`. Refuses nesting. Warns on size. If the instance exists in the copy and has no `GateUnit`, it adopts it in the copy and runs `pull`. |
| `gate world adopt <unitId> --shared` | Stamp `GateUnit`/`GateId` onto an instance that already exists in the **shared** place (built by hand before gate). It is one plugin job, compare-and-swap on the unit's serialized hash, and writes only attributes and a tag. Then `gate copy refresh --paths` brings the ids into the copy. Warns that it adds attributes to someone else's instances. |
| `gate world pull [unitId...] [--from copy\|shared]` | Serialize units from the copy (default) or the shared place, write `units/<id>.rbxm`, `services.json` and terrain boxes into the worktree. `--from shared` is how a person's live Studio edits get into git. |
| `gate world push [unitId...]` | Make the copy match the worktree's files: deliver units, services and terrain into the copy with the same op engine as a land. Used after `git merge main` and by `gate copy new` (first push on connect also pushes world). |
| `gate world status [--shared]` | Per unit: copy vs worktree file vs landed stamp vs live. States: `clean`, `edited-in-copy` (pull it), `ahead` (landable), `live-changed` (lands through merge), `conflict` (would be refused, with the instances and properties), `missing-live`, `duplicate-ids`, `claimed-by <card>`. |
| `gate world claim <unitId...>` / `release` | Soft claim (section 4.5). Warns on overlap and never refuses. |
| `gate world merge <unitId>` | Resolve a git conflict on a unit file inside the copy's Studio (4.4). |
| `gate land` | Lands code **and** world from `main`'s tip in one land (section 8). `--world-only` and `--code-only` narrow it; `--atomic` makes any unit refusal refuse the whole land. |
| `gate world textconv <file>` | Diff driver (above). |

### 4.3 The agent workflow

This extends place-copies section 5.

1. **Branch and copy:** `git worktree add`, `gate copy new --id <card> --up`. The copy holds the latest Team Create save plus the live overlay, and the worktree's world files are pushed into it on connect.
2. **Declare:** `gate world claim <units>`. If the card makes something new, `gate world add Workspace.Map.Harbor` first.
3. **Build** in the copy through Studio MCP (`execute_luau`, `multi_edit` on instances, `insert_asset`), or by running the card's own `tools/*.luau` builder scripts. Builder scripts stay the preferred way for generated content, because they merge as text.
4. **Test** freely in the copy: playtests, multiplayer tests, lint, screenshots. No lock and no queue.
5. **Pull and commit:** `gate world pull`. Commit `world/` with the code. `git diff` shows the textconv dump.
6. **Merge main:** `git merge main`. Code merges as text. If a unit file conflicts (another card landed the same unit), run `gate world merge <unit>` (4.4). Then `gate world push`, build, `gate push`, and test again what the merge touched.
7. **Land:** fast-forward `main`, then `gate land`. Exit 2 lists refused units, instances and properties. Follow "What to do about a refusal" (section 5.5). No `--force` without the person's yes.
8. **Finish:** `gate world release`, `gate copy rm`, hand in the commit with test JSON, lint JSON and the textconv diff.

### 4.4 Two branches editing one unit (git conflict on an rbxm)

git can't merge the bytes, and gate won't write rbxm from Rust. The merge runs in a Studio, with the same engine as a land:

1. `gate world merge <unit>` takes base, ours and theirs from git (`git merge-base`, `:1:`/`:2:`/`:3:`).
2. Serve diffs them per (GateId, property), as in section 5.
3. The copy's plugin deserializes **ours** into the copy (replacing the unit there), then applies the op list "theirs vs base" with the same compare-and-swap ops a land uses.
4. It serializes the result into `units/<id>.rbxm` and marks the file resolved.

Clashes on one property are listed. The agent picks a side per property (`--ours`/`--theirs`, or `--take <GateId>.<prop>=theirs`) or rebuilds that bit with its builder script. Until `gate world merge` exists (build step W5), the rule is: take main's file, `gate world push`, and redo your change, which is cheap when the change is a builder script.

### 4.5 Claims become soft

Claims no longer protect anything. The compare-and-swap on every property does that. They exist to save wasted work:

- `gate world claim` writes `ServerStorage.GateWorld` attribute `C_<unitId>` = `{card, who, pc, at}` through the **shared** plugin. Coord claims stay readable too, and the mirror's `Claimed-By:` lines take both.
- A claim on a unit someone else claimed **warns** ("held by boxes#7 since <time>; landing may conflict") and records both.
- A land of a unit claimed by another card warns. Hearth cards can see claims through `gate status`.
- Claims expire after 24 h of no pull or land by their holder. This is a staleness hint, not a lease.

## 5. Concurrent edits in the shared place: detect, merge, refuse

### 5.1 The three trees

For each unit a land touches:

- **base** = the blob named by the live stamp `U_<unit>` (git has it: it is in `<landedSha>`; serve runs `git fetch` on the configured remotes when the sha is missing);
- **ours** = `units/<id>.rbxm` at `main`'s tip;
- **live** = the shared plugin's `SerializeInstancesAsync({root})`, uploaded to serve in 1 MB chunks (existing `CHUNK_BYTES`).

Serve reads all three with rbx_binary **only to diff**. It never writes them back.

### 5.2 Paths

| live vs stamp | ours vs base | Result |
|---|---|---|
| live == base | ours == base | nothing to do |
| live == base | changed | **fast path:** apply diff(base → ours) as ops; each op's compare-and-swap expects the base value |
| live != base | ours == base | nothing to land; `status` says `live-changed` and suggests `gate world pull --from shared` |
| live != base | changed | **merge path**, per property (table below) |
| unit missing live (stamp present) | any | refuse: "deleted in Studio since it landed"; never resurrect |
| no stamp (first land of a new unit) | | insert: deserialize ours under its parent (parents find-or-created as `GateFolder`s); stamp |
| no stamp, but an instance with that path exists and has no `GateUnit` | | refuse: "something unmanaged is there; `gate world adopt --shared` it first" |

Merge path, per (GateId, property), attribute and tag set:

| ours vs base | live vs base | Result |
|---|---|---|
| changed P | unchanged P | set P, with the compare-and-swap expecting the base value |
| changed P | changed P to the same value | no-op |
| changed P | changed P to a different value | **conflict:** that instance is refused, and the rest of the unit lands (unless `--atomic`) |
| deleted X | X unchanged | delete, compare-and-swap on X's serialized hash |
| deleted X | X changed | refuse X |
| changed X | X deleted | refuse; never resurrect |
| new X | (live can't have it) | insert via Deserialize of X's own subtree from ours |
| moved X (new parent GateId) | X moved elsewhere | refuse X |

### 5.3 The ops the plugin applies

Each op checks and writes with no yield in between, the same way the script `put` op does. Between ops the plugin yields (`task.wait()`) every ~2 ms of work, so the shared Studio never freezes for long.

- `setProp {gid, prop, value, expect}`: for scriptable properties whose value the plugin can encode and compare. Values travel as tagged JSON (`{"t":"CFrame","v":[12 numbers]}`), one encoder per type in the reflection database. Floats compare exactly against the base value that live was read as.
- `setAttr {gid, name, value, expect}` and `tags {gid, add, remove, expect}`.
- `insert {parentGid | parentPath, rbxm, gid}`: `DeserializeInstancesAsync`, parent, then re-point refs (5.4).
- `replace {gid, rbxm, expectHash}`: for a difference in a property the plugin can't set (Union `MeshData`/`ChildData`, `PhysicsData`, `SerializedOverrides`, a type rbx_binary can't decode such as `0x23`). It deserializes ours' single instance, moves the live children across (the `swap` op's pattern), and destroys the old one. Allowed only when live's own serialization of that instance, without its children, equals base's.
- `delete {gid, expectHash}` and `move {gid, newParentGid, expectParentGid}`.

After the last op of a unit the plugin serializes the unit again, and serve stamps `U_<unit>` with the result's blob id **and** checks that it equals the blob the merge predicted. When it differs, serve reports `drift` (it doesn't fail the land), and the next `status` shows what differs.

### 5.4 References and joints across the unit edge

What serialization does (tested):
- refs inside the serialized tree (ObjectValue, `PrimaryPart`, WeldConstraint) are re-pointed;
- refs to outside come back nil;
- a `Weld` whose other part is outside the tree **is dropped**;
- non-archivable children are dropped.

So:

- **Outbound refs** (from inside the unit to outside: ObjectValue → a spawn point, Motor6D → a part in another unit, constraints, Attachments):
  - at `pull`, serve records each as `{gid, prop, target: <unitId>/<GateId> or service path}` in the unit's sidecar `units/<id>.refs.json`;
  - at land, the plugin re-points them after insert or replace;
  - a target that live no longer has refuses that instance ("Weld.Part1 points at X, which is gone").
- **Joints that leave the unit** are reported at pull as a warning ("Weld Harbor.Crane.Hook → Dock.Post crosses units; it travels as a ref, not inside the rbxm"). The plugin rebuilds them from the sidecar so they aren't dropped.
- **Inbound refs** (from elsewhere in the place into the unit): `setProp` never breaks them, because the instance stays the same. `replace` and `delete` would. Before either, the shared plugin scans for inbound refs to that instance (ObjectValues, joints, `PrimaryPart`, constraints, `Attachment` users, `Beam`/`Trail` attachments, `Highlight.Adornee`, `ProximityPrompt` parents; the full list of reference-typed properties comes from the reflection database). It re-points them to the new instance in the same plugin step, and reports what it re-pointed.
- **Non-archivable instances** inside a unit are warned about at pull ("won't travel") and left alone at land.

This is the main reason the default apply is per-property in place and not "swap the whole unit": instances keep their identity, inbound refs, Team Create selection and the mirror's script ids. A whole-unit swap stays available as `gate land --replace <unit>` when someone wants exactly the copy's bytes and the live unit is unchanged since base. It refuses otherwise.

### 5.5 What to do about a world refusal

The refusal names the unit, the instance (path + GateId) and the property, with three values: base, ours and live.

- **Live's value is right** (a person fixed something): `gate world pull --from shared <unit>`, then merge in the branch (4.4), test, land again.
- **Ours is right:** ask the person who made the live edit. `gate land --take-ours <unit>/<gid>.<prop>` is `--force` scoped to one property, and needs the person's yes like every `--force`.
- **Both:** rebuild it in the copy from the merged state, and land again.

## 6. Terrain

Terrain is one instance holding a voxel grid, so it isn't instance-shaped. It lands in **boxes**: 128-stud cubes aligned to the 4-stud voxel grid. A box's id is its corner `x_y_z` in box units.

- **Ownership:** `world/terrain/<x>_<y>_<z>.rbxm` exists only for boxes the repo owns. `gate world add terrain:<x0>_<y0>_<z0>..<x1>_<y1>_<z1>` declares a range.
- **Capture in the copy:** `pull` runs `Terrain:CopyRegion(box)` → `SerializeInstancesAsync({region})` per declared box. Tested: a 16×4×4-cell region is 742 bytes.
- **Live hash:** the shared plugin reads `ReadVoxelChannels(box, 4, {"SolidMaterialIndex", "SolidOccupancy", "LiquidOccupancy"})`, packs the channels into a buffer in a fixed order and posts it, and serve hashes it. `SolidMaterialIndex`, not `SolidMaterial`, because only it keeps slots 2-63. The stamp `T_<box>` = `<hash>:<landedSha>`. `CopyRegion` bytes aren't the hash, because their determinism isn't proven (spike W-S4).
- **Land, per box:**
  1. Compare material slots and `MaterialColors` first (`terrain/slots.json` vs live `GetMaterialSlot` 2-63). A slot mismatch refuses every box (wrong materials otherwise), unless the land also sets the slots, which it does when ours changed them and live didn't, under compare-and-swap per slot.
  2. If the live hash equals the stamp: `DeserializeInstancesAsync` the box's `TerrainRegion`, then `PasteRegion(region, corner, true)`. `pasteEmptyCells = true`, so carving lands too. Re-stamp.
  3. If they differ: **voxel-level three-way.** The plugin reads live channels, serve sends base and ours channels (decoded from the rbxms with `ReadVoxelChannels` in the **copy**, which has a Terrain to paste into and read back), and the plugin writes `WriteVoxelChannels` only for the voxels where ours ≠ base and live == base. Voxels where both changed differently are a conflict: refuse the box and list the voxel count and bounds. A first version may just refuse every changed box (build step W7, then W8).
- **Limits:** `ReadVoxelChannels` takes at most 4,194,304 voxels per call; a 128-stud box is 32×32×32 = 32,768. Large terrain edits are many boxes, yielding between boxes.
- **Water, decoration, grass:** `Terrain.Decoration`, `WaterColor`, `WaterWaveSize` etc. are Terrain properties, so they go in `services.json` under `"Terrain"`. `VoxelGridAssetContentMap` (type `0x23`) is never touched by gate.
- **Copies:** the cloud base already carries all terrain. The live overlay carries Terrain whole (place-copies step 7).

## 7. Lighting and other services

- **Service properties** that the repo owns are listed in `services.json`, only the ones someone chose to own (`gate world pull --service Lighting.ClockTime,Lighting.Ambient`). Each lands as `setProp` with compare-and-swap against the stamp `S_<Service>`, which holds the JSON of the owned values as last landed. Properties nobody listed are never touched, so a person tuning `Lighting.Brightness` live isn't overwritten.
- **Children of services** are units: `Lighting.Atmosphere`, `Lighting.Sky`, post effects, `SoundService` SoundGroups, `Teams.Red`, `MaterialService` variants, `StarterGui.HUD`, `StarterPlayer.StarterCharacterScripts` contents that aren't code.
- **Non-scriptable service properties** (`SignalBehavior2`, `StreamingEnabled` family, `UseNewLuauTypeSolver`, `FluidForces`, `ExtendLightRangeTo120`): live-only, changed by a person in Studio or Game Settings. `gate world status --shared` lists their live values read from the latest base file, so a copy test that depends on them can say so.

## 8. The shared landed record (code and world)

This is the "shared" finding, adopted with world added. Today `refs/gate/landed/<placeId>` is local to one repo on one PC: PC B's land can revert what PC A just landed, silently.

**Layer 1: the record in the place.**
- `ServerStorage` attribute `GateLanded_<repoId>` (repoId = the repo's root commit sha, first 12 hex) = JSON `{sha, prev, branch, remote, userId, name, pc, card, landId, at, gate, world: {units, boxes}}`.
- `at` is `workspace:GetServerTimeNow()`. PC clocks were seen about 4.3 s off server time.
- The plugin writes it as the last op of a land, after every code and world op has reported back.
- Before anything else, `gate land` reads it through the plugin: the recorded sha must be an ancestor of `main`'s tip.
  - Unknown sha: run `git fetch` on the configured remotes.
  - Still unknown: exit 2 "place holds <sha> landed by <name> on <pc> at <time>; fetch and merge it".
  - `--force` skips this and warns.
- `refs/gate/landed/<placeId>` becomes a cache of this value. A Roblox version-history restore takes the record back with the place, so it stays true. A git ref would go stale, so the ref can only be a cache.

**Layer 2: a land lease, then a settle wait.**
1. Write `GateLanding` = `{landId, userId, name, pc, card, expires: serverTime + 120}`, but only when it is empty or expired. Renew it every 30 s.
2. Wait 2 s (about 50 times the measured 37 ms data ping) and read it again. Abort if it isn't ours.
3. Watch `GetAttributeChangedSignal("GateLanding")` during the land. Anyone else's lease appearing aborts before the record is written.
4. Read it again right before writing `GateLanded_*`, then clear it.

When everyone shares one remote, also `git push --force-with-lease` the ref `refs/gate/landed/<placeId>` as the final step. That makes the final step atomic between PCs and gives lands a `git log`.

**Layer 3: provenance on everything a land writes.** Layer 3 is what makes lost lease races and unshared repos safe.
- **Scripts:** `GateLand = <repoId>:<sha>`. A land that would overwrite or delete a script whose `GateLand` sha isn't an ancestor of its tip treats it like a Studio edit: merge where a base exists, else refuse ("landed by X from <sha>"). The plugin's swap check has to allow `GateLand` beside `GateHash` (`swapBlocker` refuses any other attribute today).
- **World:** the unit stamps `U_*`, `T_*` and `S_*` already carry `<landedSha>`. Before the fast path, serve checks that sha is an ancestor of the tip. If it isn't, someone else landed that unit from history this land lacks: the merge path runs with that blob as base (fetched), or refuses when it can't be fetched.

**Hearth:** an agent takes `take_resource land:<placeId>` for the duration of `gate land` and releases it after. People landing by hand don't need it: Layers 1-3 cover them. `gate status` shows `GateLanding` and every `GateLanded_*`, so Hearth and people see who is landing now and who landed last.

**Several people, several PCs:**
- Each person's land goes through **their own** Studio's Gate plugin, each person on their own account in the same Team Create session.
- The record, leases, stamps and claims are attributes in the place, so Team Create carries them to every PC.
- `--share-bases` (or one shared remote) is needed for merges against another person's landed code. World bases come from the stamps' `<landedSha>`, so they need the commits on a shared remote too.
- People whose repos share no history are protected per script and per unit by Layer 3, and get refusals instead of merges.

## 9. Staleness checks before a land

All are warnings except the guard. They show in `warnings` and on stderr.

| Check | When it fires | Says |
|---|---|---|
| Guard (Layer 1) | live `GateLanded_*` sha not an ancestor of the tip | exit 2, fetch and merge |
| Tested commit | the copy's last `gate test`/playtest record is for a commit other than the tip | "tested on <old>; landing <tip>" |
| Copy base | the copy was made from a version older than the newest in `/assets/v1/assets/{id}/versions`, **and** a unit being landed changed live since (live hash ≠ the stamp the copy saw) | "your copy saw Harbor as of version 18; it changed live since; `gate copy refresh --paths` and re-test" |
| Live record moved | `GateLanded_*` in the copy's file ≠ live now | "place now has <new> by <who>" |
| Studio version | the copy Studio's version ≠ the shared Studio's | "bytes may differ; units will take the merge path" (correct, slower) |
| Assets | a unit holds `MeshContent`/`TextureContent` of kind `Opaque` or `Object`, or an asset id whose creator can't be read by the place owner | "upload it first: `gate world assets`" (section 10) |
| Packages | a unit is or holds a `PackageLink` | "a later AutoUpdate can overwrite this land" |
| Claims | a landed unit is claimed by another card | names the card |
| Scripts in units | a unit holds a `LuaSourceContainer` that the project also maps | refused at pull: "code belongs to the project" |
| Size | a unit's serialization exceeds the freeze budget | "split it" |

`behindSecs` (seconds since the copy's base version was saved, from the copy JSON) is shown with them.

## 10. Packages, meshes and assets made in copies

**Packages are carried, never used to deliver.**
- A plugin can't create or re-point a `PackageLink` (not creatable; `PackageId` and `VersionNumber` read-only; `AutoUpdate` RobloxScriptSecurity).
- Each package version is a moderated cloud asset under one account, outside git and outside the compare-and-swap. Auto-updates also break place version-history rollback.
- So a unit that is or holds a package lands its bytes like anything else, with a warning. Whether a `PackageLink` even survives `DeserializeInstancesAsync` is spike W-S7: Terrain, also not creatable, did.
- Packages remain the right tool for shared parts reused **across places**. That is a person's choice, made in Studio.
- The skill forbids publishing a package from a copy.

**Meshes and images made in a copy** (`EditableMesh`, `EditableImage`, generated content):
- Tested: an `EditableMesh` MeshPart comes back with `MeshContent = None`; an opaque `CreateDataModelContentAsync` one survives only as a 57-byte handle, which almost certainly doesn't resolve in another Studio.
- So `gate world assets` uploads them first, in the copy, with `AssetService:CreateAssetAsync(..., Enum.AssetType.Mesh | Image)`. gate's plugin is a locally loaded plugin, so this runs without a prompt. It then swaps the content to `Content.fromAssetId(id)` (`CreateMeshPartAsync` for meshes) and records `assets.json`.
- **Ownership across people:** uploads default to the signed-in Studio user. On a group-owned experience, gate passes the group as creator (the `CreatorId`/`CreatorType` request fields; checked in W9), so everyone's place can load the asset (EditableMesh and asset loading need assets owned by, or shared with, the game owner). When the place's owner isn't the uploader and the asset can't be read as the owner, the land warns.
- Land refuses (warns, with `--force` the person's yes) units with `Opaque`/`Object` content left.

**Unions:** a union's look depends on its cloud CSG `AssetId` and child data. Cross-place pastes are known to lose them. The copy and the shared place are the same experience and owner, so this probably works, but it is unproven: spike W-S3. Until it's proven, unions land through `insert`/`replace` (bytes verbatim) and `status` marks them `unproven`.

**Creator Store inserts** keep the skill's rule: insert into a scratch folder, count scripts and remotes, destroy assets that carry code. Now this happens in the copy, so a bad asset never reaches the shared place.

## 11. What stays live-only

- **People editing in Studio.** People keep building directly in the shared place, and that is fine: their edits are what the merge path merges with. `gate world pull --from shared` turns them into git when someone wants them owned. The world mirror (build step W9) commits unit changes to `studio/<placeId>` like scripts.
- **Anything not in a unit.** gate never writes outside declared units, services.json properties and owned terrain boxes.
- Non-scriptable service properties and Game Settings.
- Saving and publishing the place, version-history restores, package publishing and updates, game passes and products (Open Cloud).
- DataStore and MemoryStore data. Copies have `PlaceId 0` (place-copies Q2).
- Quick hot-fixes that someone decides to make live. They show up as `live-changed`, so the next land merges with them.

## 12. The skill rules this replaces, and what remains

| `roblox-shared-studio` rule | With `gate world` |
|---|---|
| 1. One Studio session, ever; use the shared Studio's `studio_id` | Agents never drive the shared Studio. They use their copy's `gate-<card>` row. The shared Studio is touched only by the Gate plugin during lands. |
| 2. Claim before you touch (Coord, all-or-nothing, `want`, `claimAvailable`, sweeps one sub-tree at a time) | Soft `gate world claim` that warns and never refuses. Sweep cards declare many units and land them. Merges and refusals replace the hard claim. |
| Shared parent folders: find-or-create in one call, never delete | Land creates parents as `GateFolder` (existing `dir` op) and deletes them only when empty and gate-made. |
| 3. Shared files claimed briefly, add-only, `multi_edit`, `Coord.fresh` | Already git files under the copies design. World equivalents (a shared walkway) are units that merge per property. |
| Property edits claim-change-release in one `execute_luau` | Gone: edits happen in the copy; the land's ops are the compare-and-swap. |
| 4-5. Playtest lock, queue, edit windows, edit gap, max hold | Gone (place-copies section 8 already drops them). |
| 6. Short Studio scripts, `task.wait()` chunks, no undo or ChangeHistory, never rebuild outside your claim, never run shared generators | Still true **in the copy** for freezing and undo hygiene. "Outside your claim" becomes "outside your units", which `pull` and land enforce. Shared generators run only in copies, and their output lands as units. |
| 7. Lint your territory, building rules (Neon, overlaps, flush, grounding, size, no X-grass, cover spacing, American theme), previewing templates | All stay, now run in the copy. Previews happen in the copy, so the "1,000 studs out, destroy in the same call" dance goes away. |
| 8. Assets and images | Stays, in the copy, plus `gate world assets` for uploads. |
| 9. Don't save the place | Stays for the shared place. Copies are never saved to the cloud. |
| 10. Finishing: no commit for Studio work | Gone: world is a commit, the hand-in carries the textconv diff. |

**What remains of Coord:**
- Coord itself (`ServerStorage.AgentTools.Coord`) remains for live-only work: an agent asked to hot-fix live under a person's yes, and places not yet using `gate world`. The mirror keeps reading its claims.
- It is retired per place once every card on it lands world through gate.
- The gate skill (place-copies section 8) gets a "World" section with 4.3, 5.5 and 4.5.

## 13. Evidence (read-only spikes, Test Gate, Studio 0.749.0.7491426)

Every test built instances in memory and never parented them. Live Terrain still had 0 cells afterwards, and nothing was saved and no playtest was started.

**Serialization**
- Byte-exact round trip (5,490 bytes). Deterministic, identity-free (twice, and a `Clone()`, byte-equal). Attributes sorted.
- 8 attribute types round trip, including a string containing `\0`, CFrame, NumberSequence, Font and Rect.
- Tags are kept, as SharedString `0x1c`.
- CRLF `Source` survives byte-equal.
- In-tree refs (ObjectValue, `PrimaryPart`, WeldConstraint) are re-pointed. Out-of-tree refs come back nil. A `Weld` to an outside part is dropped. `Archivable = false` is dropped.
- Services can't be serialized; `workspace.Terrain` can (3.5 KB, `SmoothGrid`, `MaterialColors`, `VoxelGridAssetContentMap`).
- Deserializing Terrain gives a second, unparented Terrain. A voxel round trip of Terrain through a buffer showed 0 differences over 96 solid voxels. `CopyRegion` → serialize → deserialize → `PasteRegion` works.
- MeshPart keeps `MeshId`. `EditableMesh` content is lost. Opaque content stays a 57-byte handle.
- Union untestable read-only.
- Test Gate's whole Workspace: 11 KB in 3.1 ms. Its 6 `World` children: 27.5 ms.

**Identity**
- `UniqueId` is present and stable across versions 18→19 for all 355 instances, but a plugin can't read it and the buffer leaves it out.
- `HistoryId` is zero. `GetDebugId` is per session.

**Team Create**
- No documented instance merge. Last writer wins. Reconnects take the server's side.
- `NetworkClient` present, data ping 37 ms.
- `Players:GetPlayers()` lists collaborators in Edit.
- `GetServerTimeNow()` works in Edit and was 4.3 s off `os.time()`.

**Elsewhere**
- Rojo 7.6+ delivers MeshParts and Unions with `DeserializeInstancesAsync` (its plugin calls `/api/serialize`). It matches instances by name + class and has no instance merge. Its two-way sync is "very broken".
- `RequestAsync` bodies take binary.

## 14. Build steps, in order

Each step is a mergeable PR with `cargo test`, `cargo clippy --all-targets` and `luau-compile` on the plugin. Tests drive fake plugins over HTTP on 127.0.0.1 and never start a real Studio, as today. The steps marked "live" are each one spike session in Test Gate or a copy.

| # | Build | Proves |
|---|---|---|
| W0 | Spikes W-S1…W-S4 (section 15). They decide the hash and apply rules | parented re-serialization is stable; ops keep bytes predictable |
| W1 | **Shared record (section 8, Layers 1-3) for code.** `GateLanded_<repoId>`, `GateLanding` lease, `GateLand` per script, `swapBlocker` allows `GateLand`, `gate status` shows them, `--force-with-lease` ref push when a remote is set | two PCs (two fake plugins sharing one attribute store with a replication delay) landing at once: one aborts, nothing reverts; a land from a repo missing the recorded sha is refused |
| W2 | `world/` layout, `units.json`, `gate world add/pull` from a copy, `textconv` diff driver, rbx_binary read-only diff (GateId-keyed), duplicate-id strip in the plugin | a unit built in a copy becomes a commit whose `git diff` reads in words; bytes in git equal what Studio wrote |
| W3 | `gate world push` into copies, using the op engine (`setProp`, `setAttr`, `tags`, `insert`, `replace`, `delete`, `move`) with per-op compare-and-swap; value encoders per type from the reflection database | a copy made from main plus `world push` serializes to the committed blob (byte-equal), so pushes after it plan as no-ops |
| W4 | `gate land` world: stamps `U_*`, fast path, merge path, refusals per instance/property, refs sidecar and re-pointing, inbound-ref scan, `--atomic`, `--replace`, `--take-ours`; `gate world adopt --shared` | live edited by "a person" (fake plugin) on another property lands merged; the same property refuses with three values; a cross-unit Weld survives; a delete of a live-edited instance refuses |
| W5 | `gate world merge` in the copy Studio; `gate world claim/release`; staleness warnings (section 9) | two branches moving different parts of one unit merge without a person; a same-property clash lists both values |
| W6 | Services: `services.json`, `S_*` stamps, `setProp` on services; Lighting children as units | `ClockTime` lands; a person's live `Brightness` change is untouched; a live `ClockTime` change refuses |
| W7 | Terrain boxes, whole-box: `CopyRegion` capture, channel hash, `PasteRegion` when live == base, slot check | a carved tunnel built in a copy lands; a box someone painted live meanwhile refuses with its bounds |
| W8 | Terrain voxel three-way (`WriteVoxelChannels` of ours-changed, live-unchanged voxels) | a road built in a copy and grass painted live in the same box both survive |
| W9 | World mirror: unit changes in the shared place committed to `studio/<placeId>` as rbxm (quiet-time debounce, serialization off the hot path); `gate world assets` uploads with group creator | a person's live building edit shows as a mirror commit with a readable diff; a copy-made mesh lands and loads on another account's Studio |
| W10 | Skill: "World" section in the gate skill; Coord retired per place | an agent on a fresh card builds, tests and lands a building and a terrain patch from the skill alone, while a person edits beside it in the shared Studio and nothing of theirs is lost |

W1 doesn't depend on the rest and closes the existing cross-PC hole for code first. W6 and W7 can run beside W4/W5.

## 15. Spikes with exact Test Gate experiments

"Read-only" means: `execute_luau` in Test Gate's Edit DataModel, instances built unparented (or under `nil`), nothing saved, no play. "Copy" means a hidden copy Studio of Test Gate (after S3). The spikes that write into the shared place need Stephen's yes, and are marked.

**W-S1. Does a unit re-serialize identically once parented, and in another Studio?** It decides whether stamps can be blob ids. (copy)

1. In a copy: build a Model of 50 Parts, a WeldConstraint, a SurfaceGui, attributes and tags.
2. `b1 = SerializeInstancesAsync({m})`. Parent it under Workspace and `task.wait(1)`, then `b2`.
3. Move a part and move it back, then `b3`.
4. Deserialize `b1` in a **second** copy Studio, parent it, `b4`.
5. Pass: `b1 == b2 == b3 == b4`. If parenting changes bytes (physics sleeping, `WorldPivot`, assembly data), record which property chunks differ (rbx_binary diff), and either exclude those from the hash or hash `ser` of an unparented `Clone()`.
6. Also run the read-only check now and after Stephen's next Studio update: `sha256(SerializeInstancesAsync({w}))` for each `Workspace.World` child.

**W-S2. Can the plugin apply per-property ops and predict the result bytes?** (copy)

1. From one base unit, apply ops in Luau (`CFrame`, `Color`, `Material`, an attribute, a tag, a new child via Deserialize, a delete).
2. Serialize, and compare with a unit built by applying the same edits in another copy.
3. Pass: byte-equal. Fail modes to record: float re-encoding (`CFrame` from 12 numbers vs Studio's rotation ids), attribute order (sorted, so fine), child order (Deserialize appends last: check that serialization orders children by insertion, and whether `move` needs to keep sibling order).

**W-S3. Unions, MeshParts, SurfaceAppearance across copy → copy.** (copy)

1. In copy A: `UnionAsync` two parts (needs a parented DataModel), add a toolbox MeshPart with `SurfaceAppearance`, serialize.
2. In copy B: deserialize and parent. Screenshot both, compare `Size`, `MeshId` and `UsePartColor`, then serialize again.
3. Pass: visible and byte-equal. Then repeat B as the shared place (with Stephen's yes, into `Workspace.GateSpike`, deleted after) to prove copy → shared.

**W-S4. Terrain box determinism and hash.** (read-only, then copy)

1. Read-only: on an unparented Terrain (deserialized from `SerializeInstancesAsync({workspace.Terrain})`), `FillBlock` a 128-stud box, `CopyRegion` twice and serialize both: equal?
2. `ReadVoxelChannels(box, 4, {SolidMaterialIndex, SolidOccupancy, LiquidOccupancy})` packed into a buffer, twice: equal? Time it for a full 128³ box.
3. In a copy: `SetMaterialSlot(5, ...)`, paint with slot 5, round trip a box into a second copy with different slots, and check the slot comparison catches it.

**W-S5. Team Create behaviour with two accounts.** (writes; needs Stephen's yes and a second account, e.g. Brennen's or a test account on the second PC)

1. **Replication delay:** PC A sets `ServerStorage.GateSpike = nonce`. PC B's `GetAttributeChangedSignal` handler records `GetServerTimeNow()`. 20 samples idle, 20 while A applies 300 `setProp` ops.
2. **Last-writer-wins:** both set the same attribute in the same frame (scheduled at an agreed server time), and both read it after 2 s. Pass: they agree. Sets the settle wait in Layer 2.
3. **Live edit vs land:** B drags a part of a unit while A lands ops on other properties of it. Pass: both edits kept, and A's re-serialization stamp matches.
4. Delete the attributes and parts afterwards.

**W-S6. Freeze and size on a real map.** (read-only)

1. On the biggest place gate serves (Extraction BR or the warehouse), `SerializeInstancesAsync` per top-level Workspace child, timing each with `os.clock()` and sampling Studio's private bytes.
2. Sets the warn thresholds in 3.2 and the chunking of land ops.

**W-S7. PackageLink inside a buffer.** (read-only, needs a package)

1. `InsertService:LoadAssetAsync(<a package Stephen owns>)`, kept unparented.
2. Serialize it, deserialize it, and read the `PackageLink` child's `PackageId` and `VersionNumber`.
3. Pass/fail decides whether packaged units land with their link or as plain models.

**W-S8. Binary over HTTP.** (Gate plugin, which already has HTTP permission, against a test route of a dev serve on 127.0.0.1)

1. Post a buffer holding all 256 byte values via `RequestAsync` with `buffer.tostring`, and echo it back.
2. Pass: equal both ways. Then the chunked upload of a 10 MB unit.

**W-S9. Inbound reference scan cost.** (read-only)

1. Build the list of reference-typed properties from the reflection database.
2. Scan `game:GetDescendants()` for refs into one Model, and time it on the W-S6 place.
3. Decides whether the scan runs per land or from an index the plugin keeps updated with `DescendantAdded`/`Changed`.

## 16. Open questions for Stephen

1. **Undo for lands.** Should a land be one ChangeHistory recording in the shared Studio, so Ctrl+Z there undoes it as one step? Today the skill bans recordings for agents, because undo history is shared. Recommendation: no recording. Undo is `git revert` + land, and the record keeps `prev`.
2. **GateId clutter.** Every instance in a unit gets a `GateId` attribute that people see in Properties. (a) As designed. (b) Only where siblings share name and class (renames then refuse). Recommendation: (a), and revisit after a real map.
3. **People's live edits to owned units.** (a) As designed: merged at the next land, and pulled into git only when someone runs `pull --from shared`. (b) The world mirror (W9) opens a Hearth card when a person edits an owned unit. Recommendation: (a), and (b) once W9 exists.
4. **Who uploads copy-made assets** on a group place: the agent's Studio user (Stephen) with the group as creator, or a group Open Cloud key. Recommendation: group as creator through the plugin. Group API keys can't download places, but they can create assets.

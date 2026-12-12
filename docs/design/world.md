# Design: world edits built in copies and landed (`gate world`)

Status: design, with W1 built (14) and the W0 spikes run live in copies on 2026-12-04 (results in 13, decisions folded into 3-6 and 17). Critiqued 2026-12-04 (stamps now name a base that is always in git, one three-way path, ids given out only at pull and land, terrain voxels in git, cost and waiting spelled out, spikes W-S10/W-S11 added). It builds on `docs/design/place-copies.md`: copies (steps 1-3), `gate land` (step 5) and the live overlay (step 7). This document replaces that doc's section 7 ("What stays in the shared place") and its step 9 (`gate models push`). The evidence comes from three read-only spikes in Test Gate (Studio 0.749.0.7491426, Edit mode, nothing parented, saved or played), summed up in section 13.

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
| **Code-owned values** | attributes and properties on scripts the project delivers, and `$properties` in the project file | stays with `gate push`/`gate land` code delivery, not world (built in protocol 8: `docs/design/models.md`) |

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
- **Duplicated ids.** `Clone()`, Ctrl+D and copy-paste copy attributes, and a person's Studio may not run the Gate plugin (no gate, button off, old version). So duplicates are resolved **where they are used**, not by a watcher that has to be running everywhere:
  - At pull (copy) and at land (shared), the plugin lists every `GateId` held by more than one instance. The holder is the one whose parent `GateId` and `Name` match base's record of that id; the others count as new instances without an id (next bullet). If that still leaves more than one candidate, only those instances are refused, by path, and `gate world status` names them.
  - The plugin may also strip a duplicate's id on `DescendantAdded` as a nicety (fewer refusals); nothing depends on it.
  - Cut + paste (Ctrl+X, Ctrl+V) and undoing a delete bring the id back with no other holder, so identity follows the object. That is the wanted result.
- **New instances and their ids.** Ids are given out in only two places, so two plugins never race to name the same instance:
  - **In the copy, at `pull`.** Before serializing, serve sends the copy's plugin the ids to set. An instance without a `GateId` first **inherits** an id from base by **ordinal**: under the same parent `GateId`, the k-th child with a given `Name` + `ClassName` (in `GetChildren()` order) takes the id of base's k-th child with that `Name` + `ClassName`, unless a live instance in the copy already holds that id; past the end of base's list it gets a fresh random id. Parents are done before children, so a rebuilt subtree inherits all the way down. (W-S1 step 8: "exactly one base match" inherited 1 of 54 instances of a rebuilt 50-part model, because same-named siblings are normal and a fresh parent id cuts off every child below it; the ordinal rule inherited 54 of 54 and the result serialized byte-equal to base. `GetChildren()` order is creation order, which a builder script repeats.) Inheriting is what keeps builder scripts usable: a script that destroys and rebuilds a model every run would otherwise turn every land into "delete everything, insert everything", which refuses on any live edit and breaks inbound refs.
  - **In the shared place, only during a land**, by the landing plugin (it holds the lease, section 8). Instances people add by hand stay without an id until then.
  - **Pairing at land:** an instance new in ours and an instance new in live (no id, or a stripped duplicate) under the same parent `GateId` with the same `Name` and `ClassName`, unique on both sides, are taken as **the same instance added twice** (a person's part that the agent's copy picked up from the autosave, say). Equal properties merge; differing ones conflict with no base. The land then sets ours' id on the live one. Without this rule, a person's hand-added part that reached a copy would be inserted a second time.
- **The conflict unit is one property (or one attribute, or the tag set) of one instance.** Two people moving different parts of one building both land. Two people setting the same part's colour to different values conflict on that one part.
- **Refusals are found before anything is written.** A land plans every unit first (serialize live, diff, decide), then writes. By default any planned refusal refuses the whole land before a single write, so the shared place never holds a combination nobody tested (a door frame without its hinge, code that looks for a part that didn't land). `--partial` lands everything that didn't clash and reports the rest. Only a compare-and-swap that fails *during* the writes (someone edited in the gap between plan and write) can still leave a unit partly landed; the report says which, and the next land finishes it. (Open question 5.)
- **Granularity guidance** (warnings, not rules):
  - A unit is the smallest thing one card owns: a building, a zone folder, one screen, one template.
  - A map is many units, never one.
  - `gate world add` warns above 5,000 instances or 4 MB of rbxm. Those are the S4/W-S6 numbers to set (section 15), because serializing a unit freezes the shared Studio for the land.

### 3.3 Where the stamps live

**As built (W1-W4): a land's stamps live in the landed record, not in attributes of their own.** A unit's stamp is `record.world.units.<unitId>` = `{path, blob, fp, sha, refs}` inside the repo's `ServerStorage.GateLanded_<repoId>` (`world::land::Stamp`, `stamps_of`), written in the land's one record compare-and-swap together with the code's `sha`, so code and world move together and every PC reads one value. `blob` is this section's `base`, `fp` its `live`, and `repo` is implicit (one record per repoId). Record jobs touch only `GateLanded_*`, `GateLandLease_*` and `GateMinGate`. No `U_*`, `T_*`, `S_*` or `C_*` attribute exists, and the real place has no `ServerStorage.GateWorld`. A `GateWorld` folder exists **only in copies**, where its one attribute `Stamps` = JSON `{unit: fp}` tells `gate world status` which edits were made in the copy since the last pull or push. Terrain boxes (W7) and service properties (W6) are not built; their stamps would go into the record beside `world.units`, not into `T_*`/`S_*` attributes. The `U_*`/`T_*`/`S_*`/`C_*` names below are the first design, kept so later sections read; each such mention means the record stamp (or, for `C_*`, a claim store that does not exist yet, 4.5).

Stamps must not sit inside the bytes they hash. So the hash of a unit is **not** an attribute on its root:

- (First design, not built: the record replaced it, see above.) `ServerStorage.GateWorld` is a `Configuration` that gate creates (marked `GateFolder`). It carries one attribute per unit, `U_<unitId>` = JSON `{"base": <blob>, "sha": <landedSha>, "repo": <repoId>, "live": <hash>}`:
  - `base` is the git blob id of `units/<id>.rbxm` at `sha`: the file the last land delivered. It is always in git (in `sha`), so any PC with the commit can use it as the merge base.
  - `sha` is the commit that land came from; `repo` is the repo it came from (section 8, Layer 3).
  - `live` is the hash of the unit's serialization **right after** that land. It differs from `base` whenever the land merged with live edits (a person's change on another property, kept): those bytes exist nowhere in git, which is why the base is the file that landed, not what live became.
- Terrain boxes and service properties get stamps too (`T_<box>`, section 6; `S_<Service>`, section 7), with `sha` and `repo` as here. As built (R4) the box stamps are in the landed record beside `world.units`: `world.terrain.boxes.<x_y_z>` and `world.terrain.slots` (section 6). Service properties have none.
- **Hashes** are sha256 over the rbxm with every chunk decompressed (payloads verbatim, chunk order kept), not over the bytes as packed. That way a change of compressor or compression level in a Studio update doesn't count as a change. (Studio 0.749 packs every chunk with LZ4, not zstd, W-S1.)
- **Serialize parented and settled** (W-S1, W-S3). The first parenting of a freshly built unit changes its bytes once (a `WeldConstraint` gets its `CFrame0` and `State`, and its unanchored part's rotation moves by one float32 ulp); from then on the parented form is a fixed point: deserialize it in another Studio, parent it, and it serializes to the same bytes. A `SurfaceAppearance` fills `TexturePackContent` (an engine-made `rbxassetid`) a moment after it is created. So `pull` and every hash serialize units where they live (parented), and serialize twice, taking the bytes once two consecutive ones agree. `TexturePackContent` is engine-derived: the diff never plans an op for it (it isn't settable), it only stays in the hash.
- **What counts as a change** (W-S1 step 3). Moving one part away and back with `CFrame +=` gives the same bytes; `Model:PivotTo` away and back does not (most parts' `CFrame` and the model's `WorldPivotData` drift by float32 ulps). The diff compares stored values exactly, so such a round trip is a real (tiny) `CFrame` change on those parts. No tolerance in v1 between git's files: a tolerance would turn a false "changed" (safe) into a false "unchanged" (unsafe). **Since 1.3.7, one narrow tolerance on the live side only** (`tree::same_value_settled`): in a land's merge, every compare against what the shared place holds (base against live, main against live, a replace's or delete's look for live edits, the merge's read-back after the settle), a whole-unit land's read-back (`changedDuringLand`: a restored joint can settle its part a hair away too) and its "already there" check of a unit with no stamp (`Tree::same_content_settled`), and the plugin's check of an assembly op's `expect` (in a land, and in a copy push, which writes through the same check) take an assembly `CFrame` (`CFrame`, `C0`, `C1`, `PivotOffset`, `WorldPivotData`/`WorldPivot`, a `WeldConstraint`'s `CFrame0`/`CFrame1`) within 1e-3 studs per position component and 1e-5 per rotation-matrix entry as the same value. Why: Studio moves such values by itself, `PivotTo`'s float32 ulps (W-S1) and (12-10, live-121) the re-solve of an unanchored welded part when a land toggled its `WeldConstraint` off and on (up to ~2.5e-4 studs). Exact, that noise read as a person's edit: the land's read-back called it `contended` (old stamp kept), later lands `kept` it, and once main moved that part it became a three-value clash. Still exact: base against main (a deliberate small edit in main lands: when live is as base left it, main's value is written even if it is within the tolerance of live's), diffs and copy plans (`diff.rs`; a copy push's write check is the plugin's, so tolerant as above), `--replace`'s already-there check, attributes, every other property, and every hash and fingerprint. Accepted cost: a person's live edit under 1e-3 studs (or a rotation under 1e-5) to a part a land moves at the same time is overwritten without a clash.
- **"Untouched" test:** the shared plugin serializes the unit and serve hashes it. Equal to `live`: nobody touched the unit since it landed (`status` can say so without diffing). It does not decide what gets written: every land diffs base, ours and live per property (section 5), and when live equals base that simply reduces to applying base → ours.
- **Hash drift** is safe in one direction only, so the hash covers the full serialization rather than a hand-picked property list:
  - A false "changed" (a Studio update re-encodes bytes; floating-point jitter) only means the per-property diff runs and finds nothing.
  - A false "unchanged" would clobber someone's edit silently. Hashing everything rules it out.

## 4. How an agent builds world in a copy and lands it

### 4.1 Files in git

```
world/
  units.json                 # [{id, path, class, note?}] declared units, path = where it lives in the place
  units/<unitId>.rbxm        # SerializeInstancesAsync({root}) from the copy, bytes exactly as Studio wrote them
  services.json              # {"Lighting": {"ClockTime": 14, ...}, ...} only properties the repo owns
  terrain/slots.json         # material slots 2-63: (material, variantName, color) per slot (section 6)
  terrain/<x>_<y>_<z>.rbxm   # one TerrainRegion per 128-stud box the repo owns (section 6)
  terrain/<x>_<y>_<z>.vox    # that box's voxel channels, packed (section 6): the three-way's input
  assets.json                # meshes/images uploaded for this repo: {localName: assetId, owner}
```

**Why rbxm and not rbxmx or JSON:**
- Only the engine writes a faithful snapshot. Unions, MeshParts, `AttributesSerialize`, `SerializedOverrides`, `PhysicsData` and `ModelMeshData` are properties a plugin can't read but the rbxm carries.
- rbx_dom round trips lose data (S2: `VoxelGridAssetContentMap` dropped, `Tags` rewritten, CFrames re-encoded).
- So gate keeps the bytes Studio wrote and **never writes an rbxm from Rust**. Rust only reads them (to diff) and moves them.
- **Reading for the diff is not rbx_binary's decoded tree alone.** rbx_binary skips property types it doesn't know (S2: `0x23` vanished silently), and a property the diff can't see is a property whose live edit a `replace` would overwrite unseen. The diff walks the `PROP` chunks itself, as `rbxl.rs` already does, decodes the types it knows into per-instance values, and for a type it doesn't know compares the whole chunk: if that chunk differs between two trees, every instance of that class in the unit counts as changed on that property. Such a property can only be delivered by `replace`, which then requires live == base for it.
- **Git growth.** Decided by W-S1 step 7: units stay **as Studio packed them**. Studio packs chunks with LZ4, which is local, so git deltas one version against the next well: in a 3,000-part unit (24,369 bytes as Studio wrote it) one moved part was a 46-byte git delta and one recoloured part 24 bytes. Studio does read chunks stored uncompressed (and re-serializes them to its own packed bytes exactly), but unpacked the same unit is 983,096 bytes in the worktree and its git object 14.4 KB against 5.5 KB packed, for deltas of 89 and 72 bytes: no gain, 40x the checkout. The hash stays over unpacked chunks (3.3).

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
| `gate world adopt <unitId> --shared` | Stamp `GateUnit`/`GateId` onto an instance that already exists in the **shared** place (built by hand before gate). It is one plugin job, compare-and-swap on the unit's serialized hash, and writes only attributes and a tag (in `task.wait()` chunks: a big map is thousands of attribute writes that Team Create replicates to everyone). It then serializes the adopted unit, commits `units/<id>.rbxm` and `units.json` on the current branch, and stamps it in the landed record (`record.world.units.<id>`) with that commit, so the unit has a base in git from its first moment (an adopt that left no file would leave every later land without a base). Copies made before the adopt lack the ids; `pull`'s path inheritance (3.2) gives their instances the adopted ids, and `gate copy refresh --paths` (place-copies step 9) brings them in properly. Warns that it adds attributes to someone else's instances. |
| `gate world pull [unitId...] [--from copy\|shared]` | Serialize units from the copy (default) or the shared place, write `units/<id>.rbxm`, `services.json` and terrain boxes into the worktree. `--from shared` is how a person's live Studio edits get into git. |
| `gate world push [unitId...]` | Make the copy match the worktree's files: deliver units, services and terrain into the copy with the same op engine as a land. Used after `git merge main` and by `gate copy new` (first push on connect also pushes world). |
| `gate world status [--shared]` | Per unit: copy vs worktree file vs landed stamp vs live. States: `clean`, `edited-in-copy` (pull it), `ahead` (landable), `live-changed` (lands through merge), `conflict` (would be refused, with the instances and properties), `missing-live`, `duplicate-ids`, `claimed-by <card>`. |
| `gate world claim <unitId...>` / `release` | Soft claim (section 4.5). Warns on overlap and never refuses. |
| `gate world merge <unitId>` | Resolve a git conflict on a unit file inside the copy's Studio (4.4). |
| `gate land` | Lands code **and** world from `main`'s tip in one land (section 8). `--world-only` and `--code-only` narrow it. By default a planned refusal anywhere refuses the whole land before anything is written (3.2); `--partial` lands what didn't clash. `--dry-run` shows the plan. |
| `gate world textconv <file>` | Diff driver (above). |

### 4.3 The agent workflow

This extends place-copies section 5.

1. **Branch and copy:** `git worktree add`, `gate copy new --id <card>`, then `gate studio up <card> --wait` (there is no `--up`). The copy holds the latest Team Create save plus the live overlay, and the worktree's world files are pushed into it on connect.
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

Clashes on one property are listed. The agent picks a side per property (`--ours`/`--theirs`, or `--take <GateId>.<prop>=theirs`) or rebuilds that bit with its builder script.

**Built (W5-merge, src/world/gitmerge.rs; tested with fakes, not yet run live):** as above, in the worktree's own copy (decision D1 (a)), refusing a copy with unpulled edits of the unit; clashes refuse until named (D2 (a)). Base, ours and theirs compare exactly (`merge::merge_exact`): no settle tolerance between git files. Steps 3 and 4 run as two copy apply jobs (ours whole when the copy doesn't hold it, then theirs' ops), then a pull and `git add`; no protocol change. Sidecars come from the merge base, `HEAD` and `MERGE_HEAD`. Contract: docs/agents.md "Unit file conflicts".

### 4.5 Claims become soft

Claims no longer protect anything. The compare-and-swap on every property does that. They exist to save wasted work:

- `gate world claim` writes `ServerStorage.GateWorld` attribute `C_<unitId>` = `{card, who, pc, at}` through the **shared** plugin. (Not built, and no longer fits: the real place has no `GateWorld`, unit stamps live in the landed record (3.3), and record jobs may touch only `GateLanded_*`, `GateLandLease_*` and `GateMinGate`. A claim store needs a place of its own and widens that rule; the only claims gate reads today are Coord's `ServerStorage.AgentTools.Claims`, by the mirror.) Coord claims stay readable too, and the mirror's `Claimed-By:` lines take both.
- A claim on a unit someone else claimed **warns** ("held by boxes#7 since <time>; landing may conflict") and records both.
- A land of a unit claimed by another card warns. Hearth cards can see claims through `gate status`.
- Claims expire after 24 h of no pull or land by their holder. This is a staleness hint, not a lease.

## 5. Concurrent edits in the shared place: detect, merge, refuse

### 5.1 The three trees

For each unit a land touches:

- **base** = the blob named by the live stamp's `base` (git has it: it is `units/<id>.rbxm` in the stamp's `sha`; serve runs `git fetch` on the configured remotes when the sha is missing, and refuses the unit when it still can't find it);
- **ours** = `units/<id>.rbxm` at `main`'s tip;
- **live** = the shared plugin's `SerializeInstancesAsync({root})`, uploaded to serve in 1 MB chunks (existing `CHUNK_BYTES`).

Serve reads all three with rbx_binary **only to diff**. It never writes them back.

### 5.2 Paths

There is one path: the per-property three-way below. When live's bytes equal base's it reduces to "apply base → ours" (what earlier drafts called the fast path); nothing about safety depends on telling the two apart.

| live vs base | ours vs base | Result |
|---|---|---|
| equal | equal | nothing to do |
| any | changed | per property (table below); each op's compare-and-swap expects the live value the plan read |
| changed | equal | nothing to land; `status` says `live-changed` and suggests `gate world pull --from shared` |
| unit missing live (stamp present) | any | refuse: "deleted in Studio since it landed"; never resurrect |
| unit present live | unit removed from `units.json` | delete the live root only when live equals base for the whole unit; else refuse ("removed in git, edited live since") |
| no stamp (first land of a new unit) | | insert: deserialize ours under its parent (parents find-or-created as `GateFolder`s); stamp |
| no stamp, but an instance with that path exists and has no `GateUnit` | | refuse: "something unmanaged is there; `gate world adopt --shared` it first" |
| no stamp, but another unit's root is at that path or above or below it | | refuse: "the place already has unit <id> there" (two branches declared overlapping units; fix `units.json`) |
| stamp from another repo (`repo` differs) and its `sha` isn't fetchable | any | refuse the unit (section 8, Layer 3) |

Per (GateId, property), attribute and tag set:

| ours vs base | live vs base | Result |
|---|---|---|
| changed P | unchanged P | set P, with the compare-and-swap expecting the base value |
| changed P | changed P to the same value | no-op |
| changed P | changed P to a different value | **conflict:** that instance is refused (and with it the land, unless `--partial`) |
| new X | new X' paired with it (3.2) | merge their properties with no base: equal is a no-op, different is a conflict; then X' takes X's `GateId` |
| (no change) | new X in live | left alone: a person's addition is theirs |
| deleted X | X unchanged | delete, compare-and-swap on X's serialized hash |
| deleted X | X changed | refuse X |
| changed X | X deleted | refuse; never resurrect |
| new X | (live can't have it) | insert via Deserialize of X's own subtree from ours |
| moved X (new parent GateId) | X moved elsewhere | refuse X |

### 5.3 The ops the plugin applies

Each op checks and writes with no yield in between, the same way the script `put` op does. Between ops the plugin yields (`task.wait()`) every ~2 ms of work, so the shared Studio never freezes for long.

- **Ops on one assembly go together.** Setting the `CFrame` of a part that is welded (`WeldConstraint`, `Weld`, `Motor6D`) moves the parts welded to it (known engine behaviour; W-S2 confirms it in Edit). Applied one part at a time, the second part's compare-and-swap would find it already moved and fail. So the plugin groups every `CFrame`/`Position`/pivot op of one assembly into one no-yield step: check every expect first, then **set `Enabled = false` on the assembly's joints, write the joints' `C0`/`C1` and every part's `CFrame`, set `Enabled` back**, then read every written value back. As built, the joints go off before the first op of the unit and back on after the references are pointed again, and only the joints the ops can drag (see "Joints off" below). W-S2 step 3: in Edit, setting either part's `CFrame` moves the other through a `WeldConstraint`, `Weld` or `Motor6D` (also an anchored Part0, through a `WeldConstraint`), so with writes one at a time the last part written wins and drags the rest. Writing all `CFrame`s without disabling the joints gave ours' bytes in only 2 of 6 cases (joint class x anchored Part0); disable, write, enable gave them in 6 of 6. Disabling and re-enabling in the same step is not itself a change: the bytes equal ours'.
- **Scripts that live inside a unit** (ones the project doesn't map, such as a door's own Script from the toolbox) are world, but their `Source` is written with the script `put` rules: refused while the script is open in an editor, and through `ScriptEditorService` above the `.Source` limit.
- **Values the plugin compares** come from Rust as tagged JSON. Floats travel as the exact double the stored float32 widens to (Rust's shortest round-trip form of that `f64`), so `==` in Luau is exact. Quantized types are encoded as stored, not as authored: `Part.Color` is `Color3uint8` in the file, so the expect is the `/255` value Luau reads back, which is the float32 of it widened (12/255 reads back as 0.047058824449777603, not 0.047058823529411764). Attributes hold doubles and travel as the double. W-S2: every value sent this way (`%.17g` of what Luau read) and set in another Studio gave byte-equal units. `CFrame` goes as its 12 components; the file's rotation id (an id for exact axis-aligned matrices, else 9 floats) follows from the values, and `CFrame.Angles(0, math.rad(90), 0)` is not exact (a -4.37e-8 term), so it travels as 9 floats.

- `setProp {gid, prop, value, expect}`: for scriptable properties whose value the plugin can encode and compare. Values travel as tagged JSON (`{"t":"CFrame","v":[12 numbers]}`), one encoder per type in the reflection database. Floats compare exactly against the base value that live was read as, except an assembly `CFrame` (`CFrame`, `C0`, `C1`, `PivotOffset`, `WorldPivot`), in a land or a copy push alike, which passes within the settle tolerance (1.3.7, "What counts as a change").
- `setAttr {gid, name, value, expect}` and `tags {gid, add, remove, expect}`.
- `insert {parentGid | parentPath, rbxm, gid}`: `DeserializeInstancesAsync`, parent, then re-point refs (5.4).
- `replace {gid, rbxm, expectHash}`: for a difference in a property the plugin can't set (Union `MeshData`/`ChildData`, `PhysicsData`, `SerializedOverrides`, a type rbx_binary can't decode such as `0x23`). It deserializes ours' single instance, moves the live children across (the `swap` op's pattern), and destroys the old one. Allowed only when every property of that instance (known types per value, unknown types per chunk, 4.1) is equal in live and base. Rust decides that from the three trees.
- **Where `insert` and `replace` get their instance.** Rust can't cut one instance out of a unit's rbxm (it never writes rbxm). So for a unit with any `insert` or `replace`, serve sends ours' whole `units/<id>.rbxm` once; the plugin deserializes it **unparented**, takes the instance with the op's `GateId` out of that tree (for `replace`, after moving its children out of it, so only the instance itself is used) and throws the rest away. Refs inside the inserted subtree stay right because they were re-pointed inside the whole tree; refs to the rest of the unit are re-pointed by `GateId` like outbound refs (5.4).
- `delete {gid, expectHash}` and `move {gid, newParentGid, expectParentGid}`.
- **Sibling order is in the bytes** (W-S2): reparenting a child out and back moves it to the end of `GetChildren()` and changes every per-class property chunk of the unit. `insert` (Deserialize + parent) and Studio's own new instance both append last, so an insert into ours and into live lands in the same place. A `move` (or a `replace`, which recreates the instance) appends last, which differs from ours whenever ours has it elsewhere. **A land puts main's order back** (12-10, `merge::plan_order`): after the other ops, an `order` op per parent whose children would end in another order than the target. The target is three-way on the `GateId`s base, ours and live share under that parent. Live in base's order (or ours'): ours' order, and a child live has that ours doesn't keeps its place after the same sibling. Live reordered (a person): live's order, with ours' new children next to their neighbours in ours, and a `kept` note when ours reordered too. Never a clash. The op carries `children` (the target) and `expect` (what the plan predicts the plugin holds after the other ops: inserts, moves in and replaces last, moves out and deletes gone). The plugin checks `expect` against the children with those ids and works out the final order, filling the slots those ids hold. A re-parent puts a child last, so it keeps the longest start of that order already in place and moves only the rest, each out and back in. Children without a listed id stay in their slots, a `GeneratedFolder` is never moved, and a `Model`'s `PrimaryPart` that the re-parent clears is put back. **Welded unanchored parts** (12-10): out of the DataModel and back turns a joint on again, and Studio may then settle an unanchored welded part up to about 2.5e-4 studs away. The exact compares read that as a person's edit. So before it moves anything, the plugin looks at each child that would move and everything under it: an enabled joint in it, or one anywhere that joins a part in it (`GetJoints`), that holds an unanchored part at either end. If it finds one, or can't tell, it moves nothing under that parent. The op still counts as done, with `skipped` saying why, and the land warns which parent kept its order. A replaced or inserted child then stays last. Only a plugin whose read says `features: ["order"]` gets the op. With an older one, a unit whose only ops were `order` ops is refused (stamping main's file would lose main's order for good); with other ops it lands, order shows as `drift`, and the land warns which parents kept the old order. Children at the end of live that an earlier land's replace put there (`Merge::already_replaced`, nothing after them but more of those or ids base and ours don't share, and among themselves in ours' order) are left out of the three-way, so they don't read as a person's reorder. Parents whose children are the same ids in the same order in base, ours and live, and that no op touches, are skipped. Order a place drifted into before this reads as a person's reorder (base is main's old file), so a land keeps it; `gate world push` in a copy still fixes it there. A `gate world pull` from a copy whose only change is child order keeps the unit's file (state `unchanged`, sidecars saved, a warning naming the parents), and `gate world push` puts the copy back. An adopt from the shared place still writes what the place holds. The cost: a reorder made on purpose in a copy alone doesn't reach git.

After the last op of a unit the plugin serializes the unit again, and gate stamps the unit in the landed record (`record.world.units.<unit>`, 3.3) with `blob` = ours' blob, `sha` = the tip and `fp` = the fingerprint of what live now is. It also diffs that serialization against ours plus the live edits the plan kept: anything else is reported as `drift` (it doesn't fail the land; Studio re-encoding shows up here first, and child order with a plugin that takes no `order` op), and the next `status` shows what differs.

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
- **Joints that leave the unit** are reported at pull as a warning ("Weld Harbor.Crane.Hook → Dock.Post crosses units; it travels as a ref, not inside the rbxm"). Because serialization drops the `Weld` instance itself, not just the ref, the sidecar records the whole joint (class, name, parent `GateId`, `C0`, `C1`, `Enabled`, both parts), and the plugin recreates it from the sidecar after insert so it isn't lost.
- **Inbound refs** (from elsewhere in the place into the unit): `setProp` never breaks them, because the instance stays the same. `replace` and `delete` would. Before either, the shared plugin scans for inbound refs to that instance (ObjectValues, joints, `PrimaryPart`, constraints, `Attachment` users, `Beam`/`Trail` attachments, `Highlight.Adornee`, `ProximityPrompt` parents; the full list of reference-typed properties comes from the reflection database). It re-points them to the new instance in the same plugin step, and reports what it re-pointed.
- **Non-archivable instances** inside a unit are warned about at pull ("won't travel") and left alone at land.

This is the main reason the default apply is per-property in place and not "swap the whole unit": instances keep their identity, inbound refs, Team Create selection and the mirror's script ids. A whole-unit swap stays available as `gate land --replace <unit>` when someone wants exactly the copy's bytes and the live unit is unchanged since base. It refuses otherwise.

### 5.4b Cost in a big place

Serializing happens in Stephen's (or a person's) working Studio, so it is the cost that matters:

- A land serializes only the units it changes (ours ≠ base), each once before planning and once after writing. Untouched units cost nothing.
- `gate world status --shared` must not serialize every unit of a big map. The shared plugin keeps a dirty set: `game.ItemChanged` and `DescendantAdded`/`DescendantRemoving` mark the unit an instance belongs to (one ancestor walk to the nearest `GateUnit`). Status serializes only dirty units, and reports the rest as `untouched since <time> (not re-hashed)`. The dirty set is a hint for status only; a land always hashes.
- Unit size caps the freeze, so the 3.2 warning is the real tool. W-S6 sets the number on the biggest real place; until then the budget is a guess.
- The inbound-ref scan before a `replace` or `delete` walks the place unless W-S9 says an index is needed; `setProp`-only lands never scan.
- Serve's side (rbxm reading, diffing, git) is Rust on unit-sized files and isn't the bottleneck.

### 5.5 What to do about a world refusal

The refusal names the unit, the instance (path + GateId) and the property, with three values: base, ours and live.

- **Live's value is right** (a person fixed something): `gate world pull --from shared <unit>`, then merge in the branch (4.4), test, land again.
- **Ours is right:** ask the person who made the live edit. `gate land --take-ours <unit>/<gid>.<prop>` is `--force` scoped to one property, and needs the person's yes like every `--force`.
- **Both:** rebuild it in the copy from the merged state, and land again.

### 5.6 What the compare-and-swap can't catch, and what covers it

The plugin's check-then-write is atomic **in the landing Studio only**. Team Create has no server-side compare-and-swap, so two windows remain:

- **A person's edit in flight.** Someone drags part P in their Studio while the land writes P's `CFrame`: both checks passed locally, the Team Create server keeps whichever arrives last. The window is one replication delay (W-S5 measures it; data ping was 37 ms). Narrowed, not closed:
  - the landing plugin writes only properties the plan says ours changed, so the window only matters for a property both sides touch in the same fraction of a second;
  - after the writes, the plugin waits the settle time (Layer 2's) and reads every written property back. A value that isn't what it wrote means someone else's write won (or Studio itself changed it after gate's write), and the land reports `contended` with base, ours and the value now there, instead of stamping as if it had won. What it can't see is the reverse (its write won over a person's drag that hadn't replicated yet); that person sees their part jump, as with any Team Create collision today.
- **A second land from another PC.** Covered by Layers 1-3 (section 8): the lease makes it rare, and provenance makes a lost race refuse rather than revert.

**Undo in the landing Studio.** A land writes into whichever Studio runs it (Stephen's, or a person's own). W-S10 showed that Studio folds changes a plugin makes outside any ChangeHistory recording into the **most recent** undo step: after a person's recorded edit, the land's unrecorded writes are undone (and redone) together with it, so the person's next Ctrl+Z reverts their own last action **and** the land's writes since, silently. So every land (and every `gate push`/record job that writes into a place a person has open) runs inside its own recording, `TryBeginRecording("gate land <sha>")` ... `FinishRecording(Commit)`: then Ctrl+Z undoes the whole land as one named step and nothing else (tested). `TryBeginRecording` returns nil while another recording is open (a person mid-drag), so the plugin retries on the next frame and the step waits for it. Open question 1 is decided this way.

## 6. Terrain

Terrain is one instance holding a voxel grid, so it isn't instance-shaped. It lands in **boxes**: 128-stud cubes aligned to the 4-stud voxel grid. A box's id is its corner `x_y_z` in box units.

**As built (W7 in copies, 12-11; the Studio calls it rests on checked live on 1.5.0, section 13; `src/world/terrain.rs`, `src/world/terrain_cli.rs`, plugin `TerrainBoxes`, feature `terrain`, no protocol bump).** The declaration is `world/terrain/terrain.json` = `{"ranges": ["x0_y0_z0..x1_y1_z1", ...]}` (not `units.json`, which released gates parse; overlapping ranges refused, at most 1024 boxes), so a box with no file yet is declared. `slots.json` = `{"slots": [{slot, material, variant, color}]}`, the non-empty slots 2-63, colour per slot (no separate `MaterialColors`). The `.vox` layout is fixed: three planes, no header, `SolidMaterialIndex` u8, then `SolidOccupancy` and `LiquidOccupancy` as f32 little-endian, voxel `(x, y, z)` of the box at entry `x + 32*y + 1024*z` (x fastest). `ReadVoxelChannels` runs over `Region3((x,y,z)*4 studs, (x,y,z)+32 voxels)` at resolution 4, `CopyRegion` over `Region3int16(corner, corner + 31)` (max is inclusive, checked live). Pull writes only boxes whose voxels changed, and a `.rbxm` whose bytes differ from the copy's region (deterministic, W-S4). `slots.json` is merged per slot (base: the copy's `terrain:slots` stamp): a pull takes what the copy changed, keeps what the file is ahead on, and refuses a slot both changed. Push into a copy sets slots first (each `{slot, set, expect}` a compare-and-swap; D9 (a): gate writes the slots the repo has or had, never one only the copy has, nor resets one a declared box uses; a copy with no stamp gets every slot in `slots.json`, since nothing says which the repo changed, with a warning for those that held something else), stamps each slot it set even when another failed, refuses a box that uses a slot `slots.json` doesn't define, refuses a box or slot changed in the copy since its last pull or push and every box whose `.vox` uses a refused slot (unless `--force`), then per box checks its fingerprint, pastes and reads back in one step without a yield, and compares the read-back with the `.vox` byte for byte; it yields between boxes. The copy's stamps (`terrain:<box>`, `terrain:slots`) live in `GateWorld`'s `Stamps` beside the units'; a pull sets them in a second job once its files are written. `.gitattributes` gets `world/terrain/*.vox -text diff=gate-world -merge` (regions are under the `**/*.rbxm` line; `terrain.json` and `slots.json` stay plain text, merged by line: branches that each add a range or slot at the same place conflict and keep both lines). The land is in the next paragraph. `git diff` reads a `.vox` through textconv (totals, voxels per material named from `slots.json`, one line per 4-stud layer with a hash), and `pull`/`status`/`push` say the changed-voxel count and bounds in studs.

**As built (R4, 12-11: W7-land, W7-slots land side, W7-adopt; `src/world/terrain_land.rs`, `src/world/terrain_adopt.rs`, plugin `TerrainBoxes.land`/`landAll`/`landSlots`, feature `terrainLand`, no protocol bump; fakes only, nothing landed live yet).** Steps 1, 2 and 4 of "Land, per box" below; step 3 since W8 (next paragraph).

- What waits is told from git and the record alone (blobs at main's tip against the stamps), so an already-landed main still stops before Studio is asked. The plan reads boxes with a list of fingerprints gate already has (main's, the base's, air's): the `.vox` travels only when the box is none of them.
- Stamps: `world.terrain.boxes.<x_y_z>` = `{vox, rbxm, sha, live}`; `world.terrain.slots` = `{blob, sha, held}`. The base is always the blob at `sha` in git. `held` is the exception list: a slot refused under `--partial`, or whose write failed, keeps its old base (null: empty) while the rest of the table moves on; without it the next land would take a person's later change back to the old value for "nobody touched it". Patched by raw value, so a newer gate's fields stay. A stamp that doesn't read refuses, never counts as unstamped.
- No stamp: an empty box is pasted, one equal to main's is stamped, anything else refuses until adopted or `--replace` (D11 (a) + (b)). For slots no stamp means the place's non-empty slots are the place's.
- Slots (D9 (a)): as step 1 below, but per slot: a mismatch refuses only the boxes that use that slot, and only when material or variant differ (a colour alone is look, not meaning). Slots go in before the boxes, resets after them all.
- The plugin takes a shared write only with the land lease it must match (`lease` = `{name, landId}`), checked again in the same no-yield step as slots, voxels, paste and read-back. A region that doesn't read back as main's `.vox` is pasted out again. It makes no `GateWorld` and no stamps there.
- Write-ahead: one record job before the first terrain write puts `world.terrain.unsettled` = `{boxes: {id: {vox, rbxm, sha}}, slots: {n: {value, sha}}}` in the record (same lease, same compare-and-swap; the final record write builds on it) and the final one takes off what landed. A stamp alone can't tell "never written" from "written, and nobody could say so": main going back to the stamped `.vox` then looked landed. A marked box or slot is always read again; when the place holds exactly what the mark names, that is gate's own write and becomes the base (`Item.from`, `SlotPlan.moved`), so no person is blamed. A first land has no record to mark, and its boxes no stamp, so they wait anyway.
- A slot change reaches every voxel that uses the slot, so the plan (`keep_paint`) takes out a reset, or a set that changes material or variant, while live voxels this land leaves alone use it: a refused box's, or, in a box that isn't landing, voxels of that slot where main's `.vox` has none. That costs a read of every declared box (fingerprints, voxels only where they differ), only when such a slot change is planned. Resets are checked once more right before they go. What is left is paint between the read and the write: a warning (`late_looks`), since the slot job and the box jobs are separate steps.
- A slot table stamped from a commit main lacks (an adopt on a branch) blocks only what needs it: `waits` while main's `slots.json` is the one at the record's `sha`. The provenance check comes before the base is read, so a clone that can't get that commit waits too. `--replace terrain:slots` then sets main's slots but empties none.
- `landSlots` puts a slot back when the set took and read back otherwise (what a real Studio does for a missing variant, raise or take it, isn't recorded).
- An older plugin or serve refuses only the terrain and doesn't count as a clash: the land goes on and exits 2.
- Adopt needs the person's yes per range (D11; the skill's rule 9). It is the way live paint gets into git, so a stamped box can be adopted again when live isn't what the stamp says.

**As built (R5, W8, gate 1.7.0: the voxel three-way; `src/world/terrain_merge.rs` pure, `terrain_land::merge_box`, plugin `TerrainBoxes.merge`, feature `terrainMerge`, no protocol bump; fakes only, nothing landed live yet).** Step 3 below, changed by the W8 spike (section 13, D12 (a)+(b) and voxel-exact seams):
- Where W7 refused a stamped box live changed since its last land, the plan now merges it: base = the stamp's `.vox` blob, ours = main's, live = the read. Per voxel, whole voxels (a mixed voxel can be a state the engine normalises away), each normalised first (solid 1.0 with any liquid is solid 1.0 liquid 0: that is what a write leaves of Studio's solid 255/256 in water, so without it such a voxel would fail its read-back on every land): ours == base keeps live's (`kept`), live == base writes ours' (the write set, `written` once the place was written, `toWrite` on a box refused, planned, not applied or of unknown fate), ours == live does nothing, else a conflict.
- Conflicts refuse the box with count, bounds (voxels in the box and studs), the slot names both sides used there and how many are "ours empty, live only repainted" (paint over a cut, the usual case); one conflicted box refuses the whole land (the unit rule), `--partial` lands the rest. `--take-ours terrain:<box>` (the person's yes) adds the conflict voxels to the write set as ours'; live's other paint stays.
- Only the write set is written, as runs of 1 x 1 x k voxels along z (`<box>.runs` in the job's `blobs`: `[x, y, z, k]` then k voxels of `[u8, f32, f32]`), never the composed box: a whole-box write throws on one voxel of an empty slot anywhere in the box, and can drop water or round 255/256 in voxels nobody changed. A box live == base still pastes; an empty write set is stamped without a job.
- The plugin, per box in one no-yield step after fetching the runs: lease, the slots the write set uses (as the plan read them, and none empty: `GetMaterialSlot`), the live fingerprint (else `notApplied`), `CopyRegion` of the box, `WriteVoxelChannels` per run, a read-back that must be the merged box's fingerprint (computed in Rust: live with the write set's voxels normalised). A throw partway or a mismatch pastes the copy back (`notApplied`, never half written; many writes aren't one atomic write). Then the job's settle and the second read (`contended` against the merged fingerprint).
- Stamps: `vox` = ours' blob, `live` = the merged read-back, so the next land's base is main's file and the kept paint stays a live change it leaves alone (as units' `blob` against `fp`). A merge whose job never reported: a voxel live holds as the unsettled mark's `.vox` does is gate's own write and takes that as its base (`terrain_merge::with_marked`).
- Slots: a merged box's `uses` are the write set's slots; the slots of the live paint it keeps whose material differs from main's at that voxel (as `painted` counts boxes outside the plan: a voxel live only sculpted is main's slot there, so main's slot change is meant for it) hold back a reset or a repurposing set like a refused box's live voxels do, and a landed merge is read again before the late slot sets.
- An older plugin (no `terrainMerge` in the shared read's `~slots` `features`, which the CLI plans by; also in `begin`, which serve checks before it queues a merge) keeps W7's whole-box refusal, its words naming `gate plugin install`.
- Not proven: Team Create replication of many small writes, a person painting while a merge writes, and whether terrain writes join a person's undo step (section 13's list).

- **Ownership:** `world/terrain/<x>_<y>_<z>.rbxm` exists only for boxes the repo owns. `gate world add terrain:<x0>_<y0>_<z0>..<x1>_<y1>_<z1>` declares a range.
- **Capture in the copy:** `pull` runs, per declared box, `Terrain:CopyRegion(box)` → `SerializeInstancesAsync({region})` into `terrain/<box>.rbxm`, **and** `ReadVoxelChannels(box, 4, {"SolidMaterialIndex", "SolidOccupancy", "LiquidOccupancy"})` packed into a buffer in a fixed order (material index as one byte, occupancies as the float32 the engine returns) into `terrain/<box>.vox`. Rust reads `.vox` directly, so the three-way needs no Studio to decode base and ours. Tested: a 16×4×4-cell region is 742 bytes as rbxm; a full box's `.vox` is 32,768 × 9 bytes before git's own compression. `pull` writes only boxes whose `.vox` hash changed since the worktree's file, so a big terrain isn't re-captured whole.
- **Live hash:** the shared plugin packs the same channels the same way and posts them; serve hashes them. `SolidMaterialIndex`, not `SolidMaterial`, because only it keeps slots 2-63 (the Terrain reference documents this channel with `SetMaterialSlot`). The stamp `T_<box>` = `{"base": <.vox blob>, "sha", "repo", "live"}` like a unit's (as built: in the landed record, above). `CopyRegion` bytes aren't the hash, because their determinism isn't proven (spike W-S4).
- **Land, per box:**
  1. Compare material slots and material colours first (`terrain/slots.json` vs live `GetMaterialSlot(2..63)`, which returns `(material, variantName, color)` per slot; `SetMaterialSlot(slot, material, variantName, color)` takes all four, the variant `""` for none and resolvable only in a parented Terrain; `ResetMaterialSlot` empties a slot. Slots 2-22 are filled by default, 23-63 empty. `slots.json` holds all three per slot, so the material colours live there, per slot, with nothing in a separate `MaterialColors` entry. `Terrain.MaterialColors` is not scriptable, so gate uses the slot getters and setters). W-S4: a `TerrainRegion` carries slot **indices** only, and `PasteRegion` writes an index into a Terrain whose slot is different or **empty** without any error (`WriteVoxelChannels` refuses an empty slot); slot 5 repurposed in one copy painted as Brick in the other. So this check is what keeps a paste honest. The `SolidMaterial` channel does not follow repurposed slots (index 5 set to Ground read back as Brick), which is one more reason the hash uses `SolidMaterialIndex`. A slot mismatch refuses every box (wrong materials otherwise), unless the land also sets the slots, which it does when ours changed them and live didn't, under compare-and-swap per slot. A slot ours added that live has empty is set before any box is written; a slot live repurposed (same index, other variant) is a conflict, because every voxel painted with it would change look.
  2. If live's channels equal base's: `DeserializeInstancesAsync` the box's `TerrainRegion`, then `PasteRegion(region, corner, true)` (`corner` is a `Vector3int16` in voxels). `pasteEmptyCells = true`, so carving lands too. Then read the channels back and check they equal ours' `.vox` (W-S4 checks that a paste reproduces them exactly). Re-stamp.
  3. If they differ: **voxel-level three-way** in serve from the three `.vox` buffers; the plugin writes `WriteVoxelChannels` only for the voxels where ours ≠ base and live == base. Voxels where both changed differently are a conflict: refuse the box and list the voxel count and bounds. W7 refused every box live changed; W8 built this (as built above: runs, not the whole box).
  4. **Check and write in one step.** `WriteVoxelChannels` and `PasteRegion` write the whole box, so a person painting between gate's read and gate's write would be painted over. The plugin therefore gets base's `.vox` (and for step 3 the list of voxels to set) from serve, and in one no-yield step reads the live channels, compares them with what the plan saw, and writes; any difference aborts that box (`failed`, land again).
- **Limits:** `ReadVoxelChannels` takes at most 4,194,304 voxels per call; a 128-stud box is 32×32×32 = 32,768. Large terrain edits are many boxes, yielding between boxes.
- **Water, decoration, grass:** `Terrain.Decoration`, `WaterColor`, `WaterWaveSize` etc. are Terrain properties, so they go in `services.json` under `"Terrain"`. `VoxelGridAssetContentMap` (type `0x23`) is never touched by gate.
- **Copies:** the cloud base already carries all terrain. The live overlay carries Terrain whole (place-copies step 7).

## 7. Lighting and other services

**As built (W6 path A, decided 12-11):** owned service values come from `$properties`/`$attributes` on the service node of the project file, not `services.json`, and are delivered with the code by the per-key `props` op (stamp `GateProps` on the service itself, plugin feature `serviceProps`); see docs/agents.md "Service properties". The `services.json` / `S_<Service>` / `pull --service` design below is not built; a pull from a copy may come later if agents tune lighting in Studio rather than in JSON.

- **Service properties** that the repo owns are listed in `services.json`, only the ones someone chose to own (`gate world pull --service Lighting.ClockTime,Lighting.Ambient`). Each lands as `setProp` with compare-and-swap against the stamp `S_<Service>`, which holds the JSON of the owned values as last landed (not built; as built that stamp goes in the landed record, 3.3). Properties nobody listed are never touched, so a person tuning `Lighting.Brightness` live isn't overwritten.
- **Children of services** are units: `Lighting.Atmosphere`, `Lighting.Sky`, post effects, `SoundService` SoundGroups, `Teams.Red`, `MaterialService` variants, `StarterGui.HUD`, `StarterPlayer.StarterCharacterScripts` contents that aren't code.
- **Non-scriptable service properties** (`SignalBehavior2`, `StreamingEnabled` family, `UseNewLuauTypeSolver`, `FluidForces`, `ExtendLightRangeTo120`): live-only, changed by a person in Studio or Game Settings. `gate world status --shared` lists their live values read from the latest base file, so a copy test that depends on them can say so.

## 8. The shared landed record (code and world)

This is the "shared" finding, adopted with world added. Today `refs/gate/landed/<placeId>` is local to one repo on one PC: PC B's land can revert what PC A just landed, silently.

**Layer 1: the record in the place.**
- `ServerStorage` attribute `GateLanded_<repoId>` (repoId = the repo's root commit sha, first 12 hex) = JSON `{sha, prev, branch, remote, userId, name, pc, card, landId, at, gate, world: {units, boxes}}`. As built (`src/record.rs`, `gate land` in `src/main.rs`): `{sha, prev, branch, by: {userId, machine}, at, gate, landId, project, roots, rootMounts, world: {units, terrain: {boxes, slots}}}`, `world` only once a land has stamped a unit or terrain (section 6); no `remote`, `name`, `card` or `boxes`.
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
- **World:** the unit stamps (as built: `record.world.units.<id>`, 3.3; `T_*` and `S_*` not built) carry `sha`. A stamp has no `repo` field: the repo is implicit, the repoId of the record it sits in. (First design: the three-way still ran with the stamp's `base` as base when `sha` wasn't an ancestor of the tip. Not built that way.) As built (`world::land`), before merging a stamped unit the land checks that this clone has the stamp's `sha` (fetching the remotes once if it doesn't) and that `sha` is an ancestor of the tip. If either fails, the unit is refused ("{id} was last landed or adopted from X, which main doesn't contain ... Merge that commit into main, then land again"), because merging main's older file would undo what that commit put there. Only then does the three-way run with the stamp's `blob` as base; when that blob can't be fetched the unit is refused too.

**Hearth:** an agent takes `take_resource land:<placeId>` for the duration of `gate land` and releases it after. People landing by hand don't need it: Layers 1-3 cover them. `gate status` shows `GateLanding` and every `GateLanded_*`, so Hearth and people see who is landing now and who landed last.

**Several people, several PCs:**
- Each person's land goes through **their own** Studio's Gate plugin, each person on their own account in the same Team Create session.
- The record (with the stamps inside it) and the lease are attributes in the place, so Team Create carries them to every PC. Claims are not built (4.5).
- `--share-bases` (or one shared remote) is needed for merges against another person's landed code. World bases come from the stamps' `sha`, so they need the commits on a shared remote too. `gate land` checks that the configured remote has the commit it lands (`git ls-remote`/`branch -r --contains` after a fetch) and warns when it doesn't: until it is pushed, every other PC refuses the units it stamped, because their base can't be fetched. (Pushing it is the person's or the card's normal git step; gate doesn't push branches.)
- People whose repos share no history are protected per script and per unit by Layer 3, and get refusals instead of merges.
- **Mixed gate versions.** Everything above protects only against gates that know it. A collaborator still on a gate from before W1 can `gate push` code over landed code with no guard at all. So W1 also writes `ServerStorage` attribute `GateMinGate` = the lowest gate version that honours the record; every gate from W1 on refuses to write into a place whose `GateMinGate` is above its own version ("update gate"). Older gates can't be made to look; turning W1 on for a place is the moment everyone who pushes to it updates (open question 7).
- **Many attributes on one instance from several PCs.** Leases and records (stamps inside them) are attributes of `ServerStorage`; the design had stamps and claims on `GateWorld` too, but the real place has no `GateWorld` (3.3). Whether Team Create replicates attributes one by one or as the whole attribute blob (`AttributesSerialize` is one property in the file) decides whether two PCs writing different attributes at once (two repos' `GateLanded_*`, or a record and a lease) can lose one. W-S5 tests it; it hasn't run. (First design, not built: if the blob is the unit, each stamp and claim became its own `StringValue` under `GateWorld`. With stamps in the record that no longer fits; a fix would have to keep within what record jobs may touch, 3.3.)

## 9. Staleness checks before a land

All are warnings except the guard. They show in `warnings` and on stderr.

| Check | When it fires | Says |
|---|---|---|
| Guard (Layer 1) | live `GateLanded_*` sha not an ancestor of the tip | exit 2, fetch and merge |
| Tested commit | the copy's last `gate test`/playtest record is for a commit other than the tip | "tested on <old>; landing <tip>" |
| Copy base | the copy was made from a version older than the newest in `/assets/v1/assets/{id}/versions`, **and** a unit being landed changed live since (live hash ≠ the stamp the copy saw) | "your copy saw Harbor as of version 18; it changed live since; `gate copy refresh --paths` and re-test" |
| Live record moved | `GateLanded_*` in the copy's file ≠ live now | "place now has <new> by <who>" |
| Studio version | the copy Studio's version ≠ the shared Studio's | "bytes may differ; units will take the merge path" (correct, slower) |
| Assets | a unit holds `MeshContent`/`TextureContent` of kind `Opaque` or `Object`; or an asset id that is in neither the base place nor `assets.json`; or an uploaded asset still in moderation | "upload it first: `gate world assets`", "new asset ids: ...", "asset <id> is still in moderation" (section 10) |
| Packages | a unit is or holds a `PackageLink` | "a later AutoUpdate can overwrite this land" |
| Claims | a landed unit is claimed by another card | names the card |
| Scripts in units | a unit holds a `Script`/`LocalScript`/`ModuleScript` at a path where the project also delivers a script | refused at `gate world pull` and `add` (built, `world::cli::unit_scripts`, and serve's ids answer so the copy isn't stamped): "code belongs to the project" (remedy: move the mapping or the unit; a push puts a deleted script back); scripts the project doesn't deliver are a warning there (they land without code provenance) |
| Size | a unit's serialization exceeds the freeze budget | "split it" |
| Untested merge | the plan keeps live edits the copy never saw (live ≠ what the copy's base had for that unit) | "Harbor lands merged with 3 live edits your copy didn't have: <props>; `gate copy refresh --paths` and re-test, or land as is". This is the honest limit of "tested in a copy": a merge is a combination nobody ran. |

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
- So `gate world assets` uploads them first, in the copy, with `AssetService:CreateAssetAsync(object, Enum.AssetType.Mesh | Image, {CreatorId, CreatorType, Name, Description})`. It then swaps the content to `Content.fromAssetId(id)` (`CreateMeshPartAsync` for meshes) and records `assets.json`.
- **Unverified: the upload permission prompt.** The reference doesn't say whether `CreateAssetAsync` prompts in a plugin; Roblox's beta announcement describes a per-plugin permission the user grants. In a hidden copy Studio a prompt is an invisible modal that blocks the copy until the timeout kills it. Spike W-S11 checks whether a grant made once in a visible Studio (like the HTTP permission) carries over to hidden ones. If it doesn't, the fallback is an upload by serve through Open Cloud (`POST /assets/v1/assets`, a `.obj` or `.gltf` serve writes from the vertices and faces the copy plugin reads off the `EditableMesh`; images as PNG), with the signed-in user's token. Mesh files aren't rbxm, so "never write rbxm from Rust" still holds.
- **Ownership across people:** uploads default to the signed-in Studio user. On a group-owned experience, gate passes the group as creator (`CreatorType = Group`, `CreatorId` = the group), so everyone's place can load the asset (EditableMesh and asset loading need assets owned by, or shared with, the game owner). That needs the uploader's group role to allow creating group items; without it the upload fails and gate says so. Through Open Cloud, a group-owned upload may need a group-owned key; W-S11 records which route works for a member's own sign-in.
- **Moderation.** A new asset is moderated before others can load it. `assets.json` records the upload; the land warns while an asset the unit uses isn't approved yet (Open Cloud's asset read gives its moderation state), because the shared place would show a grey box until it is.
- **Other people's assets** (Creator Store meshes, a collaborator's own uploads) need no upload. The land warns only for ids not in the base place and not in `assets.json`: gate can't check who may load an asset, so it names the new ones and leaves the judgement to whoever lands.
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
- **Built (W10-coord-retire, decisions D16 and D3):** the switch is `"gate": {"coordRetired": true}` in the place's project file, beside `"world"` (it counts only with a world folder). A git file, not a place attribute: soft claims were dropped (D3), so nothing needs a store in the place, and older gates ignore the key. Not in `world/units.json`, which is a bare list every gate parses (an object there breaks older gates and lands). `gate world coord` reads it (no copy, no serve) and `gate world status --json` carries `coordRetired`; the skill, one static file for every place, tells agents to check it before any live world edit, and in a retired place to take no Coord claims and land every world change. Partial retirement (D16): terrain outside declared boxes and service values the project doesn't name stay live under Coord; Coord stays for hot-fixes with the person's yes. Not built: `gate world claim/release` and the `C_<unitId>` attributes (D3 dropped them), and a land or status warning about live edits outside units. One place at a time, Test Gate first; switching a place on is the person's yes.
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

**Checked against the Creator Hub reference (2026-12-04, no Studio)**
- `Terrain:GetMaterialSlot`/`SetMaterialSlot`/`ResetMaterialSlot` exist; slots 2-63 are writable, 0 and 1 are Air and Water; the `SolidMaterialIndex` channel is what reads and writes them.
- `Terrain.MaterialColors` is Not Scriptable (use `Get`/`SetMaterialColor`).
- `PasteRegion(region: TerrainRegion, corner: Vector3int16, pasteEmptyCells)`, `CopyRegion(Region3int16)`.
- `AssetService:CreateAssetAsync(object, assetType, requestParameters)` takes `CreatorId`/`CreatorType`; whether it prompts in a plugin is not documented (W-S11).
- `ChangeHistoryService` says nothing about plugin changes outside a recording (W-S10).
- What setting a welded part's `CFrame` does to the rest of the assembly isn't on the `WeldConstraint` page (W-S2 step 3).

**Elsewhere**
- Rojo 7.6+ delivers MeshParts and Unions with `DeserializeInstancesAsync` (its plugin calls `/api/serialize`). It matches instances by name + class and has no instance merge. Its two-way sync is "very broken".
- `RequestAsync` bodies take binary.

**W0 results (live, 2026-12-04, Studio 0.749.0.7491426)**

Run in two hidden copy Studios of Test Gate version 25 (`gate copy new` A and B from one base, `gate studio up`), through Studio MCP `execute_luau` (whose calls are each wrapped in an "Assistant N" ChangeHistory recording). Blobs moved between the two Studios and to the PC through `HttpService:RequestAsync` to a throwaway 127.0.0.1 server: 256 byte values went both ways unchanged (a first W-S8 check). Diffs by chunk on the PC: decompress each chunk, label `PROP` chunks by class and property, decode `CFrame` per instance. Nothing was saved or played; the copies were removed after. Stephen's Studio was not touched. sha256 below is of the bytes Studio wrote (first 16 hex).

- **API:** `SerializeInstancesAsync`/`DeserializeInstancesAsync` are on `SerializationService` (not `AssetService`). Studio packs every chunk with **LZ4** (176 `PROP`, 5 `INST`, `META`, `SSTR`, `PRNT` chunks in the 50-part unit; `END` raw).
- **W-S1 re-serialization.** Unit: a Model of 50 Parts (10 unanchored, names `P0`-`P9` repeated, attributes on all, a tag on every third), a `WeldConstraint` (anchored to unanchored part), a `SurfaceGui` with a `TextLabel`, `GateUnit` attribute and tag, `PrimaryPart`.
  - Unparented `b1` = 10,748 bytes (`627e7b5fae982ed7`); `ser(Clone())` equal.
  - Parented, after 1 s: `b2` = 10,776 bytes (`59417eaf817d3a7e`), **not** `b1`. Exactly three chunks differ: `WeldConstraint.CFrame0` (now set), `WeldConstraint.State`, and `Part.CFrame` of the welded unanchored part only (two rotation terms, +5.96e-8 = one float32 ulp).
  - One part moved by `CFrame +=` and back: `b3 == b2`. An unanchored part moved and back: equal too.
  - `Model:PivotTo` away and back: 10,968 bytes (`b83822591004c1dc`), differs: `Part.CFrame` of 46 of 50 parts by float32 ulps, `Model.WorldPivotData`, `Model.ModelMeshCFrame`.
  - Studio B (other process): `deser(b1)` re-serialized unparented `== b1`, parented `== b2`; `deser(b2)` parented `== b2`; the same build script run in B gave `b1` unparented and `b2` parented. **The parented form is a fixed point across Studios.**
  - Step 6 baseline (copies, not Stephen's Studio): `Workspace.World` children serialize identically in A and B (3.3-4.6 ms each): Baseplate 4,046 B `cdff19cce8c83c4b`, Obelisks 3,943 B `d7d1568a3d9c7d11`, Ruins 4,723 B `9d2c20ff5841a48c`, RuinsDoorway 3,964 B `7ec1d6639ae3d754`, SpawnDoorway 3,964 B `d7cce7deec9c133d`, SpawnLocation 4,106 B `fd4dd3a3f4a780e0`. The re-run after Stephen's next Studio update is still owed.
  - Step 7: `b2` repacked with every chunk uncompressed (24,627 bytes, same unpacked hash) deserializes, and re-serializes (unparented and parented) to `b2` exactly. Git, `gc --aggressive`: 54-instance unit edited (7 ops of W-S2) delta 427 B unpacked vs 576 B packed; 3,000-part unit (24,369 B packed, 983,096 B unpacked; serialize 7.8 ms) one part moved: delta 46 B packed vs 89 B unpacked, one recoloured: 24 B vs 72 B; base objects 5.5 KB packed vs 14.4 KB unpacked.
  - Step 8 (builder rebuild): ids set on all 54 instances, `bI` = 11,151 B (`e331ebe2df3741df`); destroy, rebuild with the same script, parent. "Exactly one base match" inherited 1 of 54 (the root); ordinal matching (k-th same `Name`+`ClassName` sibling) inherited 54 of 54 and serialized **byte-equal to `bI`**.
- **W-S2 ops.** Base = `b2` reloaded in A and in B (B's re-serialization equal to base). In A, edits as a person would make them: one part's `CFrame` rotated 13 degrees and moved, `Color` = RGB(12, 200, 77), `Material` = Slate, attribute `hp` = 0.1, tag `Door`, a new `Part` child, one part destroyed. In B the same as ops: values sent as `%.17g` of what Luau read in A (12 `CFrame` components, the float32 colour components, the double attribute), the new child as its own rbxm deserialized and parented, the delete. Both 10,924 B, `02635df19eb3a7f0`: **byte-equal**. Chunks changed vs base: `Part.AttributesSerialize`, `CFrame`, `Color3uint8`, `Material`, `Name`, `Tags`, `size`, `SSTR`.
  - Rotations: 7 parts (identity, Y 90, X 180, Z 90, Y -90, X90+Y90, `fromOrientation(0, pi, 0)`) authored in A and set from 12 numbers in B: byte-equal (4,151 B `2b95854f724d441f`). Only identity got a rotation id; `CFrame.Angles` with 90 degrees isn't exact (-4.37e-8), so it is stored as 9 floats.
  - Sibling order: reparenting one child out and back (it goes last) changed 7 `Part` chunks.
  - Step 3, joints in Edit (`WeldConstraint`, `Weld`, `Motor6D`; Part0 anchored or not; Part1 unanchored): setting either part's `CFrame` moves the other by the same amount (Part1 moved 5.00 when Part0 was set, Part0 moved 3.00 when Part1 was set, including an anchored Part0 through a `WeldConstraint`); both parts anchored: nothing moves. Group writes of a self-consistent target: positions right in either order. Inconsistent targets (relative offset changed): the part written last wins and drags the other. Against a reference built directly at ours' positions, writing all `CFrame`s (+ `C0`/`C1`) was byte-equal in 2 of 6 cases; `Enabled = false`, write `C0`/`C1` and `CFrame`s, `Enabled = true` in one step was byte-equal in **6 of 6**.
- **W-S3 unions and meshes, copy A to copy B.**
  - Union: `UnionAsync` of a block and a ball, then `SubtractAsync` of a post (12 ms), in a Model: 23,474 B (`145bc28e79ead865`), deterministic. The geometry travels inside the file (`SSTR` 35 KB: `MeshData2`, `ChildData2`, `PhysicalConfigData`, `SolidMeshHolder` as SharedStrings; `AssetId` isn't a property any more). In B: unparented and parented re-serialization **byte-equal**, a raycast hits the union at the ball's top (y = 33), `UnionAsync` on the deserialized union works.
  - MeshPart: a Creator Store MeshPart (asset 17865215167, `MeshId` 17865214420, `Precise`), plus a `SurfaceAppearance` (ColorMap 17865215057) added in A. Serialized 1 s after creating it: 8,594 B; seconds later 8,632 B. Only `SurfaceAppearance.TexturePackContent` differs: empty, then `rbxassetid://91360999835399`. In B, both the settled blob and the unsettled one deserialize and serialize (at once, 1, 3, 6 s) to the **settled** bytes `601c107f22b00879`; size, `MeshId`, ColorMap match; raycast hits the mesh.
  - Screenshots of the same camera in A and B: identical (barrel with its texture, union block and dome).
  - Not run: step 3 (copy to the shared place) needs Stephen's yes.
- **W-S4 terrain.**
  - Step 1 (unparented Terrain, deserialized from the copy's Terrain): grass block 128x40x128, a rock ball, a water slab; `CopyRegion` of the 32x32x32-voxel box twice: equal, 1,015 B serialized (`9ebb25115ed77c4a`).
  - Step 2: `ReadVoxelChannels(box, 4, {SolidMaterialIndex, SolidOccupancy, LiquidOccupancy})` twice: equal. Full 128-stud box: read 1.75 ms, pack into a buffer 1.41 ms, `.vox` = 294,912 bytes (9 per voxel; 10,488 non-air voxels, 300 with water, 128 fractional).
  - Step 3: `PasteRegion` of the captured region into the copy's live Terrain (empty there; 0.3 ms) reads back equal to the `.vox`; the region deserialized from its rbxm too; `CopyRegion` of the pasted box at the same corner serializes to the original region bytes (at another corner it doesn't: the region records its extents). The land case: live box holding base (filled), ours = base with a tunnel carved and an asphalt road, `PasteRegion(ours, corner, true)` over it: channels **equal ours' `.vox`** (10,428 non-air). `pasteEmptyCells = true` carves.
  - Step 4: see section 6 (slot signature, empty slots written by paste, `SolidMaterial` not following slots). The whole-Terrain serialization does carry the slot table (slot 40 with its variant and colour came back), a `TerrainRegion` doesn't.
- **W-S10 undo** (one Studio, outside Team Create; the "person" is a scripted `TryBeginRecording`/`FinishRecording`, the "land" a write from a deferred thread outside any recording, as the Gate plugin's writes are):
  - Land write (P green), then person's recorded edit (Q transparency), then `Undo()`: only Q reverted. Read alone, this looks safe.
  - Person's recorded edit (P yellow), then land writes (P blue, Q 0.7), then `Undo()`: **P went back to green and Q to 0**, both land writes undone with the person's step; `Redo()` brought back blue and 0.7. Unrecorded writes join the latest recorded step.
  - Person's recorded edit, then the land inside its own recording "gate land", then `Undo()`: exactly the land reverted (material and Q), the person's colour kept; next undo step is the person's. Studio printed no warning in any case.
- **Checked live on 1.5.0 (12-11, hidden copy):** `ReadVoxelChannels` answers arrays indexed `[x][y][z]`; `Region3int16`'s max is inclusive; `PasteRegion` reads back byte-identical, also over another material, and leaves the neighbouring boxes alone; `GetMaterialSlot` on an empty slot returns no values; `ResetMaterialSlot` empties any slot, the default ones (2-22) too.
- One oddity not reproduced: once, an air region copied from a just-cleared Terrain pasted as filled; repeated both ways (Clear then CopyRegion; Clear, read, CopyRegion), it pasted as air.

## 14. Build steps, in order

Each step is a mergeable PR with `cargo test`, `cargo clippy --all-targets` and `luau-compile` on the plugin. Tests drive fake plugins over HTTP on 127.0.0.1 and never start a real Studio, as today. The steps marked "live" are each one spike session in Test Gate or a copy.

| # | Build | Proves |
|---|---|---|
| W0 | Spikes W-S1…W-S4 and W-S10 (section 15). They decide the hash and apply rules. **Done 2026-12-04** (13, "W0 results") | parented re-serialization is stable; ops keep bytes predictable |
| W1 | **Shared record (section 8, Layers 1-3) for code.** `GateLanded_<repoId>`, `GateLanding` lease, `GateLand` per script, `swapBlocker` allows `GateLand`, `gate status` shows them, `--force-with-lease` ref push when a remote is set, `GateMinGate` check | two PCs (two fake plugins sharing one attribute store with a replication delay) landing at once: one aborts, nothing reverts; a land from a repo missing the recorded sha is refused |
| W2 | `world/` layout, `units.json`, `gate world add/pull` from a copy, `textconv` diff driver, read-only diff keyed by GateId (known types by value, unknown types by chunk), id inheritance at pull, duplicate resolution, hashes over unpacked chunks | a unit built in a copy becomes a commit whose `git diff` reads in words; bytes in git equal what Studio wrote. **Done 2026-12-04** (branch `world-w2w3`; `tests/world.rs`, `tests/world_fixtures.rs`; live in hidden copies of Test Gate: a 5-part plinth pulled at 4,661 bytes, FNV of the file = Studio's serialization; `git diff` read in words) |
| W3 | `gate world push` into copies, using the op engine (`setProp`, `setAttr`, `tags`, `insert`, `replace`, `delete`, `move`) with per-op compare-and-swap; value encoders per type from the reflection database | a copy made from main plus `world push` serializes to the committed blob (byte-equal), so pushes after it plan as no-ops. **Done 2026-12-04** (live: a fresh copy took v2 whole, byte-equal 4,712 bytes, next push `unchanged`; v1 by 5 ops and back by 5 ops incl. insert/delete, a 4-op welded assembly move, all exact with no whole-unit fallback; a copy edit refused, `--force` took it; each write one "Gate world apply" undo step). Not in W3: the assets check, opaque per-instance decoding, scripts inside units |
| W4a | **Owned units** (`"owned": true` in `units.json`): `gate land`, after the code push and under the same lease and record, lands owned units whose blob changed since the last land, whole, from git's exact bytes, as a compare-and-swap against the fingerprint the last land stamped (`record.world.units.<id>` = `{path, blob, fp, sha}`: in the record, not on the unit's root, which a ProceduralModel regenerates from); inserted when unstamped and the path is empty; a person's edit refuses that unit (exit 2, readable `changes`) while code and other units land; `--replace [units]` overrides. Derived rule (`tree::DERIVED`: `GeneratedFolder` under `ProceduralModel`): kept in the bytes, out of fingerprints, ids, diffs and merges, collapsed in textconv. Refs sidecar `units/<id>.refs.json` recorded at pull, re-pointed after copy push and land (missing target = warning). Plugin feature `worldLand`, serve `/gate/world {place, shared: true}` (read/apply only, `GateMinGate`-checked); one "Gate land world" recording per land. Review fixes (same day): the stamp is the serialization taken right after the write (a settled one that differs is `changedDuringLand`; the next land that changes the unit refuses it), the stamp keeps outside `refs` (a person re-pointing one is an edit), references are pointed after every unit of the job is written and units referring into a replaced unit get theirs re-pointed, nothing after the write fails the land (`unstamped`), the plugin's id lookup skips derived subtrees, a pull keeps a recorded reference whose target the copy lacks, dotted/ambiguous reference paths aren't recorded. Gate 0.5.0: the record's `world` field is new, and gate 0.4.0 drops it when it rewrites the record (its next land would then refuse every owned unit), so a place using owned units sets `GateMinGate` >= 0.5.0 (`gate land --min-gate 0.5.0`, the person's call once every PC has updated). Live-test fixes (Test Gate, 12-04): every land JSON has `state` (a units-only land too), a copy push's whole-unit insert/replace counts in `applied`, serve retries a copy or test Studio boot once after a boot timeout | `tests/world.rs` (fake shared plugin): insert of a new owned unit; unchanged blob is `alreadyLanded`; changed blob over an untouched live unit replaces; a person's edit refuses with words and `--replace` lands it; a change only inside `GeneratedFolder` isn't an edit; the Generator ref recorded at pull and re-pointed after land and after copy push; missing target warns; deleted live refuses; two PCs (two serves, one place and record): the second sees the first's stamp; two units in one land (one refused, one replaced, stamps apart; a reference between them, and into a replaced unit); a person re-pointing `Generator` refused; occupied paths (unmanaged, unstamped and different, exactly main's file); an edit between read and write (`notApplied`), during read-back (`changedDuringLand`), a read-back failure (`unstamped`); no `worldLand` plugin (exit 1, then `codeAlreadyLanded`); a project in a subfolder; a pull keeping a reference with a missing target. **Built 2026-12-04**, tested with fakes; proven live in Test Gate 12-04 |
| W4 | `gate land` world: stamps `U_*`, per-property three-way, plan-then-write with `--partial`, pairing of new instances, assembly op groups, read-back after settle (`contended`), refs sidecar and re-pointing, inbound-ref scan, `--replace`, `--take-ours`; `gate world adopt --shared` (with its commit) | live edited by "a person" (fake plugin) on another property lands merged; the same property refuses with three values; a cross-unit Weld survives; a delete of a live-edited instance refuses; a person's hand-added part that reached the copy is not inserted twice; a builder-script rebuild lands as property changes, not delete + insert. **Built 2026-12-04**, tested with fakes (see "W4 step notes"); the per-property merge proven live on Build to Survive 12-06 (land 542bc2d) |
| W5 | `gate world merge` in the copy Studio; `gate world claim/release`; staleness warnings (section 9) | two branches moving different parts of one unit merge without a person; a same-property clash lists both values |
| W6 | Services: `services.json`, `S_*` stamps, `setProp` on services; Lighting children as units | `ClockTime` lands; a person's live `Brightness` change is untouched; a live `ClockTime` change refuses |
| W7 (built: copies 1.5.0, lands R4; not landed live yet) | Terrain boxes, whole-box: `CopyRegion` + `.vox` capture, channel hash, check-and-`PasteRegion` in one step when live == base, slot and colour check | a carved tunnel built in a copy lands; a box someone painted live meanwhile refuses with its bounds |
| W8 | Terrain voxel three-way (`WriteVoxelChannels` of ours-changed, live-unchanged voxels) | a road built in a copy and grass painted live in the same box both survive |
| W9 | World mirror: unit changes in the shared place committed to `studio/<placeId>` as rbxm (quiet-time debounce, serialization off the hot path); `gate world assets` uploads with group creator | a person's live building edit shows as a mirror commit with a readable diff; a copy-made mesh lands and loads on another account's Studio |
| W10 | Skill: "World" section in the gate skill; Coord retired per place | an agent on a fresh card builds, tests and lands a building and a terrain patch from the skill alone, while a person edits beside it in the shared Studio and nothing of theirs is lost |

W1 doesn't depend on the rest and closes the existing cross-PC hole for code first. W6 and W7 can run beside W4/W5.

**W1 step notes (branch `land-record`, code lands only, protocol 6, gate 0.4.0).** Built: Layer 1 and Layer 2 of section 8 for code, under the names the build card set; Layer 3 is not built yet.
- Attributes (all on `ServerStorage`): `GateLanded_<repoId>` = JSON `{sha, prev, branch, by: {userId, machine}, at, gate, landId}` (the plugin stamps `at` with `workspace:GetServerTimeNow()`, serve stamps `by.userId` from the session); the lease `GateLandLease_<repoId>` = JSON `{holder, landId, until}` (per repo, not one `GateLanding` per place); `GateMinGate`.
- repoId: first 12 hex of the root commit reached from `main` by first parents, or `gate.repoId` in the project file. Chosen over a stored id because every clone of one history computes it with nothing committed, it never changes as `main` moves, and unrelated histories never share a record. `gate.repoId` covers a rewritten history and teams that want a readable name. A shallow clone is refused (it can't see the root).
- Record jobs: `POST /gate/record` queues ops (`landRead`, `landLease`, `landRelease`, `landRecord`, `landMinGate`) in the place's push slot; the plugin runs a job's ops in one step without yielding, each a compare-and-swap with an expect value, and stops at the first that fails (`src/record.rs`, plugin `applyRecordOp`).
- `gate land`: lock (local) -> read record + take lease in one job (wait while another PC holds it, `--wait`) -> `GateMinGate` check -> settle wait (2 s) and re-read the lease -> ancestry check against the place's record (the local ref only when the place has none; a recorded commit missing from the clone is exit 2 "git fetch") -> build -> renew the lease for the push and re-check the record -> push -> write the record (only if the lease is still ours and the record still what was read) + release -> move the local ref (cache). Every exit gives the lease back. `--min-gate <v>` sets `GateMinGate` after the land (never above the landing gate's own version); without one, a land warns.
- `GateMinGate` is enforced by the CLI on land (exit 1 "update gate") and by serve on every push into a real place (the CLI sends its version), from the attributes the plugin reports with every scripts post.
- Direct pushes into a landed place still warn, now naming the place's record (who, which PC, server time).
- Not in this step: Layer 3 (`GateLand` per script, `swapBlocker`), the attribute-change watch during the land (the lease is re-checked at the record write instead), the `--force-with-lease` ref push, a fetch on an unknown sha, Hearth's `land:<placeId>` resource. (Layer 3 and the fetch: see "W1 Layer 3 step notes" below; the ref push: "W1 ref push" below.)
- Tested with fakes (`tests/land.rs`): two PCs (two serves, two clones of one history, one shared attribute store, place and server clock) landing in turn without `--init` on the second; a stale land from a clone lacking the recorded sha is refused, then lands after fetch + merge; a held lease waits until server time passes it; a lease taken during the settle wait aborts with nothing pushed; `GateMinGate` above the gate refuses land and push.
- Needs live proof: `workspace:GetServerTimeNow()` in an edit-mode plugin (else the PC clock), attribute replication over Team Create between two PCs (whole blob or per attribute, W-S5) and the 2 s settle against it, and the protocol 6 plugin in Test Gate.

## 15. Spikes with exact Test Gate experiments

"Read-only" means: `execute_luau` in Test Gate's Edit DataModel, instances built unparented (or under `nil`), nothing saved, no play. "Copy" means a hidden copy Studio of Test Gate (after S3). The spikes that write into the shared place need Stephen's yes, and are marked.

**W-S1. Does a unit re-serialize identically once parented, and in another Studio?** It decides whether stamps can be blob ids. (copy)

1. In a copy: build a Model of 50 Parts, a WeldConstraint, a SurfaceGui, attributes and tags.
2. `b1 = SerializeInstancesAsync({m})`. Parent it under Workspace and `task.wait(1)`, then `b2`.
3. Move a part and move it back, then `b3`.
4. Deserialize `b1` in a **second** copy Studio, parent it, `b4`.
5. Pass: `b1 == b2 == b3 == b4`. If parenting changes bytes (physics sleeping, `WorldPivot`, assembly data), record which property chunks differ (rbx_binary diff), and either exclude those from the hash or hash `ser` of an unparented `Clone()`.
6. Also run the read-only check now and after Stephen's next Studio update: `sha256(SerializeInstancesAsync({w}))` for each `Workspace.World` child.
7. Repack `b1` with every chunk stored uncompressed (payloads verbatim) and `DeserializeInstancesAsync` it in a copy: does Studio take it, and does the result serialize back to `b1`? Decides how units are stored in git (4.1).
8. Pull path inheritance: run a builder script that destroys and rebuilds the model, set ids by the 3.2 inheritance rule, serialize: the ids match `b1`'s and the diff against `b1` is empty.

**Result (W0, 13):** parenting changes the bytes once (weld state, one ulp), then the parented form is byte-stable across moves and Studios; `PivotTo` round trips drift. Uncompressed chunks load and re-serialize exactly, but LZ4-packed units delta fine in git, so units stay packed. Inheritance needs the ordinal rule (54/54 byte-equal vs 1/54). Decides: hash = sha256 over unpacked chunks of the parented, settled serialization; stamps can name git blobs; no tolerance in the diff.

**W-S2. Can the plugin apply per-property ops and predict the result bytes?** (copy)

1. From one base unit, apply ops in Luau (`CFrame`, `Color`, `Material`, an attribute, a tag, a new child via Deserialize, a delete).
2. Serialize, and compare with a unit built by applying the same edits in another copy.
3. Weld assemblies: in Edit, set the `CFrame` of one part welded to another by a `WeldConstraint`, a `Weld` and a `Motor6D`; record whether the other part moves. Then apply a whole-assembly op group (5.3) and check every part ends where ours has it.
4. Pass: byte-equal. Fail modes to record: float re-encoding (`CFrame` from 12 numbers vs Studio's rotation ids), attribute order (sorted, so fine), child order (Deserialize appends last: check that serialization orders children by insertion, and whether `move` needs to keep sibling order).

**Result (W0, 13):** pass, byte-equal across Studios with values sent as `%.17g` of what Luau reads (colour as float32 of `/255`). Rotation ids follow from the values. Child order is in the bytes (`move`/`replace` append last: drift, not refusal). Assemblies need joints disabled during the group write (6/6 vs 2/6). Decides the W3 encoders and the 5.3 op-group rule.

**W-S3. Unions, MeshParts, SurfaceAppearance across copy → copy.** (copy)

1. In copy A: `UnionAsync` two parts (needs a parented DataModel), add a toolbox MeshPart with `SurfaceAppearance`, serialize.
2. In copy B: deserialize and parent. Screenshot both, compare `Size`, `MeshId` and `UsePartColor`, then serialize again.
3. Pass: visible and byte-equal. Then repeat B as the shared place (with Stephen's yes, into `Workspace.GateSpike`, deleted after) to prove copy → shared.

**Result (W0, 13):** copy to copy passes for a union (geometry inline as SharedStrings) and a MeshPart with SurfaceAppearance (byte-equal, identical screenshots); `TexturePackContent` settles a moment after creation and converges in the other Studio. Unions no longer need `unproven` between copies; copy → shared (step 3) is still owed with Stephen's yes.

**W-S4. Terrain box determinism and hash.** (read-only, then copy)

1. Read-only: on an unparented Terrain (deserialized from `SerializeInstancesAsync({workspace.Terrain})`), `FillBlock` a 128-stud box, `CopyRegion` twice and serialize both: equal?
2. `ReadVoxelChannels(box, 4, {SolidMaterialIndex, SolidOccupancy, LiquidOccupancy})` packed into a buffer, twice: equal? Time it for a full 128³ box.
3. In a copy: `PasteRegion` a captured box, then `ReadVoxelChannels` it: equal to the `.vox` captured with it? (Section 6 relies on it.)
4. In a copy: `SetMaterialSlot(5, ...)`, paint with slot 5, round trip a box into a second copy with different slots, and check the slot comparison catches it.

**Result (W0, 13):** `CopyRegion` and the packed channels are deterministic; a full box reads and packs in about 3 ms into 294,912 bytes; paste reproduces `.vox` exactly, also over a filled box with a carve. Regions carry slot indices only and paste ignores slot mismatches, so the slot check of section 6 is required. Decides: the `.vox` hash and check-then-`PasteRegion` of W7 hold as designed; `slots.json` holds material, variant and colour.

**W-S5. Team Create behaviour with two accounts.** (writes; needs Stephen's yes and a second account, e.g. Brennen's or a test account on the second PC)

1. **Replication delay:** PC A sets `ServerStorage.GateSpike = nonce`. PC B's `GetAttributeChangedSignal` handler records `GetServerTimeNow()`. 20 samples idle, 20 while A applies 300 `setProp` ops.
2. **Last-writer-wins:** both set the same attribute in the same frame (scheduled at an agreed server time), and both read it after 2 s. Pass: they agree. Sets the settle wait in Layer 2.
3. **Live edit vs land:** B drags a part of a unit while A lands ops on other properties of it. Pass: both edits kept, and A's re-serialization stamp matches.
4. **Attributes on one instance:** A and B set *different* attributes of `ServerStorage.GateSpike` in the same frame. Pass: both survive on both PCs. Fail: stamps and claims move to one `StringValue` each (section 8).
5. Delete the attributes and parts afterwards.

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

**W-S10. Undo after a plugin write.** (copy)

1. In a copy, have the Gate plugin set a part's `Color` outside any recording (as a land would).
2. Then make an ordinary recorded change (as a person would, through `ChangeHistoryService:TryBeginRecording`/`FinishRecording`), and call `ChangeHistoryService:Undo()` once.
3. Record whether the plugin's change was undone too, and whether Studio warned. Decides open question 1.

**Result (W0, 13):** yes: unrecorded plugin writes join the latest recorded step, so a person's Ctrl+Z can revert a land; no warning. A land inside its own recording undoes as one step. Decides open question 1: one recording per land (and per push into a place someone has open).

**W-S11. Asset upload from a hidden copy.** (copy; uploads one test mesh, needs Stephen's yes)

1. In a visible copy, `CreateAssetAsync` a small `EditableMesh` as Mesh with the user as creator; note any prompt and grant it.
2. Repeat in a hidden copy Studio: does it run without a prompt?
3. Repeat with `CreatorType = Group` on a group Stephen can upload to.
4. If any step prompts in the hidden copy: upload the same mesh as `.obj` through Open Cloud with the signed-in user's token, user and group creator.
5. Archive the test assets afterwards.

**W1 Layer 3 step notes (branch `w4-shared-world`, protocol 8, code lands only). Built, fakes only** (Luau compile-checked, not run in Studio).
- `GateLand = <repoId>:<sha>` on every script a land writes (put, same-text restamp, swap to a script), set by the plugin's `stampScript` beside `GateHash`. Plain and copy pushes never set it and leave it as it was. The plugin reports it per script (`land` in `scripts`, part of the change key); `swapBlocker` allows it beside `GateHash`.
- `gate land` sends `land: {repoId, sha, branch, check, partial}` with its push. Serve (`server::land_provenance`, outside the Gate lock) collects the distinct `GateLand` values on the place's scripts and decides each in the repo (`land::provenance`): not `<valid repoId>:<40 hex>` (edited by hand) refuses; another repoId refuses ("from another repo ... shares no history"); a sha the clone lacks gets one `git fetch --all --no-tags` of the remotes (20 s limit, remote-tracking refs only), then refuses if still missing; a sha the tip doesn't contain refuses. The words name who landed it when that repo's `GateLanded_*` record names that sha. `deliver::plan_with` refuses a put, swap or delete of a script carrying such a value unless Studio already holds the land's text (then it is restamped with this land's `GateLand`: a same-text put, so a later change to it isn't refused for the other land).
- **Merge where a base exists: not built.** The only base on the script is `GateHash`, which is the other land's own text, so a three-way merge against it would return this land's text: a silent revert. gate keeps no base from the landing branch's own history per script (built output, roblox-ts), so these scripts are refused, never merged.
- Stephen's decision 5 (12-04) for these refusals: any Layer 3 refusal refuses the whole push before anything is queued (`wholeRefused`, `state: "refused"`, `job: null`, exit 2, record and lease untouched); `gate land --partial` queues the rest (the record still doesn't move). Other script refusals in a land (Studio edits that don't merge) still land the rest, as before.
- `--force` stamps but sends `check: false` (no Layer 3 refusals), as it skips the Layer 1 guard.
- Layer 1's unknown sha: when the place's record names a commit the clone lacks, `gate land` fetches the remotes once before the guard (`fetched` in the JSON); the refusal then says the fetch didn't find it.
- Owned units carry no `GateLand` (W4a stamps live in the record): the compare-and-swap against the record's stamp already refuses a unit another land wrote (lost race: the stamp's `fp` differs; another repo: no stamp of this repo and something at the path). No unit provenance was added: a lost-race unit is refused with "changed in the shared place since it landed" words, not "another land", and no new test covers units here (the W4a tests cover both refusals). The `U_*` stamps with `sha`/`repo` are W4.
- **Not built:** the attribute-change watch, Hearth's `land:<placeId>` resource. (The `--force-with-lease` push of `refs/gate/landed/<placeId>` came later: "W1 ref push" below.)
- **W1 ref push (branch `r1-lease-push`, no protocol change, fakes only).** When the repo has a remote (`origin`, else its only remote), `gate land` reads the remote's `refs/gate/landed/<placeId>` (`git ls-remote`) right after the repo lock, before the place's lease, and after the record is written pushes `main` to that ref with `--force-with-lease=<ref>:<read value>` (empty = must not exist yet), so a racing update of the shared ref is refused rather than overwritten (`land::ref_remote`, `remote_landed`, `push_landed`; JSON `refPush`). A refused or failed push is a warning and never changes the exit code: the place's record is what counts, the ref is the lands' `git log`. A read that fails skips the push (never a plain force). No push on a dry run, a refusal or `alreadyLanded`. Tested in `tests/land.rs` (`the_landed_ref_is_pushed_to_the_remote_with_a_lease_and_a_racing_update_is_refused`: a bare remote by local path; first push with "must not exist", a racer moves the remote ref while the land holds the place's lease and is left standing, the next land pushes over the racer's value; `two_pcs_share_the_remote_landed_ref_and_a_land_that_waited_pushes_on_top`: two clones of one bare remote, each land moves the remote's ref and leaves the other clone's cache alone, and a land that read the remote and then waited on the place's lease while the other PC landed is refused once, re-reads, finds the commit its record replaced, and pushes on top: `retriedAgainst`). The retry exists because the remote is read before the lease wait: without it every contended land would be refused and the remote's ref would trail the record. If the other PC's push is still in flight at the retry, the land stays `refused` (the ref trails until the next land). A remote that is another PC's working clone (not bare) gets its own `refs/gate/landed/<placeId>`, its local cache, moved by the push; use a bare remote. `ref_remote` always runs `git remote` (a remote may come from the global, system or worktree config).
- **W1 ref push, r2 (branch `r2-lease-push`, no protocol change, fakes only).** r1 pushed the ref (and so `main`'s commits) to the remote on every land, publishing commits nobody had pushed, and read the remote before the lease even on lands that then stopped. Now the remote is touched only after the record is written, or on an `alreadyLanded` run whose local note `refs/gate/landed-remote/<placeId>` (the remote's value last seen by an `ls-remote` or a push that went through; outside `refs/remotes/`, so no prune drops it and it never proves a commit is pushed) disagrees with the record (`land::share_landed`, `on_remote`, `seen_ref`; main's `share_ref`). Order, cheapest first: a remote-tracking ref of the remote must contain the landed commit (`git for-each-ref --contains`, local; else `notOnRemote`, a one-line note, no network); one `ls-remote` of the ref (R) and of the branches those tracking refs name; R = the record: `inStep`; none of those branches still holds the landed commit (or a commit the clone has that contains it, after fetching just the branches that moved to commits it lacks: the tracking ref was stale): `notOnRemote` with a fetch note; R absent, the commit the record replaced (covers `--force`) or an ancestor of the landed commit: push with `--force-with-lease=<ref>:R`, read and tried once more if refused; anything else (a later land, a commit the clone lacks): `leftAsIs`. The not-backwards rule matters because the read is after the record: the lease is released with the record write, so another PC may land and push before the read. JSON `refPush` is now `{remote, before, state[, note][, retried]}` (`expected`, `retriedAgainst`, `skipped` and `notPushed` are gone). Refused lands and in-step `alreadyLanded` runs make no network call. Tested in `tests/land.rs`: `the_landed_ref_is_pushed_to_the_remote_over_older_lands_and_never_over_a_later_one` (replaces r1's racer test), `two_pcs_share_the_remote_landed_ref_and_a_land_that_waited_pushes_on_top` (updated), `no_push_when_commit_not_on_remote` (no ref and no object reaches the bare remote), `retry_on_next_land` (pushed on the next `alreadyLanded` run once main is pushed; then with the remote URL dead, an `alreadyLanded` run and a refused land both stay quiet), `the_landed_ref_push_is_refused_against_a_stale_lease` (`push_landed` directly: a stale or "must not exist" lease is refused and the remote ref stays). The lease now only covers the short read-to-push window, which the land tests don't race. An `alreadyLanded` run gives the place's lease back before it touches the remote, and counts the record's `prev` as replaced too, so a `--force` land whose share was skipped is caught up later (`retry_on_next_land_after_a_force_land`). Also tested: `no_push_when_the_tracking_ref_is_stale` (main forced back and the commit pruned upstream: nothing shared), `a_dead_remote_warns_after_the_land_sets_min_gate`. A recording land shares last, in `land_end`: after the lease is given back, `GateMinGate` is set and the ProceduralModels are repaired, so a slow remote delays none of them.
- Mixed versions: a gate from before protocol 8 neither stamps nor checks `GateLand`, so it can still overwrite another land's scripts. A place that wants Layer 3 from every PC needs `GateMinGate` at the first release that has it: 0.6.0 (the W4 review fixes bumped the crate, see the W4 notes; tagging and releasing stay Stephen's call).
- Tested with fakes (`tests/land.rs`, unit tests in `deliver.rs`): a same-repo descendant (another clone) lands over earlier lands and restamps, a plain push doesn't stamp; a land that lost the lease race (the place holds a sibling land's scripts, the record names their parent) refuses per script (a change and a delete), writes nothing, record unmoved, finds the sibling commit by fetching origin first; `--partial` lands the rest; after merging the sibling it lands; a land from an unrelated repo refuses with words naming the other repo and who landed it; a record sha the clone lacks is fetched before the guard decides; `GateLand` parsing is strict; swaps are refused too; a same-text script is restamped; a dry run says `wholeRefused`; text mode names each refused script.
- Needs live proof: the plugin setting and reporting `GateLand` in Studio, and Team Create carrying it to the other PCs.

**W4 step notes (branch `w4-shared-world`, protocol 10 after the merge with properties). Built and tested with fakes**; proven live on Build to Survive 12-06 (land 542bc2d).
- **Every declared unit lands**, owned or not (Stephen 12-04: people's edits to owned units are merged at the next land too). `gate land` reads every unit whose file, path or references sidecar changed since its stamp's commit, plans all of them before the code push (`world::land::plan_world`), and writes them after it (`write_world`), under the same lease and record. `--code-only` leaves the world alone.
- **Stamps stay in the record** (`record.world.units.<id>` = `{path, blob, fp, sha, refs}`), not as `U_*` attributes: one compare-and-swap moves code and world together, every PC reads one value, and a ProceduralModel's root can't lose them. `U_*` was not built; the record's `blob` and `sha` give the merge base (`blob`) and the references base (the sidecar at `sha`, else the stamp's `refs`).
- **Per-property three-way** (`src/world/merge.rs`): base = the stamp's blob, ours = `main`'s file, live = the shared place's serialization, all pruned of derived subtrees. Keys per instance: parent (a move), class, `Name`, each property, `@attr`, `Tags`; values compared by their exact encoding (base against main always; against live, an assembly `CFrame` within the settle tolerance counts as the same since 1.3.7, "What counts as a change"). Only ours changed: an op (`set`, `attr`, `tags`, `move`; `replace` when a property ops can't set differs, and only when live still equals base). Only live changed: kept (`kept`, with a warning that the combination is untested). Both, differently: a conflict `{gid, path, prop, base, ours, live}`. Deletes go for the top-most deleted subtree, refused when live changed anything under it or added an id-less instance there. An instance main keeps found inside it counts as moved out only when this land plans its `move`; one a person moved in refuses as a `Parent` clash, which `--take-ours` doesn't override (the delete would destroy it), and the `delete` op carries `keep` so the plugin refuses it if a planned move failed. **A replace already there:** a class change or an opaque chunk live already holds as main has it (an earlier land wrote it, then kept its old stamp: `contended`, `unstamped`, a crash) isn't planned again, and the replace guard counts only live edits that differ from main's value, so a half-applied land lands again instead of refusing whole. Op order: pairs, inserts, moves, replaces, sets, deletes, then `order` (section 5.3, sibling order). The plugin checks every set's, attr's, tags' and assembly op's expect in one pass before it writes any of them, with no yield until the writes are done. A write can make Studio change another property by itself (`TextScaled = true` turns `TextWrapped` on); checked one at a time, the next op took that for a person's edit and the unit went `notApplied` (Boxes Inc, 12-09). A person's edit is still caught, since the checks read the state the plan judged against. Writes stay in name order, which puts the driving property first (`TextScaled` before `TextWrapped`, `Shape` before `Size`). If Studio then overrides main's value, the read-back marks the unit `contended`. A plain `set` or `attr` whose expect fails but whose value already reads as main's is ok and not written. An assembly op never skips like that: a `pivot` at its target doesn't mean what it generated is. The plugin's assembly rule (CFrame/C0/C1/PivotOffset written together with joints off) is the op group: no new grouping beyond what copy pushes already do. **Joints off** (12-10, live-121): a joint the ops can drag is off from before the first op until the references are pointed again, all in the same no-yield step. Before, joints were off only around the assembly writes. A `replace` ran first with them on and carried the old part's attachments to the new one, so an enabled `RigidConstraint` pulled its unanchored partner. An outside `Weld` re-pointed at the new part did the same. The partner's `CFrame` expect then failed and the group was refused after the replaces were in. A joint the ops can drag is one whose `Part0`/`Part1`/`Attachment0`/`Attachment1` is a `replace`, `move`, `pivot` or assembly-set target or under one, or that is such a target itself. Outside joints come from the job's `RefWalk` look, which a land opens only when it replaces something, so a land without one leaves them as before. A joint an `insert` or `replace` brings in is off before it is parented. Only these are toggled, never every joint of the unit: turning a `WeldConstraint` off and on makes Studio settle its unanchored part up to about 2.5e-4 studs away, which the exact compares read as a person's edit (since 1.3.7 the live-side compares take that as no edit: "What counts as a change"). A `set` of `Enabled` on a joint gate turned off checks its expect against the value before, and its value is what the joint gets at the end; when it fails, the joint goes back on. A `set` that turns a joint on is written at the end too, so it drags nothing meanwhile.
- **Plan-then-write, whole by default** (Stephen 12-04, decision 5): a refused unit refuses the whole land, code included, before anything is written (exit 2, `state: "refused"`); `--partial` lands the rest and leaves refused units and their stamps as they are. `--take-ours <unit>/<GateId>.<prop>` (or `<unit>/<GateId>`) settles a clash main's way; `--replace` lands units whole as before.
- **Pairing:** an id-less live instance with the same parent, name and class as an instance ours inserts (a person's hand-added part that also reached the copy) is given ours' id (`pair` op), never inserted twice; properties that differ between the two are conflicts without a base. Only a unique match on both sides pairs: with two look-alike candidates gate can't tell which is which, so ours is inserted beside them (a visible duplicate, never a guess). Live duplicate `GateId`s (a person's copy-paste) refuse the unit instead of being stripped: stripping would be a write gate can't prove right.
- **The write:** the plugin checks the whole unit's fingerprint against the read (`expectFp`, FNV over the serialization) before any op; a unit that changed since is planned once more (one retry), then `notApplied`. After the ops the plugin uploads `<id>~written` (the stamp's source), waits the settle (`GATE_LAND_SETTLE_MS`, default 2 s, at most 10 s), restores joints, points references and serializes again: a value gate wrote that reads otherwise is `contended` (the old stamp stays, so the next land shows the clash). **A Generator switch** (12-10): Studio puts back an attribute the model's generator declares when it is removed while that generator is in charge, and a switch doesn't take it away. So when a land re-points a `ProceduralModel`'s `Generator` and removes an attribute on it, the removal is marked `afterRefs`: the plugin runs it after the references, with the same compare-and-swap, and only if the Generator now points where the land meant. Its result says `late`. The plugin then waits the settle again before the read-back, so a value put back meanwhile is `contended`, not stamped. `~written` is still taken right after the first ops, so an edit made during the settle is never stamped as gate's; gate takes the late removals that went in out of it before it stamps. An older plugin ignores the mark, and the unit ends `contended` as before. A Generator a person switched in Studio that left the old value behind still clashes: main never decided on it.
- **References:** three ways per `(instance, property)`, from the sidecars (`world::land::merge_refs`). An instance this land inserts takes main's. One it replaces comes with none, so each is pointed again from the three-way: live's when main left it as base had it, main's when live did, else a clash. Any other: what main changed or cleared is sent as a compare-and-swap (`check`, `expect` = the target the plan read), so a person re-pointing it after the plan's read (the code push and settle wait run in between, and references serialize as nil, so `expectFp` can't see it) is left as they set it and the unit is `contended`; a reference main cleared is cleared (the plugin only set them before). **Inbound scan:** when a plan deletes instances, the land reads the unit again with `inbound` and the plugin walks the whole place (`game:GetDescendants`, yielding every 4000) for references into them; any refuses that delete. A `replace` in the shared place re-points inbound references at the new instance.
- **Joints across the unit edge** (`units/<id>.joints.json`): Studio's serialization drops a `Weld`/`Motor6D` whose other part is outside the unit (section 5.4); pull records each, and after an insert, replace or merge that recreates its parent the plugin makes it again. A merged land never touches the live joint (base, ours and live all lack it), and makes the joints main's sidecar gained since the stamp's commit (a sidecar change alone makes the unit pending). Not built: a joint main changed or removed is neither changed nor removed live (restore only creates a missing one).
- **`gate world adopt <unit> --shared`:** under the land lease, marks the unit at its declared path in the shared place, gives ids (as a pull in a copy), writes what it holds into the unit's file and sidecars, commits the world folder on the current branch ("world: adopt <id> from place <n>") and stamps it in the record (compare-and-swap on the record). Needs a landed record (`gate land --init --code-only` first) and a clean world folder; refuses a unit already stamped. **Stamp ancestry:** a land refuses a unit whose stamp's commit `main` doesn't contain (after one fetch), so an adopt on an unmerged branch is never merged over by main's older file.
- **Version (review fix):** gate is 0.6.0 (`world::land::MERGE_GATE`). 0.5.0 (W4a) treats `stamp.fp == live` as "nobody edited it" and lands whole, but a W4 stamp's `fp` includes the live edits a merge kept; it also drops other units' stamps and never restores joints. A land with world units warns while the place's `GateMinGate` is below 0.6.0; raising it stays the person's call. The protocol is in both the plugin and `src/lib.rs` (a unit test compares them).
- **Open after the review fixes:** a replace a land wrote but never finished (Studio closed during the settle wait) is "already there" next time: its joints are sent again (restore only makes missing ones), but its outside references read as a person's clear (base and main agree, live empty) and stay empty. Opaque chunks compare per class, so a half-applied replace of one instance of a class with another of that class still in base's bytes refuses as before.
- **Not built:** `gate world pull --from shared` (refuses, saying what to do: people's live edits stay in the place, merged around, and reach git when built into the unit in a copy); `U_*` stamps (above); a unit removed from `units.json` is not deleted from the place (it simply stops landing); a `move` into an instance this land inserts refuses as a conflict instead of ordering it; `--world-only`; joint changes and removals (above).
- Tested with fakes (`tests/world.rs`, unit tests in `merge.rs` and `land.rs`): a live edit on another property lands merged and is kept; the same property refuses whole with three values, `--take-ours` and `--replace` land it; a partly-clashing land refuses entirely and `--partial` lands the rest; a cross-unit Weld survives the insert and a later merge; a builder-script rebuild in the copy keeps its ids and lands as `set` ops (instance identity and a person's reference to it hold, their other edit survives); a hand-added part that reached the copy is paired, not inserted twice, and the next land is clean; deleting a live-edited instance refuses, `--take-ours` deletes it; a reference re-pointed both ways clashes; races (retry, same-property race, `contended`, `changedDuringLand` on `--replace`); a reference re-pointed during the land is left and `contended`, then clashes with three values; a reference main cleared is cleared; a kept instance a person moved into a deleted one refuses; a replace a half-applied land already wrote isn't planned again; a replaced instance keeps a person's reference or clashes; `adopt --shared`.
- **Moved models** (12-06, no protocol bump; measured in a hidden copy of Test Gate, landed with fakes only). A unit only moved in a copy used to refuse: `PivotTo` changes `WorldPivotData` and `ModelMeshCFrame`, no plugin can set either by those names, and a root can't be replaced per instance.
  - `WorldPivotData` is the serialized `Model.WorldPivot`, which a plugin can set: the same bytes come out, and it moves nothing, so order against the parts' `CFrame` ops doesn't matter (they go in one assembly step anyway). An unset pivot (`none`) reads as the middle of the parts, so its expect is `any` and `expectFp` guards it. Nothing sets one back to none: that still wants a replace.
  - `ModelMeshCFrame` adds up every `PivotTo` a model ever had and can't be set, `ModelMeshSize`/`ModelMeshData` are rebuilt by the engine, the `Slim*` pair was empty in all we saw (`tree::CACHES`). Merges, copy plans and change lists skip them, opaque chunks of those names included. `Tree::fingerprint` keeps them, so stamps made before still match; what asks "is it the same unit" (pull, push, status, drift, `changedDuringLand`, already there) uses `Tree::same_content`, which skips them. Left over: a live cache that changed since the stamp, or an adopt whose file kept its old caches, can say `overEdits` on `--replace`.
  - A `ProceduralModel` whose `WorldPivot` is set leaves what it generated at the old spot (`ForceGeneration` doesn't help). So it takes a `pivot` op: the plugin sets `WorldPivot` and moves everything in the `GeneratedFolder` directly under it by `new * old:Inverse()`, as absolute targets read before anything is written, the joints they can drag off (a `PivotTo` per child throws welded parts hundreds of studs off). Not `model:PivotTo`, which would move the model's own children under their own ops; not a new generation, which is what doubles content in Team Create.
  - An older plugin must never get one, nor the rest of that unit's ops without it. So the plugin says `features: ["pivot"]` in each shared read's answer (not in `begin`: serve relays a job's results as they are, so a running older serve does too), a plan with a pivot and no such feature refuses, and the apply is marked `pivotMerge` instead of `merge`, which an older plugin refuses before it writes.
  - As before (refused at a unit's root, a `replace` inside it): a `ProceduralModel` whose live pivot is none (Studio gives every one a value, as far as we saw; where its content is then wasn't measured).
- Needs live proof: the `pivot` op in the real place and in Team Create with several Studios; the plugin's merge apply, settle and read-back, the inbound scan's cost in a big place, and joint restore, in Test Gate.

## 16. What people do by hand, and where anyone still waits

**By hand (Stephen, or each person on their own PC):**
- Keep the shared place open in their Studio while lands run: a land needs a Gate plugin connected to the shared place, and no tool may start one. Agents' lands wait while it's closed.
- Update gate everywhere when a place turns W1 on (`GateMinGate`), and restart Studio after a plugin update.
- Split an existing hand-built map into units once (`gate world add` + `adopt --shared`). An agent can propose the split (by top-level model, zone folder and size) and run it; Stephen says yes, because adopt writes ids onto everyone's instances.
- Say yes to the spikes that write into the shared place (W-S3 step 3, W-S5) or upload (W-S11), and provide a second account for W-S5.
- Grant the asset-upload permission once if W-S11 shows it is needed; have a group role that may create group items.
- Say yes to any `--force`/`--take-ours`.

**Where agents and people still wait:**
- **Lands are one at a time per place** (the lease, and Hearth's `land:<placeId>` resource). A land is plan + writes + settle; big units make it longer, which is one more reason to keep them small.
- **On the landing Studio being open** (above).
- **On a copy Studio slot** (3 by default, RAM-bound) for building, testing and `gate world merge`.
- **On moderation** of uploaded meshes and images before the shared place shows them.
- **On each other only when they touch the same property** of the same instance, or the same voxels: that is a refusal to resolve, not a queue.

## 17. Open questions for Stephen

1. **Undo for lands.** Decided by W-S10: unrecorded plugin writes are folded into the person's latest undo step, so **every land is one ChangeHistory recording** in the landing Studio (Ctrl+Z there undoes the whole land and nothing else); `git revert` + land stays the way to undo a land for everyone. This applies to today's code lands and pushes into a place a person has open too (they are unrecorded now), so W1's push and record jobs get the recording in W3, ahead of world. The skill's ban on recordings stays for agents' own `execute_luau` work.
2. **GateId clutter.** **Decided 12-04: (a), every instance.** Every instance in a unit gets a `GateId` attribute that people see in Properties. (a) As designed. (b) Only where siblings share name and class (renames then refuse). Recommendation: (a), and revisit after a real map.
3. **People's live edits to owned units.** **Decided 12-04: (a), merged at the next land; (b) once W9 exists.** (a) As designed: merged at the next land, and pulled into git only when someone runs `pull --from shared`. (b) The world mirror (W9) opens a Hearth card when a person edits an owned unit. Recommendation: (a), and (b) once W9 exists.
4. **Who uploads copy-made assets** on a group place: the agent's Studio user (Stephen) with the group as creator, or a group Open Cloud key. Recommendation: group as creator through the plugin. Group API keys can't download places, but they can create assets.
5. **A land that partly clashes.** **Decided 12-04: (a), refuse the whole land; `--partial` to land the rest.** (a) As now designed: any planned refusal refuses the whole land before anything is written, `--partial` to land the rest. (b) Land everything that doesn't clash by default, `--atomic` for all-or-nothing. (a) never puts an untested combination into the shared place and costs a re-land after resolving; (b) gets more in sooner but can leave a half-landed building or code that expects a part that didn't come. Recommendation: (a).
6. **Uploading copy-made meshes when Studio prompts.** If W-S11 shows hidden copies get a prompt: (a) serve uploads through Open Cloud with the signed-in user, (b) the agent hands the upload to a person in a visible Studio. Recommendation: (a).
7. **Turning W1 on for a place with several people.** Old gates can't be made to respect the landed record. (a) Turn it on per place once everyone who pushes there has updated; until then `gate land` warns that the place has no `GateMinGate`. (b) Turn it on at once and accept that a not-yet-updated collaborator can revert landed code. Recommendation: (a); it's one message to Brennen per place.

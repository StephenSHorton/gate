# Creation mark `GateMade` (gate 0.6.1)

Status: built on branch `made-mark` (off `origin/main` 6c7f841, gate 0.6.0), fakes only. Revised after three reviews; what changed and what was turned down is in "Review notes" at the end.

## Why

Gate 0.6.0 deletes only inside a current `$path` mount. What a land delivered outside one (the record's `roots`/`rootMounts`, passed to `deliver::plan_with` as `Provenance::prev_roots`/`prev_mounts`) and the project later dropped is only listed under `kept` ("removed from the project; gate deletes only inside a $path, so delete it in Studio") and carried in `pendingRoots` (`src/deliver.rs` 1410-1450). The reason is that gate 0.5.0 set `GateFolder` on containers it **adopted**, of any class: Roblox's `Lighting.Sky`, a person's `RemoteEvent`. So `GateFolder` can't tell gate's own instances apart from adopted ones.

0.6.1 adds a creation mark: the attribute `GateMade = true`. Gate sets it only on instances it creates itself. With it, a land can delete a dropped group outside a `$path`.

**Invariant.** Outside a `$path`, a land deletes a dropped group only when two things hold for **every** member:

- it carries `GateMade`;
- it passes every check a delete inside a `$path` makes today: stamped and clean scripts, nothing foreign, no edited delivered values, never a `ROBLOX_MADE` container, whole groups or nothing, and Layer 3 provenance.

Outside a `$path` three more checks apply to every member (review notes R1, R3, R5):

- **A class with no state gate can't see.** Only `Folder`, the three script classes, `RemoteEvent`, `UnreliableRemoteEvent`, `RemoteFunction`, `BindableEvent`, `BindableFunction`, `Configuration`, and a `ValueBase` whose `GateProps` lists `Value`. A `$className` Part a designer moved has no edited delivered key, so any other class keeps the group: "may hold Studio edits gate can't see".
- **Landed by this repo.** It carries a `GateLand` of this repo's history (scripts since 0.5; from 0.6.1, folders a land creates too). Anything a plain push, another repo or a lost branch made keeps the group.
- **No other repo's roots.** The group doesn't overlap a root of another repo's `GateLanded_*` record.

And the land itself must qualify. `drop_outside` is set only when all of these hold:

- it is a `gate land` without `--force` (`check`);
- the plugin has `madeMark`;
- the place marks (`GateMinGate` >= 0.6.1);
- the record it reads was written for this same project file (`record.project`).

If any member fails, the whole group stays. It is reported under `kept` as now and stays in `pendingRoots`; a member another land wrote from history this one lacks keeps its group too, and never refuses the land. The plugin checks the whole group again at apply time, before it deletes anything.

Not changed: deletes inside a `$path` (no mark is needed there), plain pushes (they never delete outside a `$path`), and world units.

## 1. Where the plugin makes instances

Line numbers are in `plugin/Gate.server.luau` at 6c7f841. The three classes:

- **Create** sets the mark, only when the op says so (see section 4).
- **Replace** inherits the old instance's mark and never sets a fresh one.
- **Adopt** never sets the mark.

There is no backfill: no op ever adds `GateMade` to an instance that already exists.

| Line | Site | Class | 0.6.1 |
|---|---|---|---|
| 1289 | `dir`: `Instance.new(op.class)` when nothing is at the path; sets `GateFolder` (1294) | Create | `GateMade = true` iff `op.made == true`; `GateLand = op.land` when the op carries one (a land into a marking place) |
| 1275-1286 | `dir` finds an existing child: an unmarked `adoptable` Folder gets `GateFolder` (1284); anything else is only reported | Adopt | never. A Folder carrying a stray `GateMade` but no `GateFolder` isn't `adoptable` (the mark counts as an extra there, R6) |
| 1308 (+ big-source branch 1321-1334, same instance) | `put` with no existing script (`expect == nil`) | Create | `GateMade = true` iff `op.made == true`, set beside `stampScript` before `Parent` (1314) / after the write (1330) |
| 1353-1399 | `put` onto an existing script (an update, or `--adopt` over an unstamped one: `stampScript(existing)`) | Adopt / update | never. Taking over an unstamped script clears a stray `GateMade` on it (a copy-pasted gate script whose stamp was stripped) |
| 1474 (+ big-source branch 1485-1505) | `swap`: new instance replaces `old` (Folder <-> script, script class change) | Replace | `if old:GetAttribute("GateMade") == true then new:SetAttribute("GateMade", true)`, right before `replaceWith`, after the last `swapBlocker` pass of either branch. Never from `op`. A new Folder gets `GateLand = op.land` when the op carries one, as a new script does through `stampScript` |
| 1533 | `props`: `fresh` instance, used only to read class defaults, destroyed at 1567 and never parented | Probe | never |
| 1594 | `props` sets `GateProps` on an existing (maybe a person's) instance | Adopt | never |
| 1856 | `setStamp`: `ServerStorage.GateWorld` Configuration (world bookkeeping) | Internal | never. It is not in any project's `roots`, and a mark would only make it eligible for deletion |
| 2111 | `restoreJoints`: `Instance.new(j.class)` weld inside a unit | World | never |
| 2192 | world `insert`: `src:Clone()` from the unit file | World | never set. The clone carries whatever attributes the file has, verbatim (section 3.5) |
| 2214 | world `replace`: `src:Clone()` | World | as 2192 |
| 2172-2181 | world `pair`: a person's instance takes main's `GateId` | Adopt | never |
| 1946 | `SerializationService:DeserializeInstancesAsync`: the unit file's instances behind `src`/`ours` (2192, 2214, 2625) | World | never set; attributes carried verbatim |
| 2617 | world `insertUnit`: intermediate `Folder`s on the unit's path, marked `GateFolder` | World | never. Unit paths belong to world. Unmarked, these folders keep a code zone's group if one ever overlaps (section 5) |
| 2625 | world `insertUnit`: the unit (`ours`) parented whole | World | never set; carried verbatim |
| 3130 | Gate panel UI (`new`), in the dock widget, not the DataModel | UI | never |

Outside the plugin nothing makes instances in a place: `src/rbxl.rs` edits chunks of copy files, and `gate world adopt --shared` sets only `GateId` (Adopt).

## 2. Where the marks are named, and whether `GateMade` joins them

### Plugin

| Where | What | `GateMade`? |
|---|---|---|
| 231-238 constants | `STAMP`, `LAND_STAMP`, `DIR_MARK`, `PROPS` | add `local MADE = "GateMade"`, with a comment: set only on what gate created (`op.made`), inherited by swaps, never by an adopt. Also `ROBLOX_MADE` (the same list as `deliver::ROBLOX_MADE`; a `lib.rs` test checks they agree) and `DROP_CLASSES` (the classes a `dropGroup` may delete, same as `deliver::DROP_CLASSES`) |
| 344-345 `chainOf` key | `st:`/`gl:` | add `"mk:" .. tostring(s:GetAttribute(MADE) == true)`, so a mark change re-sends the script |
| 618-639 `extrasBeyond` | skips `mark`, `PROPS`, `LAND_STAMP` and the keys `GateProps` lists | **must** skip `MADE` when its value is `true` **and `i` carries `mark`**. Otherwise 0.6.1 reads its own folders as `foreign`/`extras` (section 3). Any other value (`"x"`, `false`), or `GateMade` on an instance without the mark (so an adopt can't turn it into a full mark, R6), still counts as extra |
| 640-646 `track` | reports instances carrying `DIR_MARK` or `PROPS` | no change. `GateMade` alone doesn't make a gate container, and gate always sets it together with `GateFolder` or `GateHash` |
| 660-681 `hasExtras`/`foreignOf` | | covered through `extrasBeyond`. `foreignOf`'s child test (`DIR_MARK ~= true`) is unchanged |
| 684-700 `adoptable` | | covered through `hasExtras`. Adopting never sets `MADE` |
| 1036-1050 scripts batch | `stamp`, `land`, `props` | add `made = if s:GetAttribute(MADE) == true then true else nil` |
| 1086-1105 folders batch and `fkey` | `gate`, `foreign`, `extras`, `props` | add `made` and `land` (the folder's `GateLand`) to the entry and both to `fkey` |
| 1147-1152 `stampScript` | `GateHash`, `GateLand` | unchanged. The mark is set by the create sites, not on every write |
| 1156-1163 `gateOwned`/`childNamed` | picks among same-named siblings | unchanged |
| 1233-1265 `swapBlocker` | `DIR_MARK`, `hasExtras`, `extrasBeyond(old, STAMP)` | covered through `extrasBeyond`: a marked folder or script still swaps |
| 1402-1433 `del` | a descendant with any attribute keeps the script | unchanged. Gate-made folders under a script also carry `GateFolder`, so they block exactly as today |
| 2918-2936 job loop | counts `failed` for every non-ok result | `applyOp` returns a third value, `kept`; the loop puts `kept = true` in the result and counts it apart ("1 kept"), never as not applied |
| 1435-1458 `rmdir` | `DIR_MARK`, `hasExtras` | covered through `hasExtras` |
| new `dropGroup` op | | section 4.3 |
| 892 `begin` features | `{"test", "world", "worldLand"}` | add `"madeMark"` |
| 1-60 header comment | | one paragraph on the mark and `dropGroup` |

### Serve (Rust)

| Where | `GateMade`? |
|---|---|
| `src/layout.rs` 28-45 `ScriptMsg` (`stamp`=GateHash, `land`=GateLand, `props`=GateProps) | add `#[serde(default, skip_serializing_if = "is_false")] pub made: bool`. A missing field (a 0.6.0 plugin) means false |
| `src/layout.rs` 73-96 `FolderMsg` (`gate`=GateFolder, `foreign`, `extras`, `props`) | add `made: bool`, defaulting the same way, and `land: Option<String>` (its `GateLand`). Update the `extras` doc comment: gate's own also includes `GateMade` and `GateLand` |
| `src/deliver.rs` 1-43 module doc, `Op` 58-114 | `Dir` and `Put` gain `made: bool` (skip if false); `Dir` gains `land` (only while marking); a Folder `Swap` carries `land` while marking; new `Op::DropGroup` (section 4.2); `Op::path()` gains the arm. The `Rmdir`/`Swap` doc comments ("carries nothing else", "nothing but `GateHash`") and the module doc name `GateMade` as gate's own |
| `src/deliver.rs` 247-259 `Provenance` | gains `drop_outside: bool` (the Why section: a land, not forced, `madeMark`, a marking place, the same project) and `other_roots` (every other repo's record `roots` in the place). Doc comments on `prev_roots` change: dropped ones may be deleted |
| `src/deliver.rs` 282-288 `PushOpts` | gains `mark: bool` (creates carry `made`). The struct literals in the deliver tests gain `mark: false` |
| `src/deliver.rs` 1029-1035, 1410-1450 | new planning (section 5) |
| `src/server.rs` 49-67, 181-208 protocol notes | add a "0.6.1 (no protocol bump)" block: `made`, `madeMark`, `dropGroup`, kept results |
| `src/server.rs` 546-556 `op_kind` | `Op::DropGroup` -> `"dropGroup"` |
| `src/server.rs` 559-600 `Job::report`, 498-510 `done_line` | results with `kept: true` go to `kept`, not `failed` (section 6); the event line says "N kept", not "not applied" |
| `src/server.rs` 789-798 `PushSnapshot`, 1019, 1033-1043 `land_provenance` | carries the session's `features` and the place's `GateMinGate`; sets `opts.mark` and `prov.drop_outside`. `LandPush` (744) gains `dropOutside`, the CLI's same-project-and-not-forced verdict, false when absent (an older CLI). Provenance values come from folders' `GateLand` too; `other_roots` from the other `GateLanded_*` records in `snap.attrs` |
| `src/server.rs` 1955-1966 min-gate check in the push snapshot | the `madeMark` refusal (section 3.4) |
| `src/server.rs` 1070-1090 `dry_report` | `dropGroup` entry `{"op": "dropGroup", "path", "members": n}` |
| `src/props.rs` 254 | already refuses project attributes starting with `Gate`, so a project can never deliver `GateMade` through `$attributes`. No change; add `GateMade` to the test at 463 |
| `src/record.rs` 373 (`is_record_attr("GateHash")` false) | add `assert!(!is_record_attr("GateMade"))` |
| `src/land.rs` 369-400 (`GateLand` refusals) | no change: provenance applies to the members of a group (section 5) |
| `src/lib.rs` 34-37 | new `MADE_MIN_GATE` (section 3.4) |
| `src/main.rs` 1656-1663 land warnings | new `made_gate_warning` (section 3.4); `land.dropOutside`; a `--min-gate` below 0.6.1 in a place at 0.6.1+ is refused (1374-1381) |
| `src/world/*` | none of these names the code marks: `tree.rs` 130-140 lifts only `GateId` out of `Attributes` and keeps the rest as plain attributes. So a `GateMade` inside a unit is an ordinary attribute, like `GateHash` or `GateFolder` there today. No change |
| `tests/land.rs` 23, 255-300 fake | the place model gains folders, `made` and folder `GateLand`, its `begin` lists `madeMark`, and it handles `dropGroup` (section 8) |
| `tests/mirror.rs` 1060-1115, 1180-1240 fakes | `made` in the folder and script reports; `dir`/`put` honour `made` |
| `tests/plugin/ops.luau`, `prelude.luau` | new checks (section 8). The prelude already has attributes, `FindScriptDocument` and `UpdateSourceAsync` |

## 3. What gate 0.6.0 does with `GateMade` (constraint 3)

### 3.1 The 0.6.0 plugin counts it as foreign on folders and as extras on scripts

```lua
-- plugin/Gate.server.luau 617-623 (0.6.0)
-- Attributes or tags on `i` other than `mark`, PROPS and what PROPS lists: things gate never set.
local function extrasBeyond(i: Instance, mark: string): boolean
	local stamp = propsOf(i) or {}
	for name in i:GetAttributes() do
		if name ~= mark and name ~= PROPS and name ~= LAND_STAMP and stamp["@" .. name] == nil then
			return true
```

`hasExtras(i)` is `extrasBeyond(i, DIR_MARK)` (660-662), and `foreignOf` starts with `if hasExtras(f) then return true end` (670-673). So for a 0.6.0 PC, every folder carrying `GateFolder` and `GateMade` is reported `foreign = true, extras = true` (1086-1104).

### 3.2 What follows in 0.6.0, for things a 0.6.1 PC created in the shared place

1. **Folders the project dropped are never deleted, even inside a `$path`.** Serve (`deliver.rs` 1360-1366):

   ```rust
   if f.foreign {
       out.kept.push(Refusal { ..., reason: "removed from the project but holds or carries things gate didn't write; left in place".into(), .. });
   ```

   The plugin's own `rmdir` refuses as well: `if hasExtras(inst) then return "has attributes or tags gate didn't set"` (1453-1455). Whole-or-nothing (1385-1408) then keeps everything else in that dropped folder's group.

2. **Folder -> script swaps are refused at plan time** (an `init.luau` or `index.ts` added). `swap_folder` requires `!f.extras` (`deliver.rs` 1102-1105), so the plan refuses with "carries attributes or tags gate didn't set; move them off it in Studio" (1108-1109). That refusal is in `refused` before `out.blocking` is counted (1280), so **a 0.6.0 land refuses whole**, and a push exits 2.

3. **Script -> Folder and script class-change swaps fail at apply time.** 0.6.0 serve plans them, since it doesn't know script extras, but the plugin refuses:

   ```lua
   -- swapBlocker, 1256-1258 (0.6.0)
   if extrasBeyond(old, STAMP) then
       return "has attributes or tags gate didn't set"
   ```

   The result is a `failed` op: exit 2, and the land doesn't record.

4. **Unaffected:** `put`/update (1298-1400 never read attributes), `del` of a marked script (1402-1433 looks only at the attributes of its descendants), `props`, `dir` (a marked folder found already there is just reported), and mirroring.

5. **0.6.0 serve:** `ScriptMsg` and `FolderMsg` have no `deny_unknown_fields`, so a `made` field from a 0.6.1 plugin is ignored. 0.6.0 serve never sends `made` or `dropGroup`.

6. **World:** the plugin serializes units with Studio's own serializer, with every attribute in it. `tree.rs` keeps every attribute but `GateId` as data. A mark only shows up there if a gate-made instance sits inside a unit, and then it is an ordinary attribute (as `GateHash` is today). Merge and fingerprint treat it like any other attribute. Nothing to change.

None of this is destructive: 0.6.0 only keeps or refuses. But points 1-3 break ordinary work for a 0.6.0 PC in a place where 0.6.1 has marked things, and a land from that PC refuses whole on point 2.

### 3.3 A protocol bump doesn't help

`PROTOCOL` (`src/lib.rs` 32, plugin 230) is checked only between a serve and the plugin talking to it (`server.rs` 1537-1545), and those two sit on one PC. The break above is another PC's 0.6.0 plugin meeting marks in the shared Team Create place. The only thing that keeps such a PC out is the place's `GateMinGate`.

### 3.4 Decision: mark only where `GateMinGate` >= 0.6.1; no protocol bump

- **`src/lib.rs`:** `pub const MADE_MIN_GATE: &str = "0.6.1";`. Doc comment: gates older than this read `GateMade` as a person's attribute (section 3.2), so gate writes the mark only into places that keep them out.
- **Serve decides, per push.** `opts.mark = target.place().is_some() && GateMinGate >= MADE_MIN_GATE`, where `GateMinGate` comes from `snap.attrs[MIN_GATE_ATTR]`, parsed with `record::parse_version`. `opts.mark` also needs the session's `madeMark` (else the push is refused, below). When it is set, every `Dir` and every `Put { expect: None }` the plan makes carries `made: true`. Copies and test places never get **new** marks: they report no `gateAttrs`. But a copy is the shared place's latest Team Create save byte for byte, so a copy of a marked place carries every mark the place had (R7).
- **The plugin marks only when told.** It sets `GateMade` on a create only for `op.made == true`, and on a swap only by inheritance. A 0.6.0 PC never meets a mark in the shared place until the person raises `GateMinGate` to 0.6.1, and raising it locks that PC out anyway. So 0.6.0 PCs keep working unchanged in the shared place. Two ways a 0.6.0 PC still meets marks, both non-destructive (it only keeps or refuses, as in 3.2):
  - **Its copies.** A copy of a marked place carries the marks, and the `GateMinGate` check never runs for copies (`server.rs` 1957). In such a copy a 0.6.0 PC (or a 0.6.1 serve with a 0.6.0 plugin) sees marked folders as `foreign`: dropped folders stay, and Folder <-> script swaps are refused. `docs/agents.md` says so; `gate plugin install` and updating gate fix it.
  - **A lowered `GateMinGate`.** `gate land --min-gate` below 0.6.1 in a place at 0.6.1 or newer is refused ("... marks stay; older gates would refuse swaps of what gate made"). A person can still edit the attribute in Studio; marks stay then, and 0.6.0 PCs get 3.2 points 1-3. Documented.
- **A plugin older than its serve.** With 0.6.1 serve and a 0.6.0 plugin on one PC (the plugin wasn't reinstalled), the version check sees only serve and CLI. Serve therefore refuses (409) a push into a real place whose `GateMinGate` >= `MADE_MIN_GATE` when the session's `features` lack `"madeMark"`: "the Gate plugin in Studio is older than gate (it doesn't know GateMade); run `gate plugin install`, restart Studio, and push again". Add it in the min-gate block (`server.rs` 1955-1966). This is what makes `GateMinGate` cover the plugin too.
- **Land warning.** `made_gate_warning(min)` sits beside `props_gate_warning` (`main.rs` 1658). When the land's effective min (`a.min_gate` or the place's) is below 0.6.1 **and its push left something in `pendingRoots`** (so there is something outside a `$path` the mark would let it delete; an unconditional warning would be noise on every land), it warns: "gate 0.6.1 marks what it creates (GateMade) so a land can delete what the project dropped outside a $path; it writes the mark only once the place's GateMinGate is 0.6.1, because older gates read it as someone else's attribute and refuse swaps of it. Once every PC that pushes or lands here runs 0.6.1 or newer, land once with --min-gate 0.6.1 (ask the person first)". It is the sixth warning in `docs/agents.md`.
- **No protocol bump.** Every addition is additive and fails closed:
  - `made` defaults to false on both sides;
  - `madeMark` is a `begin` feature, as `world`/`worldLand` were ("no protocol bump: additive", `server.rs` 124, 142);
  - outside deletes use a **new op name**, so a 0.6.0 plugin answers `"unknown op dropGroup"` (1600) and deletes nothing.

  `PROTOCOL` stays 10. The `lib.rs` test that checks the plugin and serve agree is unchanged.
- **Consequences, stated in the docs:**
  - What gate created before the place's `GateMinGate` reached 0.6.1 stays unmarked forever (no backfill). Outside a `$path` it is reported under `kept` as in 0.6.0.
  - The land that raises `--min-gate 0.6.1` writes `GateMinGate` after its push (`main.rs` 1828), so marking starts with the next push or land.

**Alternative for the lead to pick instead: always mark, warn only.** The plugin sets the mark on every create, whatever the place's min.
- For: marks start at once, everywhere, including copies.
- Against: every 0.6.0 PC in such a place gets points 1-3 of section 3.2 (refused swaps, whole land refusals, folders that are never cleaned up) until the person raises the min.

I recommend the gated version; it is what "keep 0.6.0 PCs working" asks for.

### 3.5 World and the mark

World jobs never set `GateMade`. A unit file can still hold a gate-made instance: one pulled from a copy of a marked place (copies carry the place's marks, 3.4), or one adopted `--shared` from a marked place. `insert`/`replace` clones carry the attribute verbatim; stripping it would rewrite Studio's bytes and make every merge show an `attr` change. Landing such a unit into a place below 0.6.1 puts marks in front of 0.6.0 PCs (3.2 points 1-3): documented, not refused.

This never lets a code delete reach world instances. A code delete outside a `$path` needs the item reported (`GateFolder`/`GateHash`), inside a code zone, landed by this repo, and passing every check in sections 4.3 and 5. And every instance of a unit carries `GateId` (its root `GateUnit` too), which `dropGroup` refuses outright ("belongs to world unit ..."), besides `extrasBeyond` already counting it as an extra. Derived subtrees carry no `GateId`, but they hold no gate marks of their own either (they are regenerated), and a `GeneratedFolder`/`ProceduralModel` is not a class a `dropGroup` deletes.

## 4. Wire shapes

### 4.1 Serve to plugin, creates

```json
{"op": "dir", "path": ["Workspace", "Arena"], "class": "Folder", "made": true, "land": "a448953e75ff:9eae6d8..."}
{"op": "put", "path": ["Workspace", "Arena", "Spawner"], "class": "Script", "source": "...", "stamp": "<blob>", "expect": null, "made": true, "land": "a448953e75ff:9eae6d8..."}
```

`made` is absent when false: an update `put`, or any push where `opts.mark` is off. `swap` never carries it. `dir`'s `land` (and a Folder `swap`'s) is sent only by a land while `opts.mark` is on, so a place below 0.6.1 never gets folders with `GateLand` (0.6.0's `extrasBeyond` skips `GateLand`, older ones may not).

### 4.2 Serve to plugin, the delete outside a `$path`

```rust
/// Delete a dropped group outside every `$path` (only from `gate land`, only to a plugin with
/// `madeMark`): `path` is the group's root, `members` everything gate saw in it (root included),
/// each with what the plugin must find. The plugin deletes the root (and so all of it) only
/// if every descendant is a listed member and every member passes; otherwise nothing.
DropGroup { path: Vec<String>, members: Vec<Member> },

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Member {
    /// A gate script: class, Source must equal `expect`, `GateLand` must equal `land`.
    Script { path: Vec<String>, class: String, expect: String, land: String, texts: BTreeMap<String, String> },
    /// A gate container (`GateFolder`) of class `class`, `GateLand` equal to `land`.
    Folder { path: Vec<String>, class: String, land: String, texts: BTreeMap<String, String> },
}
```

`texts` (left out when empty) is, for every `GateProps` key stamped by hash (a string of 1024 characters or more), the live text serve saw and hashed to the stamp. The plugin requires `readKey(inst, key) == text`, so a long string edited after the plan is never deleted (R2). `land` is the `GateLand` serve saw; the plugin requires it unchanged, so a member another repo's land restamped since is kept (R6).

Example:

```json
{"op": "dropGroup", "path": ["ReplicatedStorage", "Old"], "members": [
  {"kind": "folder", "path": ["ReplicatedStorage", "Old"], "class": "Folder", "land": "a448953e75ff:9eae..."},
  {"kind": "folder", "path": ["ReplicatedStorage", "Old", "Net"], "class": "RemoteEvent", "land": "a448953e75ff:9eae..."},
  {"kind": "script", "path": ["ReplicatedStorage", "Old", "Client"], "class": "ModuleScript", "expect": "return {}\n", "land": "a448953e75ff:9eae..."}
]}
```

Members are absolute paths, sorted shallow to deep. There is no `dropEdited`: `drop_outside` needs a land that isn't forced, and outside a `$path` any edit keeps the group.

**Why a new op and not a flag on `del`/`rmdir`.** A 0.6.0 plugin ignores an unknown field, so `{"op": "del", "outside": true}` would delete with no mark check and no group check. An unknown op fails closed. Checking the whole group before deleting anything also needs the group in one op: `applyOp` runs one op at a time (2914-2935).

### 4.3 Plugin `dropGroup` (new branch in `applyOp`, no yield anywhere)

1. Resolve the parent of `path` with `resolve(path, #path - 1)`; no parent means the group is gone: success, as `del`/`rmdir` answer "already gone". Among the parent's children named `path[#path]`: none is success too; more than one refuses "two instances at <path> (duplicated?)".
2. Build the group's live set: the root plus `root:GetDescendants()`, each keyed by its names from the service down joined with `"\0"` (a name may hold a `.`, R8). A key held twice refuses "two instances at <p> (duplicated?)".
3. The live set must equal the member set:
   - a descendant not listed refuses: "<p> is in it and gate didn't plan it (added since gate looked?)". This catches a person's Part under a gate script, which serve can't see;
   - a listed member that is missing refuses: "<p> went since gate looked".
4. Every member must pass:
   - `GateMade == true` ("<p> isn't something gate made") and `ClassName == member.class`;
   - no `GateId` or `GateUnit` attribute ("<p> belongs to a world unit"; R7);
   - a class in `DROP_CLASSES`, and a `ValueBase` only when its `GateProps` lists `Value` ("<p> is a <class>, which may hold Studio edits gate can't see"; R1);
   - `tostring(GateLand) == member.land` ("<p> was landed again since gate looked");
   - every `texts` key reads exactly that text, and `editedKeys(inst, propsOf(inst) or {})` is empty;
   - **Script:** `GateHash ~= nil`; `sourceOf(inst) == member.expect`; not `extrasBeyond(inst, STAMP)`, which is stricter than in-`$path` `del` because a person's tag or attribute keeps it outside a `$path`; not open in an editor (`FindScriptDocument`).
   - **Folder:** `GateFolder == true`; not `hasExtras`; not a Roblox-made container (name equals class and the class is in the plugin's `ROBLOX_MADE`).
5. If everything passes, `root:Destroy()`: one call, all or nothing. Otherwise nothing is touched, and the answer is `{ok = false, kept = true, reason = "<member>: <why>; nothing in <path> was deleted"}`. `applyOp` returns a third value, `kept`, and the job loop passes it through.

The mirror needs no change. The next sweep sees the scripts' chains gone and sends `removed` (1026-1030); the folders go through `pendingRemoved` (1076-1081).

## 5. Planning a delete outside a `$path` (`deliver::plan_with`)

This replaces the report-only block at 1410-1450 when `prov.drop_outside` is set. Without it (a plain push, where `prov` is None and so there are no zones; a plugin without `madeMark`; a place below 0.6.1; `gate land --force`; a record another project file wrote), today's reporting stays exactly as it is, byte for byte.

- **Zones:** unchanged (1417-1420). These are the previous roots the project dropped, plus former mounts that are plain nodes now.
- **Droppable:** `droppable(a)` = `a` lies in a zone, and the project doesn't have it (`!desired.insts.contains_key(a)`), and it isn't inside a current mount (`!in_mount(a)`), and it isn't a Roblox-made container (last name == class, class in `ROBLOX_MADE`; the class comes from `folders` or `chain_class`).
  - So a former mount that is still a project node is not droppable itself; its dropped children are.
  - A Roblox container is never a group; its gate-made children are each their own group.
- **Group of a live script or reported folder `p`:** its shallowest droppable ancestor, `p` included. Groups are disjoint and never overlap the deletes inside a `$path`, which only reach paths inside mounts.
- **Members:** every live script (all of `live.scripts`, not the deduplicated `by_path`) and every reported folder under the group root `G`, `G` included.
- **A group goes (`Op::DropGroup`) only if all of these hold**, checked in this order (the first that fails names the reason):
  - `G` itself is a reported member. An unreported container (made by hand, or an unmarked one from gate 0.2.x) keeps the group.
  - `G` overlaps no root of another repo's `GateLanded_*` record (`prov.other_roots`; R3).
  - No two members, or a member and any other reported instance, share a path.
  - Every chain link strictly between `G` and a member is itself a member, so no unmarked container sits in between.
  - **Every member:**
    - `made`;
    - a class in `DROP_CLASSES` (a `ValueBase` only with `Value` in its stamp; R1);
    - `land` is a `GateLand` of this repo (`parse_land_stamp`, repo id = `prov.stamp`'s) that Layer 3 doesn't block (`prov.foreign`, built from scripts' and folders' `GateLand`). A member another land wrote from history this land lacks keeps the group under `kept`; it is never counted in `provenance` and never refuses the land (R4);
    - `edited_keys(props)` is empty, and every hash key's text was reported (else `edited_keys` counts it edited).
  - **Script member:** `stamp.is_some()` and `stamp_matches(stamp, source)`.
  - **Folder member:** `gate && !foreign`; not Roblox-made; the reported instance for its path. A props-only instance (`gate == false`, a person's own that gate only set values on) keeps the group.
- **Otherwise** the group stays (section 6).
- **Order:** `DropGroup` ops join `dels`, deepest first by root path (1462-1464). They come after every create, swap and props op.

## 6. What gets reported, and pending

- **A group that goes:** one plan entry `{"op": "dropGroup", "path": "<G>", "members": n}`. When applied it counts once in `applied`.
- **A group kept by the plan:** a `kept` entry at each of the shallowest of gate's own things in it (stamped scripts, gate folders), which is what 0.6.0 names today (1435-1449). The reason names the first member that keeps it, so a person knows what to look at:
  - no mark: "removed from the project; <member> was made before this place's GateMinGate reached 0.6.1 (or adopted), so gate can't tell it is its own: delete <G> in Studio (ask the person first)". For `member == G` the text says "it";
  - unreported root or link: "removed from the project, but <link> isn't gate's; delete <G> in Studio (ask the person first)";
  - another repo: "removed from the project, but another repo's land (<id>) delivers <root>; left in place";
  - class: "removed from the project, but <member> is a <class>, which may hold Studio edits gate can't see; delete <G> in Studio (ask the person first)";
  - not landed by this repo: "removed from the project, but <member> wasn't delivered by a land of this repo (a plain push, or another repo); delete <G> in Studio (ask the person first)";
  - provenance: "removed from the project, but <member>: <why>; left in place";
  - edited: "removed from the project, but <member>: <keys> edited in Studio (or its text); left in place";
  - foreign or extra child: "removed from the project, but <member> holds or carries things gate didn't write; left in place";
  - duplicate: "removed from the project, but two instances are at <member> (duplicated?); delete one in Studio".
  - A Roblox container and a person's props-only instance are still never named as the thing to delete, as today.
- **A group the plugin kept at apply time:** its result carries `kept: true`. `Job::report` (`server.rs` 559-574) adds `{path: G, reason: "left in place: <plugin reason>"}` to `kept` and leaves it out of `failed` and `applied`; `done_line` says "N kept". So `push_exit` (`main.rs` 1046-1055) stays 0 and the land records, consistent with `kept` being "reported, never a failure" (agents.md 102). A race or an unseen child doesn't fail every later land.
- **`pendingRoots`:** unchanged code. A zone stays pending while anything of gate's own is in it, and the root of a planned `DropGroup` is gate's own, so a zone with a planned drop stays pending too. It leaves the record at the first land that finds it empty. That needs a land that runs: a land of an unchanged `main` stops at `alreadyLanded`, so the zone stays in the record until `main` moves (or `--again`). The plan needs no feedback from apply.

## 7. Documentation changes

- **`docs/agents.md`:**
  - 97: "Five warnings" becomes six, adding the `GateMinGate` below 0.6.1 one (section 3.4).
  - 111-119: add `{"op": "dropGroup", "path": ..., "members": n}` to the plan example, plus a line: "`dropGroup`: (land only) a group a previous land delivered outside every `$path` that the project dropped, deleted whole: everything in it is gate-made (`GateMade`), landed by this repo and untouched".
  - 102 (`kept`): add that a group the plugin refused at apply also lands here ("left in place: ...").
  - 478-481 (Folders): gate 0.6.1 marks what it creates with `GateMade` in places whose `GateMinGate` is 0.6.1 or newer, and swaps keep it. Adopted containers and folders made before then never carry it. `GateMade` (on an instance gate marked) and `GateLand` count as gate's own attributes, like `GateFolder`.
  - 494 (gate's own attributes don't stop a swap), 506-507 (Swaps: "carries no attributes or tags of its own", "besides `GateHash`"): name `GateMade` and `GateLand` as gate's own.
  - 495: "outside a `$path`, `--force` doesn't reach it" stays true; reword it for the new rule.
  - 499: rewrite. Deletes happen inside a `$path` (a push or a land) and, from 0.6.1, outside one by a land, but only for a dropped group whose every member gate made (`GateMade`), this repo landed, and nobody changed, whole or nothing, of classes with nothing gate can't see. Anything else is listed under `kept` with what keeps it, and stays pending. Accepted: a person's duplicate of a gate-made script carries the mark, so a clean duplicate inside a dropped group goes with it, as a clean duplicated stamped script inside a `$path` does today.
  - Copies: a copy of a marked place carries its marks; a 0.6.0 PC (or plugin) refuses swaps there.
  - 387-388: add a third bullet, "Raise `GateMinGate` to 0.6.1 so gate marks what it creates".
  - 406 (`GateMinGate`): a push into a place at 0.6.1+ also needs the current plugin (the `madeMark` refusal), a `--min-gate` below 0.6.1 is refused there, and add both messages to the errors table near 422.
- **`skill/SKILL.md` 170:** one sentence: 0.6.1 needs `GateMinGate` 0.6.1 before lands clean up outside `$path`s; still the person's call. The `lib.rs` skill test keeps commands in step.
- **Repo `CLAUDE.md`:**
  - the "Writes to the place" bullet: deletes are also land-only `dropGroup`s of `GateMade` groups outside a `$path`;
  - the "Properties" bullet's min-gate list: `MADE_MIN_GATE`.
- **`src/server.rs` protocol doc:** a "0.6.1 additions (no protocol bump)" block, and the protocol 3/4 text ("no other attribute or tag", "carries no attribute or tag but `GateHash`") names `GateMade`/`GateLand` as gate's own.
- **`src/deliver.rs`:** module doc and the `Rmdir`/`Swap` comments (83-91, 17-22).
- **Plugin header:** one paragraph; `DIR_MARK`'s comment ("creates (or adopts)") says adopted ones never get `GateMade`.

## 8. Tests to add

All targeted. Run them with `CARGO_TARGET_DIR=C:/Users/4step/projects/gate-wt/made-target`.

### Unit tests, `src/deliver.rs` (`cargo test --lib deliver::`)

Helpers: folders and scripts with `made` and `land`; `prov` with `drop_outside: true` and this repo's stamp. The existing `PushOpts { .. }` literals gain `mark: false`.

1. `made_groups_outside_a_path_drop_whole`: a dropped former mount `ReplicatedStorage.Old` holding a made folder `Net` and a made, clean, stamped, landed script. One `DropGroup` at `ReplicatedStorage.Old` with three members, shallow to deep; no `kept`; `pending_roots` still holds the zone.
2. `one_unmarked_member_keeps_the_group`: the same with one script `made: false`. No delete ops; one `kept` at `ReplicatedStorage.Old` naming that script; zone pending; `!refuses_land()`.
3. `an_adopted_sky_is_never_dropped`: `Lighting.Sky` `gate: true, made: false`. Kept as in 0.6.0.
4. `outside_groups_keep_for_every_reason`, table-driven, each keeping the group with its reason: an edited script; an edited `GateProps` key on a folder; a long text not reported; a foreign folder; a props-only instance; two same-named made scripts; an unreported container between the root and a script; a Part (`$className`); an `ObjectValue`/`StringValue` without `Value` stamped; a script without `GateLand` (a plain push); a member landed by another repo; a group overlapping another repo's root.
5. `outside_force_changes_nothing`: `PushOpts { force: true }` still keeps the edited script.
6. `another_lands_script_in_a_dropped_group_keeps_it`: the member's `GateLand` is foreign: kept, `provenance == 0`, `!refuses_land()`, no ops.
7. `roblox_containers_are_never_a_group`: zone `StarterPlayer.StarterPlayerScripts` with two made scripts in it. Two `DropGroup`s, one per script, and none at the container.
8. `former_mount_now_a_node_drops_its_children`: `prev_mounts` holds `ReplicatedStorage.TS`, which the project now has as a plain node. Its dropped made children are dropped as groups; `TS` stays.
9. `no_drop_without_drop_outside`: `plan()` (no prov) and `drop_outside: false` give today's reporting, byte for byte.
10. `creates_carry_made_only_when_marking`: `PushOpts { mark: true }`. `Dir` and `Put { expect: None }` carry `made`; update `Put`, `Swap` and `Props` don't. With `mark: false` none do. `Dir` carries `land` only when marking in a land.
11. In-`$path` unchanged: the existing tests pass untouched. Add one case where a made folder inside a mount is `rmdir`ed as before.

### Other unit tests

- `src/layout.rs`: `ScriptMsg`/`FolderMsg` without `made` deserialize to false, and serialize without it.
- `src/lib.rs`: `MADE_MIN_GATE` parses, is no newer than `CARGO_PKG_VERSION`, and `min_gate_refusal(Some(MADE_MIN_GATE), "0.6.0")` is `Some`; the plugin's `ROBLOX_MADE` and `DROP_CLASSES` lists equal `deliver`'s.
- `src/server.rs`: `opts.mark`/`drop_outside` follow features, `GateMinGate`, `check` and `dropOutside`, and are off for copies; the `madeMark` refusal applies only in places at or above 0.6.1; `Job::report` and `done_line` move `kept: true` results into `kept`; `other_roots` reads other repos' records.
- `src/props.rs` 463 and `src/record.rs` 373: the reserved-name assertions above.

### `tests/plugin_luau.rs` + new `tests/plugin/made.luau`

New test `plugin_made_mark_and_drop_group`. It runs the real plugin under `luau.exe` and checks:

- `dir`/`put` with `made = true` set `GateMade`; without it they don't. `dir`'s `land` sets `GateLand`. A `dir` finding an existing Folder (adopt) never sets it, and a Folder carrying a stray `GateMade` without `GateFolder` isn't adopted.
- `swap`: a marked old Folder gives a marked new script, and an unmarked one an unmarked script. Script -> Folder keeps the mark.
- `hasExtras`/`foreignOf` ignore `GateMade = true` on a marked folder and count `GateMade = "x"`.
- The scan reports `made` for folders and scripts, and the sweep key changes when the mark does.
- `dropGroup`:
  - a clean group is destroyed whole; a gone root answers success;
  - each of these leaves **every** instance in place and answers `kept = true` with the member named: one member unmarked, a Part under a script, an edited Source, a tag on a script, an open document, a missing member, a same-named sibling of the root, a same-named pair inside, a member carrying `GateId`, a changed `GateLand`, a changed long text, a `StringValue` without `Value` stamped.
- An unknown op still answers `unknown op` (the fail-closed path a 0.6.0 plugin takes).

### `tests/land.rs` (`cargo test --test land -- <names>`)

The fake gains folders, `made`, folder `GateLand` and `dropGroup`. Its `begin` lists `madeMark` unless a test drops it, and the fake place's `gateAttrs` carry `GateMinGate`.

- `land_drops_a_dropped_root_gate_made_outside_a_path`, with `GateMinGate` 0.6.1:
  - land 1 delivers `ReplicatedStorage.Old` outside the `$path` (marks set);
  - land 2 of a new commit without it plans and applies one `dropGroup`, exits 0, `pendingRoots` holds the zone;
  - land 3 of another new commit records no pending zone (the same `main` would stop at `alreadyLanded`).
- `below_made_min_gate_nothing_is_marked_and_dropped_roots_stay_kept`: `GateMinGate` 0.6.0. No `made` on ops, and land 2 lists `kept` as 0.6.0 does.
- `a_group_the_plugin_keeps_is_kept_not_failed`: the fake answers `kept: true`. Report `kept`, exit 0, the record moves, the zone stays pending.
- `a_plugin_without_made_mark_gets_no_drop_and_is_refused_at_made_min_gate`: a place at 0.6.1 refuses the push with the `gate plugin install` message.
- `gate_min_gate_refuses_older_gates` (existing) lands `--min-gate <CARGO_PKG_VERSION>` (0.6.1 now) and then pushes: it keeps passing because the fake's `begin` lists `madeMark`.

### `tests/mirror.rs`

Not added: `a_plain_push_never_drops_outside_a_path` is covered by deliver test 9 (a plain push has no `Provenance`, so no zones and no `drop_outside`) and by server's unit test that `drop_outside` needs a land. The mirror fakes report no `made`, which defaults to false.

Never `tests/world.rs` for this; the world path is unchanged.

## Review notes

Three reviewers attacked the first version of this design. What changed (R numbers are used above):

- **R1, edits gate can't see (accepted).** Every edit check compares only the keys `GateProps` lists. A `$className` Part outside a `$path` that a designer moved, resized and recoloured passes them all. Outside a `$path` a member must now be of a class whose state gate sees: `deliver::DROP_CLASSES` (Folder, scripts, remotes, bindables, Configuration) and a `ValueBase` whose stamp lists `Value`. Scripts' `Enabled` is not checked; a disabled dropped script goes, as inside a `$path` today. The alternative (compare every property with a fresh instance) was turned down: reading every property of every class through the plugin is a large surface for one edge.
- **R2, long strings re-checked at apply (accepted for `dropGroup`).** Members carry `texts`. The same gap in in-`$path` `del`/`rmdir` is older than this change and the design leaves in-`$path` deletes unchanged; not touched here.
- **R3, whose zone is it (accepted).** A land of another project file in the same repo inherited the record's zones and could drop the other project's trees; `drop_outside` now needs `record.project` to equal this land's project (the CLI sends `dropOutside`). Not enough alone: the record write used to carry the old record's `pendingRoots` (and its `roots`, when the project didn't load) into a record stamped with this land's project, so the next land of it passed the check with the other project's zones. Those are now carried only when `record.project` names this project (`same_project` in `main.rs`); otherwise they are listed under `kept` once and forgotten. A group's root is always one of gate's own things (`gates` in `plan_drops`), never a person's instance at a dropped node (props-only or unreported), so `kept` never names one to delete and gate's own things inside it can still drop. Another repo's live tree in a zone (repo A dropped `ReplicatedStorage.Remotes`, repo B now delivers it and B's `dir` found A's instances) is kept when the group overlaps a root of another `GateLanded_*` record, and members must carry this repo's `GateLand`.
- **R4, `--force` and provenance (accepted).** `gate land --force` sends `check: false`, which empties Layer 3's foreign set, so the first design's "`--force` never reaches these deletes" was wrong. `drop_outside` now needs `check`. A provenance-blocked member outside a `$path` only keeps its group (under `kept`): the first design made it refuse the whole land, which would have turned every 0.6.0 record whose zone holds another repo's landed script into a land that refuses whole after upgrading.
- **R5, no provenance on folders and plain-pushed scripts (accepted).** Lands now set `GateLand` on what `dir` creates (and on a Folder a swap makes) while marking, folders report it, and every member of a group must carry a `GateLand` of this repo's history that Layer 3 allows. A hotfix plain-pushed into a zone, or a RemoteEvent another repo made there, keeps the group.
- **R6 (accepted).** `extrasBeyond` skips `GateMade` only on an instance carrying the mark, so a stray `GateMade` can't be adopted into a full mark; `put --adopt` clears a stray `GateMade` on the script it takes over. Members carry the `GateLand` serve saw and the plugin requires it unchanged.
- **R7, copies carry marks (accepted).** Sections 3.4 and 3.5 said copies are never marked; a copy is the place's save byte for byte. The safety argument now rests on the plugin's whole-group check, and `dropGroup` refuses any member carrying `GateId`/`GateUnit`. A 0.6.0 PC's copies of a marked place keep or refuse (never delete) and that is documented.
- **R8, dotted keys (accepted).** `dropGroup` keys paths by names joined with `"\0"`.
- **R9, `GateMinGate` lowered after marks exist (accepted in part).** `gate land --min-gate` below 0.6.1 in a place at 0.6.1+ is refused, naming why. A person editing the attribute in Studio can't be stopped; documented. The suggested extra warning when a place below 0.6.1 reports marked instances was left out: the land doesn't see the plugin's folder reports, and the cases are the same edit by hand.
- **R10, world carries marks into lower places (documented).** See 3.5.
- **R11, version bump (accepted).** Cargo.toml and Cargo.lock go to 0.6.1; `MADE_MIN_GATE` is that version, and the land fake's `begin` lists `madeMark` so `gate_min_gate_refuses_older_gates` keeps passing.
- **R12, `kept` counted as not applied (accepted).** `done_line` and the plugin's job loop count `kept` results apart.
- **R13, the plugin has no `ROBLOX_MADE` (accepted).** Added, with `DROP_CLASSES`, and a `lib.rs` test that both lists match serve's.
- **R14, zero matches at the root (accepted).** "Already gone" is success, as in `del`/`rmdir`.
- **R15, land 3 can't run on the same `main` (accepted).** Tests make a new commit per land; section 6 says a pending zone stays in the record until `main` moves.
- **R16, missed sites and comments (accepted).** The `DeserializeInstancesAsync` row, the agents.md swap lines, the deliver and server doc comments and the `DIR_MARK` comment are in sections 1 and 7. The `PushOpts` literals gain `mark: false`.

Turned down:

- **Make the mark identify its owner (`GateMade = "<repoId>:<project>"`).** The lead specified `GateMade = true`. Ownership is what `GateLand` already carries; requiring this repo's `GateLand` on every member, plus the same-project and other-roots checks, covers the same cases without a second identity scheme.
- **Refuse every push from a plugin without `madeMark`, copies included.** It would refuse every push from fakes and plugins that predate 0.6.1, in copies of places that hold no marks at all, and what it prevents is non-destructive (keeps and refusals). Pushes into a real place at 0.6.1+ are refused; copies are documented.
- **Re-check long texts in in-`$path` `del`/`rmdir`.** Older than this change, and outside it (R2).

## Review round 2 (12-05): stopped, not merged

A second adversarial review (3 lenses, each finding checked by 3 skeptics) confirmed seven
problems on top of round 1's three, five of them wrong deletes:

1. Two project files of one repo share a node outside a `$path`: a land of Q deletes what P still
   delivers. The record is one per repo and holds only the last project's roots; `other_roots`
   skips this repo's own record, and every member carries this repo's `GateLand`.
2. Another repo delivering the same tree through a service-level `$path` mount is invisible:
   `roots()` leaves out service mounts and what is inside them, so `other_roots` finds no overlap.
3. The other-repo overlap check runs at plan time against serve's cached `ServerStorage`
   attributes; leases are per repo, so another repo can land between the plan and the apply, and
   the plugin's `dropGroup` never re-reads the `GateLanded_*` records.
4. A plain push updating a landed script or value keeps the old `GateLand` beside a fresh stamp,
   so a hotfix in a zone passes every check (contradicts R5).
5. An optional `$path` whose folder is missing in the land worktree makes a still-declared former
   mount a zone; 0.6.0 only listed it under `kept`.
6. `dropGroup` resolves the parent through `childNamed`, which picks a same-named sibling
   silently; the wrong parent means "already gone", reported as applied with nothing kept.
7. `extrasBeyond` skips `GateMade` whenever it is present, so an adopt of a Folder carrying a stray
   `GateMade` (copied, or set by hand) promotes it to a full creation mark (contradicts R6).

**Root cause.** Inside a `$path` the mount says whose tree it is. Outside one, the plan infers
"this project dropped it" and "nobody else delivers it" from one per-repo record read at plan
time. All five wrong deletes are that inference failing, so per-finding fixes keep surfacing new
cases (as 0.6.0's five rounds did).

**Decision owed (Stephen).** Outside a `$path` stays report-only (`kept`, as 0.6.0) until
ownership is recorded per project (which project file delivered each instance, kept current by
plain pushes too) and checked at apply time in the plugin, not inferred at plan time.

**Version.** This branch claims 0.6.1 and `MADE_MIN_GATE = "0.6.1"`, but 0.6.1 was released from
main without it (chunked replies, pull fixes). Renumber before any merge: a gate without mark
handling must never satisfy the mark floor.

**Open.** The land suite on this branch failed `a_second_clone_lands_into_a_place_served_from_the_first`
(a 60 s read timeout) in two of three runs, and one run hung; d7b54ea raised the CLI wait to 180 s
but the cause was not measured. Compare against main's full-suite baseline before trusting it.

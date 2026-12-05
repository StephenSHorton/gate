# Creation mark `GateMade` (gate 0.6.1)

Status: design, not built. Branch `made-mark`, off `origin/main` 6c7f841 (gate 0.6.0).

## Why

Gate 0.6.0 deletes only inside a current `$path` mount. What a land delivered outside one (the record's `roots`/`rootMounts`, passed to `deliver::plan_with` as `Provenance::prev_roots`/`prev_mounts`) and the project later dropped is only listed under `kept` ("removed from the project; gate deletes only inside a $path, so delete it in Studio") and carried in `pendingRoots` (`src/deliver.rs` 1410-1450). The reason is that gate 0.5.0 set `GateFolder` on containers it **adopted**, of any class: Roblox's `Lighting.Sky`, a person's `RemoteEvent`. So `GateFolder` can't tell gate's own instances apart from adopted ones.

0.6.1 adds a creation mark: the attribute `GateMade = true`. Gate sets it only on instances it creates itself. With it, a land can delete a dropped group outside a `$path`.

**Invariant.** Outside a `$path`, a land deletes a dropped group only when two things hold for **every** member:

- it carries `GateMade`;
- it passes every check a delete inside a `$path` makes today: stamped and clean scripts, nothing foreign, no edited delivered values, never a `ROBLOX_MADE` container, whole groups or nothing, and Layer 3 provenance.

If any member fails, the whole group stays. It is reported under `kept` as now and stays in `pendingRoots`. The plugin checks the whole group again at apply time, before it deletes anything.

Not changed: deletes inside a `$path` (no mark is needed there), plain pushes (they never delete outside a `$path`), and world units.

## 1. Where the plugin makes instances

Line numbers are in `plugin/Gate.server.luau` at 6c7f841. The three classes:

- **Create** sets the mark, only when the op says so (see section 4).
- **Replace** inherits the old instance's mark and never sets a fresh one.
- **Adopt** never sets the mark.

There is no backfill: no op ever adds `GateMade` to an instance that already exists.

| Line | Site | Class | 0.6.1 |
|---|---|---|---|
| 1289 | `dir`: `Instance.new(op.class)` when nothing is at the path; sets `GateFolder` (1294) | Create | `GateMade = true` iff `op.made == true` |
| 1275-1286 | `dir` finds an existing child: an unmarked `adoptable` Folder gets `GateFolder` (1284); anything else is only reported | Adopt | never |
| 1308 (+ big-source branch 1321-1334, same instance) | `put` with no existing script (`expect == nil`) | Create | `GateMade = true` iff `op.made == true`, set beside `stampScript` before `Parent` (1314) / after the write (1330) |
| 1353-1399 | `put` onto an existing script (an update, or `--adopt` over an unstamped one: `stampScript(existing)`) | Adopt / update | never |
| 1474 (+ big-source branch 1485-1505) | `swap`: new instance replaces `old` (Folder <-> script, script class change) | Replace | `if old:GetAttribute("GateMade") == true then new:SetAttribute("GateMade", true)`. Copy it right after the last `swapBlocker` pass and before `replaceWith`: after the second check in the big-source branch (1499), where `new` is already parented under `"<name> (gate swap)"`. Never from `op` |
| 1533 | `props`: `fresh` instance, used only to read class defaults, destroyed at 1567 and never parented | Probe | never |
| 1594 | `props` sets `GateProps` on an existing (maybe a person's) instance | Adopt | never |
| 1856 | `setStamp`: `ServerStorage.GateWorld` Configuration (world bookkeeping) | Internal | never. It is not in any project's `roots`, and a mark would only make it eligible for deletion |
| 2111 | `restoreJoints`: `Instance.new(j.class)` weld inside a unit | World | never |
| 2192 | world `insert`: `src:Clone()` from the unit file | World | never set. The clone carries whatever attributes the file has, verbatim (section 3.5) |
| 2214 | world `replace`: `src:Clone()` | World | as 2192 |
| 2172-2181 | world `pair`: a person's instance takes main's `GateId` | Adopt | never |
| 2617 | world `insertUnit`: intermediate `Folder`s on the unit's path, marked `GateFolder` | World | never. Unit paths belong to world. Unmarked, these folders keep a code zone's group if one ever overlaps (section 5) |
| 2625 | world `insertUnit`: the unit (`ours`) parented whole | World | never set; carried verbatim |
| 3130 | Gate panel UI (`new`), in the dock widget, not the DataModel | UI | never |

Outside the plugin nothing makes instances in a place: `src/rbxl.rs` edits chunks of copy files, and `gate world adopt --shared` sets only `GateId` (Adopt).

## 2. Where the marks are named, and whether `GateMade` joins them

### Plugin

| Where | What | `GateMade`? |
|---|---|---|
| 231-238 constants | `STAMP`, `LAND_STAMP`, `DIR_MARK`, `PROPS` | add `local MADE = "GateMade"`, with a comment: set only on what gate created (`op.made`), inherited by swaps, never by an adopt |
| 344-345 `chainOf` key | `st:`/`gl:` | add `"mk:" .. tostring(s:GetAttribute(MADE) == true)`, so a mark change re-sends the script |
| 618-639 `extrasBeyond` | skips `mark`, `PROPS`, `LAND_STAMP` and the keys `GateProps` lists | **must** skip `MADE` when its value is `true`. Otherwise 0.6.1 reads its own folders as `foreign`/`extras` (section 3). Any other value (`"x"`, `false`) still counts as extra |
| 640-646 `track` | reports instances carrying `DIR_MARK` or `PROPS` | no change. `GateMade` alone doesn't make a gate container, and gate always sets it together with `GateFolder` or `GateHash` |
| 660-681 `hasExtras`/`foreignOf` | | covered through `extrasBeyond`. `foreignOf`'s child test (`DIR_MARK ~= true`) is unchanged |
| 684-700 `adoptable` | | covered through `hasExtras`. Adopting never sets `MADE` |
| 1036-1050 scripts batch | `stamp`, `land`, `props` | add `made = if s:GetAttribute(MADE) == true then true else nil` |
| 1086-1105 folders batch and `fkey` | `gate`, `foreign`, `extras`, `props` | add `made` to the entry and `"\0m:" .. tostring(made)` to `fkey` |
| 1147-1152 `stampScript` | `GateHash`, `GateLand` | unchanged. The mark is set by the create sites, not on every write |
| 1156-1163 `gateOwned`/`childNamed` | picks among same-named siblings | unchanged |
| 1233-1265 `swapBlocker` | `DIR_MARK`, `hasExtras`, `extrasBeyond(old, STAMP)` | covered through `extrasBeyond`: a marked folder or script still swaps |
| 1402-1433 `del` | a descendant with any attribute keeps the script | unchanged. Gate-made folders under a script also carry `GateFolder`, so they block exactly as today |
| 1435-1458 `rmdir` | `DIR_MARK`, `hasExtras` | covered through `hasExtras` |
| new `dropGroup` op | | section 4.3 |
| 892 `begin` features | `{"test", "world", "worldLand"}` | add `"madeMark"` |
| 1-60 header comment | | one paragraph on the mark and `dropGroup` |

### Serve (Rust)

| Where | `GateMade`? |
|---|---|
| `src/layout.rs` 28-45 `ScriptMsg` (`stamp`=GateHash, `land`=GateLand, `props`=GateProps) | add `#[serde(default, skip_serializing_if = "is_false")] pub made: bool`. A missing field (a 0.6.0 plugin) means false |
| `src/layout.rs` 73-96 `FolderMsg` (`gate`=GateFolder, `foreign`, `extras`, `props`) | add `made: bool`, defaulting the same way. Update the `extras` doc comment: gate's own also includes `GateMade` |
| `src/deliver.rs` 1-43 module doc, `Op` 58-114 | `Dir` and `Put` gain `made: bool` (skip if false); new `Op::DropGroup` (section 4.2); `Op::path()` gains the arm |
| `src/deliver.rs` 247-259 `Provenance` | gains `drop_outside: bool` (serve sets it when the session has `madeMark`). Doc comments on `prev_roots` change: dropped ones may be deleted |
| `src/deliver.rs` 282-288 `PushOpts` | gains `mark: bool` (creates carry `made`) |
| `src/deliver.rs` 1029-1035, 1410-1450 | new planning (section 5) |
| `src/server.rs` 49-67, 181-208 protocol notes | add a "0.6.1 (no protocol bump)" block: `made`, `madeMark`, `dropGroup`, kept results |
| `src/server.rs` 546-556 `op_kind` | `Op::DropGroup` -> `"dropGroup"` |
| `src/server.rs` 559-600 `Job::report` | results with `kept: true` go to `kept`, not `failed` (section 6) |
| `src/server.rs` 789-798 `PushSnapshot`, 1019, 1033-1043 `land_provenance` | carries the session's `features`; sets `opts.mark` and `prov.drop_outside` (section 4.1) |
| `src/server.rs` 1955-1966 min-gate check in the push snapshot | the `madeMark` refusal (section 3.4) |
| `src/server.rs` 1070-1090 `dry_report` | `dropGroup` entry `{"op": "dropGroup", "path", "members": n}` |
| `src/props.rs` 254 | already refuses project attributes starting with `Gate`, so a project can never deliver `GateMade` through `$attributes`. No change; add `GateMade` to the test at 463 |
| `src/record.rs` 373 (`is_record_attr("GateHash")` false) | add `assert!(!is_record_attr("GateMade"))` |
| `src/land.rs` 369-400 (`GateLand` refusals) | no change: provenance applies to the members of a group (section 5) |
| `src/lib.rs` 34-37 | new `MADE_MIN_GATE` (section 3.4) |
| `src/main.rs` 1656-1663 land warnings | new `made_gate_warning` (section 3.4) |
| `src/world/*` | none of these names the code marks: `tree.rs` 130-140 lifts only `GateId` out of `Attributes` and keeps the rest as plain attributes. So a `GateMade` inside a unit is an ordinary attribute, like `GateHash` or `GateFolder` there today. No change |
| `tests/land.rs` 23, 255-300 fake | the place model gains folders and `made`, and handles `dropGroup` (section 8) |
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
- **Serve decides, per push.** `opts.mark = target.place().is_some() && GateMinGate >= MADE_MIN_GATE`, where `GateMinGate` comes from `snap.attrs[MIN_GATE_ATTR]`, parsed with `record::parse_version`. When `opts.mark` is set, every `Dir` and every `Put { expect: None }` the plan makes carries `made: true`. Copies and test places never get marks: they have no reported `gateAttrs`, they are only the agent's own, and leaving them unmarked keeps marks out of unit files pulled from copies.
- **The plugin marks only when told.** It sets `GateMade` on a create only for `op.made == true`, and on a swap only by inheritance. A 0.6.0 PC never meets a mark until the person raises `GateMinGate` to 0.6.1, and raising it locks that PC out anyway. So 0.6.0 PCs keep working unchanged.
- **A plugin older than its serve.** With 0.6.1 serve and a 0.6.0 plugin on one PC (the plugin wasn't reinstalled), the version check sees only serve and CLI. Serve therefore refuses (409) a push into a real place whose `GateMinGate` >= `MADE_MIN_GATE` when the session's `features` lack `"madeMark"`: "the Gate plugin in Studio is older than gate (it doesn't know GateMade); run `gate plugin install`, restart Studio, and push again". Add it in the min-gate block (`server.rs` 1955-1966). This is what makes `GateMinGate` cover the plugin too.
- **Land warning.** `made_gate_warning(min)` sits beside `props_gate_warning` (`main.rs` 1658). Whenever the land's effective min (`a.min_gate` or the place's) is below 0.6.1, it warns: "gate 0.6.1 marks what it creates (GateMade) so a land can delete what the project dropped outside a $path; it writes the mark only once the place's GateMinGate is 0.6.1, because older gates read it as someone else's attribute and refuse swaps of it. Once every PC that pushes or lands here runs 0.6.1 or newer, land once with --min-gate 0.6.1 (ask the person first)". It is the sixth warning in `docs/agents.md`.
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

World jobs never set `GateMade`. If a unit file holds a gate-made instance (a unit pulled from a copy cannot, since copies are never marked; a unit adopted `--shared` from a marked place could), `insert`/`replace` clones carry the attribute verbatim. Stripping it would rewrite Studio's bytes and make every merge show an `attr` change. That is harmless: a code delete outside a `$path` also requires the item to be reported (`GateFolder`/`GateHash`), to sit in a code zone, and to pass every check below.

## 4. Wire shapes

### 4.1 Serve to plugin, creates

```json
{"op": "dir", "path": ["Workspace", "Arena"], "class": "Folder", "made": true}
{"op": "put", "path": ["Workspace", "Arena", "Spawner"], "class": "Script", "source": "...", "stamp": "<blob>", "expect": null, "made": true}
```

`made` is absent when false: an update `put`, or any push where `opts.mark` is off. `swap` never carries it.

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
    /// A gate script: class, Source must equal `expect`.
    Script { path: Vec<String>, class: String, expect: String },
    /// A gate container (`GateFolder`) of class `class`.
    Folder { path: Vec<String>, class: String },
}
```

Example:

```json
{"op": "dropGroup", "path": ["ReplicatedStorage", "Old"], "members": [
  {"kind": "folder", "path": ["ReplicatedStorage", "Old"], "class": "Folder"},
  {"kind": "folder", "path": ["ReplicatedStorage", "Old", "Net"], "class": "Folder"},
  {"kind": "script", "path": ["ReplicatedStorage", "Old", "Net", "Client"], "class": "ModuleScript", "expect": "return {}\n"}
]}
```

Members are absolute paths, sorted shallow to deep. There is no `dropEdited`: a land never forces (`main.rs` 1688 passes `force: false`), and outside a `$path` any edit keeps the group.

**Why a new op and not a flag on `del`/`rmdir`.** A 0.6.0 plugin ignores an unknown field, so `{"op": "del", "outside": true}` would delete with no mark check and no group check. An unknown op fails closed. Checking the whole group before deleting anything also needs the group in one op: `applyOp` runs one op at a time (2914-2935).

### 4.3 Plugin `dropGroup` (new branch in `applyOp`, no yield anywhere)

1. Resolve the parent of `path` with `resolve(path, #path - 1)`. Among the parent's children named `path[#path]` there must be **exactly one**; otherwise refuse: "two instances at <path> (duplicated?); nothing deleted".
2. Build the group's live set: the root plus `root:GetDescendants()`, each keyed by its dotted path. A path held twice refuses: "two instances at <p> (duplicated?)".
3. The live set must equal the member set:
   - a descendant not listed refuses: "<p> is in it and gate didn't plan it (added since gate looked?)". This catches a person's Part under a gate script, which serve can't see;
   - a listed member that is missing refuses: "<p> went since gate looked".
4. Every member must carry `GateMade == true` ("<p> isn't something gate made"), and `ClassName == member.class`.
   - **Script:** `GateHash ~= nil`; `sourceOf(inst) == member.expect`; `#editedBeyond(inst, {}) == 0`; not `extrasBeyond(inst, STAMP)`, which is stricter than in-`$path` `del` because a person's tag or attribute keeps it outside a `$path`; not open in an editor (`FindScriptDocument`).
   - **Folder:** `GateFolder == true`; not `hasExtras`; `#editedKeys(inst, propsOf(inst) or {}) == 0`; not a Roblox-made container (name equals class and the class is in the plugin's copy of `ROBLOX_MADE`).
5. If everything passes, `root:Destroy()`: one call, all or nothing. Otherwise nothing is touched, and the answer is `{ok = false, kept = true, reason = "<member>: <why>; nothing in <path> was deleted"}`. The job loop (2923-2930) passes `kept` through. `applyOp` returns a third value, or the loop tests `op.op == "dropGroup"`.

The mirror needs no change. The next sweep sees the scripts' chains gone and sends `removed` (1026-1030); the folders go through `pendingRemoved` (1076-1081).

## 5. Planning a delete outside a `$path` (`deliver::plan_with`)

This replaces the report-only block at 1410-1450 when `prov.drop_outside` is set. Without it (a plain push, where `prov` is None and so there are no zones; or a plugin without `madeMark`), today's reporting stays exactly as it is.

- **Zones:** unchanged (1417-1420). These are the previous roots the project dropped, plus former mounts that are plain nodes now.
- **Droppable:** `droppable(a)` = `a` lies in a zone, and the project doesn't have it (`!desired.insts.contains_key(a)`), and it isn't inside a current mount (`!in_mount(a)`), and it isn't a Roblox-made container (last name == class, class in `ROBLOX_MADE`; the class comes from `folders` or `chain_class`).
  - So a former mount that is still a project node is not droppable itself; its dropped children are.
  - A Roblox container is never a group; its gate-made children are each their own group.
- **Group of a live script or reported folder `p`:** its shallowest droppable ancestor, `p` included. Groups are disjoint and never overlap the deletes inside a `$path`, which only reach paths inside mounts.
- **Members:** every live script (all of `live.scripts`, not the deduplicated `by_path`) and every reported folder under the group root `G`, `G` included.
- **A group goes (`Op::DropGroup`) only if all of these hold:**
  - `G` itself is a reported member. An unreported container (made by hand, or an unmarked one from gate 0.2.x) keeps the group: "<G> isn't something gate made".
  - Every chain link strictly between `G` and a member is itself a member, so no unmarked container sits in between.
  - No two members, or a member and any other reported instance, share a path.
  - **Script member:**
    - `made`;
    - `stamp.is_some()`;
    - `stamp_matches(stamp, source)`; `--force` doesn't reach here (lands never force, and a plain push has no zones);
    - `edited_keys(props)` is empty;
    - Layer 3: `prov.blocks(l)` is None. A script another land wrote from history this land lacks is handled as inside a `$path`: `out.provenance += 1` and a refusal "removed from the project, but <why>; left in place" (1290-1294), so the land refuses whole, which keeps one repo from deleting another's land. This is the one behaviour change for lands that pass today: they only reported such a script.
  - **Folder member:**
    - `gate && made && !foreign`;
    - `edited_keys(props)` is empty;
    - not Roblox-made;
    - the reported instance for its path (`folders.get(&p).id == f.id`, as at 1352-1355).
    - A props-only instance (`gate == false`, a person's own that gate only set values on) keeps the group.
- **Otherwise** the group stays (section 6).
- **Order:** `DropGroup` ops join `dels`, deepest first by root path (1462-1464). They come after every create, swap and props op.

## 6. What gets reported, and pending

- **A group that goes:** one plan entry `{"op": "dropGroup", "path": "<G>", "members": n}`. When applied it counts once in `applied`.
- **A group kept by the plan:** one `kept` entry at `G`, `G` being the shallowest of gate's own things in it, which is what 0.6.0 names today (1435-1449). The reason names the first member that keeps it (shallowest, then by path), so a person knows what to look at:
  - no mark: "removed from the project; <member> was made before this place's GateMinGate reached 0.6.1 (or adopted), so gate can't tell it is its own: delete <G> in Studio (ask the person first)". For `member == G` the text says "it" instead of the member's path;
  - edited: "removed from the project, but <member>: <keys> edited in Studio (or its text); left in place";
  - foreign or extra child: "removed from the project, but <member> holds or carries things gate didn't write; left in place";
  - duplicate: "removed from the project, but two instances are at <member> (duplicated?); delete one in Studio";
  - unmarked link: "removed from the project, but <link> isn't gate's; left in place".
  - A Roblox container and a person's props-only instance are still never named as the thing to delete, as today.
- **Provenance:** in `refused`, counted in `provenance` (section 5).
- **A group the plugin kept at apply time:** its result carries `kept: true`. `Job::report` (`server.rs` 559-574) adds `{path: G, reason: "left in place: <plugin reason>"}` to `kept` and leaves it out of `failed` and `applied`. So `push_exit` (`main.rs` 1046-1055) stays 0 and the land records, consistent with `kept` being "reported, never a failure" (agents.md 102). A race or an unseen child doesn't fail every later land.
- **`pendingRoots`:** a zone stays pending when anything of gate's own in it (stamped script, or gate folder that isn't Roblox-made) is not inside a planned `DropGroup`, **or** when a `DropGroup` is planned in it. The second clause keeps a zone recorded until a later land sees it empty; the cost is one extra land carrying the zone. So it doesn't matter whether the plugin really deleted the group, and the plan needs no feedback from apply. `main.rs` 1777-1797 is unchanged.

## 7. Documentation changes

- **`docs/agents.md`:**
  - 97: "Five warnings" becomes six, adding the `GateMinGate` below 0.6.1 one (section 3.4).
  - 111-119: add `{"op": "dropGroup", "path": ..., "members": n}` to the plan example, plus a line: "`dropGroup`: (land only) a group a previous land delivered outside every `$path` that the project dropped, deleted whole: everything in it is gate-made (`GateMade`) and untouched".
  - 102 (`kept`): add that a group the plugin refused at apply also lands here ("left in place: ...").
  - 478-481 (Folders): gate 0.6.1 marks what it creates with `GateMade` in places whose `GateMinGate` is 0.6.1 or newer, and swaps keep it. Adopted containers and folders made before then never carry it.
  - 495: "outside a `$path`, `--force` doesn't reach it" stays true; reword it for the new rule.
  - 499: rewrite. Deletes happen inside a `$path` (a push or a land) and, from 0.6.1, outside one by a land, but only for a dropped group whose every member gate made (`GateMade`) and nobody changed, whole or nothing. Anything else is listed under `kept` with what keeps it, and stays pending. Accepted: a person's duplicate of a gate-made script carries the mark, so a clean duplicate inside a dropped group goes with it, as a clean duplicated stamped script inside a `$path` does today.
  - 387-388: add a third bullet, "Raise `GateMinGate` to 0.6.1 so gate marks what it creates".
  - 406 (`GateMinGate`): note that a push into a place at 0.6.1+ also needs the current plugin (the `madeMark` refusal), and add that message to the errors table near 422.
- **`skill/SKILL.md` 170:** one sentence: 0.6.1 needs `GateMinGate` 0.6.1 before lands clean up outside `$path`s; still the person's call. The `lib.rs` skill test keeps commands in step.
- **Repo `CLAUDE.md`:**
  - the "Writes to the place" bullet: deletes are also land-only `dropGroup`s of `GateMade` groups outside a `$path`;
  - the "Properties" bullet's min-gate list: `MADE_MIN_GATE`.
- **`src/server.rs` protocol doc:** a "0.6.1 additions (no protocol bump)" block.
- **Plugin header:** one paragraph.

## 8. Tests to add

All targeted. Run them with `CARGO_TARGET_DIR=C:/Users/4step/projects/gate-wt/made-target`.

### Unit tests, `src/deliver.rs` (`cargo test --lib deliver::`)

Helpers: `with_folders_m` (adds `made`); `live` scripts get a `made` flag; `prov` with `drop_outside: true`.

1. `made_groups_outside_a_path_drop_whole`: a dropped former mount `ReplicatedStorage.Old` holding a made folder `Net` and a made, clean, stamped script. One `DropGroup` at `ReplicatedStorage.Old` with three members, shallow to deep; no `kept`; `pending_roots` still holds the zone. The next plan with an empty place has nothing pending.
2. `one_unmarked_member_keeps_the_group`: the same with one script `made: false`. No delete ops; one `kept` at `ReplicatedStorage.Old` naming that script; zone pending; `!refuses_land()`.
3. `an_adopted_sky_is_never_dropped`: `Lighting.Sky` `gate: true, made: false`. Kept, reported as in 0.6.0 (extends `dropped_roots_are_reported_never_deleted_...`).
4. `outside_groups_keep_for_every_in_path_reason`, table-driven, each keeping the group with its reason:
   - an edited script (stamp mismatch);
   - an edited `GateProps` key on a folder;
   - a foreign folder;
   - a props-only instance;
   - two same-named made scripts;
   - an unreported container between the group root and a script.
5. `outside_force_changes_nothing`: `PushOpts { force: true }` still keeps the edited script.
6. `another_lands_script_in_a_dropped_group_refuses_the_land`: `provenance == 1`, `refuses_land()`, no ops.
7. `roblox_containers_are_never_a_group`: zone `StarterPlayer.StarterPlayerScripts` with two made scripts in it. Two `DropGroup`s, one per script, and none at the container.
8. `former_mount_now_a_node_drops_its_children`: `prev_mounts` holds `ReplicatedStorage.TS`, which the project now has as a plain node. Its dropped made children are dropped as groups; `TS` stays.
9. `no_drop_without_the_feature_or_outside_a_land`: `plan()` (no prov) and `drop_outside: false` give today's reporting, byte for byte.
10. `creates_carry_made_only_when_marking`: `PushOpts { mark: true }`. `Dir` and `Put { expect: None }` carry `made`; update `Put`, `Swap` and `Props` don't. With `mark: false` none do.
11. In-`$path` unchanged: the existing tests pass untouched. Add one case where a made folder inside a mount is `rmdir`ed as before.

### Other unit tests

- `src/layout.rs`: `ScriptMsg`/`FolderMsg` without `made` deserialize to false, and serialize without it.
- `src/lib.rs`: `MADE_MIN_GATE` parses, is no newer than `CARGO_PKG_VERSION`, and `min_gate_refusal(Some(MADE_MIN_GATE), "0.6.0")` is `Some`.
- `src/server.rs` (if its module has tests):
  - `opts.mark` follows `GateMinGate` against `MADE_MIN_GATE`, and is off for copies;
  - the `madeMark` refusal applies only in places at or above 0.6.1;
  - `Job::report` moves `kept: true` results into `kept`.
- `src/props.rs` 463 and `src/record.rs` 373: the reserved-name assertions above.

### `tests/plugin_luau.rs` + new `tests/plugin/made.luau`

New test `plugin_made_mark_and_drop_group`. It runs the real plugin under `luau.exe` and checks:

- `dir`/`put` with `made = true` set `GateMade`; without it they don't. A `dir` finding an existing Folder (adopt) never sets it.
- `swap`: a marked old Folder gives a marked new script, and an unmarked one an unmarked script. Script -> Folder keeps the mark. The big-source branch inherits too (`UpdateSourceAsync` from the prelude).
- `hasExtras`/`foreignOf` ignore `GateMade = true` and count `GateMade = "x"`.
- The scan reports `made` for folders and scripts, and the sweep key changes when the mark does.
- `dropGroup`:
  - a clean group is destroyed whole;
  - each of these leaves **every** instance in place and answers `kept = true` with the member named: one member unmarked, a Part under a script, an edited Source, a tag on a script, an open document, a missing member, a same-named sibling of the root, a same-named pair inside.
- An unknown op still answers `unknown op` (the fail-closed path a 0.6.0 plugin takes).

Optional, as evidence for section 3: run the 0.6.0 plugin (`git show 6c7f841:plugin/Gate.server.luau`) through the same harness on a `GateFolder` + `GateMade` folder and assert `foreignOf` is true, which pins the reason for the gate.

### `tests/land.rs` (`cargo test --test land -- <names>`)

The fake gains folders, `made` and `dropGroup`. Its features include `madeMark` unless a test drops them, and the fake place's `gateAttrs` carry `GateMinGate`.

- `land_drops_a_dropped_root_gate_made_outside_a_path`, with `GateMinGate` 0.6.1:
  - land 1 delivers `$path` `ReplicatedStorage.Old` (marks set);
  - land 2 without it plans and applies one `dropGroup`, exits 0, `pendingRoots` holds the zone;
  - land 3 records no pending zone.
- `below_made_min_gate_nothing_is_marked_and_dropped_roots_stay_kept`: `GateMinGate` 0.6.0. No `made` on ops, and land 2 lists `kept` as 0.6.0 does.
- `a_group_the_plugin_keeps_is_kept_not_failed`: the fake answers `kept: true`. Report `kept`, exit 0, the record moves, the zone stays pending.
- `a_plugin_without_made_mark_gets_no_drop_and_is_refused_at_made_min_gate`:
  - without the feature, a place at 0.6.0 gets today's report;
  - a place at 0.6.1 refuses the push with the `gate plugin install` message.

### `tests/mirror.rs`

- `a_plain_push_never_drops_outside_a_path`: a plain push into a place with marked items outside mounts plans no `dropGroup` (a regression guard for "land-only"). The fakes report `made`.

Never `tests/world.rs` for this; the world path is unchanged.

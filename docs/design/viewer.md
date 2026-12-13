# Viewer: double-click a model file, see it in gate

Status: phase 1 built and merged on `viewer-design` (12-06): core (`viewer-core`), 1a (window, `--register`/`--unregister`/`--status`, `gate view`, icon and version resource, `scripts/release-windows.sh`, README) and 1b (`--shot`/`--shots`/`--info`, JSON, goldens, agents.md, the skill line); what each decided is under section 1. **Proven live** (headless, on this PC, "Phase 1 integrated" below): release `gate view --shots --json` on the software adapter (WARP), plus one run on the default adapter, on real boxes-inc and build-to-survive units and a real copy place. **The window:** Stephen opened it himself and said ship it. **Not run on this PC, by rule:** `--register` has only run against the in-memory store and a scratch registry root (it writes his registry, so it is his to run), so the double-click itself, "Open with", the icon in Explorer and spike S6 are untested; S4, S5 and S8-S10 hadn't run by then. Spikes in section 7 come first; where this note says **unsure**, a spike decides it. S1 and S2 ran 12-06 (results under the section 7 table; sections 1 and 3 updated from them). S3 and S7 ran 12-06 on the Mac ("S3 and S7 results" in section 7; section 2's Mac route follows them), except S7's default-handler calls, which wait for Stephen's OK on the Mac. Phase 2 (the Mac app) is built, 12-12; what it decided is at the end of section 2 "Mac". Phase 3's window half (explorer, properties, approximation list) is built, 12-12: "Phase 3, the window's half" in section 1. S4, S5 and S8 have run (12-12); unions, mesh children and trusses are drawn since: "Real meshes" in section 1. Terrain and world folders are built, 12-12: "Terrain and world folders" in section 1. Phase 4 (assets) is built, 12-12: "Phase 4" in section 1; the window's background loading has only run in tests. Materials, a place's own light, lamps and `SurfaceAppearance` are built, 12-12, with S11's fixes to trusses, decals and mesh children: "Materials and light" in section 1; compared with S11's Studio pictures by eye.

The ask: double-click a `.rbxm`/`.rbxmx` (and, opt-in, `.rbxl`/`.rbxlx`) and it opens in a renderer that ships with gate. The same renderer runs headless so agents can get a screenshot of what they built, with JSON saying what it drew and what it only approximated.

The viewer is **read-only**: it never writes a model or place file, never talks to Studio, serve or the shared place. It reads files through `rbx_binary` / `rbx_xml` into a `WeakDom` and draws them. (gate's rule "never read + write a place through rbx_binary" holds: there is no write.)

## 0. Measured on this PC (12-05)

Read from the registry (no change made):

| Extension | HKCU `Software\Classes` | HKLM `Software\Classes` | Explorer `FileExts` (UserChoice) |
|---|---|---|---|
| `.rbxl` | `(Default) = Roblox.Place`, `ShellNew` | none | none |
| `.rbxlx` | `(Default) = Roblox.Place`, `ShellNew` | none | none |
| `.rbxm` | none | none | none |
| `.rbxmx` | none | none | none |

`HKCU\Software\Classes\Roblox.Place\shell\Open\command` = `"...\Roblox\Versions\version-7f4fdf0456f844a4\RobloxStudioBeta.exe" "%1"`: a version-pinned path that Studio rewrites when it updates. So **Studio holds places, not models**. Double-clicking a `.rbxm` today does nothing useful, which is why taking models by default is safe and taking places is not.

Also from the repo: `gate login` already asks for `openid profile legacy-asset:manage asset:read` (`auth/`, `src/auth.rs`), the scope community reports name for Asset Delivery downloads (unverified for OAuth tokens, spike S4). The repo has `rbx_binary` 3.0.1 / `rbx_dom_weak` 4.2 / `rbx_reflection` 7 / `rbx_reflection_database` 3 and, since models part 2, `rbx_xml` 3.0.1 (`src/models.rs`); `gate-view` takes the same versions (section 3).

## 1. Command surface

### Two binaries

- **`gate`** (console, as today) gets a `view` subcommand. It is the agent and CLI entry: it parses arguments, finds `gate-view` and runs it.
- **`gate-view`** (new, `#![windows_subsystem = "windows"]` on Windows; on Mac also inside `Gate Viewer.app`, for `--register`) holds the renderer. The file association points here.

Why a second binary:
1. A double-click on a console binary flashes a terminal window. A GUI-subsystem exe doesn't.
2. wgpu, winit, egui and the image crates stay out of `gate`'s build. `gate`'s compile, clippy and test times (CLAUDE.md "Checks") don't grow, and a `gate` bug fix doesn't relink the renderer.
3. The renderer can crash or hang on a strange file without taking an agent's `gate` process with it. `gate view` puts a timeout on it.

Layout: a Cargo workspace. The root crate stays `gate`; `viewer/` is a member crate `gate-view` with no dependency on `gate`. Phase 4 needs `auth::TokenStore` and its refresh for asset downloads; depending on `gate`'s lib would pull `tiny_http`, `keyring`, `zstd` and the rest into the viewer build, so phase 4 moves `TokenStore` and the refresh into a small workspace crate `gate-auth` that both binaries use. `cargo test -p gate` and the existing checks are unchanged; the viewer has its own checks (`cargo clippy -p gate-view`, `cargo test -p gate-view <names>`).

`gate view` finds `gate-view` next to its own exe (`std::env::current_exe()` directory; on Mac also the installed `~/Applications/Gate Viewer.app`), else `GATE_VIEW_EXE` (tests). Missing: exit 1, "gate-view isn't next to gate.exe; unzip the whole release zip into one folder".

A GUI-subsystem process still writes to std handles it inherits. For `--shot`/`--shots`/`--info` and `--wait`, `gate view` spawns `gate-view` with piped stdout/stderr and relays them, so `--json` works through it. A detached `gate view <file>` (window, no `--wait`) spawns it with `Stdio::null()` for all three handles, never inherited or piped, so the viewer never writes into a pipe whose reader has already exited. Run directly (double-click), `gate-view` has no console and reports errors in its window.

### Commands

| Command | What it does |
|---|---|
| `gate view <file> [--select <path>]` | Opens a window on the file and returns at once (detached), unless `--wait`. `--select Workspace.Map.Harbor` selects and frames that instance. |
| `gate view <file> --shot <out.png> [--size 1024x768] [--camera <cam>] [--focus <path>] [--hide <path>]... [--assets cache\|fetch\|off] [--adapter auto\|hardware\|software] [--json]` | Headless: no window, no focus taken, no sound. Renders one PNG and exits. |
| `gate view <file> --shots <dir> [--views iso,front,top,...] [--size ...] [--focus/--hide/--assets/--adapter as --shot] [--json]` | One load, several views, `<dir>/<view>.png` each. Agents usually want `iso,front,top`. |
| `gate view <file> --info [--json]` | No render: the tree summary, bounds, counts, what would be approximated. Fast, no GPU. |
| `gate view --register [--places] [--take] [--json]` | Opt-in file association (section 2). |
| `gate view --unregister [--json]` | Removes exactly what `--register` wrote. |
| `gate view --status [--json]` | What is registered, where it points, whether it's stale or overridden. |

`<file>`: `.rbxm`, `.rbxmx`, `.rbxl`, `.rbxlx`, and without a header a gate project's world folder and one `.vox` of it ("Terrain and world folders" below). The kind comes from the header (`<roblox!` binary vs `<roblox` XML, after a BOM, whitespace and one `<?xml ... ?>` declaration), never the extension; model vs place from the root's children (services or not). A place renders `Workspace` (and `Lighting` settings); a model renders every `BasePart` under its roots wherever they sit.

**Cameras** (`--camera`): `fit` (default) = `iso`; named views `iso` (yaw 45°, pitch -30°), `front`, `back`, `left`, `right`, `top`, `bottom`, all framed to the bounds (or `--focus`'s bounds) with a margin. Roblox axes: Y up, an instance's front face is -Z (its `LookVector`), so `front` puts the camera on the -Z side looking toward +Z. Explicit: `--camera pos=x,y,z;look=x,y,z[;fov=70]` in studs, world space. The JSON always gives back the camera used, so an agent can nudge it.

**JSON** (one object on stdout, as `docs/agents.md` does elsewhere):

```json
{
  "file": "world/units/harbor.rbxm",
  "kind": "model",
  "shots": [{"path": "iso.png", "view": "iso", "width": 1024, "height": 768,
             "camera": {"pos": [..], "look": [..], "fov": 70}}],
  "bounds": {"min": [..], "max": [..], "size": [..]},
  "counts": {"instances": 812, "parts": 640, "drawn": 601, "approximated": 39, "notDrawn": 172},
  "approximated": [{"path": "Harbor.Crane.Hook", "class": "MeshPart", "why": "meshAsBox", "detail": "...", "asset": 1234, "reason": "notCached"}],
  "approximatedTotals": {"meshAsBox": 31, "textureMissing": 8},
  "assets": {"drawn": 12, "fetched": 0, "missing": {"notCached": [1234]}, "missingTotals": {"notCached": 1}},
  "notDrawnTotals": {"Script": 40, "Attachment": 90, "ParticleEmitter": 2, "Terrain": 1},
  "adapter": {"name": "Microsoft Basic Render Driver", "backend": "dx12", "software": true},
  "warnings": []
}
```

`approximated` lists at most 50 entries, the totals count all of them. `why` values: `meshAsBox`, `unionAsBox`, `textureMissing`, `decalMissing`, `materialApprox` (what gate can't show of a material: section 1, "Materials and light"), `specialMeshApprox`, `terrainApprox`, `terrainSkipped`, `unsupportedShape`. An agent reads `approximated` before trusting the picture: a crane made of MeshParts drawn as boxes is a crane-sized pile of boxes, not a broken build.

**Exit codes** (as `docs/agents.md`): 0 ok (approximations are not failures), 1 error (unreadable file, no GPU adapter at all, `gate-view` missing; message says what to do), 2 refused (`--register` would take an extension another app holds and `--take` wasn't given).

### How agents get a file to view

Agents build in hidden copies (`gate copy`, `gate studio up`). The copy's `.rbxl` on disk is only as new as Studio's last save, so it's not the source. **World units** are: `gate world pull <unit>` writes `world/units/<id>.rbxm` from the copy's live state, Studio's own bytes. So the loop is `gate world pull harbor && gate view world/units/harbor.rbxm --shots out --json`. The `roblox-gate` skill gets that one line under "check what you built". `gate place download` output (`<placeId>.rbxl`) views the same way.

**Outside world units** (was the open gap: `gate world add` marks the copy and gives ids, so an agent who built something outside a unit had no file to shoot without changing its copy): `gate view --copy <path> [--copy-id <id>]` (roadmap R6 viewer-copy-subtree, plugin feature `copyRead`, no protocol bump; built and tested with fakes, not run live yet). Serve's `POST /gate/world/subtree {copy, path}` queues a world job `{kind: read, copyRead: true}` in the copy's slot; the plugin (`Models.copyRead`) serializes the instance at the dotted path, settled, uploads it as unit `view` and writes nothing (no ids, marks, stamps, recording), and lists content that isn't uploaded (`unuploaded`; gate warns on stderr); gate writes `<temp>/gate-view-copy/<copy>-<path>.rbxm` and runs gate-view on it with the remaining flags. Only an agent's own copy: serve refuses `place`/`shared`, test places and plugins without `copyRead`; the plugin refuses outside a copy. Contract in `docs/agents.md` "Seeing what you built".

### Phase 1 core: what it decided (12-06)

Built on `viewer-core`; the builders of 1a and 1b extend it. Code map in CLAUDE.md ("Viewer"). Where the core settled something this note left open, or differs from it:

- **Crate layout:** `viewer/` is a lib (`gate_view`) plus a thin `main.rs` (`windows_subsystem = "windows"`). Modes are split by builder: `cli::dispatch` hands the window to `window.rs`, `--shot`/`--shots`/`--info` to `shots.rs`, `--register`/`--unregister`/`--status` to `assoc.rs` (stubs then; 1a and 1b filled them). The modes build their scene with `scene::scene_of(&loaded, opts)`, which carries the decoder's warnings into the scene, so the `Loaded` can be dropped. The root package stays the workspace's default member, so `cargo build`/`cargo test`/`scripts/test-all.sh` at the root still build only gate. All of section 3's pinned crates are declared now (winit and egui unused so far) so the lock is settled once; `Cargo.lock` only gained packages.
- **`--adapter auto|hardware|software`** is in the flag set (section 3 named it, the command table didn't), with `GATE_VIEW_ADAPTER` as its default (the flag wins). `auto` = hardware, else the software adapter. The command table's shot rows take it.
- **Flags per mode:** `--camera` only with `--shot` (`--shots` takes `--views`); `--focus` and `--hide` with `--shot`, `--shots` and `--info`; `--json` with every mode but the window; `--select`/`--wait` window only; `--places`/`--take` only with `--register`. Two modes at once, a mode missing its file, or `--register`/`--unregister`/`--status` given a file: usage error. **Usage errors are exit 2** (as clap and gate), JSON under `--json`.
- **Counts:** `drawn` = parts drawn exactly, `approximated` = parts drawn approximately (and fully transparent ones whose decals aren't at hand), `notDrawn` = every other instance, so `drawn + approximated + notDrawn == instances` (the section 1 example satisfies this). `parts` = the `BasePart`s in scope (a model's whole tree, a place's `Workspace`; `Terrain` excepted) drawn or not: parts with `Transparency` 1 or under a `--hide` path count in `parts` and in `notDrawn`/`notDrawnTotals`, and so do a place's parts outside `Workspace` (but not in `parts`). `instances` excludes rbx-dom's placeholder root.
- **Classes:** `Part` and its subclasses (`Seat`, `SpawnLocation`, ...) by `Shape` (enum item names from the reflection database, never hard-coded numbers); `WedgePart` wedge; `CornerWedgePart` corner wedge; `TrussPart` as bars (a box with `materialApprox` for a `Size` Studio gives no truss); `VehicleSeat` (a `BasePart` of its own, not a `Part`) an exact box; every `MeshPart` subclass from its mesh asset (`meshAsBox` without it); every `PartOperation` subclass from the mesh in the file (`unionAsBox` with the reason when there is none to read), a `NegateOperation` drawn see-through (transparency at least 0.7, the blended pass) as Studio shows a negate part not yet unioned; any other `BasePart` a box with `unsupportedShape`. A part whose class is drawn exactly is still approximated by its children (fix after review, 12-06): a `DataModelMesh` child takes the place of its shape ("Real meshes" below; a FileMesh whose mesh isn't at hand is `specialMeshApprox`, the part's own shape at its `Size`), then a `Decal` or `Texture` whose image isn't (`decalMissing`, `textureMissing`; detail names the `Face`). One reason per part: the class's first, then mesh, decal, texture. Bounds (and so framing, `bounds`, `--focus`) are of the drawn shape: the box of the mesh's own vertices, not the whole `Size`. `Terrain` counts once, as `terrainApprox` or `terrainSkipped`, and empty terrain in `notDrawnTotals`. A `--hide` path that matches nothing is a warning.
- **Defaults:** a property the file omits takes the reflection database's default for the class; `Color` falls back to `BrickColor` (old files).
- **Unreadable properties:** XML decodes with `DecodePropertyBehavior::ReadUnknown` (properties newer than the database are kept, not dropped); what either decoder skips it reports only through `log::warn!`, which a thread-local collector turns into `warnings` lines (checked: an XML value of a type `rbx_xml` doesn't know is skipped with a warning naming the type and property, and the file loads). A file that doesn't decode at all is exit 1.
- **Cameras:** `iso` sits front-right-above (+X, +Y, -Z), sees the front, top and right faces. `front` shows world +X on the left of the picture (the model's right, seen from its front). `top` and `bottom` keep +Z (the back) at the top of the picture. Framing fits all eight corners of the bounds (not a bounding sphere) with margin 1.1 at the image's aspect; nothing drawn frames a 4-stud box at the origin.
- **Rendering:** MSAA 4x when the adapter supports it (WARP does, asserted in the render test); sun + ambient + hemisphere fill with fixed model defaults (`render::lit` is the CPU mirror tests use); background sRGB (206, 214, 224); transparent parts sorted back to front by part centre, blended, no depth write. Shape geometry (one place: `viewer/src/mesh.rs`) is as measured in Studio (S8).

### Phase 1a: what it decided (12-06)

- **`gate view`** (`src/view.rs`): `GATE_VIEW_EXE` wins over the gate-view beside gate (not "else", as section 1 had it): with a shared target folder the real `gate-view.exe` sits next to the test's `gate.exe`, and a test must never open the real window. The window mode is "a file and no flags but `--select`, `--assets`, `--adapter`" (any other flag, typos included, runs piped so gate-view's usage error comes back; a bad value of those three, `--adapter quantum`, still goes detached and its error is lost); no arguments at all is gate's own usage error (exit 2), since gate-view with none opens its "no file" window; gate checks the file exists, then spawns detached (`DETACHED_PROCESS`, new process group, out of the caller's job when allowed) with null handles **and** first marks its own std handles non-inheritable: CreateProcess inherits every inheritable handle, so a viewer spawned from `gate view` run by an agent through a pipe held that pipe open and the agent waited for the window to close (found by `tests/view.rs`). Everything else is piped and relayed live, exit code passed through, under `GATE_VIEW_TIMEOUT_SECS` (default 300; none for `--wait`); a timeout kills gate-view and is exit 1 (JSON only if gate-view printed none).
- **Window** (`viewer/src/window.rs`): left or right drag orbits, middle (or Shift + left) pans, wheel zooms, `F` frames again (WASD fly, picking and the explorer are phase 3). Frames from `iso` on load, the `--select` subtree when given (no match: a warning in the bar, everything framed). The top bar: file, kind, instances, parts, drawn, "N parts drawn as boxes" (`meshAsBox` + `unionAsBox`) and "M other approximations", then up to 5 warnings (decoder warnings, `--select`, `associationStale`). A file that doesn't load opens the window with the error in it; with no GPU at all, a message box. gate-view started with no file (the exe double-clicked) opens a window saying how to open one. Surface: an `*Srgb` format if offered, else the first format with an sRGB view format, so the core renderer and egui (which picks its gamma shader from the format) both come out right. egui 0.38 needs its `default_fonts` feature (off by default; without it every label is blank).
- **Icon and version:** `viewer/build.rs` (embed-resource 3, needs the SDK's rc.exe and fails without it) embeds `viewer/assets/gate-view.ico` as resource 1 (generated by `make-icon.py`, an isometric block) and a `VERSIONINFO` (`FileDescription` Gate Viewer, `ProductName` gate, the crate version). Checked on the built exe: `VersionInfo.FileDescription` = Gate Viewer, the associated icon is ours.
- **Association** (`viewer/src/assoc.rs`): a model extension held by another app without `--take` writes everything else (ProgID, Open with, the verb), skips the default, lists it in `heldBy` and exits 2 with the whole report as the JSON (`error` says `--take`). A machine-wide (HKLM) default counts as held. `--take` records the HKCU `(Default)` it replaced (none if only HKLM held it) and a re-register keeps the first one. Places never get a default without `--places --take` in the same call (an earlier `--places` kept in the bookkeeping only keeps `Gate.Place` and "Open with" current; fixed after review 12-06, before it a later `--take` alone took places too), and Studio holding them isn't a refusal. `--unregister` leaves an extension's `(Default)` to its `taken` record when it has one (no spurious `leftAlone` after a plain set then a take). `UserChoice` and `UserChoiceLatest` are read (the latter's `ProgId` as a value, or in a `ProgId` subkey); a choice naming `Gate.*` or `...gate-view.exe` isn't an override. `--status` also reports `takenBack` (a taken default someone took back) and `associationStale` with `staleWhy` `missing`/`otherCopy`. The scratch root for the real-registry test is `HKCU\Software\GateViewTest\<pid>-<nanos>` with `Classes`, `MachineClasses` and `FileExts` under it (not `gate-test-<pid>\Classes`). `associationStale` reaches the window and `--status`, and since the merge the shot modes' `warnings` (`shots::run_for_cli`; `shots::run`, what tests call, reads no registry, and tests that spawn the binary set `GATE_VIEW_NO_ASSOC_CHECK`).
- **Release:** `scripts/release-windows.sh <ref> [--upload] [--force]` (no upload by default, any ref; `--upload` needs tag `v<ver>`) builds both release exes, writes `THIRD-PARTY-LICENSES` with cargo-about under `about.toml` (accepted licences; gate and gate-view skipped as private, MIT in `LICENSE`) and `about.hbs`, and zips with Windows' own `tar.exe`. Licences in today's graph beyond section 2's list: `BSD-2-Clause-Patent` (ustr), `CDLA-Permissive-2.0` (webpki-roots), `MPL-2.0` (option-ext, gate's dirs). The Mac zips got the viewer in phase 2.

### Phase 1b: what it decided (12-06)

Built on `viewer-1b` (on top of `viewer-core`): `--shot`, `--shots`, `--info` in `viewer/src/shots.rs`, goldens, the agents.md section "Seeing what you built" and the skill line. Where 1b settled something open:

- **One path:** `shots::load_scene` (load, `scene_of`, drop the DOM) -> `target_bounds` (`--focus`) -> `render_views` (every camera on one `Offscreen`, one adapter per process) -> `report`. The golden tests call `render_views` too, so they check the pixels `--shot` writes. `--info` never opens an adapter.
- **JSON:** the same keys in every mode: `--info` has `shots: []` and `adapter: null`. A shot's `view` is the view's name, null for an explicit `--camera`; `path` is where the PNG went (`<dir>/<view>.png` for `--shots`, `--shot`'s path as given). `--focus` adds `focus: {path, bounds}`; `bounds` stays the whole drawing. `exitCode` 0 on success (as gate's JSON). Missing folders for the output are created.
- **`--focus` with nothing drawn at or under it** is exit 1 (the message says what isn't drawn), in `--info` too, checked before any adapter opens. `--hide` matching nothing stays a warning (core).
- **Without `--json`** the modes print a short summary to stdout: each PNG written with its camera as a `--camera` value, the counts, bounds, approximation totals, adapter, warnings.
- **Errors:** an unreadable or non-Roblox file, no adapter, an image size the adapter can't make, a PNG that can't be written: exit 1, `{error, exitCode}` under `--json` (`cli::run`).
- **One `Renderer` draws one camera at a time:** its camera uniform is a single buffer written through the queue, so two threads drawing on one `Renderer` at once draw with each other's camera (seen: the parallel golden run before the fix). The modes render sequentially; the golden tests share one software `Offscreen` behind a mutex. The window (1a) has its own `Renderer`.
- **Goldens** (`viewer/tests/goldens.rs`, `viewer/tests/goldens/*.png`, 13 images): each shape alone (4 x 2 x 3) from iso at 128; a `WedgePart` from the right at 128; a `WedgePart` turned 90 degrees about Y from front and iso at 128; a half transparent block over an opaque one from the front at 128; a nested model (slab, a tower Model inside a Model with a wedge roof, a ball) from iso, front and top at 256; all five shapes in a row from iso at 256. Software adapter only (WARP), tolerance 8 per channel, at most 0.5% of pixels over; `GATE_VIEW_BLESS=1` rewrites; a mismatch writes the actual image under the target's `tmp/goldens/`.
- **What the goldens were checked against (by looking at each, 12-06):** `mesh.rs`'s convention and `camera.rs`'s views; Studio since S8. Seen and as intended: the wedge is high at its back (+Z) and slopes down to its front (-Z), the slope facing the camera from iso and, from the right, the high side on the picture's left; turned 90 degrees about Y (`CFrame.Angles(0, math.pi/2, 0)`) its front faces -X, so from the front the high side is on the left; the corner wedge's apex stands over its (+X, -Z) corner (front view: a triangle tall at +X; top view: the ridges meet at the bottom-left, the +X/-Z corner); the cylinder lies along X with its +X cap toward the iso camera, diameter the smaller of Y/Z; the ball is the sphere of the smallest axis; `front` puts +X on the picture's left and `top` +Z at the top (the nested model's tower at +X/+Z sits top-left from above, the ball at -X/-Z bottom-right); the transparent block mixes over the opaque one and over the background. Named views are perspective (fov 70), so from `top` tall parts lean outward from the centre (the tower's roof lies outside the slab's outline); an orthographic `top` would be a later flag.
- **Studio agrees (S8, 12-12):** 786 rays cast at each shape in three sizes in Studio 0.750 and at `mesh.rs`'s triangles meet within 0.0002 studs (a ball's or cylinder's flat facets aside). No golden changed.
- **`--info` on Studio files:** the W0 blobs (`tests/fixtures/world`, read from gate-view's tests, unchanged) all load with no warnings; counts match an independent count from `rbx_binary` and the reflection database; `s3_mesh*` report `meshAsBox`, `s3_union` is drawn from its mesh.
- **Skill:** the line is under "Building rules" (the skill has no "check what you built" heading). It names `gate view`, which only the 1a builder adds to gate; since the merge gate's `skill_uses_only_commands_gate_has` test checks for it.

### Phase 3, the window's half: what it decided (12-12)

`viewer/src/explorer.rs` and `props.rs`, shown by `window.rs`. Nothing here changes a shot.

- **Left, the tree.** Name and class, in the file's order. It opens on the only root, or on `Workspace`. The search (name or class, any case) shows matches and what holds them; opening a match shows all it holds; clearing it goes back to the whole tree at the selection.
- **One selection**, an instance and not only a part: a click on a row, on a part in the picture, on a reference, in the approximation list, or `--select`. All but the first bring the row into view, opening what is above it. The outline and `F` take the part's own box, or for a model the box around what is drawn in it. Reload keeps the open rows, the search and the selection (by names from the root, and which one of that name).
- **Right, the properties** the file holds (a default the file leaves out isn't listed), then attributes and tags. Enums by name, colors with a sample, a `CFrame` as position and Studio's `Orientation`, references as the path of what they point at. Text is cut at 300 characters or 6 lines, with its length; binary values are only a size.
- **The approximation list** opens from the count in the top bar.
- **Which instance a draw is** comes from `scene::scene_with_refs`, as paths repeat. `Scene` and its JSON are unchanged.
- **Keys:** only the search field ever keeps the keyboard. While it has it nothing flies; a click anywhere else gives the keys back to the camera.
- **The picture is still the whole window**, with the panels over it. Framing uses the width that is clear of them.
- **100k instances** (release build, no GPU, 100 models of 1000 parts): index 8 ms, a frame with every row open under 1 ms, a keystroke in the search 16 ms, selecting `Workspace` 2 ms.
- **Copy:** a right-click offers "Copy value" on a property, attribute, tag or the path, and "Copy path" on a row of the tree. What is copied is the whole text and exact numbers, not what is shown; a `CFrame` is the twelve numbers `CFrame.new` takes. An empty or binary value has no menu. The system clipboard is egui-winit's `clipboard` feature (`arboard`); tests read egui's output and never touch it.
- **Not there:** an outline for an instance that isn't drawn.

### Real meshes: unions, mesh children, trusses (12-12)

No network and no new crate. `scene::look` decides how a part is drawn; a `Draw` holds its mesh (`Arc<TriMesh>`, shared by every part that looks the same), its scale and its place.

- **Renderer:** one kind of mesh for everything, the unit shapes included: positions, normals, colours, indices. `upload` sends each mesh once, packed into buffers of about 32 MB, and draws all its parts in one call, shadows too. Normals go through the inverse transpose. The mesh's own colours are drawn only where the part asks for them.
- **Unions** (`solid.rs`): every `PartOperation` subclass from its `SolidMeshHolder` (the layout is in the module's comment), `vertex * Size / InitialSize`, stored normals kept. `UsePartColor` true draws the part's `Color`, false the mesh's own colours and never the union's `Color` (S11). Meshes are read once each, by their hash.
- **`unionAsBox`** is left for a union without a mesh in the file (older ones keep it on Roblox: "Phase 4" below) when that isn't at hand, or with one gate can't read; `detail` says which.
- **Damaged files:** every count is checked against the bytes left before memory is taken, every index against its table, at most 3 million corners a mesh, and 3 million triangles of union meshes read and 20 million drawn in one file (the rest are `unionAsBox`, as is a mesh that would reach over 10 times its `Size`): a small file can unpack to far more. Tested on every cut and on changed bytes at every place.
- **Mesh children** as S8 saw them on `Part`s, with s = `Size` * `Scale`, moved by `Offset` (studs, part axes): Brick, Torso and `BlockMesh` a box of s; Wedge and CornerWedge the same shapes at s; Sphere an ellipsoid of s; Cylinder along X and `CylinderMesh` along Y with the smaller of the other two as diameter; Head Studio's rounded cylinder at 0.962 of its box, a plain full-size one when s.y is over 2.8 times the larger of s.x and s.z. **Prism, Pyramid, ParallelRamp and RightAngleRamp draw nothing in Studio**, so the part counts in `notDrawn`. A decal on such a part isn't drawn either. The part's class doesn't matter: the same on a WedgePart, Seat or CornerWedgePart (S11), On a union or a truss, which weren't tried, a mesh child isn't applied: the part's own shape is drawn, `specialMeshApprox`. A negative `Scale` counts as positive on these built-in shapes (S11 measured Wedge and Cylinder); a FileMesh is mirrored, and shows its inside, as in Studio.
- **Capsule** (`PartType` 5, newer than the reflection database) is a block, as Studio 0.750 draws it.
- **Truss:** bars of 0.25 studs on the 12 edges of every 2-stud cell, with diagonals by `style` (the file's name for `Style`). S11 measured them from all sides, along X, Y and Z: the default has one diagonal a side and cell, turning from cell to cell, bridge style one that turns halfway along; the opposite side's runs the other way. `NoSupports` was seen along Z only. Over 64 cells, or not 2 x 2 across: a box, `materialApprox`.
- **A MeshPart without its mesh** is a box of its `Size` around the part's CFrame. A mesh that isn't centred on its own origin sits elsewhere in Studio, and the detail says so: the file doesn't hold how far. Once the mesh is there, it sits right (S11: no recentring).
- **Picking** meets triangles: a click through a truss or an open doorway selects what is behind it. The outline is the box of the mesh's vertices.
- **See-through unions** are blended a part at a time, so a hollow one can show its far inner faces over its near ones.
- **Goldens added:** `mesh_children_iso_256`, `truss_iso_256`, `truss_right_256` (close to S8's head-on picture), `unions_iso_256`, `studio_union_iso_256` (W0's `s3_union.rbxm`).
- **On real files:** 315 units and places at hand, not one union left as a box. The place with the most unions (3,054 drawn, 8,500 instances) loads in 0.11 s as before, and a shot on WARP at 1280 x 900, start to finish, takes 0.89 s (0.86 s as boxes).
- **WARP uploads slowly:** about 8 MB a second on this PC, whatever the buffer's usage or the memory hints (measured 12-12). The union meshes of a place at hand are a few MB at most; phase 4's MeshParts will feel it.

### Phase 4: what it decided (12-12)

Meshes, old unions, decals and textures, from Roblox or from the cache. Modules: `assets.rs` (which asset an instance names, and the `Library` of what is at hand), `fetch.rs`, `cache.rs`, `stock.rs` (the three `--assets` modes and the window's loading thread), `filemesh.rs`, `picture.rs`, `faces.rs`; `scene.rs` places, `render.rs` draws.

- **Modes:** `cache` is the default for `--shot`, `--shots` and `--info`, so they make no network call unless asked; `fetch` is the window's. `--info` takes `--assets` too, so an agent can fill the cache without a picture.
- **Download** (S4): `GET {apis}/asset-delivery-api/v1/assetId/{id}` with gate's sign-in, then the `location` it names with no credential at all (redirects are off in both). Errors are read from the body, as many come with a 200. 4 at once, 3 tries, at most 64 MB a file and 4,000 a run; the rate headers are kept to. Not signed in: nothing is asked, and the assets are `notCached`. No message holds a signed address.
- **Ids** from every form seen: `rbxassetid://N`, `rbxasset://` (a file of Studio's own: not drawn, `notFound` and no id), `http(s)://<any host of roblox.com>/.../asset/?id=N`; any other address isn't asked for. Both the old string properties and `Content` ones.
- **Cache:** `~/.gate/assets/files/<2>/<blake3>` by content and `index/<id>.json`, one small file an asset rather than one index, so several viewers never write over each other; temp file + rename, the hash checked on every read. At 1 GB the least recently used go, down to 4/5. A refusal (`noAccess`, `notFound`) is believed for 6 hours. `GATE_VIEW_ASSETS_DIR` names another folder (tests always do).
- **Sign-in:** the crate `gate-auth` finds the client secret as gate does, and renews under gate's lock. **gate-view never deletes the sign-in** (`fetch::Kept`): Roblox also refuses to renew when the client secret is missing, and a window opened from Explorer may not have gate's environment; gate drops it when Roblox refuses gate. The window never ends while it is renewing (`fetch::settle`), and a headless run with a `GATE_VIEW_TIMEOUT_SECS` under 180 doesn't renew, as gate may stop it halfway. On a Mac the keychain may ask whether `gate-view` may read gate's entries, for each of them and again after a renewal (not seen yet).
- **Mesh files** (S5): `rbx_mesh` for v1-v5, our own chunk reader for v6 and v7, `draco-core` (pure Rust) for v7. LOD 0 only; `LODS` of `[0, 0]` means the whole mesh. **No recentring:** a vertex is drawn at `v * Size / InitialSize` in the part's axes, off-centre meshes included.
- **Damaged files:** counts are checked against the bytes before memory is taken, and a reader that panics is an `unreadable` asset. 106 hostile mesh samples: none allocates over 330 KB. `rbx_binary` reserves by whatever a count says, and a failed reserve ends the program, so `counts.rs` first walks every chunk of a binary model file, the attributes in it included, and the attributes of an XML one; 269 real files all pass, in 28 ms at most. A model asset may unpack to 128 MB, a file the person opens to 2 GB, and neither to more than 64 MB and 256 times its own size. An XML file may nest 2,000 elements deep (its reader calls itself for each, on a thread with the room), and the paths of a file's instances may come to 256 MB.
- **Images:** PNG (`png`) and JPEG (`zune-jpeg`), at most 4096 a side read and 1024 kept, mips made in linear light. An image is uploaded once and shared. Past 256 MB of them the rest are kept at 64 pixels.
- **Faces** (S8): a decal is drawn over the part's own triangles, its place worked out for each pixel from the part's axes, so one way of drawing covers blocks, wedges, balls, cylinders and heads. A part with `Transparency` 1 shows its decals still.
- **JSON:** `assets` counts what was read for drawing, fetched and is missing by reason; an approximation that comes from an asset has its id and `reason`.
- **Window:** opens at once with boxes; the meshes come in as they arrive. The top bar counts only what is still missing.
- **Decals on meshes and unions** (S11): each triangle belongs to the face its normal leans to most, and the image lies over the whole mesh's bounds on that face, not on the mesh's uvs. On a union the image is stretched over the bounds of that face's own triangles instead. A higher `ZIndex` lies on top, then a Decal over a Texture, then the later child. Textures on balls, heads and uneven cylinders follow S11's pictures. Left as `decalMissing` / `textureMissing`: a decal on a FileMesh, a Texture on a CornerWedge, and a decal's newer properties that turn or move its image: not measured.
- **Real run** (12-12, software adapter, scratch cache): test-gate's place, 3 asked for, 3 fetched and drawn, no MeshPart left as a box; five free models, 41 fetched, 1 refused (`noAccess`), meshes 2.00, 3.00, 4.01 and 7.00 and their images right to the eye.

### Terrain and world folders (12-12)

Terrain, from spikes S9 (`Terrain.SmoothGrid`) and S11 (how Studio draws it):

- **The voxels** (`viewer/src/terrain.rs`, pure; the byte layout is in its header): a place's `Terrain` and a `TerrainRegion` hold the same blob, 32^3-voxel chunks with run-length runs. The reader is checked against Studio's own captures of our test-gate boxes: cell by cell against the `.vox` of the same box, and by writing the blob again to Studio's exact bytes. A chunk that is one thing throughout (deep ground, open water) is kept as one value. Refused, as `terrainSkipped` with the reason: an unknown version, damage, a chunk twice or more than a million studs away, over 131,072 chunks, over 8,192 that aren't one thing throughout. The copy of our gym also names `VoxelGridAssetContentMap`, a kind of value the decoder skips with a warning: what it holds wasn't looked at.
- **The surface** (`terrain_mesh.rs`): Studio's own rule as S11 measured it with rays on a box of ours: surface nets over the voxels' middles, with the surface wherever some meets none, at 4 x level studs from the one that has some. So full ground stands 2 studs past its voxels each way, and a thin layer shows as a thin plate. (S9's half-full rule was about 2 studs too low.) Water is the same 2 studs lower, carried one voxel sideways into the ground so it stays level at a shore. A test holds the mesh against 3,212 ground and 260 water heights from Studio: all within 0.02 studs but 131 ground ones on Sand, at most 0.45 off and each with Sand under or beside it, where Studio cuts a quad in two the other way (why isn't known). One mesh a chunk, made on up to 8 threads, chunk edges shared bit for bit so the ground is closed. Over 8 million triangles is `terrainSkipped`. The limit is for all terrain of a file together, as a small file can hold any number of regions: the first that goes past it and all after it are skipped. So are two others: 64 MB of voxel data read, whatever comes of it, and 64 MB of draws, as each chunk's holds the terrain's path. Wide ground is slow on the software adapter: 900 chunks of flat ground (3.9 million triangles) took 21 s for one picture. Flat ground isn't drawn with fewer triangles yet. Meshing the same terrain again (a window's scene is rebuilt as assets arrive) gives back the same meshes, or the same refusal.
- **Colours** go by slot: `Terrain.Materials`, else `MaterialColors`, else Studio's defaults for slots 2 to 22, else grey and a warning naming the slots. A region and a `.vox` hold no colours: a `slots.json` beside the file gives them.
- **Water** is a second, see-through mesh in `WaterColor`, with `WaterTransparency` kept between 0.1 and 0.9, drawn before other see-through parts. It is open where it meets ground.
- **Patterns:** the ground shows its material's pattern ("Materials and light" below), twice as large as on parts and in a milder tint; both by eye against S11's overview picture.
- **What differs from Studio,** and why every drawn terrain is `terrainApprox`: Studio roughens Rock (up to 1.24 studs; materials other than Grass, Sand, Mud, Ground and Rock weren't tried); a material ends in steps of a voxel where Studio blends; gate's patterns stand in for Studio's textures, and there is no grass, whose steep sides Studio shows as brown earth; water in its plain `WaterColor`, where Studio's default water looks a light, clear blue. A region or a world folder ends in a wall where its boxes end. Water's faces against full ground are left out, gate's own choice, as the ground hides them. Not compared with Studio: water beside ground less than half full, which of `Materials` and `MaterialColors` wins when they differ, and variant names in `Materials` (read as text, never seen).
- **Framing:** `bounds` holds the terrain, but the views, the window's first look and `F` with nothing selected frame the parts (a `SpawnLocation` alone doesn't count), as ground goes on far past what stands on it. The JSON says so in `framed`. `--focus Workspace.Terrain` frames the terrain; a click on it picks the `Terrain`.
- A `TerrainRegion` is drawn from a model only; Studio shows none that lies in a place.

World folders (`viewer/src/world.rs`): `gate view <folder>` takes a world folder (`docs/design/world.md`: it has `units.json` or `terrain/terrain.json`) or the folder of a project whose `gate.world` names one, and shows it as the place it describes, `kind` `world`:

- Units go at their `units.json` paths, under the names in their own files. The declared boxes become one `Terrain`, so they join up, read from the `.vox`, else the `.rbxm`, with `slots.json` as `Terrain.Materials`. `$properties` and `$attributes` of the project's services are set on them. The project file is looked for up to five folders above a world folder; `default.project.json` wins.
- No file holds the services and the folders on the way to a unit, so the viewer makes them (with the project's `$className` when it gives one): they count in `instances` and are in the tree.
- A unit or box with no file yet, a broken one, a unit's file with none or several instances at the top (gate refuses those too), a unit declared inside another, or a value the viewer can't read is a warning and the rest shows. Broken lists (`units.json`, `terrain.json`) are errors. Ids are checked before they name a file, and a project can only name a folder relative to itself. A unit whose root has another name in its file than in `units.json` shows under the file's, with a warning. All units together may unpack to what one file may (2 GB), an instance counted as 1 KB.
- Not shown: the project's scripts and models, `refs.json` (references to outside a unit) and `joints.json`.
- Nothing is written, and the window doesn't watch the folder.

A single `.vox` has no header, so it opens only with the exact length (294,912 bytes) and a name that says where it is (`0_0_-1.vox`).

### Materials and light (12-12)

From spike S11's pictures and numbers. Modules: `materials.rs` (a row of numbers for each material), `materials.wgsl` (the one shader that draws a pattern from a row), `lighting.rs` (sun, fill, sky, lamps; pure), `parts.wgsl` (everything else on the GPU), `scene.rs` (what a file says about them).

- **Patterns** are made in the shader, with no images. A row holds noise (its size, depth, how stretched), a layout (bricks, planks, tiles, stones, plates), how the colour is tinted, shine, mirror and glow. Plastic and SmoothPlastic are clean, with a small shader of their own. The goal is to know the material at a glance, not a pixel match; the mean brightness and colour were set against S11's sheets, most within a few steps of 255 on grey.
- **Where a pattern lies:** on the part, not in the world (this note first planned world space): from each face's top left corner, in studs, so it moves with the part and doesn't stretch. S11 measured the start for Brick and WoodPlanks only, and on blocks, wedges, balls and cylinders; on MeshParts, unions and trusses it is taken to be the same.
- **From far away** a pattern fades into its mean colour as its features get smaller than a pixel (`materials_far_iso_320.png`), so nothing shimmers.
- **See-through:** Glass at `Transparency` 0 is opaque, as in Studio. ForceField is an unlit shell without its moving pattern (`materialApprox`). Neon is unlit in its brightest colour, with no glow around it, and lights nothing, as in Studio.
- **A place's light** (`Kind::Place` and `World`): the sun by S11's formula from `ClockTime` (or `TimeOfDay`) and `GeographicLatitude`, the moon when it is down; the fill from the larger of `Ambient` and `OutdoorAmbient` in each channel, plus the sky's share by `EnvironmentDiffuseScale`; `Brightness`, `ColorShift_Top` and `_Bottom`, `GlobalShadows`; S11's tone curve. What `Lighting` doesn't say is a Baseplate's; when it says nothing of the time, sun or ambient (a world folder whose project gives `Lighting` no values), a line in `notes` says the light may not be the place's own. A model keeps the fixed light it always had, so pictures of models stay comparable.
- **Night stays readable:** when the light on what faces up is under a set least, the fill is raised, and `lighting.raised` says so. Studio's default night is just over it and stays as it is.
- **Sky:** a plain gradient by the sun's height. The `Sky`'s own pictures, `Atmosphere`, `Clouds`, post effects and `ExposureCompensation` aren't drawn; each that a place has is one line in `notes`.
- **Lamps:** `PointLight`, `SpotLight` and `SurfaceLight` in a part or an attachment of one, by S11's Realistic rule: `Brightness`, `Range`, `Color`, `Angle`, `Face`, `Enabled`. A SurfaceLight shines from its whole face. The 64 that matter most to the camera are drawn (strength and range over distance), picked again for each picture; `lights.over` counts the rest. They cast no shadows, so they shine through walls (`lights.shadows` false). The Soft style's blur isn't drawn.
- **`SurfaceAppearance`** on a MeshPart: `ColorMap` with each `AlphaMode`, `NormalMap`, `RoughnessMap`, `MetalnessMap` and `Color`, from the same fetch and cache as any image. A map that isn't at hand is `textureMissing` with its id and reason; without its ColorMap the part shows its own `TextureID`. The normal map's axes come from the uvs in the shader, as meshes' tangents aren't read. Left as `materialApprox`: one with an `EmissiveMask` or with no image gate can draw. Not compared with Studio.
- **`materialApprox` is now only:** a `MaterialVariant` (shown as its base material), ForceField, a material number gate doesn't know, those two kinds of SurfaceAppearance, and a truss of a `Size` Studio doesn't make.
- **Not measured, drawn by guess:** how strong ColorShift is, `Ambient` indoors alone, light from below the horizon, where patterns of the other materials start, and a SurfaceAppearance's look with maps missing. Seen to differ from Studio: plastic's faint highlight isn't drawn (tops up to 6 steps of 255 darker), metal mirrors the plain sky and not what is around it.
- **Pipelines** are built when a scene first needs them, side by side. The pattern shader is slow to build (about 0.8 s more for a place with materials on the software adapter), so clean scenes don't. The window builds the rest on a thread after its first picture, so a scene that arrives later (images fetched, a reload) doesn't stop it.
- **What it costs** (software adapter, release build, 1280 x 900, one shot from start to finish, least and middle of 6 runs, before -> after): the biggest place at hand, 8,908 instances and 3,925 parts, nearly all clean, with 13 lamps, 2.89 / 3.29 s -> 2.99 / 3.30 s; its `--info` takes 0.25 to 0.4 s either way. A made-up worst case, 4,000 parts of all materials under 67 lamps at night: 1.48 / 1.59 s -> 2.79 / 3.03 s. One block: 0.84 / 1.13 s -> 1.12 / 1.22 s. On a GPU it wasn't timed.
- **Goldens:** `golden_materials_320` (a sheet per family), `golden_materials_on_shapes_320`, `golden_lit_places_320` (day and night), `golden_lamps_320`, `golden_surface_appearances_320` (images made in the test). The terrain goldens changed, as ground now has patterns; the model ones didn't.

### Phase 1 integrated: what the live check showed (12-06)

`viewer-1a` and `viewer-1b` merged into `viewer-design` (conflicts only in `cli.rs`'s stub test, gone with the last stub, and the docs). Release `gate.exe` + `gate-view.exe`, `gate view <file> --shots <dir> --adapter software --json` (WARP; one unit also on the default `auto` adapter, below) on copies of real files (read only): boxes-inc units `corner`, `racking`, `palletjack`, `boxes`; build-to-survive units `hideout-pocket`, `harvest`, `bounty-deny`; the copy place `gate-stuff-1592.rbxl` whole and with `--focus Workspace.Gym.Exhibits` / `Workspace.Gym.Exhibits.Shift`. All exit 0, every PNG looked at.

- **Placement, size, rotation, colour:** right as far as a picture can tell without Studio: racks stand on their floors with beams level, boxes sit on pallets and shelves with their tape stripes aligned across the top, the truck, dock ramp (wedges) and doors line up, rotated parts (signs, angled boards) sit where their neighbours expect them. Nothing floats, sinks or is mirrored. No unit at hand has MeshParts or unions, so `approximated` was empty everywhere (correct: they are built from Parts).
- **Framing was loose, fixed:** named views looked at the bounds' centre and backed off until the farthest corner fit, so under perspective the near corners set the distance and a third of most iso shots was empty sky above the model. `camera::frame` now slides the camera in its own plane so the corners' projection is centred and the tighter axis meets the margin exactly (`Fit::Tight`); the window keeps `frame_centred` (it orbits around `look`, which should stay the middle of the model). The iso goldens were re-blessed for it (same shapes, larger and centred; front/top/right goldens didn't change) and looked at old against new.
- **Places:** a place frames its whole `Workspace`, so a 1024-stud baseplate (`Workspace.Gym.Floor` here) makes everything else specks. That is the honest bounds; agents shoot a place with `--focus` (docs/agents.md says so). Not changed.
- **Warnings:** the place reports one decoder warning (`Terrain.VoxelGridAssetContentMap`, a value type `rbx_binary` 3.0.1 doesn't know); harmless, the file loads.
- **Perspective:** `top` close up shows tall parts' sides (fov 70); an orthographic `top` stays a later flag.
- `associationStale` now reaches the shot modes' `warnings` too (`shots::run_for_cli` -> `assoc::stale_warning()`, reads the registry only; nothing when gate-view isn't registered; never in tests).

## 2. Double-click

### Windows

Everything under `HKCU\Software\Classes` (per user, no admin). Nothing under HKLM, nothing in `Explorer\FileExts\...\UserChoice` (Windows hash-protects it, and writing it is exactly the "stealing" this must not do).

What `gate view --register` writes:

| Key | Value | When |
|---|---|---|
| `Gate.Model` | `(Default) = Roblox model (gate)`; `FriendlyTypeName = Roblox model (gate)`; `DefaultIcon = "<gate-view.exe>",0`; `shell\open\command = "<gate-view.exe>" "%1"` | always |
| `Gate.Place` | same, `Roblox place (gate)` | `--places` |
| key `.rbxm\OpenWithProgids`, `.rbxmx\OpenWithProgids` | value **named** `Gate.Model`, type `REG_NONE`, empty data (a value under the key, not a subkey) | always (puts gate in "Open with") |
| `.rbxm` / `.rbxmx` `(Default) = Gate.Model` | | only when no `(Default)` exists in HKCU or HKCR, or it is already `Gate.Model`; otherwise skipped and reported (`heldBy`), taken only with `--take` |
| key `.rbxl\OpenWithProgids`, `.rbxlx\OpenWithProgids` | value named `Gate.Place`, `REG_NONE`, empty data | `--places` (on Windows 11 this is the main route for places, see below) |
| `Applications\gate-view.exe\SupportedTypes` | values `.rbxm`, `.rbxmx` (and `.rbxl`, `.rbxlx` with `--places`), `REG_NONE` | optional: limits where Windows offers gate-view in "Open with > Choose another app" |
| `SystemFileAssociations\.rbxl\shell\gate-view` (and `.rbxlx`, `.rbxm`, `.rbxmx`) | `(Default) = View in gate`; `command = "<gate-view.exe>" "%1"` | right-click verb, always for models, `--places` for places |
| `.rbxl` / `.rbxlx` `(Default) = Gate.Place` | | never, unless `--places --take` (Studio holds these as `Roblox.Place`; a Studio update may rewrite them, so `--status` reports a taken place default that Studio took back) |

Never touched: `Roblox.Place` and anything under it. A right-click "View in gate" on a place comes from `SystemFileAssociations`, not from editing Studio's ProgID, so a Studio update rewriting its keys can't erase it and gate can't break Studio's open.

**Windows 11's context menu hides the verb.** Static verbs under `shell\` or `SystemFileAssociations\...\shell\` show only in the classic menu ("Show more options", or Shift+F10). The modern menu shows only `IExplorerCommand` verbs from packaged or sparse-package apps, which gate isn't. "Open with" entries from `OpenWithProgids` do show in the modern menu. So for places the main route is right-click > Open with > gate-view, and "View in gate" is secondary (classic menu only). A sparse package to get the verb into the modern menu is out of scope; S6 confirms both on a current build.

**Icon and name of the exe.** `DefaultIcon = "<gate-view.exe>",0` works only if the exe carries an icon resource, and "Open with" and the "How do you want to open this file?" dialog show the version resource's `FileDescription`; without them Windows shows the bare `gate-view.exe` and a generic icon. Phase 1a embeds an icon and a `VERSIONINFO` (`FileDescription = Gate Viewer`, `ProductName`, the version) through a build script (`embed-resource` or `winresource` crate).

After writing: `SHChangeNotify(SHCNE_ASSOCCHANGED, ...)` so Explorer picks it up without a sign-out.

**Bookkeeping:** `~/.gate/view-assoc.json` lists every key and value gate wrote, and the previous `(Default)` of any extension `--take` changed. `--unregister` deletes a key only when its value is still what gate wrote, and puts a taken `(Default)` back. A value someone else changed since is left alone and reported.

**UserChoice:** if the person once picked another app with "Always use this app", `UserChoice` wins over `(Default)` and gate can't (won't) change it. Newer Windows 11 builds also keep `UserChoiceLatest` beside `UserChoice` under `Explorer\FileExts\.ext`, with its own `ProgId` and hash, ACL-protected the same way. `--status` and `--register` read both and report `overriddenByUserChoice: true` (with which key) if either names a ProgId other than gate's; writing either stays forbidden. The message says "right-click a .rbxm > Open with > Choose another app > gate-view, Always".

**Moved or updated exe:** the command holds an absolute path. Updating by unzipping over the same folder keeps it. `--status` compares the registered path with the running `gate-view`'s, and `gate view` (any mode) adds a warning `associationStale` when the registered exe is missing or another copy; re-running `--register` fixes it. The README says: keep `gate.exe` and `gate-view.exe` in one stable folder (already the install step: "a folder on your PATH").

**First double-click** (spike S6): Windows 11 may show "How do you want to open this file?" for an extension that just gained a default ProgID. Fine either way; the spike tells the README what to say.

**Tests:** the registry goes through a trait (`AssocStore`: get/set/delete value under a root). Unit tests use an in-memory store: register on an empty system, on `.rbxl = Roblox.Place` (left alone, `OpenWithProgids` added), on a held `.rbxm` (refused exit 2, then `--take`), unregister after someone changed a value (left alone). One Windows test runs the real store under a scratch root `HKCU\Software\gate-test-<pid>\Classes` (`GATE_ASSOC_ROOT`), never `Software\Classes`, and deletes it; it skips `SHChangeNotify`. No test ever touches the real association on Stephen's PC.

### Mac

**Built (phase 2, 12-12)** along the route below; "Phase 2: what it decided" after it says where it differs.

A bare binary can't be a document handler; Launch Services only sends documents to bundles. So the Mac zip carries **`Gate Viewer.app`**:

```
Gate Viewer.app/Contents/
  Info.plist
  MacOS/gate-view        (the same gate-view binary)
  Resources/gate.icns
```

`Info.plist`:
- `CFBundleIdentifier = com.stephenshorton.gate.viewer`, `CFBundleExecutable = gate-view`, `LSMinimumSystemVersion`, `NSHighResolutionCapable = true`, `CFBundlePackageType = APPL`.
- Type declarations, per S7 (section 7, "S3 and S7 results"): Studio exports `com.Roblox.RobloxStudio-document` for `.rbxl`/`.rbxlx` only, and nothing declares `.rbxm`/`.rbxmx`. So models get UTIs gate **exports** itself (`UTExportedTypeDeclarations`, `.rbxmx` conforming to `public.xml`), and places use Studio's identifier, which gate only **imports** (a Mac without Studio then knows the type; with Studio, its export wins), never a UTI of gate's own that competes with it. (First written as `UTImportedTypeDeclarations` for `com.roblox.rbxm`/`rbxmx`/`rbxl`/`rbxlx`, before S7.) With an ad-hoc signature an exported UTI shows as untrusted.
- `CFBundleDocumentTypes`: models with `CFBundleTypeRole = Viewer`, `LSHandlerRank = Default`; places with `LSHandlerRank = Alternate` (shows in "Open With", never becomes the default over Studio).

**How the file reaches gate-view** (decided by S3, section 7 "S3 and S7 results"; first assumed otherwise): Finder sends an open-documents Apple Event, never argv (argv only when started from `gate view`). Inside a bundle it arrives as `application:openURLs:`; `openFiles:` never fired, and no launcher executable is needed. The catch is winit: **0.30.13** (what egui-winit 0.38 pins, and what `viewer/Cargo.toml` uses) installs its own `WinitApplicationDelegate`, which drops document opens (AppKit says the file "could not be opened"), and replacing that delegate panics. So phase 2 takes one of two routes:
- **On winit 0.30 (until an egui-winit release supports 0.31):** add `application:openURLs:` to winit's delegate class with `class_addMethod`, in one small Mac-only module, with a test that fails loudly if winit renames that class. It depends on winit's internals, and `applicationWillFinishLaunching:` never fires there.
- **On winit 0.31** (0.31.0-beta.4 sets no delegate): set gate-view's own `NSApplicationDelegate` (via `objc2-app-kit`) after `EventLoop::new`.

Either way, an open at launch arrives before `new_events(StartCause::Init)` and is queued until the loop's first callback (else the file a double-click launched with is lost); later opens arrive between callbacks and are forwarded with an `EventLoopProxy`. A file opened while the viewer runs opens a new window in the same process.

`gate view --register` on Mac: copies `Gate Viewer.app` from next to `gate` into `~/Applications` (a copy, not a symlink: Launch Services handles symlinked bundles poorly; a re-register replaces the copy), removes quarantine from the copy (`xattr -dr com.apple.quarantine`) **before** registering (a quarantined app is translocated and registers at the wrong path), runs `lsregister -f` on it (S7: a copied, de-quarantined bundle was listed within about 3 s without it; `-f` stays as the sure way), and for models only, when no handler is set, sets the default. `LSSetDefaultRoleHandlerForContentType` has been deprecated since macOS 12; its replacement is `NSWorkspace setDefaultApplicationAtURL:toOpenContentType:completionHandler:`, which may ask the person on current macOS. S7 tests both: which still works, and which asks. `--unregister` reverses what it did (`view-assoc.json` as on Windows). Quarantine: the zip from GitHub is quarantined; the README's `xattr -d com.apple.quarantine` line covers the app too (`xattr -dr`), and `--register` clears it on its copy anyway. Signing: ad-hoc `codesign -s - --deep` at build time (enough for Apple silicon to run it); notarization is out of scope until gate itself is notarized.

#### Phase 2: what it decided (12-12)

- **Opening files** (`viewer/src/mac_open.rs`): `install`, between `EventLoop::new` and `run_app`, adds `application:openURLs:` to `WinitApplicationDelegate` and keeps the loop's proxy. Files queue; `resumed` takes the launch's, a user event wakes the loop for later ones. A file gets a window of its own in the same process (`window::Windows`; each window has its own GPU device), a file that can't be read a system alert and no window (from `gate view <file>` the window still opens with the error in it, as on Windows). The "no file to show" window gives way to the first file. If `install` fails, the window says so and `gate view <file>` still works.
- **The test** (`viewer/tests/mac_open.rs`, no harness: macOS runs an event loop only on the main thread) runs the real loop with activation policy Prohibited, hands AppKit a real `odoc` event and checks files arrive at launch and later, and a file in argv not twice. It fails on a renamed class, a class that has the method itself, or an event that never arrives.
- **`--register`** (`viewer/src/assoc_mac.rs`): the copy is made under a hidden name without `.app`, loses its quarantine mark there, and is then swapped in. An app at that path that isn't gate's is refused. `view-assoc.json` is written before each change of a default, so a run stopped at a prompt can be undone; `gate view` puts no time limit on `--register`. Other registered copies of Gate Viewer (the unzipped one) are taken out of Launch Services, files untouched; one comes back when it is opened again. With `LSHandlerRank = Default` and With `LSHandlerRank = Default` and no other claimant macOS makes the app the models' default by itself (checked with a build registered for a moment by `lsregister -f` and removed again: `.rbxm` and `.rbxmx` went to it, places stayed Studio's with Gate Viewer in "Open With"), so the app the models' default by itself (**not run yet**), so the default is set by a call only when Launch Services names nobody, or with `--take`; the call is `NSWorkspace`'s (macOS 12, hence `LSMinimumSystemVersion` 12.0), and may ask the person. Places are in "Open With" as soon as the app is registered; `--places` matters only with `--take`.
- **Stale** means another version, not another path: the registered app is always a copy. `stale_warning` reads `view-assoc.json` and the app's `Info.plist` only, no Launch Services call per shot.
- **Plain `gate view` never registers the app.** Running the binary inside a bundle does: after `--shots` from an unzipped `Gate Viewer.app`, Launch Services listed that copy, and a listed copy becomes the models' default. So the zip also holds the bare `gate-view` beside `gate`, and `find_viewer` uses that, else the copy `--register` installed, never an app beside gate. `--register` takes the app beside the running gate-view; `--unregister` and `--status` work from the bare program. Checked from the zip: unzipping (also into a folder Spotlight indexes, 90 s), `--shots` and `--status` all leave Launch Services without it. Opening `Gate Viewer.app` by hand still registers it, as with any Mac app.

### Release packaging

- **Windows zip** `gate-<ver>-windows-x86_64.zip`: adds `gate-view.exe` beside `gate.exe`, plus `THIRD-PARTY-LICENSES`. Whatever builds that zip today adds it; if it's built by hand, this work adds `scripts/release-windows.sh` mirroring `release-mac.sh` (tag worktree, `cargo build --release --locked -p gate -p gate-view`, zip, `gh release upload`).
- **Mac zips** (`scripts/release-mac.sh`): build `-p gate -p gate-view` per target, assemble `Gate Viewer.app` (Info.plist from `viewer/macos/Info.plist` with the version substituted, icon, binary), ad-hoc sign it, zip `gate`, `gate-view`, `Gate Viewer.app`, `LICENSE`, `THIRD-PARTY-LICENSES`, `README.md` (`zip -y` to keep the bundle's structure). The existing "already attached, left unchanged" rule is kept.
- **Third-party notices:** wgpu, winit, egui, objc2, png, rbx-dom and `rbx_mesh` are MIT/Apache-2.0, and both licences require their notices in binary distributions; egui's default fonts bring the Ubuntu Font Licence, the OFL, and notices cargo-about can't see (it emits only the licence ids in a crate's SPDX expression): Hack's MIT and Bitstream Vera licences with their copyright lines (`fonts/Hack-Regular.txt`) and the emoji icon font's MIT notice, so `release-windows.sh` appends every `fonts/*.txt` of `epaint_default_fonts` verbatim and refuses a zip whose notices lack the OFL, the UFL, the Bitstream Vera licence, or Hack's and the icon font's copyright lines. Later phases add Draco (Apache-2.0, if the C++ decoder is used) and lune-roblox (MPL-2.0, which also requires saying where its source is). Nothing chosen is incompatible with gate's MIT. Both zips carry a generated `THIRD-PARTY-LICENSES` (`cargo-about` over the release build's dependency graph, run by the release scripts). Alternative for the fonts: drop egui's `default_fonts` feature and ship fonts we choose.
- **README:** one section "Viewing models": `gate view --register` once, then double-click; `gate view <file> --shot` for agents; what is drawn as boxes until assets are fetched.

## 3. Renderer stack

**Choice: wgpu + winit + egui (egui-wgpu, egui-winit), our own small renderer.**

| | wgpu + winit (+ egui) | bevy | three-d | kiss3d |
|---|---|---|---|---|
| Headless offscreen | Yes, first-class: adapter with `compatible_surface: None`, render to a texture, copy to a buffer, PNG. With the DX12 backend only, no window ever exists (S2: with all backends enabled, wgpu's GL backend left 8 hidden windows in the process, Vulkan sometimes 2; none visible, focus never moved). | Possible but bevy wants an app/window loop; headless render-to-image is a known pain point | OpenGL (glow) to my knowledge; headless GL on Windows needs a hidden window for a WGL context (**unsure**, check) | OpenGL historically, a wgpu port has been talked about (**unsure**, check) |
| Windows without a usable GPU | DX12 WARP via `force_fallback_adapter` (S2 confirmed: "Microsoft Basic Render Driver", `DeviceType::Cpu`, backend Dx12), also what wgpu's own CI uses | via wgpu, same, plus bevy's weight | GL on the Basic Render Driver: old GL only | same as three-d |
| Mac | Metal | Metal (wgpu) | OpenGL, deprecated on macOS | same |
| Binary size / startup | small: we compile only what we use; startup = adapter + pipeline creation | large, slow compile, many systems we don't need | small | small |
| Fit for "draw 10k boxes, wedges, cylinders with per-instance color" | exactly what instanced draws are for | yes, but through an ECS and asset system that buys nothing here | yes | yes |

Why not bevy: the scene is static (a file), there's no gameplay, physics or audio; bevy's compile cost and binary weight land on every release build, and headless shots fight its windowed app model. Why not three-d / kiss3d: if they are OpenGL-based as recalled (**unsure**, see the table), OpenGL is the wrong base for windowless Windows rendering and is deprecated on Mac; both points matter because `--shot` on agents' runs is half the point. wgpu gives one code path for the window and for `--shot`: the window path renders into the surface texture, the shot path into an offscreen texture of the same format, same pipelines.

egui: for the explorer tree and property inspector, it draws into the same wgpu pass, no second UI toolkit. Not used in `--shot` (the image is the viewport only).

**Pinned versions (S2, 12-06; resolved and compile-checked together on Windows, Mac side resolved only):**

| Crate | Version | Features / note |
|---|---|---|
| `wgpu` | 30.0.2 | `default-features = false, features = ["std", "parking_lot", "wgsl", "dx12", "metal"]`: no `gles`, no `vulkan` (no hidden windows, smaller build; checked: no `glow`/`ash` in the lock). 31.0.1 came out 12-05, but egui-wgpu 0.38 requires `^30.0`; move when egui does. |
| `winit` | 0.30.13 | `default-features = false, features = ["rwh_06"]`. 0.31 is still beta (0.31.0-beta.4) and egui-winit pins `^0.30.13`. |
| `egui` | 0.38.0 | |
| `egui-wgpu` | 0.38.0 | `default-features = false, features = ["winit"]` (its defaults turn on all of wgpu's default backends plus webgl) |
| `egui-winit` | 0.38.0 | `default-features = false` (add `clipboard`/`links` if wanted) |
| `glam` | 0.34.3 | 0.34 removed `Mat4::look_at_rh`/`perspective_rh`: use `glam::camera::rh::view::look_at_mat4` and `glam::camera::rh::proj::directx::perspective` (wgpu's 0..1 depth) |
| `png` | 0.18.1 | |
| `objc2` / `objc2-app-kit`, `-foundation`, `-core-foundation`, `-uniform-type-identifiers` | 0.6 / 0.3 | Mac only; the line wgpu already brings (winit 0.30 has its own 0.5/0.2) |
| `rbx_binary` / `rbx_xml` / `rbx_dom_weak` | 3.0.1 / 3.0.1 / 4.2.0 | as gate |
| `pollster` | 1.0.3 | blocks on adapter/device futures in `--shot` |

Backends at runtime: `Backends::DX12` on Windows, `Backends::METAL` on Mac (S2: DX12 only is the one that made no window at all). Device: `MemoryHints::MemoryUsage` for `--shot` (S2: the default `Performance` hint reserved 256 MB of GPU memory per process for a 10 MB scene, `MemoryUsage` 16 MB).

Other crates: `rbx_xml` 3.x (`.rbxmx`/`.rbxlx`; 3.0.1 is current and depends on `rbx_dom_weak` 4.2 / `rbx_reflection` 7 / `rbx_reflection_database` 3.0.1 like gate; 2.0.x pins `rbx_reflection` 6 / database 2 and would clash), `rbx_binary`, `rbx_dom_weak`, `rbx_reflection_database` (defaults for properties a file omits), `glam` (math), `png` (encode shots; decode textures; avoids the whole `image` crate), `rbx_mesh` 0.8.x (phase 4, MIT/Apache-2.0; mesh files v1-v5 and union data, see 4.7), a Draco decoder for mesh v7 (phase 4, see 4.7), `objc2-app-kit` (Mac only), `embed-resource` or `winresource` (Windows build script: icon and version resource).

**Shot determinism:** a shot on a hardware GPU and one on WARP differ in the last bits of rasterization and filtering. Golden tests (section 6) render on the software adapter only (`GATE_VIEW_ADAPTER=software`), at low res, compared with a tolerance; agents' shots use the hardware adapter by default and say which adapter in `adapter`.

**Agents shooting at once:** each `--shot` is a short process. A 1024x768 target plus depth and a few thousand instances is tens of MB of VRAM, released on exit (S2: one cube at 1024x768 = 10 MB allocated, 16 MB reserved with `MemoryHints::MemoryUsage`). `gate view` takes no lock by default; `--adapter software` is there for when VRAM is short (CLAUDE.md "Heavy runs" / the MLG agent gate: VRAM is the real limit on this PC). Time to a shot is about 0.4 s inside the process on DX12, hardware or WARP alike, most of it adapter selection; on this PC the process start itself costs more (0.6-2 s for an empty run of the same exe, the known slow-spawn issue), so `--shots` (one process, several views) is what agents should use for more than one picture.

## 4. What renders, in order

**Scene build** is a pure function `WeakDom -> Scene` (a list of draws: mesh kind, model matrix, color, transparency, material, plus the approximation list). It has no GPU code, so most logic is unit-tested on its JSON. The GPU side draws a `Scene` and nothing else.

1. **Parts.** `Part` with `Shape` Block / Ball / Cylinder / Wedge / CornerWedge; the legacy classes `WedgePart`, `CornerWedgePart`, `TrussPart` (bars by `Style`), `Seat`, `SpawnLocation`, `VehicleSeat` (all Parts). Unit meshes for each shape (measured in Studio, S8: the cylinder runs along X with its diameter from the smaller of Y/Z, Ball is the inscribed sphere of the smallest axis, Wedge slopes from top-back to bottom-front, CornerWedge's apex stands above its (+X, -Z) corner), scaled by `Size`, placed by `CFrame`. Instanced draws per mesh.
2. **Color and Transparency.** `Color` (`Color3uint8` in files), `BrickColor` for old files without it. `Transparency` 1 skips the draw; between 0 and 1 goes to a back-to-front sorted blended pass. `Reflectance` adds specular.
3. **Lighting basics.** One directional sun with soft shadows (one shadow map over the whole scene; see-through parts and `CastShadow` off cast none) + a sky/ground fill, fixed for models. Places are lit by their `Lighting`, built 12-12: section 1, "Materials and light".
4. **Materials.** Built 12-12: one shader, a pattern for every `Enum.Material`, in studs on the part. Section 1, "Materials and light".
5. **Explorer, inspector, camera** (window only). Orbit/pan/zoom like Studio (RMB drag orbit, MMB pan, wheel zoom, WASD/QE fly while RMB held), `F` frames the selection, frame-all on load (bounding sphere, `iso`). egui left panel: the instance tree (name, class, search filter), click selects; viewport click picks (CPU ray vs part OBBs) and selects in the tree; selection outline. Right panel: read-only properties of the selection from the `WeakDom` (every property, `Variant` formatted, attributes and tags too). Top bar: file, counts, the approximation count (clickable list).
6. **SpecialMesh / legacy meshes.** Built 12-12, `FileMesh` with phase 4: raw vertices times `Scale` plus `Offset`, ignoring `Size` (S8). The rules are in section 1, "Real meshes".
7. **Assets** (built 12-12: "Phase 4" in section 1 says how, and wins where it differs from the plan below) (needs network and `gate login`): `MeshPart.MeshId`, `SpecialMesh.MeshId`, `TextureID`, `Decal.Texture`, `Texture.Texture`, and CSG data of every `PartOperation` subclass (`UnionOperation`, `IntersectOperation`, `NegateOperation`; "unions" below means all three).
   - **Fallback** with no asset: the part's bounding box (`Size`, `CFrame`, color) drawn plainly, `meshAsBox` / `unionAsBox` / `textureMissing` in JSON. Right in size, and in place for a mesh centred on its own origin; another sits elsewhere (S8).
   - **Fetch:** `rbxassetid://N` / `http(s)://www.roblox.com/asset/?id=N` through Asset Delivery with gate's OAuth token (`auth::TokenStore`, refreshed as `place.rs` does), spike S4 for which endpoint accepts it and for assets the person doesn't own. Never logs the token.
   - **Cache:** `~/.gate/assets`, content-addressed, with a small index file for each asset id. Shared by every viewer process (write to temp + rename).
   - **Modes:** window: draw boxes at once, fetch in the background, swap meshes in as they arrive. `--shot`: `--assets cache` default (no network: shots stay fast and reproducible), `fetch` waits for downloads (with a cap), `off` skips the cache too.
   - **Mesh formats:** Roblox meshes come in 1.00, 1.01 (text), 2.00, 3.00/3.01, 4.00/4.01, 5.00, 6.00 and 7.00 (binary). 1.00 positions are scaled by 0.5 and its V coordinate flipped; 1.01 fixed the scale. 2.00-5.00 add LODs (3.x), skinning and FACS (4.x/5.x). Only 6.00 and 7.00 are chunked (`COREMESH`, `LODS`, `SKINNING`, `FACS`, `HSRAVIS`), and 7.00 compresses its `COREMESH` chunk with Google Draco. Draw LOD 0, ignore bones and FACS. `rbx_mesh` 0.8.2's README covers v1-v5 only. So phase 4 is: `rbx_mesh` for v1-v5, our own chunk reader for v6/v7 (`COREMESH` and `LODS`; other chunks skipped by length), and a Draco decoder for v7's `COREMESH`: S5 picked `draco-core` (pure Rust). Studio scales by `Size / InitialSize`.
   - **Unions:** current files hold the render mesh inline in `SolidMeshHolder` (S5: all 6,345 unions at hand), drawn since 12-12 without any asset (section 1, "Real meshes"). Only older ones need one: their `Content` (once `AssetId`) names a file whose `PartOperationAsset.MeshData` `rbx_mesh` reads (CSGMDL 2, 4, 5). Without it they are `unionAsBox`.
   - **Decals/Textures:** PNG/JPEG images from the asset (png first; JPEG decode is a second small crate if needed), on the named `Face` (Front = -Z), `Texture` tiled by `StudsPerTileU/V`, `Color3` tint and `Transparency`.
8. **Lamps and `SurfaceAppearance`:** built 12-12 (section 1, "Materials and light"). **Later:** `Beam`/`ParticleEmitter` as gizmos, `SurfaceGui`/`BillboardGui` text (no), Humanoid characters (they're MeshParts: work once 7 works).
9. **Terrain:** drawn since 12-12 from `Terrain.SmoothGrid`, in the colours of its slots (section 1, "Terrain and world folders"). Its materials show gate's patterns. Left: blended edges, grass, Rock's rough surface, the look of water.

Not drawn, counted in `notDrawnTotals`: scripts, values, attachments, constraints, sounds, GUIs, everything non-visual.

## 5. "Run the code" (later phase)

Feasible: run a model's `ModuleScript`s and `Script`s' **pure logic** under Luau against the model's own instance tree, with a stub Instance API, then render the tree as the code left it. The useful cases: a `ProceduralModel`'s `Generator` (exactly the models gate already cares about, see CLAUDE.md "Doubled ProceduralModels"), code that builds parts from data, a module's `require` graph and its errors.

Two routes:
- **`lune-roblox`** (Lune's roblox library, MPL-2.0: file-level copyleft, fine to link): an Instance API over `rbx_dom_weak` with `Vector3`, `CFrame`, `Color3`, `Instance.new`, `FindFirstChild`, properties through the reflection database. Most of the stub API already exists and runs on mlua's Luau. **Preferred**, spike before relying on it (version, which mlua it pins, how much of `Instance` works).
- **`mlua` with the `luau` feature** and our own stubs: more control, more to write.

Either way: a fresh VM per run, `mlua`'s memory limit and an interrupt for a time limit, no `io`/`os`/`net`, `require` resolves only inside the file's tree, `task.wait` returns at once (a capped number of resumes), `game:GetService` gives stub services (`Workspace`, `ReplicatedStorage`, `ServerStorage`, `Lighting` from the file; `RunService`, `TweenService`, `CollectionService` stubs), the result is rendered and listed in JSON (`ran: [{script, ok, error, ms}]`). Nothing is written back to the file.

Explicitly out: physics and anything that needs simulation (`Anchored` false parts stay where they are), `Players`, characters, `Humanoid`, networking and remotes (stubs that do nothing), DataStores, `HttpService`, `MarketplaceService`, `RunService` frame loops beyond a capped step count, rendering-dependent APIs (`Camera`, GUI layout), and any guarantee that behaviour matches Studio. Commands: `gate view <file> --run <script path>` (one script, then render), `--run-all` later if useful.

## 6. Phases

Phase 1 is two parts that run in parallel: 1a is the first thing Stephen can double-click, 1b gives agents shots. Phases 2 and 3 have no data dependency on each other and run in parallel once 1a lands (3's goldens need 1b); phase 4's spikes can start during phase 1.

A MeshPart whose mesh isn't at hand draws as a box (`meshAsBox`), so a model made mostly of MeshParts is a set of boxes of the right size until it is signed in and fetched. The README and the window's top bar say so, so a first try isn't read as broken.

| Phase | Delivers | Tested by |
|---|---|---|
| **0. Spikes** | Section 7 answered, findings written into this doc | Each spike's own throwaway check; nothing merged but the doc |
| **1a. Double-click on Windows** | Workspace + `gate-view` crate with icon and `VERSIONINFO`; read `.rbxm`/`.rbxmx`/`.rbxl`/`.rbxlx`; a read-only window: parts with shape, size, CFrame, color, transparency, flat lighting; orbit camera, frame on load; `gate view <file>` (window); `--register`/`--unregister`/`--status` on Windows; release zip gets `gate-view.exe` and `THIRD-PARTY-LICENSES`; README "Viewing models" | Scene-build unit tests on fixtures written with `rbx_binary` in the test (one of each shape, rotated CFrames, nested Models, transparent parts) comparing the scene JSON; registry tests with the memory store and the scratch root (section 2) |
| **1b. Shots for agents** | `--shot`, `--shots`, `--info`, JSON, exit codes; `docs/agents.md` section; the skill line | Golden PNGs at 128x128 and 256x256 on the software adapter (per-channel tolerance 8, at most 0.5% of pixels over it); `--info` JSON on the W0 Studio blobs in `tests/world_fixtures.rs` |
| **2. Mac** | `Gate Viewer.app`, document events, `--register` on Mac, `release-mac.sh` builds and signs the bundle | Scene/JSON tests run as on Windows; on the Mac a smoke shot (not blank, model centred: bounds of non-background pixels) instead of goldens (no software Metal adapter to match WARP); plist lint (`plutil -lint`); a manual double-click check |
| **3. Look and inspect** (built 12-12) | Procedural materials, Lighting from places, egui explorer + inspector, picking, selection outline, approximation list in the window | Goldens: a sheet per material family; egui tree built from fixtures (unit, no GPU); picking unit tests (ray vs OBB) |
| **4. Assets** (built 12-12) | `gate-auth` crate (TokenStore + refresh, shared with `gate`); asset fetch with gate login, cache, MeshPart/SpecialMesh FileMesh meshes (v1-v5 via `rbx_mesh`, v6/v7 own chunk reader + Draco), old unions' meshes (current ones are drawn since 12-12), decals and textures, `--assets` modes | Mesh reader tests on stored sample meshes (each version, 1.00's scale and V flip, a Draco-compressed v7) under `viewer/tests/fixtures/`; cache tests with a fake fetcher (no network); goldens with cached fixture meshes |
| **5. World extras** (built 12-12) | Shadows, terrain, world folders, lights, SurfaceAppearance | Terrain decoder against a Studio-saved fixture (voxel counts, known material at known cells); goldens |
| **6. Run the code** | `--run`, Luau sandbox, stub API | Luau fixture models (a Generator building a staircase): scene JSON after the run; limits (infinite loop is stopped, memory cap) |

Golden updates: `GATE_VIEW_BLESS=1` rewrites them; a changed golden is reviewed as an image in the PR.

## 7. Risks and unknowns (spike first)

| # | Question | Why it matters | Spike |
|---|---|---|---|
| S1 | `rbx_binary`/`rbx_xml` load time and memory on a large real place (Test Gate download, a W0 blob) | double-click must feel instant; agents shoot often | time `from_reader` on the biggest place at hand; if slow, decode only the part chunks gate needs (gate already walks chunks in `rbxl.rs`) |
| S2 | wgpu headless on this PC: hardware adapter and `force_fallback_adapter` (is it WARP on DX12?), time to first shot, VRAM per shot, does creating the device show any window or take focus | `--shot` must be invisible and quick on Stephen's PC while he works | a ~100 line example rendering one cube to PNG both ways, measuring; run it while the PC is idle, it creates no window |
| S3 | Mac: does winit's current release leave `NSApplicationDelegate` to the app so `application:openURLs:`/`openFiles:` arrive with winit's loop still running? | decides between in-process delegate and a launcher executable | on the Mac, a bundle with one document type, double-click a file, log the events |
| S4 | Asset Delivery with gate's OAuth token: which endpoint (`apis.roblox.com/asset-delivery-api/v1/assetId/{id}`?), does `legacy-asset:manage` on an OAuth token suffice (reports so far are about API keys), can it fetch public assets the person doesn't own (free-model meshes), rate limits | phase 4's whole value | one fetch each: an owned mesh, a public catalog mesh, a union asset |
| S5 | Which mesh version Asset Delivery serves (and whether a request can ask for an older one); `rbx_mesh` 0.8.x on real v1-v5 meshes and union data; `draco-oxide` vs C++ draco bindings on real v7 `COREMESH` chunks | size of our own v6/v7 reader and whether Draco is needed at first | parse every MeshPart mesh and union in one real place after S4; record the version histogram |
| S6 | Windows first double-click after registering a default ProgID for an extension nobody held: does Windows 11 open directly or ask? Does the "View in gate" verb appear for `.rbxl` without touching `Roblox.Place`, and only in the classic menu ("Show more options")? Does "Open with > gate-view" show in the modern menu? Do icon and `FileDescription` show? | README wording; which route the README leads with | on a throwaway Windows user or VM, not Stephen's account (this design changes nothing on his PC) |
| S7 | Mac: does Studio for Mac declare UTIs for `.rbxl`/`.rbxm`? Identifiers? Does `LSSetDefaultRoleHandlerForContentType` (deprecated since macOS 12) still set a handler without a prompt, and does `NSWorkspace setDefaultApplicationAtURL:toOpenContentType:completionHandler:` prompt? Does the copied, de-quarantined bundle register at its `~/Applications` path? | imported vs Studio's own identifiers | `mdls -name kMDItemContentType` on a file, `lsregister -dump \| grep rbx`, both default-handler calls on the Mac |
| S8 | Exact shape geometry (Wedge, CornerWedge orientation, Ball and Cylinder in non-uniform sizes) and `MeshPart` scaling (`Size` vs `InitialSize`) | wrong here = every shot subtly wrong | one Studio screenshot per shape at known sizes from an agent's hidden copy (Studio MCP `screen_capture`), compared to our first goldens |
| S9 | `Terrain.SmoothGrid` format (done 12-12: section 1, "Terrain and world folders") | phase 5 size | look for a public decoder description; decode one fixture |
| S10 | `lune-roblox` as a dependency: version, licence (recalled as MPL-2.0), mlua pin, build on Windows (Luau compiles from C++) | phase 6 route | add it to a scratch crate and run `Instance.new("Part")` against a loaded rbxm |

### S1 result (12-06)

Throwaway crate (scratchpad, not committed), release build, `rbx_binary` 3.0.1 / `rbx_xml` 3.0.1 / `rbx_dom_weak` 4.2.0, files read only. Time = median of 7 loads of bytes already in memory; heap = a counting global allocator (alloc, realloc, dealloc), retained after the load and peak during it; OS = the process's peak working set (`GetProcessMemoryInfo`) for one load in a fresh process.

| File | Size | Instances (parts) | Load | DOM heap | Peak heap |
|---|---|---|---|---|---|
| copy `gate-stuff-1592.rbxl` (biggest copy) | 0.41 MB | 4,308 (1,260) | 21.6 ms | 27.6 MB | 28.6 MB |
| copy `gate-stuff-1559.rbxl` | 0.35 MB | 3,272 (824) | 15.5 ms | 19.8 MB | 20.4 MB |
| copy `gate-stuff-1596.rbxl` | 0.33 MB | 2,774 (763) | 12.7 ms | 16.6 MB | 17.2 MB |
| boxes-inc unit `corner.rbxm` (biggest unit) | 0.05 MB | 1,504 (525) | 4.9 ms | 6.2 MB | 6.5 MB |
| boxes-inc unit `racking.rbxm` | 0.04 MB | 954 (340) | 3.8 ms | 4.0 MB | 4.3 MB |
| build-to-survive unit `hideout-pocket.rbxm` (biggest there) | 0.03 MB | 298 (193) | 0.7 ms | 1.5 MB | 1.6 MB |
| XML: rojo test project `large-1.rbxmx` (only real XML at hand) | 1.35 MB | 566 (528) | 58.7 ms | 2.8 MB | 2.9 MB |
| XML: `gate-stuff-1592` re-encoded with `rbx_xml` in memory | 15.6 MB | 4,308 | 483 ms | 28.1 MB | 28.7 MB |
| 23 copies of `gate-stuff-1592`'s roots in one binary file (scratch) | 10.9 MB | 99,063 (28,980) | 507 ms | 627 MB | 646 MB (OS peak 803 MB) |
| 67 copies of `corner.rbxm` in one binary file (scratch) | 0.13 MB | 100,703 (35,175) | 422 ms | 416 MB | 435 MB (OS 530 MB) |
| synthetic: 100k Parts with only 7 properties set | 0.42 MB | 100,002 | 232 ms | 84 MB | 478 MB (OS 509 MB) |

- The biggest real binary file on this PC is 0.43 MB (no large real place was at hand); the 100k rows are real files cloned in memory and re-encoded to scratch, so they are real Studio property sets at a scale nothing here has yet.
- **Time is fine; no chunk-level decoding needed for speed.** Real Studio files load at about 4-5 µs per instance in binary (a 100k-instance place in about 0.5 s). XML is about 20x slower than binary for the same tree (483 vs 22 ms), still under a second for anything at hand.
- **Memory is the cost:** a real Studio file's `WeakDom` takes about 4-6.4 KB per instance (every property written, as Studio does), so a 100k-instance place holds about 0.4-0.65 GB, peaking about 0.8 GB. That is the one reason left to decode only part chunks, and it is not needed for anything at hand (copies hold 3-4k instances, about 30 MB). Builders: `--shot`/`--shots`/`--info` build the `Scene` and drop the `WeakDom` before the GPU work; the window keeps it (the inspector reads it).
- A file with few properties per instance (written by tools, not Studio) peaks at about 5x its final DOM while decoding (the synthetic row; confirmed by the OS peak). Not a problem at the sizes here, worth knowing for generated test fixtures.
- The first load in a process costs about 10 MB more and a few ms (the reflection database is built lazily); the numbers above are warm.

### S2 result (12-06)

A ~150 line example (scratchpad, not committed; no winit in its dependency tree at all), `wgpu` 30.0.2 (31.0.1 is the newest release but egui-wgpu 0.38 needs 30; section 3), `glam` 0.34.3, `png` 0.18.1, `pollster` 1.0.3: one lit cube (vertex + uniform buffer, depth, back-face culling, one directional light), 1024x768 `Rgba8UnormSrgb` offscreen, copy to a buffer with 256-byte-aligned rows, map, PNG. Ran with Stephen at the PC; nothing showed or took focus.

| Run | Adapter (backend, type) | Instance | + adapter | + device | + pipeline, resources | + render, readback | + PNG = in-process total | Process wall |
|---|---|---|---|---|---|---|---|---|
| hardware, all backends | RTX 5080 (Vulkan, DiscreteGpu) | 160-190 ms | 440-475 | 475-510 | 490-525 | 495-530 | 500-535 ms | 0.8-3.0 s |
| hardware, DX12 only | RTX 5080 (Dx12, DiscreteGpu) | 11-15 ms | 300-370 | 350-425 | 360-430 | 365-435 | 370-440 ms | 0.7-2.7 s |
| hardware, Vulkan only | RTX 5080 (Vulkan, DiscreteGpu) | 115-135 ms | 120-145 | 170-190 | 180-200 | 185-200 | 180-205 ms | 0.7-4.4 s |
| `force_fallback_adapter`, DX12 only | Microsoft Basic Render Driver (Dx12, Cpu) | 12-21 ms | 330-405 | 350-420 | 350-425 | 355-430 | 360-430 ms | 0.6-3.6 s |
| `force_fallback_adapter`, all backends | Microsoft Basic Render Driver (Dx12, Cpu) | 155-200 ms | 440-470 | 455-490 | 460-490 | 460-495 | 465-500 ms | 2.1-3.0 s |

- **WARP: yes.** `force_fallback_adapter: true` on DX12 gives "Microsoft Basic Render Driver", `DeviceType::Cpu`, backend Dx12, driver 10.0.26100.9818. The JSON's `adapter` example (section 1) matches it. Its rendering cost for one cube is no different from the GPU's; a real scene on WARP is CPU-bound, not measured yet (1b's goldens are 128-256 px, small).
- **Process wall** is the time an agent waits; an empty run of the same exe (exits at once) took 0.6-2.0 s on this PC, so most of that is Windows process start here (CLAUDE.md "Test speed"), not wgpu.
- **Windows and focus:** counted with `EnumWindows` for the process before and after, and `GetForegroundWindow`. DX12 only: 0 windows, every run. All backends: 8 hidden windows (wgpu's GL backend makes WGL contexts on hidden windows). Vulkan only: 0 or 2 hidden (the driver's). None ever visible, the foreground window never changed. So: DX12 only on Windows (section 3), and `gles`/`vulkan` not compiled in. That costs about 0.2 s per shot against Vulkan (DXGI adapter selection is the slow step); accepted for no windows at all and one backend for hardware and WARP.
- **GPU memory:** wgpu's allocator reports 10 MB allocated for the cube scene on both adapters; reserved 256 MB with the default `MemoryHints::Performance`, 16 MB with `MemoryHints::MemoryUsage`. `--shot` uses `MemoryUsage`. On WARP that memory is system RAM; process RAM wasn't measured for this one.
- Hardware DX12, WARP and Vulkan gave pixel-identical PNGs for this cube (max channel difference 0). One flat-lit cube without AA or textures says nothing about real scenes: the goldens stay software-only with the tolerance in section 6.
- **wgpu 30 API points the builders will hit** (from writing it): `InstanceDescriptor::new_without_display_handle()` then set `backends`; `RequestAdapterOptions` has a new field `apply_limit_buckets` (false); `VertexState.buffers` and `PipelineLayoutDescriptor.bind_group_layouts` take `Option`s, the latter also `immediate_size`; `DepthStencilState.depth_write_enabled`/`depth_compare` are `Option`s; `RenderPassColorAttachment.depth_slice`, `RenderPassDescriptor.multiview_mask`; `BufferSlice::get_mapped_range()` returns a `Result`; `device.poll(PollType::wait_indefinitely())`; `device.generate_allocator_report()` gives the memory numbers for the JSON if wanted.

### S3 and S7 results (12-06, on the Mac)

Run on the Mac by Macbook Lead (S7) and horton#1397 (S3); everything they installed was removed afterwards.

**S7, identifiers:**
- Studio for Mac exports one UTI, `com.Roblox.RobloxStudio-document` (Launch Services stores it lowercased). It conforms to `public.data` and tags only `.rbxl`/`.rbxlx`, with the document type "Roblox Studio Experience", role Editor, `LSHandlerRank = Default`.
- Nothing declares `.rbxm`/`.rbxmx`: `mdls` gives a dynamic type (`dyn.ah62d4rv4ge81e2x2ry`). So gate can **export** its own UTIs for models without a clash. For places, use Studio's identifier with `LSHandlerRank = Alternate`, never a UTI of our own that competes with it.
- A copied, de-quarantined bundle in `~/Applications` (`ditto`, then `xattr -dr com.apple.quarantine`) is listed by `lsregister` within about 3 s, without `lsregister -f`. With an ad-hoc signature the exported UTI shows as untrusted. Whether copying alone or removing quarantine is what made it register was not separated.
- After unregistering, Launch Services is clean, but Spotlight (`mdls`) keeps showing the removed UTI until it restarts. Checks and `--status` read registration through Launch Services (`lsregister -dump` or the API), never `mdls`.
- Not run yet: whether `LSSetDefaultRoleHandlerForContentType` and `NSWorkspace setDefaultApplicationAtURL:...` set a default without asking. That waits for Stephen's OK on the Mac.

**S3, how documents arrive:**
- No launcher executable is needed. Inside a bundle, files arrive through `application:openURLs:`; `openFiles:` never fired. Never through argv.
- **winit 0.30.13** (what egui-winit 0.38 pins) installs its own `WinitApplicationDelegate`, which drops document opens: AppKit shows "could not be opened". This contradicts the route section 2 first assumed (section 2 now follows these results). Replacing winit's delegate panics. Adding `application:openURLs:` to winit's private class with `class_addMethod` works, but it depends on winit's internals, and `applicationWillFinishLaunching:` never fires there.
- **winit 0.31.0-beta.4** sets no delegate. Set our own `NSApplicationDelegate` after `EventLoop::new`. An open at launch arrives before `new_events(StartCause::Init)` and must be queued; later opens arrive between callbacks and are forwarded with an `EventLoopProxy`.
- **Phase 2 choice:** use winit 0.31 once an egui-winit release supports it. Until then use the `class_addMethod` route on 0.30, kept in one small Mac-only module with a test that fails loudly if winit's delegate class is renamed.

Other risks, no spike needed:
- **Expectations:** materials and lighting are approximations. The JSON says so; the window's top bar shows the approximation count. Don't market it as Studio-accurate.
- **XML places** with unusual property types: `rbx_xml` may refuse some; the viewer keeps going and lists unreadable properties as warnings rather than failing the file.
- **Two gates installed** (old zip elsewhere): the association points at one `gate-view`; `--status` and `associationStale` cover it.

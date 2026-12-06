# Viewer: double-click a model file, see it in gate

Status: design only, nothing built. Spikes in section 7 come first; where this note says **unsure**, a spike decides it.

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

Also from the repo: `gate login` already asks for `openid profile legacy-asset:manage asset:read` (`src/auth.rs`), the scope community reports name for Asset Delivery downloads (unverified for OAuth tokens, spike S4). The repo has `rbx_binary` 3 / `rbx_dom_weak` 4 / `rbx_reflection_database` 3 but no `rbx_xml`.

## 1. Command surface

### Two binaries

- **`gate`** (console, as today) gets a `view` subcommand. It is the agent and CLI entry: it parses arguments, finds `gate-view` and runs it.
- **`gate-view`** (new, `#![windows_subsystem = "windows"]` on Windows, inside `Gate Viewer.app` on Mac) holds the renderer. The file association points here.

Why a second binary:
1. A double-click on a console binary flashes a terminal window. A GUI-subsystem exe doesn't.
2. wgpu, winit, egui and the image crates stay out of `gate`'s build. `gate`'s compile, clippy and test times (CLAUDE.md "Checks") don't grow, and a `gate` bug fix doesn't relink the renderer.
3. The renderer can crash or hang on a strange file without taking an agent's `gate` process with it. `gate view` puts a timeout on it.

Layout: a Cargo workspace. The root crate stays `gate`; `viewer/` is a member crate `gate-view` with no dependency on `gate` until phase 4 needs `auth::TokenStore` for asset downloads (then it depends on `gate`'s lib, and gate's deps join the viewer build, not the other way round). `cargo test -p gate` and the existing checks are unchanged; the viewer has its own checks (`cargo clippy -p gate-view`, `cargo test -p gate-view <names>`).

`gate view` finds `gate-view` next to its own exe (`std::env::current_exe()` directory; on Mac also `../Gate Viewer.app/Contents/MacOS/gate-view` and `~/Applications/Gate Viewer.app`), else `GATE_VIEW_EXE` (tests). Missing: exit 1, "gate-view isn't next to gate.exe; unzip the whole release zip into one folder".

A GUI-subsystem process still writes to std handles it inherits. `gate view` spawns `gate-view` with piped stdout/stderr and relays them, so `--json` works through it. Run directly (double-click), `gate-view` has no console and reports errors in its window.

### Commands

| Command | What it does |
|---|---|
| `gate view <file> [--select <path>]` | Opens a window on the file and returns at once (detached), unless `--wait`. `--select Workspace.Map.Harbor` selects and frames that instance. |
| `gate view <file> --shot <out.png> [--size 1024x768] [--camera <cam>] [--focus <path>] [--hide <path>]... [--assets cache\|fetch\|off] [--json]` | Headless: no window, no focus taken, no sound. Renders one PNG and exits. |
| `gate view <file> --shots <dir> [--views iso,front,top,...] [--size ...] [--json]` | One load, several views, `<dir>/<view>.png` each. Agents usually want `iso,front,top`. |
| `gate view <file> --info [--json]` | No render: the tree summary, bounds, counts, what would be approximated. Fast, no GPU. |
| `gate view --register [--places] [--take] [--json]` | Opt-in file association (section 2). |
| `gate view --unregister [--json]` | Removes exactly what `--register` wrote. |
| `gate view --status [--json]` | What is registered, where it points, whether it's stale or overridden. |

`<file>`: `.rbxm`, `.rbxmx`, `.rbxl`, `.rbxlx`. The kind comes from the header (`<roblox!` binary vs `<roblox` XML), never the extension; model vs place from the root's children (services or not). A place renders `Workspace` (and `Lighting` settings); a model renders every `BasePart` under its roots wherever they sit.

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
  "approximated": [{"path": "Harbor.Crane.Hook", "class": "MeshPart", "why": "meshAsBox", "detail": "asset 1234 not in cache (--assets cache)"}],
  "approximatedTotals": {"meshAsBox": 31, "textureMissing": 8},
  "notDrawnTotals": {"Script": 40, "Attachment": 90, "ParticleEmitter": 2, "Terrain": 1},
  "adapter": {"name": "Microsoft Basic Render Driver", "backend": "dx12", "software": true},
  "warnings": []
}
```

`approximated` lists at most 50 entries, the totals count all of them. `why` values: `meshAsBox`, `unionAsBox`, `textureMissing`, `decalMissing`, `materialApprox` (only for materials with no shading of their own), `specialMeshApprox`, `terrainSkipped`, `unsupportedShape`. An agent reads `approximated` before trusting the picture: a crane made of MeshParts drawn as boxes is a crane-sized pile of boxes, not a broken build.

**Exit codes** (as `docs/agents.md`): 0 ok (approximations are not failures), 1 error (unreadable file, no GPU adapter at all, `gate-view` missing; message says what to do), 2 refused (`--register` would take an extension another app holds and `--take` wasn't given).

### How agents get a file to view

Agents build in hidden copies (`gate copy`, `gate studio up`). The copy's `.rbxl` on disk is only as new as Studio's last save, so it's not the source. **World units** are: `gate world pull <unit>` writes `world/units/<id>.rbxm` from the copy's live state, Studio's own bytes. So the loop is `gate world pull harbor && gate view world/units/harbor.rbxm --shots out --json`. The `roblox-gate` skill gets that one line under "check what you built". `gate place download` output (`<placeId>.rbxl`) views the same way.

**Open gap:** this works only for declared world units. `gate world add` marks the copy and gives ids, so an agent who built something outside a unit has no file to shoot without changing its copy. A later read-only command that serializes a copy's subtree to a temp file (no marks, no ids) closes it; not designed here.

## 2. Double-click

### Windows

Everything under `HKCU\Software\Classes` (per user, no admin). Nothing under HKLM, nothing in `Explorer\FileExts\...\UserChoice` (Windows hash-protects it, and writing it is exactly the "stealing" this must not do).

What `gate view --register` writes:

| Key | Value | When |
|---|---|---|
| `Gate.Model` | `(Default) = Roblox model (gate)`; `DefaultIcon = "<gate-view.exe>",0`; `shell\open\command = "<gate-view.exe>" "%1"` | always |
| `Gate.Place` | same, `Roblox place (gate)` | `--places` |
| `.rbxm\OpenWithProgids\Gate.Model`, `.rbxmx\OpenWithProgids\Gate.Model` | empty | always (puts gate in "Open with") |
| `.rbxm` / `.rbxmx` `(Default) = Gate.Model` | | only when no `(Default)` exists in HKCU or HKCR, or it is already `Gate.Model`; otherwise skipped and reported (`heldBy`), taken only with `--take` |
| `.rbxl\OpenWithProgids\Gate.Place`, `.rbxlx\OpenWithProgids\Gate.Place` | empty | `--places` |
| `SystemFileAssociations\.rbxl\shell\gate-view` (and `.rbxlx`, `.rbxm`, `.rbxmx`) | `(Default) = View in gate`; `command = "<gate-view.exe>" "%1"` | right-click verb, always for models, `--places` for places |
| `.rbxl` / `.rbxlx` `(Default) = Gate.Place` | | never, unless `--places --take` (Studio holds these as `Roblox.Place`; a Studio update may rewrite them, so `--status` reports a taken place default that Studio took back) |

Never touched: `Roblox.Place` and anything under it. A right-click "View in gate" on a place comes from `SystemFileAssociations`, not from editing Studio's ProgID, so a Studio update rewriting its keys can't erase it and gate can't break Studio's open.

After writing: `SHChangeNotify(SHCNE_ASSOCCHANGED, ...)` so Explorer picks it up without a sign-out.

**Bookkeeping:** `~/.gate/view-assoc.json` lists every key and value gate wrote, and the previous `(Default)` of any extension `--take` changed. `--unregister` deletes a key only when its value is still what gate wrote, and puts a taken `(Default)` back. A value someone else changed since is left alone and reported.

**UserChoice:** if the person once picked another app with "Always use this app", `UserChoice` wins over `(Default)` and gate can't (won't) change it. `--status` and `--register` report `overriddenByUserChoice: true` with "right-click a .rbxm > Open with > Choose another app > gate-view, Always".

**Moved or updated exe:** the command holds an absolute path. Updating by unzipping over the same folder keeps it. `--status` compares the registered path with the running `gate-view`'s, and `gate view` (any mode) adds a warning `associationStale` when the registered exe is missing or another copy; re-running `--register` fixes it. The README says: keep `gate.exe` and `gate-view.exe` in one stable folder (already the install step: "a folder on your PATH").

**First double-click** (spike S6): Windows 11 may show "How do you want to open this file?" for an extension that just gained a default ProgID. Fine either way; the spike tells the README what to say.

**Tests:** the registry goes through a trait (`AssocStore`: get/set/delete value under a root). Unit tests use an in-memory store: register on an empty system, on `.rbxl = Roblox.Place` (left alone, `OpenWithProgids` added), on a held `.rbxm` (refused exit 2, then `--take`), unregister after someone changed a value (left alone). One Windows test runs the real store under a scratch root `HKCU\Software\gate-test-<pid>\Classes` (`GATE_ASSOC_ROOT`), never `Software\Classes`, and deletes it; it skips `SHChangeNotify`. No test ever touches the real association on Stephen's PC.

### Mac

A bare binary can't be a document handler; Launch Services only sends documents to bundles. So the Mac zip carries **`Gate Viewer.app`**:

```
Gate Viewer.app/Contents/
  Info.plist
  MacOS/gate-view        (the same gate-view binary)
  Resources/gate.icns
```

`Info.plist`:
- `CFBundleIdentifier = com.stephenshorton.gate.viewer`, `CFBundleExecutable = gate-view`, `LSMinimumSystemVersion`, `NSHighResolutionCapable = true`, `CFBundlePackageType = APPL`.
- `UTImportedTypeDeclarations` for `com.roblox.rbxm` (`.rbxm`), `com.roblox.rbxmx` (`.rbxmx`, conforms to `public.xml`), `com.roblox.rbxl`, `com.roblox.rbxlx`. **Imported**, not exported: Roblox owns the formats; if Studio for Mac exports UTIs of its own, use its identifiers instead (spike S7; can't be checked from this PC).
- `CFBundleDocumentTypes`: models with `CFBundleTypeRole = Viewer`, `LSHandlerRank = Default`; places with `LSHandlerRank = Alternate` (shows in "Open With", never becomes the default over Studio).

**How the file reaches gate-view:** Finder sends an open-documents Apple Event, not argv (argv only when started from `gate view`). winit 0.30 promises not to register an `NSApplicationDelegate` and leaves that to the app, so `gate-view` installs its own delegate (via `objc2-app-kit`) implementing both `application:openURLs:` and `application:openFiles:` (Finder uses either, by case), forwarding paths into the winit loop as a user event. A file opened while the viewer runs opens a new window in the same process. **Unsure** (spike S3): whether winit's current release really leaves the delegate free and still pumps its loop. Fallback if not: a tiny launcher executable as `CFBundleExecutable` (objc2 or ~30 lines of Swift) that only receives the event and execs `gate-view <path>`.

`gate view --register` on Mac: copies (or symlinks) `Gate Viewer.app` from next to `gate` into `~/Applications`, runs `lsregister -f` on it, and for models only, when no handler is set, sets the default with `LSSetDefaultRoleHandlerForContentType` (from recall, checked in S7: the call and whether it still works unprompted on current macOS). `--unregister` reverses what it did (`view-assoc.json` as on Windows). Quarantine: the zip from GitHub is quarantined; the README's `xattr -d com.apple.quarantine` line covers the app too (`xattr -dr`). Signing: ad-hoc `codesign -s - --deep` at build time (enough for Apple silicon to run it); notarization is out of scope until gate itself is notarized.

### Release packaging

- **Windows zip** `gate-<ver>-windows-x86_64.zip`: adds `gate-view.exe` beside `gate.exe`. Whatever builds that zip today adds it; if it's built by hand, this work adds `scripts/release-windows.sh` mirroring `release-mac.sh` (tag worktree, `cargo build --release --locked -p gate -p gate-view`, zip, `gh release upload`).
- **Mac zips** (`scripts/release-mac.sh`): build `-p gate -p gate-view` per target, assemble `Gate Viewer.app` (Info.plist from `viewer/macos/Info.plist` with the version substituted, icon, binary), ad-hoc sign it, zip `gate`, `Gate Viewer.app`, `LICENSE`, `README.md` (`zip -y` to keep the bundle's structure). The existing "already attached, left unchanged" rule is kept.
- **README:** one section "Viewing models": `gate view --register` once, then double-click; `gate view <file> --shot` for agents; what is drawn as boxes until assets are fetched.

## 3. Renderer stack

**Choice: wgpu + winit + egui (egui-wgpu, egui-winit), our own small renderer.**

| | wgpu + winit (+ egui) | bevy | three-d | kiss3d |
|---|---|---|---|---|
| Headless offscreen | Yes, first-class: adapter with `compatible_surface: None`, render to a texture, copy to a buffer, PNG. No window ever exists. | Possible but bevy wants an app/window loop; headless render-to-image is a known pain point | OpenGL (glow) to my knowledge; headless GL on Windows needs a hidden window for a WGL context (**unsure**, check) | OpenGL historically, a wgpu port has been talked about (**unsure**, check) |
| Windows without a usable GPU | DX12 WARP via `force_fallback_adapter` (spike S2), also what wgpu's own CI uses | via wgpu, same, plus bevy's weight | GL on the Basic Render Driver: old GL only | same as three-d |
| Mac | Metal | Metal (wgpu) | OpenGL, deprecated on macOS | same |
| Binary size / startup | small: we compile only what we use; startup = adapter + pipeline creation | large, slow compile, many systems we don't need | small | small |
| Fit for "draw 10k boxes, wedges, cylinders with per-instance color" | exactly what instanced draws are for | yes, but through an ECS and asset system that buys nothing here | yes | yes |

Why not bevy: the scene is static (a file), there's no gameplay, physics or audio; bevy's compile cost and binary weight land on every release build, and headless shots fight its windowed app model. Why not three-d / kiss3d: if they are OpenGL-based as recalled (**unsure**, see the table), OpenGL is the wrong base for windowless Windows rendering and is deprecated on Mac; both points matter because `--shot` on agents' runs is half the point. wgpu gives one code path for the window and for `--shot`: the window path renders into the surface texture, the shot path into an offscreen texture of the same format, same pipelines.

egui: for the explorer tree and property inspector, it draws into the same wgpu pass, no second UI toolkit. Not used in `--shot` (the image is the viewport only).

Other crates: `rbx_xml` (new; `.rbxmx`/`.rbxlx`), `rbx_binary`, `rbx_dom_weak`, `rbx_reflection_database` (defaults for properties a file omits), `glam` (math), `png` (encode shots; decode textures; avoids the whole `image` crate), `rbx_mesh` (phase 4, mesh and CSG data; spike S5 confirms its current version, MIT/Apache licence and coverage), `objc2-app-kit` (Mac only).

**Shot determinism:** a shot on a hardware GPU and one on WARP differ in the last bits of rasterization and filtering. Golden tests (section 6) render on the software adapter only (`GATE_VIEW_ADAPTER=software`), at low res, compared with a tolerance; agents' shots use the hardware adapter by default and say which adapter in `adapter`.

**Agents shooting at once:** each `--shot` is a short process. A 1024x768 target plus depth and a few thousand instances is tens of MB of VRAM, released on exit. `gate view` takes no lock by default; `--adapter software` is there for when VRAM is short (CLAUDE.md "Heavy runs" / the MLG agent gate: VRAM is the real limit on this PC). Spike S2 measures one shot's VRAM and time on hardware and on WARP.

## 4. What renders, in order

**Scene build** is a pure function `WeakDom -> Scene` (a list of draws: mesh kind, model matrix, color, transparency, material, plus the approximation list). It has no GPU code, so most logic is unit-tested on its JSON. The GPU side draws a `Scene` and nothing else.

1. **Parts.** `Part` with `Shape` Block / Ball / Cylinder / Wedge / CornerWedge; the legacy classes `WedgePart`, `CornerWedgePart`, `TrussPart` (as a box, `materialApprox`), `Seat`, `SpawnLocation`, `VehicleSeat` (all Parts). Unit meshes for each shape (**unsure, S8**, from memory: the cylinder runs along X with its diameter from the smaller of Y/Z, Ball is the inscribed sphere of the smallest axis, Wedge slopes from top-back to bottom-front; S8 confirms before any golden is blessed, they're the first golden tests), scaled by `Size`, placed by `CFrame`. Instanced draws per shape.
2. **Color and Transparency.** `Color` (`Color3uint8` in files), `BrickColor` for old files without it. `Transparency` 1 skips the draw; between 0 and 1 goes to a back-to-front sorted blended pass. `Reflectance` adds specular.
3. **Lighting basics.** One directional sun + ambient + hemisphere fill, Studio-like defaults for models. For places, `Lighting.ClockTime`/`GeographicLatitude` set the sun, `Ambient`/`OutdoorAmbient`/`Brightness` the rest; sky as a vertical gradient. No shadows until phase 5.
4. **Materials** (one shader, a per-material row of roughness, metalness, emissive, a procedural pattern kind and scale, world-space triplanar so patterns don't stretch with `Size`): `Plastic`, `SmoothPlastic` (plain); `Neon` (unlit emissive, a cheap bloom in the window later); `Glass` (forced into the blended pass, Fresnel edge); `Metal`, `DiamondPlate`, `CorrodedMetal`, `Foil` (metallic, a pattern for plate and rust); `Wood`, `WoodPlanks` (grain noise, plank lines); `Brick`, `Cobblestone`, `Slate`, `Concrete`, `Granite`, `Marble`, `Pebble`, `Sand`, `Grass`, `Fabric`, `Ice`, `Rock`, `Asphalt`, `Basalt`, `Ground`, `Mud`, `Salt`, `Limestone`, `Pavement`, `LeafyGrass`, `Snow`, `Cardboard`, `Carpet`, `CeramicTiles`, `ClayRoofTiles`, `RoofShingles`, `Leather`, `Plaster`, `Rubber`, `CrackedLava` (emissive cracks) each a noise/tile pattern over the part's color. `MaterialVariant` names are ignored (base material, `materialApprox`). The goal is "reads as wood/metal/glass at a glance", not Studio's textures.
5. **Explorer, inspector, camera** (window only). Orbit/pan/zoom like Studio (RMB drag orbit, MMB pan, wheel zoom, WASD/QE fly while RMB held), `F` frames the selection, frame-all on load (bounding sphere, `iso`). egui left panel: the instance tree (name, class, search filter), click selects; viewport click picks (CPU ray vs part OBBs) and selects in the tree; selection outline. Right panel: read-only properties of the selection from the `WeakDom` (every property, `Variant` formatted, attributes and tags too). Top bar: file, counts, the approximation count (clickable list).
6. **SpecialMesh / legacy meshes.** `SpecialMesh` `MeshType` Brick, Sphere, Cylinder, Wedge, Head, Torso as primitives with `Scale`/`Offset`; `BlockMesh`, `CylinderMesh` the same. `FileMesh` needs an asset (7).
7. **Assets** (needs network and `gate login`): `MeshPart.MeshId`, `SpecialMesh.MeshId`, `TextureID`, `Decal.Texture`, `Texture.Texture`, `UnionOperation` data.
   - **Fallback** with no asset: the part's bounding box (`Size`, `CFrame`, color) drawn with a dashed outline in the window, `meshAsBox` / `unionAsBox` / `textureMissing` in JSON. Always correct in size and place, so layout is still judgeable.
   - **Fetch:** `rbxassetid://N` / `http(s)://www.roblox.com/asset/?id=N` through Asset Delivery with gate's OAuth token (`auth::TokenStore`, refreshed as `place.rs` does), spike S4 for which endpoint accepts it and for assets the person doesn't own. Never logs the token.
   - **Cache:** `~/.gate/assets/<sha256>` content-addressed, plus `~/.gate/assets/index.json` mapping asset id (and version when known) to sha. Shared by every viewer process (write to temp + rename).
   - **Modes:** window: draw boxes at once, fetch in the background, swap meshes in as they arrive. `--shot`: `--assets cache` default (no network: shots stay fast and reproducible), `fetch` waits for downloads (with a cap), `off` skips the cache too.
   - **Mesh formats:** Roblox mesh versions (text v1, binary v2 and later with LODs and skinning; draw LOD 0, ignore bones). The search so far shows `rbx_mesh` reading v1-v5; newer versions (v6/v7, **unsure**) are S5, with our own reader for the gaps. Scale from the mesh's own bounds to the part's `Size` (`MeshPart` stores `InitialSize`; check which one Studio scales from).
   - **Unions:** a `UnionOperation` carries either `MeshData` (older CSG data in the file) or an `AssetId` (CSG v2/v3 uploaded as an asset). `rbx_mesh` has a `MeshData` module for union data (CSGK seen in its README; the CSGPHS V3/V5/V6/V7 it lists are physics data, not render meshes); **unsure** how much of real unions it draws, S5 checks which unions in real files decode.
   - **Decals/Textures:** PNG/JPEG images from the asset (png first; JPEG decode is a second small crate if needed), on the named `Face` (Front = -Z), `Texture` tiled by `StudsPerTileU/V`, `Color3` tint and `Transparency`.
8. **Later:** `SurfaceAppearance.ColorMap`, lights (`PointLight`, `SpotLight`, `SurfaceLight` as real lights, `Brightness`/`Range`), directional shadow map, `Beam`/`ParticleEmitter` as gizmos, `SurfaceGui`/`BillboardGui` text (no), Humanoid characters (they're MeshParts: work once 7 works).
9. **Terrain:** `Terrain.SmoothGrid` is a binary blob rbx-dom doesn't decode (and `MaterialColors`). Decoding it (run-length voxel chunks: material + occupancy) and meshing it (marching cubes / surface nets, per-material color) is its own phase; until then `terrainSkipped` and its extents if known.

Not drawn, counted in `notDrawnTotals`: scripts, values, attachments, constraints, sounds, GUIs, everything non-visual.

## 5. "Run the code" (later phase)

Feasible: run a model's `ModuleScript`s and `Script`s' **pure logic** under Luau against the model's own instance tree, with a stub Instance API, then render the tree as the code left it. The useful cases: a `ProceduralModel`'s `Generator` (exactly the models gate already cares about, see CLAUDE.md "Doubled ProceduralModels"), code that builds parts from data, a module's `require` graph and its errors.

Two routes:
- **`lune-roblox`** (Lune's roblox library, MPL-2.0: file-level copyleft, fine to link): an Instance API over `rbx_dom_weak` with `Vector3`, `CFrame`, `Color3`, `Instance.new`, `FindFirstChild`, properties through the reflection database. Most of the stub API already exists and runs on mlua's Luau. **Preferred**, spike before relying on it (version, which mlua it pins, how much of `Instance` works).
- **`mlua` with the `luau` feature** and our own stubs: more control, more to write.

Either way: a fresh VM per run, `mlua`'s memory limit and an interrupt for a time limit, no `io`/`os`/`net`, `require` resolves only inside the file's tree, `task.wait` returns at once (a capped number of resumes), `game:GetService` gives stub services (`Workspace`, `ReplicatedStorage`, `ServerStorage`, `Lighting` from the file; `RunService`, `TweenService`, `CollectionService` stubs), the result is rendered and listed in JSON (`ran: [{script, ok, error, ms}]`). Nothing is written back to the file.

Explicitly out: physics and anything that needs simulation (`Anchored` false parts stay where they are), `Players`, characters, `Humanoid`, networking and remotes (stubs that do nothing), DataStores, `HttpService`, `MarketplaceService`, `RunService` frame loops beyond a capped step count, rendering-dependent APIs (`Camera`, GUI layout), and any guarantee that behaviour matches Studio. Commands: `gate view <file> --run <script path>` (one script, then render), `--run-all` later if useful.

## 6. Phases

Phases 2 and 3 have no data dependency on each other and run in parallel once phase 1 lands; phase 4's spikes can start during phase 1.

| Phase | Delivers | Tested by |
|---|---|---|
| **0. Spikes** | Section 7 answered, findings written into this doc | Each spike's own throwaway check; nothing merged but the doc |
| **1. Double-click on Windows + shots** | Workspace + `gate-view` crate; read `.rbxm`/`.rbxmx`/`.rbxl`/`.rbxlx`; parts with shape, size, CFrame, color, transparency, flat lighting; orbit camera, frame on load; `gate view`, `--shot`, `--shots`, `--info`, JSON, exit codes; `--register`/`--unregister`/`--status` on Windows; release zip gets `gate-view.exe`; `docs/agents.md` and README sections; the skill line | Scene-build unit tests on fixtures written with `rbx_binary` in the test (one of each shape, rotated CFrames, nested Models, transparent parts) comparing the scene JSON; golden PNGs at 128x128 and 256x256 on the software adapter (per-channel tolerance 8, at most 0.5% of pixels over it); `--info` JSON on the W0 Studio blobs in `tests/world_fixtures.rs`; registry tests with the memory store and the scratch root (section 2) |
| **2. Mac** | `Gate Viewer.app`, document events, `--register` on Mac, `release-mac.sh` builds and signs the bundle | Scene/JSON tests run as on Windows; on the Mac a smoke shot (not blank, model centred: bounds of non-background pixels) instead of goldens (no software Metal adapter to match WARP); plist lint (`plutil -lint`); a manual double-click check |
| **3. Look and inspect** | Procedural materials, Lighting from places, egui explorer + inspector, picking, selection outline, approximation list in the window | Goldens per material family (one sphere and one block each); egui tree built from fixtures (unit, no GPU); picking unit tests (ray vs OBB) |
| **4. Assets** | Asset fetch with gate login, cache, MeshPart/SpecialMesh FileMesh/Union meshes, decals and textures, `--assets` modes | Mesh reader tests on stored sample meshes (each version) under `viewer/tests/assets/`; cache tests with a fake fetcher (no network); goldens with cached fixture meshes |
| **5. World extras** | Shadows, lights, SurfaceAppearance, terrain decode + meshing | Terrain decoder against a Studio-saved fixture (voxel counts, known material at known cells); goldens |
| **6. Run the code** | `--run`, Luau sandbox, stub API | Luau fixture models (a Generator building a staircase): scene JSON after the run; limits (infinite loop is stopped, memory cap) |

Golden updates: `GATE_VIEW_BLESS=1` rewrites them; a changed golden is reviewed as an image in the PR.

## 7. Risks and unknowns (spike first)

| # | Question | Why it matters | Spike |
|---|---|---|---|
| S1 | `rbx_binary`/`rbx_xml` load time and memory on a large real place (Test Gate download, a W0 blob) | double-click must feel instant; agents shoot often | time `from_reader` on the biggest place at hand; if slow, decode only the part chunks gate needs (gate already walks chunks in `rbxl.rs`) |
| S2 | wgpu headless on this PC: hardware adapter and `force_fallback_adapter` (is it WARP on DX12?), time to first shot, VRAM per shot, does creating the device show any window or take focus | `--shot` must be invisible and quick on Stephen's PC while he works | a ~100 line example rendering one cube to PNG both ways, measuring; run it while the PC is idle, it creates no window |
| S3 | Mac: does winit's current release leave `NSApplicationDelegate` to the app so `application:openURLs:`/`openFiles:` arrive with winit's loop still running? | decides between in-process delegate and a launcher executable | on the Mac, a bundle with one document type, double-click a file, log the events |
| S4 | Asset Delivery with gate's OAuth token: which endpoint (`apis.roblox.com/asset-delivery-api/v1/assetId/{id}`?), does `legacy-asset:manage` on an OAuth token suffice (reports so far are about API keys), can it fetch public assets the person doesn't own (free-model meshes), rate limits | phase 4's whole value | one fetch each: an owned mesh, a public catalog mesh, a union asset |
| S5 | `rbx_mesh`: current version, licence, coverage of mesh v4-v7 and CSG data in real files | own reader vs crate | parse every MeshPart mesh and union in one real place after S4 |
| S6 | Windows first double-click after registering a default ProgID for an extension nobody held: does Windows 11 open directly or ask? Does the "View in gate" verb appear for `.rbxl` without touching `Roblox.Place`? | README wording; whether the verb route works | on a throwaway Windows user or VM, not Stephen's account (this design changes nothing on his PC) |
| S7 | Mac: does Studio for Mac declare UTIs for `.rbxl`/`.rbxm`? Identifiers? Does `LSSetDefaultRoleHandlerForContentType` still set a handler without a prompt? | imported vs Studio's own identifiers | `mdls -name kMDItemContentType` on a file, `lsregister -dump \| grep rbx` on the Mac |
| S8 | Exact shape geometry (Wedge, CornerWedge orientation, Ball and Cylinder in non-uniform sizes) and `MeshPart` scaling (`Size` vs `InitialSize`) | wrong here = every shot subtly wrong | one Studio screenshot per shape at known sizes from an agent's hidden copy (Studio MCP `screen_capture`), compared to our first goldens |
| S9 | `Terrain.SmoothGrid` format | phase 5 size | look for a public decoder description; decode one fixture |
| S10 | `lune-roblox` as a dependency: version, licence (recalled as MPL-2.0), mlua pin, build on Windows (Luau compiles from C++) | phase 6 route | add it to a scratch crate and run `Instance.new("Part")` against a loaded rbxm |

Other risks, no spike needed:
- **Expectations:** materials and lighting are approximations. The JSON says so; the window's top bar shows the approximation count. Don't market it as Studio-accurate.
- **XML places** with unusual property types: `rbx_xml` may refuse some; the viewer keeps going and lists unreadable properties as warnings rather than failing the file.
- **Two gates installed** (old zip elsewhere): the association points at one `gate-view`; `--status` and `associationStale` cover it.

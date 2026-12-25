<img src="docs/logo.png" alt="gate logo: a gateway arch with a code symbol passing through it" width="96" align="right">

# gate

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/hero-light.gif">
  <img alt="Your editor to the Team Create place through gate, with Studio edits mirrored back to a studio/<place> branch" src="docs/hero-dark.gif">
</picture>

Your Roblox code in git, delivered into live Team Create places without overwriting anyone. People and agents keep editing the place together in Studio. gate writes your project in script by script, merges with edits made in Studio, and refuses real clashes. It reads Rojo-format project files, so roblox-ts and Luau projects work as they are. It replaces Rojo, and it is built for AI agents: each agent works in its own hidden copy of the place, and only `main` reaches the shared place, through `gate land`.

**Starting a new game?** Follow [docs/new-game.md](docs/new-game.md), from an empty place to agents landing code.

**AI agents:** read [docs/agents.md](docs/agents.md). It has every command, the exit codes, the `--json` shapes and what to do about each refusal. This page doesn't repeat them.

## What it does

- **Push (replaces Rojo):** `gate push` delivers a project into Studio. Each write is a compare-and-swap. If someone edited a script in Studio since gate wrote it, gate merges both edits line by line, or refuses that script and leaves Studio's text alone. It never deletes what it didn't write. `$properties`, `$attributes`, meta files, `.txt`, `.json` and `.model.json` are delivered as Rojo would, each property a compare-and-swap too. `.rbxm` and `.rbxmx` model files are delivered whole (Studio decodes the file's bytes; an unchanged file writes nothing, a changed one replaces the model unless someone edited it in Studio), and `.csv` files become LocalizationTables. Models and `.csv` need gate 1.1.0.
- **Copies:** each agent gets a local copy of the place, opened in a hidden Studio that gate runs. It pushes and playtests there without touching the shared place.
- **Land:** `gate land` builds `main` and delivers it into the shared place, merged with what people changed live, and records what it landed in the place itself.
- **World:** parts and models can live in git too, as world units, and land with the code.
- **Mirror:** with `--mirror`, what Studio holds is committed to a git branch `studio/<placeId>`, so the place has a history.

## 1. Install

Download the zip for your computer from the [latest release](https://github.com/StephenSHorton/gate/releases/latest):

| Computer | File |
|---|---|
| Windows | `gate-<version>-windows-x86_64.zip` |
| Mac, Apple silicon | `gate-<version>-macos-aarch64.zip` |
| Mac, Intel | `gate-<version>-macos-x86_64.zip` |

Unzip it and put `gate` (`gate.exe` on Windows) in a folder on your `PATH`. Keep the model viewer (`gate-view.exe` on Windows; `gate-view` and `Gate Viewer.app` on a Mac) in the same folder ([Viewing models](#viewing-models)). If macOS refuses to open it, run `xattr -dr com.apple.quarantine gate gate-view "Gate Viewer.app"` once in that folder.

Or build it from source with Rust:

```sh
cargo install --git https://github.com/StephenSHorton/gate gate
```

Check it with `gate --version`.

**Windows or Mac?** Everything works on both. Hidden Studios (copies and `gate test`) run on a Windows PC or a Mac with Studio installed (on a Mac since 1.3.0: gate starts them from its own copy of Studio's app in `~/.gate/studio-apps`, so the places you open still go to your Studio; a hidden Studio's window flashes for a fraction of a second as it starts, and if one crashes macOS shows its "quit unexpectedly" dialog, which gate names in its warning).

## 2. Sign in

gate downloads the place from Roblox to make copies. Sign in once in your browser:

```sh
gate login      # opens Roblox's sign-in page; click Allow
gate whoami     # who gate acts as
```

On the consent page, allow access for the place's owner: you, or the group that owns it. For a group's place you need a role that can edit the experience. Pushing and landing don't need a sign-in; only copies and `gate place download` do. More in "Signing in" below.

## 3. Install the Studio plugin

```sh
gate plugin install
```

This writes `Gate.lua` into Studio's Plugins folder (`%LOCALAPPDATA%\Roblox\Plugins` on Windows, `~/Documents/Roblox/Plugins` on a Mac; `--path <dir>` writes elsewhere). A plugin it replaces is kept in `~/.gate/plugin-backup` (the 5 most recently modified), and it prints the command that puts it back. **Restart Studio** so it loads the plugin. If Studio asks for permission to reach `localhost`, allow it: that is how the plugin talks to gate.

The plugin is on by default and connects by itself whenever `gate serve` runs. The Gate button on the Plugins tab opens the Gate panel: connection, last push, what was landed and by whom, who else is in the place, the agents' copies and a log. Its switch turns Gate off for that place. Only one Studio per place needs the plugin connected: Team Create brings everyone's edits to it.

## 4. Write the project file

gate reads Rojo-format project files. Add `servePlaceIds`, the places this project may go into (the number in the place's URL, not the universe id):

```json
{
  "name": "game",
  "servePlaceIds": [1234567],
  "tree": {
    "$className": "DataModel",
    "ServerScriptService": { "$path": "out/server" },
    "ReplicatedStorage": { "$path": "out/shared" }
  }
}
```

Files under a `$path` deliver as Rojo would: scripts, `.txt`, `.json`, `.model.json` and meta files, `.rbxm`/`.rbxmx` models (one root each, delivered whole) and `.csv` files (LocalizationTables). Anything else is listed under `skipped` and doesn't reach Studio.

Commands look for `./default.project.json` unless you pass `--project <file>`. `gate sourcemap` writes a Rojo-format `sourcemap.json` for luau-lsp.

## 5. Run gate serve

`gate serve` is the one long-running process on the computer. Every Studio's plugin talks to it on `127.0.0.1:34880`. Start it once, in its own terminal:

```sh
gate serve                                        # serves ./default.project.json
gate serve --project lobby.project.json --project game.project.json --mirror ../game-studio
```

Open the place in Studio. `gate status` should now show it connected.

**More projects, no restart.** Don't start a second serve. Add projects to the running one, and its Studios connect by themselves:

```sh
gate serve add game.project.json
gate serve remove old.project.json
```

What you add is saved in `~/.gate/serve-<port>.json`, so the next plain `gate serve` serves it again.

**Upgrading gate.** Stop serve with `--handover`, install the new gate, reinstall the plugin and start serve again. The agents' copy Studios keep running and the new serve adopts them:

```sh
gate serve stop --handover
# install the new gate
gate plugin install       # then restart your own Studio
gate skill install        # then restart or brief running agent sessions: a skill loads at session start
gate serve
```

Adopted copy Studios keep the old plugin until they restart. If the new gate changed the plugin protocol they show `stuck`: `gate studio down <id>` and `gate studio up <id> --wait` restart them (with `--wait` the `up` keeps its place if others are waiting). Without `--handover`, `gate serve stop` (or Ctrl-C) stops the copy Studios too.

serve listens on port 34880. For another port, pass `--port` to `gate serve` and to every command that talks to it, and set the plugin setting `GatePort` to match (`gate login --port` is a different port, for the sign-in redirect).

## 6. Work in a copy

A copy is a local file of the shared place for one git worktree. You (or an agent) push and playtest there; nothing reaches the shared place.

```sh
gate copy new --id boxes-7      # from the worktree: downloads the latest Team Create save
gate studio up boxes-7 --wait   # its Studio, on a hidden desktop, held by gate serve
gate copy list                  # wait for state "up"
gate push                       # from this worktree, goes into the copy
gate test                       # Jest specs in a fresh hidden test place (replaces jest-roblox)
gate test --copy                # the same in your running copy (make it with gate copy new --tests)
gate studio down boxes-7        # when you stop for a while
gate copy rm boxes-7            # when the work is done
```

- `gate copy new` takes the place from the project's `servePlaceIds` (or `--place <id>`). The file is `~/.gate/copies/<id>/gate-<id>.rbxl`, byte for byte the place's last Team Create save plus a marker that says it is a copy.
- Studio MCP lists the copy's Studio as `gate-<id>.rbxl`, so an agent can drive it.
- From a worktree with a copy, `gate push` always goes into the copy. `--shared` pushes into the shared place instead, with a warning.
- `gate test` builds nothing: build first (`bun run build && gate test`). It needs `gate serve` but not the place, a copy or a sign-in.
- Never publish a copy or save it over the real place.
- On Windows copies and test Studios are muted, so their games never play into your speakers. They start from gate's own Studio folder (`~/.gate/studio-win`, links to your installed Studio's files), and only that folder's Studios are muted: Windows remembers the mute per program path, so your own Studio is never muted by it. Windows may ask once to let that path through the firewall. `gate studio up <id> --sound` (or `gate test --sound`) starts one from your normal Studio folder, unmuted, when you want to hear it. gate never does that by itself: a start it can't mute fails and says why. `gate copy list` and `gate doctor` show each copy's sound. On a Mac copies aren't muted yet.

### Fast tests without Studio (r-engine)

`gate test --tier engine` runs the specs in [r-engine](https://github.com/Anime-Vanguards/r-engine), a local Roblox engine emulator, instead of a Studio: no Studio, no `gate serve`, about 300 MB a worker and a few seconds per spec file. It is for the inner loop; **plain `gate test` in Studio stays the check before landing.**

```sh
gate engine install                       # once: the pinned r-engine 0.32.0, SHA-256 checked, into ~/.gate/engine
gate test src/server/ecs --tier engine    # those specs in r-engine, one fresh DataModel per file
gate test --tier engine --then-studio     # then the files r-engine can't be trusted for, in one Studio test place
```

- r-engine is GPL and separately installed: gate doesn't ship, bundle or link it and only runs it as its own program. `gate engine install` downloads it from its upstream release and keeps its `LICENSE`, `NOTICE` and `SOURCE.md` (which names the source commit) beside it. Or set `GATE_RENGINE` to an r-engine you installed yourself.
- Files whose r-engine results can't be trusted (a member r-engine doesn't emulate, a crash or time-out, long virtual time such as physics) are listed as **routed** and don't count; `--then-studio` runs them in Studio. Exit 0 with `complete: false` means some files weren't run anywhere (`--strict` makes that exit 1). Every root is trusted (parity was measured on a whole suite). A file r-engine fails, crashes or hangs on is routed too, and Studio's verdict decides; without a Studio run it still gives exit 2 but is marked **unconfirmed**, since most r-engine test failures pass in Studio (a crash or hang is more likely real). Keep files on Studio in the test project file:

  ```json
  "gate": {"test": {"studioOnly": ["common/move/**"], "engine": {"workers": 4, "fileTimeoutSecs": 120, "maxFrames": 60}}}
  ```

  or put `// gate-test: studio-only (why)` at the top of a spec. Details, limits (virtual time, one DataModel per file, no physics) and the JSON are in [docs/agents.md](docs/agents.md) ("Fast tests without Studio").

### Choose a project workflow

Run `gate workflow --json` before starting work and before delivery. For multiple places, specify `--project <path>`. The offline report shows the current branch, integration branch, private copies registered to this worktree and the expected handoff. Check connectivity separately with `gate copy list`.

Set `workflow` inside the project file's existing `gate` object and commit it so every collaborator sees the choice.

```json
{ "gate": { "workflow": "team", "landBranch": "develop" } }
```

- **team** requires a private copy. Submit a pull request against the integration branch and hand off the tests. After review, only the designated integrator should run `gate land --integration-owner`. The flag acknowledges responsibility. Gate does not authenticate the owner or verify GitHub reviews. Use branch protection to enforce reviews.
- **solo** requires a private copy and lets the author integrate and land tested work.
- Both modes pin `landBranch` to `main` unless another branch is configured. Setting `requireCopy` to false with either mode is an error.
- Omitting `workflow` reports `unset` and keeps existing behavior. Follow repository instructions and confirm ownership when unclear.

Upgrade the CLI and running `gate serve` on each machine for enforcement. Refresh the bundled skill with `gate skill install` for Claude Code or `gate skill install --codex` for Codex and start fresh sessions. Existing projects are unchanged until configured.

### Keep development in copies without selecting a workflow

For a team, add the following fields to the top-level `gate` object in your project file. Keep existing fields such as `builds` and `test`.

```json
"gate": { "requireCopy": true, "landBranch": "develop" }
```

- `requireCopy` blocks a direct `gate push` to the shared place. A missing copy, `--shared`, `--place`, `--force` or `--adopt` cannot bypass it. Create a copy in each worktree with `gate copy new`. Use `gate push --copy <id>` to choose among several.
- `landBranch` makes `gate land` use the named local branch and refuses any different `--branch`. Use a short branch name such as `develop` or `release/test`. A land still delivers to the shared place.
- Both fields are optional. Without them, pushes still fall back to the shared place and lands default to `main` with `--branch` available.

Upgrade the CLI and running serve together. These are safeguards against mistakes. Use Git hosting permissions for branch protection and Roblox permissions for edit access. Gate does not enforce reviews, assign a release owner or block manual Studio edits.

## 7. Land the integration branch

The examples below assume the default branch `main`. Substitute your configured branch throughout. Merge the work you want to deliver into that branch first.

```sh
git merge main                       # in your branch: build, test, push into your copy
git -C <main worktree> merge --ff-only <branch>
gate land --init                     # the first land of a place only (ask first if it holds someone's work)
gate land                            # every land after that
```

`gate land` checks `main`'s tip out in `.gate/land-<placeId>`, builds it (`--build "<cmd>"`, else `gate.land.build` in the project file, else `package.json`'s `build` script, else nothing for Luau), and pushes it into the shared place. The place must be open in Studio with the plugin connected. Then it writes a record into the place (`ServerStorage.GateLanded_<repoId>`), so every PC sees what was landed.

- **It refuses rather than overwrite.** A land is refused whole, before anything is written, when `main` doesn't contain the last land, or when it would overwrite a live edit. Exit code 2, and the message says what to do. `--dry-run` shows the plan and writes nothing.
- **One land at a time.** Lands take a lease in the place, so two PCs never land at once.
- **Already landed:** a `main` the place already has pushes nothing (`alreadyLanded`, exit 0). `--again` lands it anyway.
- **A place Rojo (or a person) already filled:** the first land refuses scripts gate didn't write where the project puts its own. With the place owner's yes, take them over once with `gate push --shared --adopt` from a build of `main`, then land. See "What to do about a refusal" in [docs/agents.md](docs/agents.md).
- **Direct pushes still work** into a landed place, with a warning: whatever they change that `main` lacks, the next land overwrites.

The refusals, their messages and flags such as `--partial`, `--force`, `--take-ours` and `--min-gate` are in [docs/agents.md](docs/agents.md) ("Landing" and "What to do when land refuses").

### World units

Parts and models can live in git as world units: one `world/units/<id>.rbxm` file each, the exact bytes Studio wrote. Build them in your copy, then:

```sh
gate world add Workspace.Map.Harbor   # declare a unit and pull it from your copy
gate world pull                       # after more edits in the copy
gate world diff                       # what changed, in words
```

Add `"gate": {"world": "world"}` to the project file. `git diff` shows units as text. `gate land` lands every unit that changed, merged per property with live edits in the shared place. A property changed both in `main` and live is a clash, and the land is refused. See "World" and "World lands" in [docs/agents.md](docs/agents.md).

Units a builder script makes can declare what they are built from: `"gate": {"builds": {"people": {"builder": "tools/People.luau", "inputs": ["src/shared/people/**"]}}}` in the project file, and shared globs in `gate-inputs.json` at the repo's top. `gate world pull people` then records the inputs' git blob ids in `world/units/people.built.json`, `gate world stale` lists units whose inputs changed since, and `gate land` refuses to land a stale one (`--allow-stale <unit>` lands it anyway). A place adopting builds whose units are already current can say so once with `gate world stamp <unit>...` (or `--all`, `--all-places`): records from `HEAD`, marked `stamped`, with no rebuild. See "Built units" in [docs/agents.md](docs/agents.md).

### Doubled procedural models

Team Create can leave a `ProceduralModel` with every generated part twice, after a land changed its `Generator` module (more than one Studio regenerated it). After every land that wrote something, gate waits a few seconds, finds such models, and points their `Generator` away and back to the same module, so they regenerate once. It touches nothing else. The land JSON reports this under `regenerated`. Models it couldn't fix are warnings and never fail the land.

## Memory budget

Each hidden Studio takes about 4-5 GB of RAM. Free memory decides how many run:

- A Studio starts only if 8 GB stays free after it, counting what the running Studios will still grow into. At most 3 copy Studios run at once; `gate test` Studios don't count against that, only against RAM.
- Studios start one after another: the next waits until the last one has signed in, usually about 7 s. Two that sign in at the same moment can sign you out of Studio.
- Not enough memory or no free slot: `gate studio up` and `gate test` fail, or with `--wait` they wait in serve's queue, first come, first served, and say what for and who is ahead (`gate copy list` shows the `queue:`).
- While someone waits, serve stops the copy idle longest to make room (reclaim): no push, world job, edit or `gate touch` for 90 s (Studio MCP calls count only with the opt-in `gate touch --hook` hook installed; without it a copy driven only through MCP looks idle) (`reclaimLingerSecs`; 0 turns it off), or a play nobody works in for 15 minutes (`reclaimPlayIdleSecs` 900). Never within 10 minutes of a world job or edit (`reclaimWorldQuietSecs` 600), never during a job, a multiplayer test or a sign-in, and never while the copy's world units or terrain hold edits not pulled to disk (`gate world pull` them). `gate studio up <id> --wait` brings it back. A gate older than this refuses a `budget.json` with these keys in it.
- Pushes and world jobs into a copy that plays are refused (exit 2): stop the play first.
- Below 6 GB free, serve stops idle copies (no push, edit or play for 2 minutes), then multiplayer-test processes. Below 4 GB it stops `gate test` Studios, newest first.
- It never stops a copy that is in use. If memory stays low anyway, serve warns loudly (`RAM LOW` / `RAM CRITICALLY LOW` in `gate copy list` and `gate status`): close something.
- Once it has booted, each copy Studio runs at the lowest CPU weight (`cpuWeight` 1): full speed while the CPU is free, the smallest share while it is busy, so your own apps win. A hard cap is opt-in (`cpuCapPercent`, default 0, off); it freezes the copy each time its share runs out.

`gate copy list` shows free RAM, each copy's size and how many more fit. Change the limits in `~/.gate/budget.json`, for example `{"maxStudios": 2}`.

## Viewing models

`gate view` opens a `.rbxm`, `.rbxmx`, `.rbxl` or `.rbxlx` file in gate's own viewer (`gate-view`, next to `gate` in the release zip). It only reads the file: it never writes it and never talks to Studio. Give it a project's world folder instead (or the project's own folder) and it shows the whole world: every unit in its place, the terrain boxes as one ground, and the service values the project sets. One terrain box (`.vox`) opens too.

```sh
gate view world/units/harbor.rbxm                        # a window; gate returns at once
gate view world                                          # all units and terrain of a project
gate view place.rbxl --select Workspace.Map.Harbor       # select and frame one instance
```

The camera moves as in Studio: hold the right button to look around, WASD and Q/E to fly (Shift: slower), the middle button to pan, the wheel to move in and out, click a part and press `F` to go to it. Dragging with the left button orbits.

On the left is the file's tree, with a search by name or class; on the right, the selected instance's properties, attributes and tags (a click on a reference goes to it). Selecting in the tree and in the picture is the same thing. Right-click a value to copy it, or a row of the tree to copy its path. `Explorer` and `Properties` in the top bar hide and show them, and a click on the line that counts what is drawn approximately lists those parts.

**Double-click** needs one step, once per user (no admin):

```sh
gate view --register          # .rbxm and .rbxmx open in Gate Viewer
gate view --status            # what is registered and where it points
gate view --unregister        # removes exactly what --register wrote
```

Windows may ask "How do you want to open this file?" the first time: pick Gate Viewer. Places (`.rbxl`, `.rbxlx`) stay Studio's: `--register --places` adds Gate Viewer to their right-click "Open with" without touching Studio's default (`--take` makes it the default anyway). If `.rbxm` already opens in another app, `--register` says so and leaves it (exit 2); `--take` takes it. The registration names the folder `gate-view.exe` is in, so keep gate in one folder; after moving it, run `gate view --register` again.

On a Mac, `--register` copies `Gate Viewer.app` into `~/Applications` and registers that copy, so after updating gate run it again. `gate view` without `--register` uses the plain `gate-view` and changes nothing about which app opens your files; opening `Gate Viewer.app` yourself does tell macOS about it. Each file you double-click gets its own window. Places stay Studio's, with Gate Viewer in their right-click "Open With" (`--register --places --take` makes it the default). `--unregister` removes the copy and gives back any default `--take` took.

**Meshes and images** live on Roblox, not in the file. The window fetches them with your sign-in (`gate login`), after it has opened, and keeps them in `~/.gate/assets` (up to 1 GB) for the next time. Until one is there, or when your account may not read it, its part is a box of the same size, and the window's top bar says how many are left, so a model of boxes isn't a broken one. `--assets off` or `--assets cache` makes no network call. A `SurfaceAppearance`'s maps come the same way.

**Materials** show as patterns of gate's own, so you can tell wood from brick or metal, not as Studio's exact textures; a `MaterialVariant` shows as its base material. A place is lit by its own `Lighting` (time of day, latitude, ambient, brightness) and its point, spot and surface lights, which cast no shadows; a model always has the same fixed light. A very dark place is drawn a little lighter, so you can still see it.

**Terrain** is drawn from its voxels, with the same patterns: its shape follows Studio's (Rock is rougher there), without the grass and blended edges. Water is see-through.

**Running a model's code:** `gate view <file> --run Stairs` (or the window's Run button, with a ProceduralModel, Script or ModuleScript selected) runs that code first and shows what it builds, so a `ProceduralModel` shows what its Generator makes now, not what Studio saved. It runs in a sandbox (no files, network or anything else on your computer; 5 seconds, 256 MB, 100,000 instances at most) and nothing is written back to the file. In a gate project, a unit's Generator comes from the project's built code: build the project first. Physics, players and solid modelling (`SubtractAsync` and the like) don't run. Nothing runs unless you ask.

For agents, `gate view <file> --shot out.png --json` renders without a window and says what it drew and what it only approximated; add `--assets fetch` to download meshes it doesn't have yet ([docs/agents.md](docs/agents.md)).

## Uploading images, models and sounds

Roblox Studio's MCP (`open_cloud_invoke`) uploads only from folders you approve in Assistant Settings -> MCP Permissions. Approve `~/RobloxUploads` once (per place, if Studio asks again); `gate upload <file>...` copies files there and tells the agent the exact upload call, and `gate upload record <file> --asset-id <id>` keeps `gate-uploads.json` beside the project file, so the same file is never uploaded twice. Details in [docs/agents.md](docs/agents.md) ("Uploading files").

## The agent skill

How agents work on a gate place (branch and worktree, copy, push, playtest, test, merge, land, resource limits, live world edits under claims) is a Claude Code and Codex skill built into gate:

```sh
gate skill install --codex    # writes $CODEX_HOME/skills/roblox-gate (default ~/.codex/skills/roblox-gate)
gate skill install    # writes ~/.claude/skills/roblox-gate
```

`roblox-gate` is the one skill for Roblox Studio work. Run it again after each gate upgrade. The source is [`skill/SKILL.md`](skill/SKILL.md).

## Signing in

```sh
gate login                                   # sign in in the browser
gate whoami                                  # who gate acts as, and until when
gate place download 1234567 -o game.rbxl     # the latest Team Create save (or --version <n>)
gate logout                                  # revoke and forget the sign-in
```

- **How:** OAuth 2.0 with PKCE as a public client: gate holds no secret. The browser comes back to `http://localhost:34881/callback`, where gate listens on 127.0.0.1 for up to five minutes.
- **What gate may do:** `openid profile` (your name), `legacy-asset:manage` (download places), `asset:read` (list their saved versions).
- **Where tokens live:** Windows Credential Manager or the macOS Keychain, else `~/.gate/token.json`. gate renews the access token by itself; the sign-in lasts 90 days from its last use. Remove gate any time in Roblox Settings > Security, or with `gate logout`.
- **API keys still work:** without a sign-in, gate uses `ROBLOX_API_KEY` from the environment, else `ROBLOX_API_KEY=...` in `~/.gate/.env`, else the Windows credential `gate-opencloud`. It must be a user key (group keys can't download places) with `legacy-asset:manage` and `asset:read`.
- **Your own OAuth app:** gate's client id is built in. To use your own, pass `--client-id`, set `GATE_OAUTH_CLIENT_ID`, or put `GATE_OAUTH_CLIENT_ID=<id>` in `~/.gate/config`. The app (Creator Dashboard > OAuth 2.0 Apps) needs the redirect URL `http://localhost:34881/callback` (one per `--port` you use) and the four scopes above. Private apps allow 10 users, and gate's built-in app is private until Roblox reviews it, so past 10 people use your own app.

## The mirror

With `gate serve --mirror <repo>`, gate commits what Studio holds to that repo once Studio has been quiet for 15 seconds (`--quiet <s>`), one branch `studio/<placeId>` per place. Each commit lists the scripts that changed. `--git-push` pushes the branches to `origin`. Copies are never mirrored. Don't stage files in the mirror repo while serve runs: gate won't commit someone else's staged work.

| File | What it holds |
|---|---|
| `src/<Service>/.../Name.luau` | ModuleScript |
| `Name.server.luau` | Script, Server or Legacy run context |
| `Name.client.luau` | Script, Client run context |
| `Name.local.luau` | LocalScript |
| `Name/init.<kind>.luau` | a script that has scripts below it |
| `gate-tree.json` | every file with its dotted Studio path, class and run context |
| `gate-place.json` | place id, name and script count |

Characters Windows refuses, `%` and `~` become `%XX`. Siblings whose names clash ignoring case get `~2`, `~3`. Bytes are kept exactly. gate only touches these files; anything else in the repo is yours.

## Development

- `cargo clippy --all-targets` stays clean. Check the plugin with `luau-compile plugin/Gate.server.luau`.
- Run the tests for what you changed (`cargo test --lib <module>::`, `cargo test --test <file> -- <name>`). The full suite runs before a release, alone on the PC: `scripts/test-all.sh` builds once and runs the test files side by side (`-j` files at a time, `-t` threads each). Running a test file by itself (`cargo test --test studios`) builds no examples, and the files that start the fake Studio, r-engine or viewer run whatever is in `target/<profile>/examples`: run `cargo build --examples` first, and `cargo build --release --examples` before `cargo test --release --test <file>`.
- Tests never use real Studio, a real browser or the credential store: they use a fake Studio (`examples/gate-fake-studio.rs`), a mock Roblox and temp folders, and listen on 127.0.0.1 only.
- Notes for agents working on gate itself are in [CLAUDE.md](CLAUDE.md).

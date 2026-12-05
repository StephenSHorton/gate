<img src="docs/logo.png" alt="gate logo: a gateway arch with a code symbol passing through it" width="96" align="right">

# gate

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/hero-light.gif">
  <img alt="Your editor to the Team Create place through gate, with Studio edits mirrored back to a studio/<place> branch" src="docs/hero-dark.gif">
</picture>

Your Roblox code in git, delivered into live Team Create places without overwriting anyone. People and agents keep editing the place together in Studio; `gate push` writes your project in script by script, merges with edits made in Studio and refuses real clashes, and the mirror gives the place a git history. It reads Rojo-format project files, so roblox-ts and Luau projects work as they are.

**AI agents:** read [docs/agents.md](docs/agents.md) (commands, exit codes, JSON shapes, what to do about a refusal).

## What it does

- **Push (replaces Rojo):** `gate push` delivers a Rojo-format project into Studio script by script. Each write is a compare-and-swap: where Studio was edited since gate wrote a script, gate merges both edits line by line, or refuses that script and leaves Studio's text alone. It never deletes scripts it didn't write, and deletes folders only when it created them (they carry a `GateFolder` attribute) and nothing else is in them. `$properties`, `$attributes`, meta files, `.txt`, `.json` and `.model.json` are delivered as Rojo would, each property a compare-and-swap against what gate last set (a person's Studio change is kept or refused, never overwritten); `.rbxm`, `.rbxmx` and `.csv` are not yet (`skipped` in the push report).
- **Mirror:** with `--mirror`, what Studio holds is committed to the branch `studio/<placeId>` once Studio has been quiet for 15 seconds. Each commit lists the scripts that changed, plus a `Claimed-By:` line for every Coord claim that covered them.
- **Several places, one serve:** one `gate serve` per computer handles a lobby and a game place (or more) at once, one `--project` per place.

Only one Studio per place needs the plugin: Team Create already brings everyone's edits to that one.

## Install

```sh
cargo install --git https://github.com/StephenSHorton/gate gate
gate plugin install        # writes Gate.lua into Studio's Plugins folder; restart Studio
```

`gate plugin install` writes to `%LOCALAPPDATA%\Roblox\Plugins\Gate.lua` (Windows) or `~/Documents/Roblox/Plugins/Gate.lua` (Mac); `--path <dir>` writes elsewhere. The plugin is on by default: it connects by itself whenever a gate serve is running. The first request asks Studio for permission to reach `127.0.0.1`; allow it. The Gate button (Plugins tab) opens the Gate panel: connection state, the gate version, the place's mirror and last push, what was landed and by whom, who else is in the place, the agents' copies on this PC and a log of what gate and its agents did. Its switch turns Gate off per place. (In copies the button is the switch and there is no panel.)

## Use

Each project lists the places it may be delivered into (Rojo's field):

```json
{ "name": "game", "servePlaceIds": [1234567], "tree": { "$className": "DataModel" } }
```

```sh
gate serve                                   # ./default.project.json
gate serve --project lobby.project.json --project game.project.json --mirror ../game-studio
gate push                                    # ./default.project.json into its place
gate push --project game.project.json --dry-run --json
gate status
gate sourcemap --project game.project.json -o sourcemap.json
```

| Command | Flags |
|---|---|
| `gate serve` | `--project <file>` (repeatable, one per place's project), `--mirror <repo>`, `--place <id>` (repeatable; with one project it adds to its `servePlaceIds`, with none it limits a mirror-only serve), `--port` (34880), `--quiet <s>` (15), `--git-push` (push mirror branches to `origin`), `--share-bases` |
| `gate push` | `--project <file>` (default `default.project.json`), `--place <id>` (when the project could go to several connected places; implies `--shared`), `--shared` (the shared place even from a worktree with a copy), `--copy <id>`, `--dry-run`, `--json`, `--adopt` (replace scripts gate didn't write), `--force` (replace Studio edits: loses them), `--port`. From a worktree with a copy it goes into the copy |
| `gate status` | `--json`, `--port` |
| `gate sourcemap` | `--project <file>`, `-o <file>` (default `sourcemap.json`) |
| `gate plugin install` | `--path <dir>` |
| `gate login` | `--client-id <id>`, `--port` (34881), `--json` |
| `gate logout` | `--json` |
| `gate whoami` | `--json` |
| `gate place download <placeId>` | `--version <n>`, `-o <file>` (default `<placeId>.rbxl`), `--json` |

A pushed project must be a served project or live in the same git repo as one (another worktree is fine), or be the same project file in another clone of a served project's repo (same root commit or `gate.repoId`, and the repos share a remote or one's remote is the other; it goes only to that served project's places that its own `servePlaceIds` list too), and its `servePlaceIds` must list a connected place. When several connected places qualify, the one bound to that same served project file wins; otherwise gate asks for `--place`.

Exit codes: **0** ok; **1** error (no serve, no Studio connected, bad project, Studio never applied the push, not signed in and no API key); **2** some scripts were refused or not applied, Roblox refused a place download to this sign-in or key, or `gate land` was refused (see "Landing main"). `--json` prints exactly one JSON object on stdout, errors included (`{"error", "exitCode"}`). Every error says what to do next.

The plugin's port is the plugin setting `GatePort`.

## Signing in

`gate place download` and `gate copy new` fetch the place file from Roblox as you. Sign in once with your Roblox account in the browser; no API key to make or paste:

```sh
gate login                                   # opens Roblox's sign-in page; click Allow
gate whoami                                  # who gate acts as, and until when
gate place download 1234567 -o game.rbxl     # the latest Team Create save (or --version <n>)
gate logout                                  # revoke and forget the sign-in
```

- **What it is:** OAuth 2.0 with PKCE as a public client: gate holds no secret. The browser comes back to `http://localhost:34881/callback`, where gate listens on 127.0.0.1 for up to five minutes.
- **What gate may do:** `openid profile` (your name), `legacy-asset:manage` (download places), `asset:read` (list their saved versions). On the consent page, allow access for the place's owner: you, or the group that owns it. Group places need a role that can edit the experience.
- **Where tokens live:** Windows Credential Manager or the macOS Keychain (service `gate`), else `~/.gate/token.json`. The access token lasts 15 minutes and gate renews it by itself; the sign-in lasts 90 days from its last use. Remove gate at any time from Roblox Settings > Security, or `gate logout`.
- **API keys still work:** without a sign-in, gate uses `ROBLOX_API_KEY` from the environment, else `ROBLOX_API_KEY=...` in `~/.gate/.env`, else the Windows credential `gate-opencloud`. It needs to be a user key (group keys can't download places) with Legacy Assets `legacy-asset:manage`, plus `asset:read`.
- **The OAuth app:** gate's client id is built in (`GATE_OAUTH_CLIENT_ID` in `src/auth.rs`). For your own app, pass `--client-id`, set `GATE_OAUTH_CLIENT_ID`, or put `GATE_OAUTH_CLIENT_ID=<id>` in `~/.gate/config`. The app (Creator Dashboard > OAuth 2.0 Apps, category Creation & Productivity Tools) needs the redirect URL `http://localhost:34881/callback` (plus one per `--port` you use) and the four scopes above. Private apps allow 10 users; more need Roblox's review.

## Copies for agents

A copy is a local file of a shared place that one agent (or one worktree) works in, so playtests and pushes don't queue on the shared place or touch it.

```sh
gate copy new --id boxes-7                  # from the worktree; place from servePlaceIds, or --place <id>
gate studio up boxes-7                      # its Studio, hidden, held by the running gate serve
gate copy list                              # state, pid, RAM, idle time, and the hidden-Studio budget
gate studio down boxes-7
gate copy rm boxes-7                        # stops its Studio first
```

`gate copy new` takes the place's latest Team Create save (cached in `~/.gate/bases/<placeId>/`, downloaded only when Roblox has a newer saved version), writes it to `~/.gate/copies/<id>/gate-<id>.rbxl` with `ServerStorage` attributes `GateCopy` and `GateCopySourcePlace`, and registers it in `~/.gate/copies.json` with the worktree and commit it was made from. The rest of the file is kept byte for byte: gate edits that one attribute chunk and copies every other chunk as it is, because reading and rewriting a place through rbx-dom loses data (see "S2 result" in [docs/design/place-copies.md](docs/design/place-copies.md)). `gate studio up` asks the running `gate serve` to start Studio on the copy on a hidden desktop, below normal priority, inside a job object, so it never shows on your screen and dies with serve. Serve keeps at most three running, refuses a start that would leave less than about 8 GB free, and stops idle copies (then multiplayer-test processes) when free RAM drops under 4 GB; `~/.gate/budget.json` changes the limits. The Gate plugin in the copy reads the marker and connects as that copy (plugin protocol 5): the copy reads `up`, and serve pushes the worktree's project into it. From then on `gate push` in that worktree goes into the copy, never the shared place, unless you pass `--shared`; serve never commits a copy to the mirror. A copy whose plugin doesn't connect within 45 s is killed with the end of Studio's log in `gate copy list`, one whose plugin goes quiet reads `stuck`, and `gate studio down` kills it at once (a plugin can't close Studio; nothing in a copy is saved). Serve refuses a published place that carries the copy marker, so a copy saved over the real place can't pass itself off as one.

| Command | Flags |
|---|---|
| `gate copy new` | `--id <id>` (default: the worktree folder's name), `--place <id>`, `--project <file>`, `--version <n>`, `--no-live` (no-op for now), `--json` |
| `gate copy list` | `--json`, `--port` |
| `gate copy rm <id>` | `--json`, `--port`; stops its Studio through serve; refused while a Studio gate didn't start has the file open |
| `gate studio up <id>` | `--wait` (for a slot or RAM), `--wait-secs`, `--json`, `--port` |
| `gate studio down <id>` | `--json`, `--port` |

## Landing main

When agents work on branches, `main` is what goes into the shared place, through `gate land`:

```sh
gate land --init      # once per place: what it holds now counts as landed, then lands main
gate land             # every time after: build main's tip, push it, record it
gate land --dry-run   # check, build and plan; push nothing, record nothing
```

`gate land` always goes into the shared place, never a copy, even run from a worktree that has one. It checks `main`'s tip out (detached) in a worktree of its own, `.gate/land` in the main worktree (kept out of `git status` through `.git/info/exclude`), cleans it (except `node_modules`), runs the build, and pushes the project at the same path through the running serve, with every refusal and merge of `gate push`. When the push is fully applied, `refs/gate/landed/<placeId>` moves to that commit.

- **The guard:** a land is refused (exit 2) when `main`'s tip doesn't contain the commit last landed into the place: landing it would delete or revert what that land delivered. Merge `main` into your branch, re-test, fast-forward `main`, land again. `--force` skips the check (and says so loudly); only with the person's yes.
- **The build:** `--build "<cmd>"` (`""` for none), else the project file's `"gate": {"land": {"build": "<cmd>"}}`, else `bun install && bun run build` (or `npm`) when `package.json` has a `build` script, else nothing (a Luau project is its own build). It runs in the project's folder through the shell.
- **One at a time:** lands in a repo take turns on `.git/gate/land.lock`, held from checkout to the ref move; a second one waits.
- **Direct pushes still work:** `gate push` into a landed place goes in, with a warning: whatever it changes that `main` lacks, the next land overwrites. Pushes into a copy never warn.

| Command | Flags |
|---|---|
| `gate land` | `--project <file>` (default `default.project.json`; the same path in `main` is used), `--place <id>` (default: the one in `servePlaceIds`), `--branch` (`main`), `--build <cmd>`, `--dry-run`, `--force`, `--init`, `--json`, `--port` |

## The agent skill

The rules agents follow on a gate place (branch and worktree, `gate copy new`, `gate studio up`, the `gate-<id>.rbxl` Studio MCP row, push and playtest in the copy, `gate test`, merge `main`, `gate land`, `gate copy rm`, resource limits, and the live-only world edits under Coord claims) are a Claude Code skill in [`skill/SKILL.md`](skill/SKILL.md), built into gate:

```sh
gate skill install            # ~/.claude/skills/roblox-gate/SKILL.md and scripts/
gate skill install --path <dir> --json
```

It is the one Roblox skill: a place without gate gets gate set up first. (It replaced the old `roblox-shared-studio` skill, deleted 2026-12-05.)

## The mirror

One mirror repo holds every place, one branch `studio/<placeId>` each. Commits share its working tree, so they run one at a time: each switches to its place's branch, writes and commits. A new place's branch starts from the repo's own branch (`main`/`master`, or whatever was checked out), or from nothing, never from another place's branch. Don't stage files in the mirror repo while the serve runs: gate refuses to commit someone else's staged work, and the place stays uncommitted until they're unstaged.

| File | What it holds |
|---|---|
| `src/<Service>/.../Name.luau` | ModuleScript |
| `Name.server.luau` | Script, Server or Legacy run context |
| `Name.client.luau` | Script, Client run context |
| `Name.local.luau` | LocalScript |
| `Name/init.<kind>.luau` | a script that has scripts below it |
| `gate-tree.json` | every file with its dotted Studio path, class and run context |
| `gate-place.json` | place id, name and script count |

- **Unsafe names:** characters Windows refuses, `%` and `~` become `%XX`.
- **Duplicates:** siblings whose names clash ignoring case get `~2`, `~3` in Studio's child order.
- **Line endings:** bytes are kept exactly, because the mirror's `.gitattributes` turns off line-ending conversion.
- **Other files:** gate only touches the files in the table above. Anything else in the repo is yours.

## Development

`cargo test` runs the unit tests, a mock Roblox for sign-in, refresh and download (it never opens a browser or touches the credential store), plus end-to-end tests over HTTP on 127.0.0.1 against a real git repo in a temp folder (several places on one serve, dry runs, the built CLI's `--json` output and exit codes, plugin install). `cargo clippy --all-targets` stays clean. Check the plugin with `luau-compile plugin/Gate.server.luau`.

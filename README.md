# gate

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/hero-light.gif">
  <img alt="Your editor to the Team Create place through gate, with Studio edits mirrored back to a studio/<place> branch" src="docs/hero-dark.gif">
</picture>

Your Roblox code in git, delivered into a live Team Create place without overwriting anyone. People and agents keep editing the place together in Studio; `gate push` writes your project in script by script, merges with edits made in Studio and refuses real clashes, and the mirror gives the place a git history. It reads Rojo-format project files, so roblox-ts and Luau projects work as they are.

## Status: phase 0, the read-only mirror

The Studio plugin sends the text of every script to `gate serve` on 127.0.0.1. `gate serve` lays the scripts out as files with Roblox Script Sync's naming and commits them to the branch `studio/<placeId>`, once Studio has been quiet for 15 seconds. Each commit lists the scripts that changed, plus a `Claimed-By:` line for every Coord claim that covered them. Nothing is ever written into Studio.

Only one Studio per place needs the plugin: Team Create already brings everyone's edits to that one.

## Use

```sh
cargo build --release
./target/release/gate serve --mirror ~/projects/<game>-studio --place <placeId>
./target/release/gate status
```

Install the plugin: copy `plugin/Gate.server.luau` to `%LOCALAPPDATA%\Roblox\Plugins\Gate.lua` (Windows) or `~/Documents/Roblox/Plugins/Gate.lua` (Mac). Then, in Studio, with the place open:

1. Click **Gate mirror** on the Gate toolbar. The choice is remembered for this place.
2. The first request asks for permission to reach `127.0.0.1`; allow it.
3. Output shows `[Gate] mirroring <place>: N scripts sent`.

`serve` options: `--port` (default 34880), `--quiet <seconds>` (default 15), `--push` (push the branch to `origin` after each commit, off by default). The plugin's port is the plugin setting `GatePort`.

## Files in the mirror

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

`cargo test` runs the layout unit tests, plus end-to-end tests over HTTP on 127.0.0.1 against a real git repo in a temp folder. Check the plugin with `luau-compile plugin/Gate.server.luau`.

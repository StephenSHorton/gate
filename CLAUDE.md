# gate: notes for agents

- **Where it stands:** read-only mirror and safe delivery (`gate push`, replacing Rojo) are built and proven live (Test Gate, Dec 2026). Next: local place copies for agents (playtest without a queue, push back to the shared place), then models/`$properties` delivery.
- **Writes to the place** happen only through push jobs: a per-script compare-and-swap (`expect`), and deletes only of scripts gate stamped and of empty folders gate marked (`GateFolder`), and swaps (Folder <-> script, script class changes) only of those, moving the children across. The mirror side only reads scripts and `ServerStorage.AgentTools.Claims`.
- **Several places, one serve:** sessions, in-flight jobs and mirror stats are keyed by place id (`Gate.sessions`, `Gate.jobs`). Mirror commits for different places share one working tree and run under the Gate lock, each switching to `studio/<placeId>` first.
- **Agent interface:** `docs/agents.md` documents the CLI, exit codes (0 ok, 1 error, 2 refused/not applied) and the `--json` shapes. Keep it in step with `src/main.rs` and `Job::report` / `Gate::status` in `src/server.rs`. Every error message says what to do next.
- **Plugin install:** `gate plugin install` writes the `include_str!`'d `plugin/Gate.server.luau`; rebuild after editing the plugin.
- **Roblox access** (`src/auth.rs`, `src/place.rs`): `gate login` is OAuth + PKCE as a public client (no secret); tokens in the OS credential store via `TokenStore`, refresh tokens rotate (store the new one first, under the lock); tests inject `MemStore`/`FileStore` and a fake opener, never the real store or a browser. Never print or log a token or key.
- **Copies** (`src/copies.rs`, `src/rbxl.rs`; design in `docs/design/place-copies.md`): registry `~/.gate/copies.json` (changes only through `Copies::update`, under `copies.lock`), bases content-addressed in `~/.gate/bases/<placeId>/`. Never read + write a place through rbx_binary: it drops and rewrites properties (S2). Edit chunks in place like `rbxl::set_marker` and carry the rest verbatim.
- **Listen on 127.0.0.1 only**, in code and in tests: any other address pops a Windows Firewall dialog on Stephen's PC.
- **Protocol** lives in `src/server.rs` (doc comment) and `plugin/Gate.server.luau`. Bump `PROTOCOL` in both when it changes.
- **Instance identity** is the plugin's per-session id, never the name. Many siblings share names (every Part's `Script`).
- **Bytes are kept exactly** (`core.autocrlf=false`, `.gitattributes` `* -text`). The compare-and-swap depends on knowing what Studio really holds.
- **Studio work** follows the `roblox-shared-studio` skill: one Studio per place, don't save the place, no input tests while Stephen is at the PC.
- **Checks:** `cargo test`, `cargo clippy --all-targets` and `~/tools/luau/luau-compile.exe plugin/Gate.server.luau`. No CI.

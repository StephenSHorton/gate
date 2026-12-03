# gate: notes for agents

- **The plan:** https://claude.ai/artifact/NkrTZknURqj6GknKvX5gE6. Phases:
  - **0:** read-only mirror (built)
  - **1:** safe delivery with a per-script compare-and-swap and a 3-way merge
  - **2:** shared modules across places
  - **3:** roblox-ts
- **Never write to the place** in phase 0 code. The plugin only reads scripts and `ServerStorage.AgentTools.Claims`.
- **Listen on 127.0.0.1 only**, in code and in tests: any other address pops a Windows Firewall dialog on Stephen's PC.
- **Protocol** lives in `src/server.rs` (doc comment) and `plugin/Gate.server.luau`. Bump `PROTOCOL` in both when it changes.
- **Instance identity** is the plugin's per-session id, never the name. Many siblings share names (every Part's `Script`).
- **Bytes are kept exactly** (`core.autocrlf=false`, `.gitattributes` `* -text`). Phase 1's compare-and-swap depends on knowing what Studio really holds.
- **Studio work** follows the `roblox-shared-studio` skill: one Studio per place, don't save the place, no input tests while Stephen is at the PC.
- **Checks:** `cargo test` and `~/tools/luau/luau-compile.exe plugin/Gate.server.luau`. No CI.

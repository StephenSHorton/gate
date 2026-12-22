## Clearer testing rules for agents

This release changes only the bundled `roblox-gate` skill. Commands, serve, the Studio plugin and the viewer behave as in 1.12.0.

- **Agents that hand in** run only the specs their change touches.
- **Whoever lands** runs plain `gate test` once, on the commit that lands. The skill used to ask every agent for a full run.
- An r-engine pass still never replaces the Studio run before a land.

**To upgrade:** install the new `gate`, run `gate skill install` (Claude Code) and `gate skill install --codex` (Codex), and start fresh sessions. The Studio plugin hasn't changed. A running 1.12.0 `gate serve` can stay up until it is next restarted.

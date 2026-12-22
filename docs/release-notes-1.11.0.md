Gate 1.11.0 adds optional team delivery safeguards.

- Set `gate.requireCopy` to `true` in a project file to keep direct pushes in private Studio copies. Gate refuses a shared push even if the worktree has no copy or the caller passes `--shared`, `--place`, `--adopt` or `--force`.
- Set `gate.landBranch` to a local branch name such as `develop`. A plain `gate land` selects that branch. A different `--branch` is refused. The destination remains the shared place.
- Existing project defaults are unchanged. The CLI and server both check delivery rules. Git reviews and Roblox edit permissions remain separate.
- Accessory comparisons in the mirror and the check for changes already present now use the same settle tolerance as lands.

Upgrade the CLI and restart serve using the normal handover procedure when outstanding work allows. Refresh the agent skill with `gate skill install`. The Studio plugin is unchanged.

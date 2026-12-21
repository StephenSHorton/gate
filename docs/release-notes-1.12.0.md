## Project workflows for agents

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

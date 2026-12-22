## Review retired units before landing

A land preview now reports previously managed units missing from the incoming manifest, even when nothing else changed. Check `world.retirements` in the JSON receipt. Omitting a unit never authorizes deletion.

- Use `--preserve-unit ID` to leave the root in Studio and stop managing it.
- Use `--remove-unit ID` only after confirming removal. Gate checks the original Git file, live content, identity and references again before removing a root. If Gate cannot verify safety, it refuses removal.
- Unresolved units block full delivery. Missing roots need no choice. Code-only lands leave the inventory alone.

## Other changes

- Different places in one repo can build concurrently in separate `.gate/land-<placeId>` folders. Lands to the same place still wait for one another.
- Gate skips redundant Generator clears for deleted models while checking for conflicting live edits.
- Recovery and plugin backups rotate by file modification time. The current recovery move is protected during cleanup. A later cleanup can expire files last modified over 14 days ago.

## Upgrade

Replace gate and gate-view, update Gate Viewer.app on macOS, and hand over an idle serve with `gate serve stop --handover` before starting the new serve with its previous arguments. Run `gate plugin install` and restart Studio after saving your work to load the updated plugin. Refresh agent instructions with `gate skill install` for Claude Code or `gate skill install --codex` for Codex, then start fresh sessions.

## Not tested

Retirement checks used synthetic fixtures. No live Team Create removal or publication was performed.

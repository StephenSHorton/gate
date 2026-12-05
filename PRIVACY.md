# gate privacy policy

Last updated: 4 December 2026.

gate is an open-source command-line tool that runs on your own computer. It has no servers and collects nothing.

## What gate stores, and where

- **Your Roblox sign-in** (when you run `gate login`): the access and refresh tokens Roblox gives gate, when they were last renewed and when the access token expires, the permissions you granted, and your Roblox user id, username and display name. They are kept on your computer in your operating system's credential store (Windows Credential Manager or macOS Keychain), or in `~/.gate/token.json` if that store isn't available.
- **Place files** you download: `gate place download` writes to the current folder or a path you give; copies made with `gate copy new` go under `~/.gate/bases/` and `~/.gate/copies/`, listed in `~/.gate/copies.json`.
- **Working files** (mirrors, merge bases) go in folders and git repositories on your computer that you choose.

## What gate sends, and to whom

- To Roblox, to do what you asked: signing in, reading your user id and name, listing a place's saved versions and downloading a place file. These requests go to Roblox's own servers under Roblox's [privacy policy](https://en.help.roblox.com/hc/articles/115004630823).
- To Roblox Studio on your own computer, over 127.0.0.1.
- To your own git remote, only when you ask for it (`gate serve --git-push` or `--share-bases`).
- Nothing goes to the gate project, its author or anyone else. There is no telemetry, analytics or crash reporting. gate never prints or logs your tokens.

## How long it is kept

- Your sign-in stays until you run `gate logout`, which revokes it at Roblox and deletes it from your computer. gate also deletes it when Roblox no longer accepts it, and Roblox ends it after 90 days unused.
- Place files and copies stay on your computer until you delete them (`gate copy rm`, `gate copy prune`, or by hand).

## Revoking access

Run `gate logout`, or remove gate's access from your Roblox account settings (Security, OAuth 2.0 apps).

## Contact

Open an issue at https://github.com/StephenSHorton/gate/issues.

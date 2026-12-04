# gate privacy policy

gate is an open-source command-line tool that runs on your own computer. It has no servers and collects nothing.

## What gate stores, and where

- **Your Roblox sign-in** (when you run `gate login`): the access and refresh tokens Roblox gives gate, plus your Roblox user id and name, kept on your computer in your operating system's credential store (Windows Credential Manager or macOS Keychain), or in a file under `~/.gate/` if that store isn't available. `gate logout` deletes them.
- **Place files** you download with gate, and its working files (mirrors, merge bases), are written to folders on your computer that you choose.

## What gate sends, and to whom

- Only to Roblox, to do what you asked: signing in, listing a place's versions, downloading a place file. These requests go to Roblox's own servers under Roblox's [privacy policy](https://en.help.roblox.com/hc/articles/115004630823).
- To Roblox Studio on your own computer, over 127.0.0.1.
- Nothing goes to the gate project, its author or anyone else. There is no telemetry, analytics or crash reporting.

## Revoking access

Run `gate logout`, or remove gate's access from your Roblox account settings (Security, OAuth 2.0 apps).

## Contact

Open an issue at https://github.com/StephenSHorton/gate/issues.

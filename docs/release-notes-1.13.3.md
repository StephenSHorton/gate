## Two Studios that start together no longer sign you out (Windows)

All Studios on a PC share one saved Roblox sign-in, and a Studio that starts often renews it. Roblox accepts the old one only once. When two Studios started in the same second, both could try to renew it. Roblox refused the second, and that Studio then deleted the sign-in they share. Every Studio on the PC was signed out, your own included, until you signed in again. Two `gate test` runs side by side, or two copies started at the same moment, were enough.

Now Gate starts one Studio at a time. The next one waits until the last one's log says how its login went, and 5 seconds more. That is usually about 7 seconds after the last one started, and at most about 30, unless it is still logging in then. Your own Studio counts too while it starts. On a Mac, Gate already worked this way.

Nothing changes in how you use it:

- `gate studio up` and `gate test` wait by themselves, with or without `--wait`, and say so. Without `--wait` they give up after 2 minutes in all, so use it when you start many at once.
- With `--wait` they keep a place in line, and the first in line starts next. That is new on a Mac too: until now, whoever asked at the right moment went first.
- `gate copy refresh` waits up to 15 seconds. If that isn't enough, it changes nothing and asks you to run it again.
- A hidden Studio that hangs and is started once more waits its turn as well.

Gate can't hold back a Studio you open yourself while a hidden one signs in. Nor can it hold back the server and players of a multiplayer test, which Studio starts together.

## `--wait-secs` is kept

`gate studio up --wait --wait-secs N` could go on for up to 2 minutes while another Studio signed in, and asked the serve again and again without a pause. It now ends after N seconds.

## Upgrade

The plugin is the same as in 1.13.2, so your Studio needs no restart. On each computer:

1. Stop an idle serve with `gate serve stop --handover`.
2. Replace gate and gate-view, and Gate Viewer.app on macOS. On macOS, move the new files into place rather than copying over the old ones.
3. Start the serve again with the arguments it had. On macOS, do that within 10 minutes: copies that wait longer are closed.
4. Refresh the agent instructions with `gate skill install` for Claude Code or `gate skill install --codex` for Codex, then start fresh sessions.

Coming from a version before 1.13.2, read the [1.13.2 notes](https://github.com/StephenSHorton/gate/releases/tag/v1.13.2) too: the plugin changed there.

## How it was checked

- **Against real logs.** The rule was replayed over the logs of 52 real Studio starts on a Windows PC. The next Studio would have started after 6.8 seconds in half of them and after 8.1 seconds in 90%. In none of them did a login begin after that.
- **Automated tests** use a stand-in for Studio. Those for this change fail without it. The full suite ran on Windows. On a Mac, the tests of starting and stopping Studios ran.
- **Not checked:** two real Studios started at the same moment with this version.

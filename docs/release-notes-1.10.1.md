gate 1.10.1: fixes.

**To upgrade:** replace gate. Run `gate skill install` and restart agent sessions so they read the updated skill.

**Fixed**

### `gate land --wait` covers the wait for another land in the repo

- `--wait <s>` used to cover only the place's land lease. The repo's land lock (another `gate land` in the same repo, into any place) always waited a fixed 900 s, so a land given `--wait 3600` still gave up after 900 s. Now `--wait` is one budget for both waits, in `gate land`, `gate world pull --from shared` and `gate world adopt --shared`. The default stays 900 s.
- A land that gives up waiting for the lock exits 2, like one that gives up on the lease (it was exit 1). The error says what it waited for, how long, and that nothing was changed. The waiting line now shows the limit: `waiting: another gate land in this repo is running (up to <s> s, --wait)`.
- Lands into different places of one repo still take turns. They share the one `.gate/land` checkout and its build output, so they can't run side by side.

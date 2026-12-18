# More agents per Studio

Status: research and proposal, 2026-12-17. Nothing here is built.

## The question

Copy Studios are the bottleneck: agents wait for one. The idea was to let an agent that is waiting piggyback on a Studio another agent owns, with `gate serve` keeping track of shared state and claims, so many more agents can work at once.

Research covered gate's code (main at 5a492cd), 25 hours of Studio logs and agent transcripts on the main PC, Roblox's current APIs, and how other systems share heavy environments. Three designs were written independently and then reviewed adversarially. This page is the result. [V] marks a claim checked in code, logs or docs; [I] marks an inference.

## What the numbers say

From one 25.4 h window (12-17), on a 61.6 GB, 16-thread PC:

- **Memory decides, not the 3-slot cap.** A copy Studio is 5.2–10 GB private, about twice what `place-copies.md` assumes (3.8 GB Edit, 4.5 GB Play). Admission often refused with only 2 copies up. [V]
- **About 41% of held copy time is idle** (30–53% depending on how long a burst of activity counts as busy). On average 2.13 copies were held but 1.26 busy. While all 3 slots were full, half that time at most one copy was doing anything. [V]
- **The idle time has two shapes.** Short gaps inside a session (median 12 s, p90 about 10 min), and long holds: 9.2 h of gaps over 10 min plus 7.2 h between a session's last action and its Studio stopping. [V]
- **Booting is cheap.** A copy takes a median 15.4 s from start to the plugin's first mirror (p90 25 s). [V]
- **One-shot tests are a big, hidden cost.** 667 throwaway `gate test` Studios started (about 26 an hour), up to 3 at once, each up to 8.3 GB while Jest runs. They take no copy slot but count against memory, and admission sizes the next Studio from the biggest one running, test Studios included (`runner.rs:538-541`). `gate test --copy`, which runs specs inside the agent's own copy, ran 24 times against 662 one-shot runs. [V]
- **A test waits mostly in the queue.** Median 68 s from start to result, p90 220 s, max 615 s; the wait before launch alone had a p90 of 165 s. [V]
- **Plays pin slots.** 277 plays took 35% of held time; 13 plays over 15 min took 4.9 h. A forgotten play keeps its slot. [V]
- **The PC is near other ceilings too.** CPU at 85–94%; each Studio uses about 1 core even when idle. Committed memory was 81 of 98 GB. Team Create Studios outside gate's budget used about as much memory as gate's own copies. [V, single sample]
- **gate can't see most Studio use.** Studio MCP calls (2,265 `screen_capture` calls in the window) never reach serve, and serve logs no pushes, tests, plays, refusals or waits. [V]

## What doesn't work: several agents inside one Studio

Two agents' code can't live side by side in one Studio:

- **Paths collide.** A push replaces each `$path` mount whole and deletes stamped scripts the pushing project lacks (`deliver.rs:1782-1812`). roblox-ts imports resolve from fixed service paths, so tenants can't be given their own subtrees. [V]
- **Play is one per Studio.** StudioTestService refuses a second session while one runs, and while a Studio plays, its Edit DataModel isn't reachable through MCP. This is the old setup of many agents on the shared place, with its PlayLock and queue, which copies replaced (`place-copies.md`, `SKILL.md`). [V]
- **No isolation inside a DataModel.** Actors and Parallel Luau don't sandbox one tenant from another. A runaway script, a crash or the 12 GB per-process cap takes everyone down at once. [V/I]
- **MCP isn't arbitrated.** Every agent's Studio MCP reaches every Studio; two agents' `execute_luau` and gate's push apply would interleave, and undo history and Output would be shared. [V]

So "linked through state" can't mean shared space in one DataModel. It can mean shared **time**: a Studio holds one agent's code at a time, and serve moves Studios between agents quickly, with the claims and queue living in serve.

## What does work, cheapest first

### 1. Use what's already built (no sharing needed)

- **Run inner-loop specs in the agent's own copy.** `gate test --copy` exists and passed the same 38 tests as a one-shot run. Make it the default when the agent's own `--tests` copy is up; keep one plain run before land. About half of one-shot runs came from worktrees whose copy was up, so this removes up to half the test boots. Needs a parity check on a big suite first (spike 3).
- **Look with the viewer before taking a screenshot.** `gate view --shots` renders world units and generators without a Studio (201 of 227 generators matched Studio). One skill line.
- **Fix admission:** budget on committed memory and working sets, not only free physical RAM, and stop one test Studio from setting the price for every launch.
- **Cap idle copies' CPU** (`cpuCapPercent` exists, off by default; the old hard cap caused stalls, so this needs a spike).

### 2. A queue and idle reclaim in serve (the "state tracker")

This is the useful core of the original idea:

- **Requests carry who's asking** (worktree, session, card). They carry nothing today.
- **A FIFO queue in serve** instead of `--wait` polling every 2 s, with fair order and `gate status` showing who waits for what.
- **A heartbeat that sees MCP use**, from a Claude Code hook in each agent, so serve knows a copy is busy even when gate isn't involved.
- **Idle reclaim:** when someone waits, stop the copy idle longest (its file stays; `gate studio up` brings it back in about 15 s). Never while its world units hold unpulled edits, and a play idle past a limit counts as idle.
- **Refuse pushes and world jobs into a copy while it plays.** This is not checked today (`push_snapshot`, `server.rs:3180`).
- **Log every refusal, wait and reclaim**, so the next round of numbers is measured, not reconstructed.

This recovers most of the long holds (16 h in the window) with no tenant swapping.

### 3. A warm test host per repo

One long-lived test Studio per repo that every worktree's `gate test` uses in turn, instead of 26 boots an hour. It reuses the `--copy` overlay (a run-mode clone; the edit DataModel isn't written). Risks: leftovers between runs, memory creep, a hung run blocking everyone (timeout, kill and reboot in about 15 s). Spike 4 decides.

### 4. Tests without Studio

- **r-engine**, a local Roblox engine emulator (Rust, GPL-2.0, v0.32.0, very active), runs a Rojo project's Luau with services and signals, has a Jest backend, and marks anything it can't emulate as Blocked. A `gate test --tier auto` could try it first and fall back to Studio for Blocked specs. No real physics, constraints or terrain collision. It must stay a separate program because of its licence. This has the biggest possible gain; spike 2 decides.
- **Roblox's cloud.** Open Cloud Luau Execution runs scripts headless on Roblox's servers (5 min per task, no physics, no auto-running scripts; whether `loadstring`, which gate's Jest runner needs, works there is unconfirmed). Roblox announced a Game Server API beta on 12-17 that starts up to 5 Team Test servers per place from Open Cloud, keeping state between tasks. Both need the agent's build uploaded to a separate scratch place, which writes to Roblox. Later, and only with a yes.
- **Rule for any cheaper tier:** passing there is good enough for the inner loop only. A commit counts as tested for land only after one run in a real Studio.

### 5. Leases: lending a warm Studio to another agent

The literal piggyback. A copy that's been idle is handed to a waiting agent working on the same place, and serve swaps code in by diff push (a median 2.3 s on small projects; unmeasured on a big game) instead of rebooting. Pushing into any copy already works (`route_copy`, `server.rs:1273`); what's missing is claims, a play lock and a sweep of leftovers.

It only beats idle reclaim when boots are slow or unreliable (8 of 114 copy launches never connected; 9 copies stopped because Studio was signed out). Build it only if replaying the measured trace shows at least 1.2× more agents served, or half the p90 wait, compared with idle reclaim (spike 0). Borrowed test runs never certify a commit.

### Dropped: one host, many seats

Running several agents in one Studio at once (Design B) was rejected for the reasons above.

### Outside gate

- **More hardware.** The Mac could run copies as a second memory budget; unproven (spike 10).
- **Studios gate doesn't manage** (open Team Create sessions) use about a third of committed memory. Closing those not needed frees room for 2–3 copies.
- **Parallelism has other limits:** CPU, build time, tokens, and merge conflicts. 22% of near-concurrent branches touched a shared runtime file.

## Spikes, in order

| # | What it measures | Pass | Needs |
|---|---|---|---|
| 0 | Replay the 25 h trace through: today; idle reclaim; leases; each with a warm test host. CPU and committed memory as limits | Leases only if ≥1.2× agents served or p90 wait halved vs idle reclaim | Nothing |
| 1 | Share of one-shot test runs whose worktree's own copy was up | ≥30% → `--copy` becomes the default | Nothing |
| 2 | r-engine on the largest game's test project and a starter project: pass, Blocked, parity, memory and CPU per worker | ≥60% pass with parity, ≤500 MB and ≤1 core per worker; kill if parity failures exceed 5% | Nothing |
| 3 | `--copy` parity on the largest suite vs a one-shot run | Same results on every test; peak under 10 GB | A copy Studio |
| 4 | Warm test host: 30 runs across two projects and branches | Same results as one-shot; ≤35 s per run; memory grows ≤10% per 10 runs | A test Studio |
| 5 | Idle CPU cap on an idle copy | ≤0.3 core idle; MCP still answers; no stalls | A copy Studio |
| 6 | Only if 0 passes: swap cost and leftovers, branch A → B → A, vs a fresh copy | Median swap ≤10 s; no leftovers | A copy Studio |
| 7 | Only if 6 passes: stop an MCP-started play from the plugin | Ends within 5 s | A copy Studio |
| 8 | Lean copy (lowest graphics): memory, video memory, CPU | Saves ≥1.5 GB or ≥0.5 core per copy | A copy Studio |
| 9 | Cloud: `loadstring` and Jest in Luau Execution and a Game Server Team Test, on a scratch place | Starter suite passes | Writes to Roblox |
| 10 | The Mac as a second budget | One copy runs there stably | The Mac's Studio |

Spikes 3–8 start hidden, muted Studios on the PC. Spikes 9 and 10 need the owner's yes.

## Recommended order

1. Spikes 0, 1 and 2. They need no Studio.
2. Build the queue, identity, heartbeat, idle reclaim, play guard and logging (section 2), and make `--copy` the default if spike 1 and 3 pass.
3. Warm test host if spike 4 passes; r-engine tier if spike 2 passes.
4. Leases only if spike 0 says so.

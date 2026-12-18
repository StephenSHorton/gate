# More agents per Studio

Status: research and proposal, 2026-12-17. 2026-12-18: section 2 (queue, identity, heartbeat, idle reclaim, play guard, logging) is built on branch `serve-queue`, to the design in "Built: queue and idle reclaim" at the end, with its tests (fakes only; not run live yet); leases (section 5) are not built (spike 0 failed them).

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

## Built: queue and idle reclaim

Design for section 2, decided 2026-12-18 from the code at `ab6a7f3`, spike 0 (`s0.md`) and its check (`check.md`). Status: being built on branch `serve-queue`, fakes only; nothing here has run against real Studio. Leases are not part of it. Spike 0 found that idle reclaim alone takes p90 time-to-copy from 86–262 s (measured bounds) to about 30 s and fits about 20% more agents before p90 passes 300 s. Spike 0 assumed gate sees MCP use; the heartbeat (part 3) is what makes that true.

What changes, in one line each:

1. **Requester identity.** Every Studio-related request says who asks.
2. **One FIFO queue in serve** for copy starts and one-shot `gate test` Studios. It replaces the CLI's 2 s polling and shows in `gate status` / `gate copy list`.
3. **`POST /gate/activity/touch` and `gate touch --hook`.** Studio MCP calls count as use. The Claude Code hook is opt-in and documented, never installed by gate.
4. **Idle reclaim.** A waiter that nothing fits stops the copy idle longest that is safe to stop.
5. **Play guard.** No push or world job goes into a copy while it plays.
6. **A timestamped log** of refusals, enqueues, admissions, reclaims and cancels: serve's stderr, the event ring and a JSONL file.

No protocol bump. The plugin gains one optional check (`playGuard`, part 5); serve doesn't depend on it.

### 1. Requester identity

`src/requester.rs` (new, pure apart from reading the environment):

```rust
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Requester {
    /// The CLI's working folder (canonical). Serve maps it to a registered copy's worktree by
    /// lexical longest prefix; no git is run for it (a spawn costs ~1 s on a busy PC).
    pub cwd: Option<PathBuf>,
    /// GATE_SESSION, else CLAUDE_CODE_SESSION_ID (Claude Code sets it for its tools' processes).
    pub session: Option<String>,
    /// GATE_AGENT: a name the agent or its harness gives itself.
    pub agent: Option<String>,
    /// GATE_CARD: a card ref (a Hearth card, say) the work belongs to.
    pub card: Option<String>,
    pub pid: Option<u32>,
    /// The CLI's gate version.
    pub gate: Option<String>,
}
```

- `Requester::from_env(cwd)` is the CLI side. Each value is cut to 200 characters, and empty ones count as absent.
- `label()` gives what logs and JSON show: `agent`, else `card`, else `session <first 8>`, else the worktree folder's name, else `pid <n>`. A request with no requester at all is `an older gate CLI`.
- These CLI requests carry `"requester": {...}` in their JSON body:
  - `POST /gate/studio/up`, `/gate/studio/down` and `/gate/copy/refresh`;
  - `POST /gate/test` and `/gate/test/copy`;
  - `POST /gate/push`, `/gate/world` and `/gate/world/subtree`;
  - `POST /gate/activity/touch`.
- Serve reads it with `#[serde(default)]`, so old CLIs and the plugin, which send none, keep working.
- `gate copy new` needs no serve. It writes `madeBy: {session, agent, card}` into the copy's registry entry. This is a typed `Option` field skipped when absent, and older gates keep it through `extra`. `gate copy list` shows it.
- Jobs: `Job.by: Option<Requester>`. `Job::report` gains `by` (the label). The event for a push or world job into a copy names the label.

### 2. The queue

#### Data structures

The queue lives inside `Studios`, in `Inner`, under the Studios lock (`src/queue.rs` holds the types; the pure rule is in `runner.rs`):

```rust
pub enum Need { Copy, Test }               // a copy Studio (slot + RAM) or a gate test Studio (RAM)

pub struct Entry {
    pub id: String,                        // the copy id, or the test place `test-<n>`: the key
    pub need: Need,
    pub by: Requester,                     // the first requester; later ones are appended to `also`
    pub also: Vec<Requester>,
    pub since: Instant, pub since_at: SystemTime,
    pub renewed: Instant,                  // last sign the waiter is still there
    pub attached: u32,                     // serve threads waiting on it right now
    pub waiting_for: &'static str,         // as last judged: slot | memory | sign-in | serve
    pub reclaims: Vec<String>,             // copies stopped for it so far
    pub hear: bool, pub force: bool,       // as `up_with`
}

pub struct Queue { pub entries: Vec<Entry> } // arrival order; keyed by `id`, so no duplicates
```

- `Inner.queue: Queue`.
- `Studios.queue_cv: Condvar` is paired with the `Inner` mutex. A waiter waits only through `wait_timeout`, which lets the lock go, so nobody holds the Studios lock while waiting (CLAUDE.md's rule).
- Notifies (`notify_all`) come from:
  - `stop` and `reap` (a slot or RAM freed);
  - `launch` (state changed);
  - an entry added or removed;
  - every watchdog pass (RAM moves by itself).
- One copy has one entry. A second `gate studio up --wait` for a copy already in line attaches to the same entry: it goes in `also` and renews the entry. The copy can only have one Studio, so it is the same request.

#### Admission rule

`runner::admit_queue`, pure, beside `admit`:

```rust
pub enum Verdict { Admit, Wait { waiting_for: &'static str } }
pub fn admit_queue(budget: &Budget, copy_studios: usize, room: &Room, needs: &[Need]) -> Vec<Verdict>
```

```
slots = maxStudios - copy_studios;  ram = room.fit_ram      // fit_ram is in Studios of room.per_studio_mb
for each need, in arrival order:
    if ram == 0:                    Wait{memory}                       (every later one too)
    Copy and slots > 0:             Admit;  slots -= 1; ram -= 1
    Copy and slots == 0:            Wait{slot}                         (takes no RAM: it can't use it)
    Test:                           Admit;  ram -= 1
```

- **No starvation.** A waiter blocked by memory blocks everyone behind it: every Studio is priced at the same `per_studio_mb`, so nothing later can fit where it doesn't. A copy blocked only by a slot lets tests behind it start on RAM it couldn't use anyway. It still can't be starved by them: a slot frees only when a copy Studio ends, which gives back that Studio's RAM in the same moment, and the copy is judged first. If the freed RAM is less than `per_studio_mb` (the stopped copy was smaller than the biggest Studio running), the copy becomes memory-blocked at the head and nothing behind it passes.
- **No idle resource held back.** The only skip is a `Test` past a slot-blocked `Copy`, on RAM that copy can't use without a slot; nothing else passes anyone. No aging and no reservation are needed. A copy blocked on its slot is what reclaim (part 4) frees.
- **Requests with no place in line** (no `wait`, an older CLI's `studio up` (1.9.0 never sends `wait`, so its `--wait` gets no place either and reclaim never runs for it), a `gate test` without `--wait`) are judged as if appended last: `admit_queue(.., [queue.., this])`. Admitted only if the verdict is `Admit`, else the old `409 {retry: true, waitingFor, error}` plus `queue: {ahead}`. They never pass anyone in line. Older CLIs keep their 2 s poll and work as before, without a place in line.
- **Queue empty:** `admit_queue(b, n, room, [x]) == admit/admit_ram(x)`, the behaviour today, exactly.
- **Global checks after the rule:** macOS memory pressure, another Studio signing in, signed out, and serve stopping. A waiter the rule admits still goes through them. A refusal there leaves it at its place: `waiting_for` = `memory`, `sign-in` or `serve`.

Worked examples (each becomes a unit test). The cap is 3 copy slots.

| Held copies | `fit_ram` | Line | Result |
|---|---|---|---|
| 3 | 1 | Copy A, Test B | A waits for a slot; B starts; reclaim for A |
| 3 | 0 | Copy A, Test B | A waits for a slot, B for memory; reclaim for A (one victim frees a slot and RAM) |
| 2 | 1 | Test B, Copy A | B starts; A waits for memory |
| 2 | 0 | Copy A | A waits for memory; reclaim for A only if stopping idle copies frees enough (part 4) |
| 2 | 2 | Copy A, then a no-wait `studio up` C | A starts; C is judged after A and starts too (1 slot, 1 Studio of RAM left) |
| 3 | 1 | Copy A, then a no-wait `gate test` X | X starts (A can't use the RAM without a slot) |
| 2 | 1 | Copy A then Copy C, a slot frees in a reclaim | A starts; C waits for a slot (C never passes A) |

#### Who waits, and how a waiter goes away

**`gate studio up --wait`** (new CLI): `POST /gate/studio/up {id, wait: true, requester, sound?, force?}`.

- Serve's route thread (already its own thread, outside the Gate lock):
  1. calls `ready_own_folder()` (never under the lock);
  2. takes the lock (`once_stopped`) and reaps;
  3. adds or attaches the entry;
  4. loops: judge, launch when admitted, else `wait_timeout(1 s)`.
- It holds the request at most `queue_poll` (15 s), then answers with the old 409 shape plus `queue` (below) and detaches.
- The CLI posts again at once (no sleep when the reply has `queue`). Each post renews the entry.
- When admitted, the thread does the rest of `up_with`'s checks, calls `launch`, removes the entry and answers `200` as today, plus `waitedMs` and `queuedAt`.
- **CLI gone:** an entry with `attached == 0` not renewed for `queue_keep` (10 s) is cancelled at the next watchdog pass. A CLI killed in the middle of a hold therefore leaves the line within 15 s + 10 s.
- An admission that lands in that window starts a Studio nobody waits for. This happens today too. It is idle at once, so reclaim takes it back after the linger.

**`gate test`** (one-shot, `wait: true`): the waiter is `testrun::drive`'s own thread. Today it calls `up_with` every 2 s; instead it adds an entry (`Need::Test`, id `test-<n>`) and waits on the same condvar.

- **CLI gone:** `Run.polled: Instant` is set by every `GET /gate/test?id=`. Every gate test CLI, old ones too, polls every 200 ms.
- When `polled` is older than `queue_keep`, `drive` removes the entry and ends the run: `the gate test CLI stopped asking while the run waited for <what>; nothing ran`. The test place is deleted as on every exit.
- `wait: false` keeps today's immediate failure, judged with no place in line.
- The run's JSON gains `queue` while it waits. `waiting` keeps its text, so older CLIs still print it.

**`gate test --copy`** starts no Studio and never queues.

**`gate copy refresh` and the boot retry** restart into the slot they hold, in one Studios lock hold, as today. They never queue.

**Entries end** on:

- admission;
- `queue_keep` expiry (event `cancel`, why `the CLI went away`);
- a non-retry refusal: copy removed (404), file missing, signed out (no `--force`), Studios that won't stay hidden. The waiter is answered with that error at once, and the entry goes;
- serve stopping: every entry ends and its waiter gets `409 {retry, waitingFor: "serve"}`. The CLI posts again to the next serve and gets a fresh place at the back.
- the copy's Studio already held (another CLI, a refresh): the waiter gets the `alreadyUp` reply.

#### Queue JSON

`GET /gate/copies` (so `gate copy list --json`) and `GET /gate/status` (`gate status --json`) gain a top-level array:

```json
"queue": [
  {"position": 1, "id": "gym", "kind": "copy", "waitingFor": "slot",
   "since": "2026-12-18T10:01:03Z", "waitedSecs": 41,
   "requester": {"label": "card horton#1412", "worktree": "C:/.../gym", "session": "816c7a50-...", "agent": null, "card": "horton#1412"},
   "also": 0, "reclaims": ["drive"], "reclaiming": null}
]
```

`budget` gains `queued` (the count) and the reclaim settings (part 4). The 409 a waiter gets carries `queue: {position, of, waitingFor, since, ahead: [{id, kind, label, waitingFor}]}`. The CLI prints `waiting in line: 2 of 3, for a slot (since 10:01:03); ahead: copy gym (card horton#1412)` whenever position or reason changes. `gate copy list` / `gate status` print a `queue:` block.

### 3. Activity heartbeat that sees Studio MCP

**`Held` gains three clocks**, besides `active`, the watchdog's idle clock, which works as today:

- `worked: Instant`: last sign of *work*. Pushes, world jobs, plugin-reported edits, MCP touches, a multiplayer test and `gate test --copy` set it; play reports don't. So a play nobody touches ages.
- `world_seen: Option<Instant>`: last world job into the copy, or edit the plugin reported. Both are state that may not be in git: unpulled world edits, or MCP edits made in place.
- `touched_by: Option<String>`: who touched it last, for the log.

`Studios::touch(id, what)` sets `active` and `worked`, and for `world`/`edit` also `world_seen`. World jobs call `touched(.., "world")` instead of `"push"` (`server.rs` world_job and copy_read_job, where `"push"` is used today). `playing()` still sets only `active` and `play_seen`.

**Route: `POST /gate/activity/touch`.** A Studios route (`is_route`), so it never takes the Gate lock.

```json
{"copy": "gym"?, "studioId": "…"?, "names": ["gate-gym.rbxl"]?, "cwd": "C:/…"?, "learn": [{"studioId": "…", "name": "gate-gym.rbxl"}]?,
 "tool": "mcp__Roblox_Studio__execute_luau"?, "requester": {...}}
```

Serve resolves the copy in this order:

1. `copy`;
2. `studioId` through the learned map `Inner.studio_ids: BTreeMap<String, String>`. A studio id known to belong to a Studio that isn't a copy maps to `""`: touch nothing, no fallback;
3. a `names` entry `gate-<id>.rbxl` (`copies::copy_of_name`);
4. `cwd`, by lexical longest-prefix match against held copies' registered worktrees, read from the registry outside the Studios lock.

It touches each copy found with `what = "mcp"` and answers `{touched: [ids], via: "copy|studioId|name|cwd|none"}`. `learn` pairs are added to the map. The map isn't persisted: after a serve restart it fills again, and `cwd` covers the meantime. Studio MCP gives a restarted Studio a new id, and an old entry is harmless.

**CLI: `gate touch [<copy>] [--studio-id <id>] [--hook] [--port]`.** One HTTP POST with a 1 s connect-and-read timeout. **It prints nothing and always exits 0**, even with no serve, an older serve (404), or input it can't read. A hook must never fail or slow a tool call more than it has to.

With `--hook` it reads the hook's stdin JSON, at most 1 MB. The fields are `session_id`, `cwd`, `hook_event_name`, `tool_name`, `tool_input`, and on PostToolUse `tool_response`, as Claude Code's hooks reference names them; check them against that reference before `docs/agents.md` is written, and read every field as optional. It sends only:

- `session` as the requester's session;
- `cwd`;
- `tool`;
- `studioId`: `tool_input.studio_id`, else `studioId`;
- `names`: strings in `tool_input` holding `gate-<id>.rbxl`, at most 8;
- on PostToolUse of `list_roblox_studios`, `learn`: every object in `tool_response` that has an `id` and a `name` containing `gate-<id>.rbxl` (text content items are parsed as JSON first). This part is best effort: the response shape is Studio MCP's and may change. `cwd` stays the fallback.

**The hook, for Stephen to roll out or not.** gate never writes anyone's settings. It is documented in `docs/agents.md` and the skill:

```json
{"hooks": {
  "PreToolUse":  [{"matcher": "mcp__Roblox_Studio__.*", "hooks": [{"type": "command", "command": "gate touch --hook", "timeout": 5}]}],
  "PostToolUse": [{"matcher": "mcp__Roblox_Studio__list_roblox_studios", "hooks": [{"type": "command", "command": "gate touch --hook", "timeout": 5}]}]
}}
```

The cost is one `gate.exe` start per MCP call; on a busy PC a process start has measured 0.1–3 s (`test-speed.md`). Without the hook, reclaim still works on what gate sees: pushes, edits the plugin reports, world jobs and plays. A copy driven only through `execute_luau` or `screen_capture` then looks idle after the linger. The skill says so.

### 4. Idle reclaim

**Settings.** In `Config`, as `Duration`s, so tests run in milliseconds. `~/.gate/budget.json` sets them in seconds, parsed like `TIMING_FIELDS`; `budget` JSON shows them.

| Key | Default | Meaning |
|---|---|---|
| `reclaimLingerSecs` | 90 | idle this long before a copy may be reclaimed; 0 turns reclaim off |
| `reclaimPlayIdleSecs` | 900 | a play with no work for this long counts as idle |
| `reclaimWorldQuietSecs` | 600 | no reclaim within this long of a world job or a plugin-reported edit |

`queue_keep` (10 s) and `queue_poll` (15 s) are `Config` fields too, but not in `budget.json`.

**Who may be reclaimed: `runner::reclaim`, pure.**

```rust
pub struct Idle { pub id: String, pub seq: u64, pub idle_secs: u64, pub worked_secs: u64, pub playing: bool,
                  pub test_processes: usize, pub world_secs: Option<u64>, pub job_mb: u64, pub reserve_mb: u64 }
pub fn reclaim(cfg: &ReclaimLimits, budget: &Budget, copy_studios: usize, room: &Room, blocked: Need, waiting_for: &str, idle: &[Idle]) -> Vec<String>
```

A held copy is a candidate only if all of these hold:

- not a test place;
- state `up` or `stuck`, not `booting`, not `stopping`;
- `test_processes == 0`: never a multiplayer test, however old;
- if it plays now (`play_seen` fresh): `worked_secs >= play_idle`, else `idle_secs >= linger`;
- `world_secs` is none or at least `world_quiet`.

Order: longest idle first (worked time for a stale play), then oldest launch. The waiter's own worktree's copy gets no exemption and no lower rank: a `gate test` from a worktree whose copy has sat idle longest stops that copy first.

How many: the shortest prefix that makes the blocked waiter fit.

- A slot: one victim. It frees its RAM too, so the waiter fits if `fit_ram` plus that RAM covers it.
- Memory: victims' `job_mb + reserve_mb` add up until `free - reserve >= per_studio + keep_free`.
- If no prefix makes it fit (other programs hold the RAM), it reclaims **nothing** and logs once a minute `reclaim wouldn't make room: <numbers>`.

**When.**

- Only for the first waiter the rule doesn't admit, and only while it has waited at least one watchdog pass. A request that waits a moment for a copy that is just stopping by itself doesn't kill anything.
- One round in flight at a time. The next round only once every victim of the last is reaped and one full watchdog pass has measured RAM after it. This stops one waiter cascading through every idle copy on a stale RAM reading.

**Thread and locks.** The watchdog thread now gets `gate: Arc<Mutex<Gate>>` as well as `st`. After `st.tick()` it calls `reclaim_round(&gate, &st)`:

1. **Studios lock:** `st.reclaim_wanted()` takes a snapshot (`Idle` per held copy, the blocked entry, `room`) and runs `runner::reclaim`, giving the candidates in order. Then the lock is released.
2. **Gate lock:** drop candidates with a job `Queued` or `Sent` (`copy_job`), a `gate test --copy` run (`copy_tests`), a `gate world` hold (`world_command`), a refresh (`refreshing`), or already `reclaiming`. Take the needed prefix of what is left and insert it into the new `Gate.reclaiming: BTreeSet<String>`. Then the lock is released. Check and mark are one hold, as `begin_refresh` does. From here every job into those copies is refused with `retry` (part 5's `copy_closed`), so none slips in.
3. **Studios lock:** `st.mark_reclaim(&[(id, seq)])`, in one hold:
   - re-check each against the same rule with the clocks as they are now, since an MCP touch or edit may have come in;
   - check `seq` is unchanged;
   - check `signs_in == No` (one that signs in is left for a later round);
   - set `stopping = true` on the ones that pass, and return their ids.

   Then the lock is released. The ids that didn't pass have their `reclaiming` mark taken off in a Gate hold after this, never under the Studios lock (that would be Studios → Gate).
4. **No lock:** a thread spawned for it runs `stop_these_marked(ids, why)`, the waiting half of `stop_these` for Studios already marked. It keeps the sign-in wait (`sign_in_cap`), so a reclaim is a sign-in-safe stop (CLAUDE.md: `stop_these` or `put_off` only). It never sleeps on the watchdog thread.
5. **Gate lock:** `end_copy_session(id)` and `reclaiming.remove(id)` for each victim, in one hold. Then `queue_cv.notify_all()`.

The marks from step 2 live in a drop guard `ReclaimMark {gate, ids, stopped}`, shaped like `RefreshMark`: its `Drop` takes every mark off and ends the sessions of the ones stopped, in one Gate hold. A panic or early return anywhere from step 2 to step 5 can't leave a copy refusing pushes for good. The guard moves into the stop thread in step 4.

Lock order stays Gate → Studios. No step holds both, and no step waits under either.

**Recording a reclaim.**

- `why` = `reclaimed for <label> (waiting <n> s for a slot|memory): idle <n> s since <lastActivity>. The file is kept: gate studio up <id> --wait starts it again, and the first push puts the worktree's branch back`.
- It goes into `lastKill`, the moved recovery files are noted as on every stop, and an event goes out at `warn`.
- The entry's `reclaims` gets the id.
- The owner's next `gate studio up` brings the copy back, file kept.
- A push into a reclaimed copy is refused (copy down) with that `lastKill` in the message.

**Never reclaimed:**

- a test place;
- a copy with a `gate test --copy` run, a multiplayer test, a job in flight, a `gate world` hold, a refresh, or a sign-in;
- a copy that is playing, until the play is stale;
- a copy whose world work or reported edits are under 10 minutes old;
- a copy whose declared world units, terrain boxes or slots hold edits not pulled to disk, or whose plugin can't say ("After review");
- with reclaim off (`reclaimLingerSecs` 0).

The low-RAM watchdog is unchanged and runs as before.

**Rollout decision for Stephen: reclaim without the hook.** Reclaim is on by default (linger 90 s), and the MCP hook (part 3) is opt-in. Without the hook, serve can't see a copy driven only through Studio MCP.

- `screen_capture`, `inspect_instance` and reads leave no trace.
- `execute_luau` changes made outside an undo recording (`check.md`: 2,680 mapped `execute_luau` calls in the window) never reach serve either.
- So such a copy is stopped 90 s after the last thing gate saw, and the in-place changes nobody pulled or pushed are lost with its Studio. The file holds only the base and what gate wrote.

The choices:

- **(a)** Roll out the hook together with this build. Spike 0's gain assumes it.
- **(b)** Ship with a long linger in `budget.json` (`reclaimLingerSecs` 600, say) until the hook is in, giving up most of the gain.
- **(c)** Ship with reclaim off (`reclaimLingerSecs` 0), so only the queue and the play guard are live.

The build keeps the default at 90 s, as asked. The README, skill and `docs/agents.md` say the hook is what makes that safe for MCP-only work.

**After review (2026-12-18).** Changes to the above, from a review of the branch:

- **Logs before the mark.** Real Studio's job holds `RobloxCrashHandler.exe` next to Studio (checked on the PC: every running Studio has one), so `may_sign_in` holds for every up copy and `signs_in` answers `Unknown` unless the logs were looked at within `LOOK_HOLDS`. The round now calls `find_logs` for its candidates (no lock) before `claim`, and again after it for the claimed whose look is half of `LOOK_HOLDS` old (a claim that waited on the Gate lock), then marks; a mark that refuses records `reclaimSkipped` with the reason. Before, every round against real Studio would have stopped nothing, silently.
- **A reclaim never stops mid-sign-in.** Its stop thread uses `stop_marked_as(.., AtCap::Leave)`: a victim still not known to be done signing in when `sign_in_cap` ends gets `stopping` off and is left running (`reclaimSkipped`), as the watchdog's `put_off` does. Asked-for stops keep "stop at the cap".
- **Handover keeps the clocks.** `HandedOver` carries `idleSecs`, `workedSecs`, `worldSecs`; a file without them (an older serve's) adopts its copies as worked and edited now.
- **A whole pass.** A waiter is due a round after two passes or `watchdog_every` in line (not one tick that may come right after it joined), and no round starts while any held Studio is `stopping`. Admission still counts stopping Studios (a start never exceeds `maxStudios` while the old one lives).
- **Gone waiters.** A place with `attached == 0` unrenewed for 2 s (`RECLAIM_DETACHED`) is left out of `admit_queue` in `judge` (the asker's own place always counts) and in `reclaim_wanted`.
- **Push planning is use** (`push_snapshot`, not a dry run).
- **Threads.** The watchdog starts each round on a thread of its own, one at a time, so the Gate lock (`claim`) never holds up low-RAM stops; `RoundEnd` (the round's end, its victims reopened) and `Attached` (a waiter counted off its place) are drop guards, so a panic leaves neither the line nor reclaim stuck. `mark_reclaim` refuses while serve stops or hands over.
- **The hook** learns from `list_roblox_studios` the copies' rows (`name` or `file` holding `gate-<id>.rbxl`) and the rows that show a Roblox place (`placeId`, or `persistedToCloud: true`; the person's Team Create Studio, as seen 12-17), so serve's "not a copy: touch nothing" path is reached; any other row is left to `cwd`.
- **Unpulled world edits (built after the review).** A serve-side dirty flag can't be kept: the plugin's `edits` count every ChangeHistory recording and every instance added or removed under the script roots, gate's own pushes and world writes included, so nothing would ever clear it. Instead the round asks the copy at reclaim time:
  - **When.** After `claim` (jobs into the claimed copies are refused, so no pull or push changes them meanwhile) and before `mark_reclaim`, on the round's thread, no lock held while it waits: `ReclaimGate::world_check(id, reclaim_check_wait)` (`Config.reclaim_check_wait`, 60 s). Only the claimed copies are asked, so an idle copy costs one read per round it is picked in, never a per-heartbeat cost.
  - **How.** Serve's `GateReclaim::check_world` finds the copy's project (`world_project`: the recorded one or the worktree's `default.project.json` when it has a world folder, else the one `*.project.json` under the worktree, three folders down, serving the copy's place with one; several: `world unknown`; a candidate that doesn't parse, or a recorded project gone from a worktree that is still there: `world unknown`, never clean; none: clean, unless world jobs ran in the copy since serve started, `Gate.world_worked`, then `world unknown`) and its world (`world::unpulled::plan`); nothing declared: clean. Otherwise it queues its own copy `read` jobs in the copy's slot, as the world mirror queues its reads: no `touched`, no hold, no `copy_closed` (the copy is marked `reclaiming` by then), `WorldWork.check` set, so `done_line` says nothing. The claimed copies are checked side by side (`std::thread::scope`), so the waiter waits for the slowest, not their sum. The check can outlast a log look (`LOOK_HOLDS`, 1 s), so after it the round looks again at the claimed copies whose look has aged, before the mark. A job still unanswered at the deadline is taken out of the slot (the plugin may still be working on it; the next read queues behind it).
  - **The baseline** (plugin feature `worldCheck`, no protocol bump). A copy's record attributes never reach serve (the plugin's `gateAttrs` is nil in a copy), so a land's stamps can't tell a fresh copy from an edited one, and a fresh copy of a shared place that moved on since the worktree's files would always read as unpulled. Instead `begin`'s answer to a plugin with `worldCheck` carries `worldBase` (`Plan::base_spec`: the declared units and boxes), and the plugin, at its Studio launch's first `begin` only (`WorldMirror.check.begun`: never at a later one, after a lost session or one whose first answer carried no `worldBase`, since edits made meanwhile would read as the file), before its first sweep and so before any job, records each unit's fingerprint and the fingerprint of its outside references and joints (`side`), each box's `.vox` fingerprint and the slot table, saying it is alive to serve every 5 s meanwhile. That is what the copy's file holds, which `gate studio up` opens again, so what still reads as its baseline loses nothing when stopped. Not covered: an edit made between the place opening and the plugin's `begin` (seconds); a plugin reloaded mid-session takes a new baseline.
  - **The check read.** One job `{kind: read, check: true}` for the units: per unit one unsettled serialization, nothing uploaded, written or marked; the result has `fp`, `stamp`, `base`, `side`, `baseSide`, `refs`, `joints`, and `unmarked` for an instance at the path that isn't marked (read, never marked). Only units whose bytes match nothing cheap get a second, settled read (`byPath`, uploaded, its own wait of `reclaim_check_wait` plus 1 s a unit), compared with the file by content. Terrain: jobs of 32 boxes with `have: true` (nothing uploaded), each box and the slot table with its `base`.
  - **Stamps after the write** (plugin feature `stampAfter`). A pull's units carry `stampAfter`; the plugin then doesn't stamp, and the CLI, once it has written the files, sends a stamp-only apply (`units: [{id, path, stamp: fp}]`, `cli::stamp_written`) that stamps each unit still holding the pulled fingerprint (`WorldMirror.check.stampUnits`), as terrain's `stamp` job already did. A pull that wrote nothing (a failed unit, a write error, a killed CLI) leaves the stamp, so the copy's edits still read as made there, to reclaim and to `gate world push`. The check trusts `fp == stamp` only from a plugin with `stampAfter`.
  - **The verdict** (`src/world/unpulled.rs`, pure): a unit is fine when nothing is at its path (`found: false` with no `why`; one with a `why`, such as two marked roots, counts as unpulled), or when its bytes read as its baseline, a trusted stamp (never for an unmarked root) or the file (its fingerprint, else after the settled read hash, `same_content` or only a reorder), and its outside references and joints are its baseline's or add nothing to the sidecars (one the copy cleared isn't counted); else unpulled. Boxes: the `.vox` fingerprint is the file's, the baseline's or a trusted stamp. Slots: unpulled when one agrees with none of `slots.json`, the baseline and a trusted stamp; a slot only the copy has counts (a pull would write it). Service values aren't pulled by `gate world` (the project holds them, pushes deliver them): nothing to check.
  - **Plays.** A copy that plays isn't read (the outbox would give the read up). It counts as clean when the check found it clean before in the same Studio (`Gate.reclaim_clean`: the launch's `seq` and when that check began) and nobody worked in it since: no world job, plugin-reported edit, push or MCP touch (`Studios::world_clock`, the later of the world and work clocks); else `world unknown`. So a stale play is reclaimed only when it was checked clean before it started playing.
  - **Use during the check.** A request `copy_closed` refuses while the copy is `reclaiming` counts as use (`touched`, `lastActivity` `request during a reclaim`), so `mark_reclaim` finds the copy busy and leaves it up unless its stop had begun; the retry says `copy <id> is being checked by a reclaim ...`.
  - **Skips.** Any claimed copy that isn't clean ends the round with nothing stopped: `reclaimSkipped`, `why` `unpulled world: <ids>` or `world unknown: <reason>` (no plugin, a plugin without `worldCheck`, which is how an older plugin makes reclaim skip, never stop; no answer in time; a job in the slot; a world that doesn't read). The verdict goes into `Gate.reclaim_kept`, and `claim` passes the copy over for `KEPT_UNPULLED` (300 s) or `KEPT_UNKNOWN` (60 s), so the next round takes a clean copy instead of asking the same one again; a world job that writes into the copy (pull, apply, assets) or a new session for it clears it at once.
  - **`reclaimWorldQuietSecs` stays**, default 600, as a guard for what the check can't see: edits outside declared units and boxes (MCP edits in place, new parts not yet in a unit) and places without a world folder. With the check in, lowering it is safe for world-only work; the default isn't changed so nothing that worked before is reclaimed sooner.
  - **Not covered:** an edit made between the check and the stop (seconds; one the plugin reports or an MCP touch moves the clocks and `mark_reclaim` refuses); units and boxes declared after the copy's Studio started (no baseline: judged by file and stamp); a git reset of the world folder after a pull (the stamp says it was written); how long the baseline and the check reads take on a large world, and whether an unsettled and a settled serialization agree in real Studio, are untested live.
  - Tests: `world::unpulled::tests`, `tests/protocol5.rs` `reclaim_keeps_a_copy_with_unpulled_world_edits_until_they_are_pulled`, `reclaim_keeps_copies_that_cant_say_and_takes_one_without_a_world`, `reclaim_trusts_the_baseline_and_a_stamp_set_after_the_write`, `a_push_during_reclaims_world_check_keeps_the_copy_up`, `tests/world.rs` `a_pull_stamps_the_copy_only_after_the_files_are_written`, `tests/plugin_luau.rs` `plugin_world_check_reads_against_a_baseline_and_stamps_pulls_after_the_write`, `tests/sign_in_stops.rs` `a_reclaim_whose_world_check_is_slow_looks_at_the_logs_again`, `server::tests::copy_closed_refuses_a_playing_or_reclaiming_copy_and_lets_dry_runs_plan`.

### 5. Play guard

`Studios::in_use` (a fresh play report, or a multiplayer test) already refuses refresh, `refresh --paths` and `gate test --copy`. It now also refuses pushes and every world job into a copy, the agent's own included. Dry runs still plan.

**`Gate::copy_closed(target)`**, today's `refreshing()` under a wider name, answers in this order:

1. a `gate test --copy` run (`copy_tests`): `retry`, as today. This comes first because the run puts the copy in run mode, which its plugin reports as playing; a push during the agent's own run must be told to wait for the run, not to stop a play;
2. a refresh: `retry`, as today;
3. `reclaiming`: `retry`, `copy <id> is being checked by a reclaim ...`, and the request counts as use (see "Use during the check");
4. `in_use`: 409 without `retry` (with `retry` when the last play report is over 3 s old, `PLAY_SETTLE`: the play may just have ended, and a play that goes on reports again within 10 s), plus `playing: true`, with the message: `copy <id> is playing (<why>): gate doesn't push or run world jobs into a copy while it plays. Stop the play (start_stop_play, or EndTest), then run it again`.

It is checked where `refreshing()` is checked now: `push_snapshot` (not for dry runs), `install`, `world_job`, `copy_read_job`, `queue_model_read` and `begin_copy_test`. The CLI turns `playing` into exit 2 (refused, nothing applied).

**The races, and how each is closed:**

- **Play starts after `install` but before the plugin takes the job.** `outbox` checks `in_use` at the `Queued → Sent` hand-out. A push or world job for a playing copy is then given up unsent (`job.give_up("copy <id> started playing before the job was sent: nothing was applied; run it again once the play ends")`), archived and logged.
- **Play starts after the hand-out.** Only the plugin can close this.
  - New plugin feature `playGuard`, listed in `begin`, no protocol bump: in a copy, `takePush` and the world job runner check `playingNow()` before the first op and report every op refused `playing`.
  - Serve doesn't rely on it. With an older plugin the window is one outbox poll (0.5 s) plus the plugin's play report (the edit DataModel posts on the change; Play's server posts at once and every 5 s).
  - A play started in the middle of a job (ops are applied 250 a frame) isn't checked again.
- **The play report is stale.** `PLAYING_FRESH` (25 s) and `play_ended` are unchanged, so a play that just ended unblocks at once on the edit plugin's next post.

### 6. Logging

`Events::record(kind, fields)` (new) is the one call for queue and reclaim facts. It does three things:

- pushes a ring event with readable text, at `info`, or `warn` for reclaims and cancels;
- prints `gate: <ISO time> <text>` to serve's stderr;
- appends a JSON line to `studio-log.jsonl` in the gate home: `{at, event, kind, id, requester, waitingFor, position, waitedMs, freeRamMb, perStudioMb, studios, testStudios, victim?, idleSecs?, why?}`.

The file goes to `.1` once it reaches 16 MB.

- **The file is off by default.** `Events.log_file: Option<PathBuf>` is `None` in `Events::default()`, which `Studios::new` and every in-process test use. Only serve's start sets it, from the gate home it runs in (as `Copies::open` sets `autosaves`). Tests that check the file set a temporary path. No test can write to the real `~/.gate`.
- **Its mutex is a leaf** like the ring's: taken under the Studios lock, never the other way round.

| Event | Text |
|---|---|
| `refuse` | `refused studio up gym for <label>: memory (<numbers>)`. Every refusal goes to the JSONL file. The ring and stderr say it once per id and reason a minute, so old CLIs' 2 s polls don't flood the panel |
| `enqueue` | `queued copy gym for <label> at 2 of 3: slot` |
| `admit` | `admitted copy gym for <label> after 41.2 s (was 2 of 3)` |
| `reclaim` | `reclaimed copy drive (idle 312 s since edit) for <label> waiting 18 s for a slot` |
| `cancel` | `cancelled test test-812 for <label> after 63 s: the CLI went away` |
| `noRoom` | `reclaim wouldn't make room for <label>: <numbers>` |
| `playRefuse` | `refused push into copy gym for <label>: it is playing` |

The play guard's refusals and every push or world job into a copy also name the requester in their events. This is the measurement spike 0 had to reconstruct: waits, refusals and reclaims, read straight from one file.

### Compatibility

| Mix | Behaviour |
|---|---|
| Old CLI → new serve | `studio up --wait` polls every 2 s with no place in line, judged after everyone in line, and gets the old 409. `gate test --wait` gets a place (its run waits in serve and its 200 ms polls keep it alive). No requester shows as `an older gate CLI` |
| New CLI → old serve | Old serve ignores `wait` and `requester` (every route reads its body as a `serde_json::Value` or by named keys; nothing uses `deny_unknown_fields`) and answers 409 at once. With no `queue` in the reply, the CLI sleeps 2 s as today. `gate touch` gets 404 and still exits 0 |
| Old plugin | No `playGuard`; serve's three checks stay |
| `budget.json` with `reclaim*` keys read by an older gate | Refused at serve start (`unknown budget field`). The README says to add them only once serve is this gate or newer |
| Registry `madeBy` | Kept by older gates through `extra` |

### Docs to change

- `docs/agents.md`: queue JSON, the 409 `queue` field, `waitedMs`, `gate touch` and the hook, `POST /gate/activity/touch`, the `playing` refusal (exit 2), the `reclaimed` `lastKill`, `by` in job reports.
- `skill/SKILL.md`:
  - keep `gate studio up --wait`; serve queues it, and the line shows in `gate copy list`;
  - an idle copy may be reclaimed while others wait, so bring it back with `gate studio up --wait`, and pull world edits early;
  - don't push while playing;
  - set `GATE_AGENT`/`GATE_CARD` when the harness gives one;
  - the MCP hook is opt-in, installed by the person.
- README budget section: the three `reclaim*` keys and the older-gate note.
- CLAUDE.md: one bullet on the queue, reclaim and play guard, with the test names.
- This section: a status line as parts land.

### Tests (fakes only: `GATE_STUDIO_EXE` fake Studio, own home, port, desktop; dead `--port` in CLI tests; run by exact name)

Unit tests, `runner::tests`:
- `queue_admits_in_order_and_nothing_passes_a_memory_blocked_waiter`
- `queue_lets_a_later_test_use_ram_a_slot_blocked_copy_cant`
- `a_slot_freed_by_a_stop_goes_to_the_copy_first_in_line`
- `queue_of_one_admits_exactly_as_admit_does`
- `a_request_without_a_place_in_line_is_judged_behind_everyone`
- `reclaim_picks_the_longest_idle_copy_even_the_requesters_own`
- `reclaim_skips_plays_multiplayer_tests_world_work_and_fresh_activity`
- `a_play_with_no_work_for_the_play_limit_counts_idle`
- `reclaim_stops_nothing_that_wouldnt_make_room`

Unit tests elsewhere:
- `queue::tests::an_entry_nobody_renews_expires_and_one_being_waited_on_doesnt`
- `requester::tests::label_prefers_agent_then_card_then_session_then_worktree`
- `studios::tests::reclaim_settings_load_from_budget_json_and_show_in_the_budget`
- `studios::tests::touch_resolves_a_copy_by_id_studio_id_name_then_cwd`
- `server::tests::copy_closed_refuses_a_playing_or_reclaiming_copy_and_lets_dry_runs_plan`
- `server::tests::copy_closed_says_wait_for_the_copy_test_before_it_says_playing`
- `server::tests::a_reclaim_mark_comes_off_when_the_round_ends_early`
- `events::tests::the_studio_log_is_written_only_where_serve_points_it`

`tests/studios.rs` (in-process `Studios`):
- `studio_up_wait_queues_in_order_and_admits_when_a_slot_frees`
- `a_waiting_studio_up_whose_cli_went_away_leaves_the_queue`
- `an_old_cli_without_a_place_in_line_gets_409_retry_and_never_jumps_the_queue`
- `a_waiting_request_reclaims_the_copy_idle_longest_and_its_owner_gets_it_back`
- `reclaim_never_takes_a_playing_copy_until_the_play_is_stale`
- `reclaim_never_takes_a_copy_with_a_multiplayer_test`
- `reclaim_never_takes_a_copy_with_recent_world_work_or_edits`
- `an_mcp_touch_keeps_a_copy_from_being_reclaimed`
- `the_queue_and_reclaims_show_in_the_copy_list_and_the_studio_log`

Other integration test files:
- `tests/testrun.rs`: `a_gate_test_waiting_for_memory_queues_and_ends_when_its_cli_stops_polling`
- `tests/sign_in_stops.rs`: `a_reclaim_never_stops_a_studio_that_signs_in`

`tests/protocol5.rs` (a serve with Gate, for the Gate-side clauses):
- `pushes_and_world_jobs_into_a_playing_copy_are_refused`
- `a_job_queued_before_play_started_is_never_sent`
- `reclaim_never_takes_a_copy_with_a_job_in_flight_a_world_hold_or_a_copy_test`
- `a_push_into_a_reclaimed_copy_says_how_to_bring_it_back`
- `requester_identity_reaches_job_reports_and_events`
- `gate_touch_hook_input_touches_the_worktrees_copy`

Also:
- `tests/cli_json.rs`: `gate_touch_with_no_serve_prints_nothing_and_exits_0`
- `tests/plugin_luau.rs`: `plugin_copy_jobs_refuse_while_playing` (`tests/plugin/play_guard.luau`)
- `lib.rs` `skill_tests`: `skill_keeps_wait_and_warns_of_reclaim`

Checks: `cargo clippy --all-targets` and `luau-compile` on the plugin, then these tests by name. The full `scripts/test-all.sh` runs once at the end, alone, through `hearth run --`.

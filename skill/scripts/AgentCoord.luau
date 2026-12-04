--!strict
-- AgentCoord: coordination for several agents working in ONE Roblox Studio session.
-- Lives in the place at ServerStorage.AgentTools.Coord. Call it from Studio MCP execute_luau (Edit DataModel):
--
--   local Coord = require(game.ServerStorage.AgentTools.Coord)
--   Coord.claim("boxes#7", "agent-name", { "Workspace.Gym.Exhibits.Forklift", "ServerScriptService.Warehouse.Systems.Forklift" })
--   Coord.release("boxes#7")
--   Coord.lockPlaytest("boxes#7", "agent-name")  /  Coord.unlockPlaytest("boxes#7")
--
-- All state is stored IN THE PLACE (ServerStorage.AgentTools.Claims, attributes), never in module memory:
-- every agent's execute_luau may run in a different Lua VM, and the place is the only thing they share.
-- Each call runs without yielding, so on Studio's single main thread it is atomic.
--
-- v2 (2026-11-25, after the first four-agent run):
--   want / unwant   line up for a held path; summary() shows the queue; claim() gives a freed path to the
--                   first waiter for WANT_GRACE seconds; releasePath/release return who was waiting
--   claimAvailable  claim every free path of a list, report the held ones (restyle / sweep cards)
--   shared files    paths listed in AgentTools' "SharedPaths" attribute: a claim on one goes stale after
--                   SHARED_TTL and summary() marks it SHARED with its age
--   log(n)          the last n claim / release / lock events, newest last (truth, not a snapshot)
--   fresh(module)   require a fresh copy of a ModuleScript (a clone next to the original, then removed)
--   lockPlaytest    also refused while another card holds a shared file (mid-edit; play would cut it off)
--   editWindow      an edit cut off by play twice: Coord.editWindow(card, agent) asks for one; no new playtest
--                   starts for up to EDIT_WINDOW; Coord.editDone(card) ends it after the write lands
--   playtest queue  a refused lockPlaytest joins a queue; when the lock frees, only the first card that is
--                   still retrying (within PLAY_QUEUE_FRESH) may take it. No more grabbing it back.

local HttpService = game:GetService("HttpService")
local ServerStorage = game:GetService("ServerStorage")

local CLAIM_TTL = 3 * 60 * 60 -- a claim not refreshed for 3 hours is stale
local SHARED_TTL = 20 * 60 -- a claim on a shared file older than 20 minutes is stale
local PLAYTEST_TTL = 15 * 60 -- a playtest lock older than 15 minutes is stale
local WANT_TTL = 30 * 60 -- a wait not renewed for 30 minutes is dropped
local WANT_GRACE = 2 * 60 -- after a release, the first waiter has this long to take the path
local LOG_MAX = 200
local EDIT_PATH = "Studio.Edit" -- want() on this asks for an edit window: no new playtest starts meanwhile
local EDIT_WINDOW = 3 * 60 -- an edit window lasts at most this long
local PLAY_PATH = "Studio.Play" -- the playtest queue: a refused lockPlaytest joins it
local PLAY_QUEUE_FRESH = 2 * 60 -- a queued card that hasn't retried for this long loses its turn
local MAX_HOLD = 10 * 60 -- the holder can't renew past this, in one go, while others are queued
local RELOCK_COOLDOWN = 45 -- a card that just released the lock waits this long before taking it again,
-- so cards that couldn't reach Coord during its playtest get time to see Edit and join the queue
local EDIT_GAP = 30 -- after any unlock, no card may lock for this long: Edit time for cards that need it

local DEFAULT_SHARED = {
	"ReplicatedStorage.Shared.Config",
	"ReplicatedStorage.Shared.Hud",
	"ReplicatedStorage.Shared.Style",
	"ServerScriptService.Warehouse.World",
	"ServerStorage.BLINK_CONFIGURATION_FILES",
	"ReplicatedStorage.Blink",
	"StarterPlayer.StarterPlayerScripts.Warehouse",
	"Workspace.Gym.Walkway",
}

export type Claim = { card: string, agent: string, paths: { string }, since: number, touched: number, sharedSince: { [string]: number }? }
export type Lock = { card: string, agent: string, since: number }
export type Want = { card: string, agent: string, path: string, since: number, touched: number }

local Coord = {}

local function now(): number
	return os.time()
end

local function tools(): Instance
	local t = ServerStorage:FindFirstChild("AgentTools")
	if not t then
		t = Instance.new("Folder")
		t.Name = "AgentTools"
		t.Parent = ServerStorage
	end
	return t
end

local function folder(name: string): Instance
	local t = tools()
	local f = t:FindFirstChild(name)
	if not f then
		f = Instance.new("Folder")
		f.Name = name
		f.Parent = t
	end
	return f
end

local function root(): Instance
	return folder("Claims")
end

-- "Workspace.Gym.Exhibits" covers "Workspace.Gym.Exhibits.Forklift" (segment-wise prefix)
local function covers(a: string, b: string): boolean
	return a == b or b:sub(1, #a + 1) == a .. "."
end

local function overlaps(a: string, b: string): boolean
	return covers(a, b) or covers(b, a)
end

local function decode(s: string): any
	local ok, v = pcall(HttpService.JSONDecode, HttpService, s)
	return if ok then v else nil
end

local function read(v: StringValue): Claim?
	return decode(v.Value) :: Claim?
end

local function key(card: string): string
	return (card:gsub("[^%w#%-_]", "_"))
end

-- Shared files: the "SharedPaths" attribute on AgentTools (comma separated), else the defaults above.
function Coord.sharedPaths(): { string }
	local raw = tools():GetAttribute("SharedPaths")
	if typeof(raw) == "string" and raw ~= "" then
		local out = {}
		for p in raw:gmatch("[^,%s]+") do
			table.insert(out, p)
		end
		return out
	end
	return DEFAULT_SHARED
end

function Coord.isShared(path: string): boolean
	for _, s in Coord.sharedPaths() do
		if overlaps(s, path) then
			return true
		end
	end
	return false
end

---- log ----

local function logEvent(kind: string, card: string, detail: string?)
	local v = tools():FindFirstChild("Log") :: StringValue?
	if not v then
		local nv = Instance.new("StringValue")
		nv.Name = "Log"
		nv.Parent = tools()
		v = nv
	end
	local list = decode((v :: StringValue).Value) or {}
	table.insert(list, { t = now(), k = kind, c = card, d = detail })
	while #list > LOG_MAX do
		table.remove(list, 1)
	end
	(v :: StringValue).Value = HttpService:JSONEncode(list)
end

-- The last n events as lines, newest last: "02:10:13 release boxes#9 ReplicatedStorage.Shared.Config".
function Coord.log(n: number?): string
	local v = tools():FindFirstChild("Log") :: StringValue?
	local list = if v then decode(v.Value) or {} else {}
	local out = {}
	for i = math.max(1, #list - (n or 30) + 1), #list do
		local e = list[i]
		table.insert(out, string.format("%s %s %s %s", os.date("!%H:%M:%S", e.t), e.k, e.c, e.d or ""))
	end
	return table.concat(out, "\n")
end

---- claims ----

-- All live claims (stale ones, and stale shared-file paths inside them, are removed as a side effect).
function Coord.claims(): { Claim }
	local out = {}
	for _, v in root():GetChildren() do
		if v:IsA("StringValue") then
			local c = read(v)
			if not c or now() - c.touched > CLAIM_TTL then
				v:Destroy()
				if c then
					logEvent("stale", c.card, "all claims")
				end
			else
				local ss = c.sharedSince or {}
				local kept, dropped = {}, false
				for _, p in c.paths do
					local since = ss[p]
					if since and now() - since > SHARED_TTL then
						dropped = true
						ss[p] = nil
						logEvent("stale", c.card, p)
					else
						table.insert(kept, p)
					end
				end
				if dropped then
					c.paths = kept
					c.sharedSince = ss
					if #kept == 0 then
						v:Destroy()
						continue
					end
					v.Value = HttpService:JSONEncode(c)
				end
				table.insert(out, c)
			end
		end
	end
	return out
end

-- Who holds a path (or something overlapping it)? Returns the claim or nil.
function Coord.holder(path: string): Claim?
	for _, c in Coord.claims() do
		for _, p in c.paths do
			if overlaps(p, path) then
				return c
			end
		end
	end
	return nil
end

---- waiting line ----

local function wants(): { Want }
	local v = tools():FindFirstChild("Wants") :: StringValue?
	local list: { Want } = if v then decode(v.Value) or {} else {}
	local live = {}
	for _, w in list do
		if now() - w.touched <= WANT_TTL then
			table.insert(live, w)
		end
	end
	return live
end

local function saveWants(list: { Want })
	local v = tools():FindFirstChild("Wants") :: StringValue?
	if not v then
		local nv = Instance.new("StringValue")
		nv.Name = "Wants"
		nv.Parent = tools()
		v = nv
	end
	(v :: StringValue).Value = HttpService:JSONEncode(list)
end

-- Line up for a path someone else holds. Renewing keeps your place. Returns your place in line (1 = next).
function Coord.want(card: string, agent: string, path: string): number
	local list = wants()
	local place = 0
	for _, w in list do
		if overlaps(w.path, path) then
			place += 1
			if w.card == card then
				w.touched = now()
				saveWants(list)
				return place
			end
		end
	end
	table.insert(list, { card = card, agent = agent, path = path, since = now(), touched = now() })
	saveWants(list)
	logEvent("want", card, path)
	return place + 1
end

function Coord.unwant(card: string, path: string?)
	local list, out = wants(), {}
	for _, w in list do
		if not (w.card == card and (path == nil or w.path == path)) then
			table.insert(out, w)
		end
	end
	saveWants(out)
end

-- Ask for an edit window: no new playtest starts until editDone (or EDIT_WINDOW passes). Use it when
-- play has cut off your Edit-mode write twice. Returns true.
function Coord.editWindow(card: string, agent: string): boolean
	Coord.want(card, agent, EDIT_PATH)
	return true
end

function Coord.editDone(card: string)
	Coord.unwant(card, EDIT_PATH)
end

-- Cards waiting for a path (or anything overlapping it), first in line first.
function Coord.waiters(path: string): { string }
	local out = {}
	for _, w in wants() do
		if overlaps(w.path, path) and not table.find(out, w.card) then
			table.insert(out, w.card)
		end
	end
	return out
end

-- The time a path was last freed (by release or releasePath), from the log.
local function freedAt(path: string): number?
	local v = tools():FindFirstChild("Log") :: StringValue?
	local list = if v then decode(v.Value) or {} else {}
	for i = #list, 1, -1 do
		local e = list[i]
		if (e.k == "release" or e.k == "stale") and e.d and (e.d == "all claims" or overlaps(e.d, path)) then
			return e.t
		end
	end
	return nil
end

-- When the playtest lock was last taken (from the log). During a playtest nobody can reach Coord to
-- renew their place in the playtest queue, so a place counts as fresh if it was renewed recently OR
-- the card was already waiting when the last playtest started.
local function lastLockAt(): number?
	local v = tools():FindFirstChild("Log") :: StringValue?
	local list = if v then decode(v.Value) or {} else {}
	for i = #list, 1, -1 do
		if list[i].k == "lock" then
			return list[i].t
		end
	end
	return nil
end

local function playQueueFresh(w: Want): boolean
	if now() - w.touched <= PLAY_QUEUE_FRESH then
		return true
	end
	local locked = lastLockAt()
	return locked ~= nil and w.touched >= locked - PLAY_QUEUE_FRESH and now() - locked <= PLAYTEST_TTL
end

-- A waiter ahead of this card who still has the grace window on a just-freed path.
local function queuedAhead(card: string, path: string): Want?
	for _, w in wants() do
		if overlaps(w.path, path) then
			if w.card == card then
				return nil
			end
			local freed = freedAt(path)
			if freed and now() - freed <= WANT_GRACE then
				return w
			end
			return nil
		end
	end
	return nil
end

---- claiming ----

local function conflictsFor(card: string, paths: { string }): { Claim }
	local conflicts = {}
	for _, c in Coord.claims() do
		if c.card ~= card then
			for _, p in c.paths do
				for _, q in paths do
					if overlaps(p, q) and not table.find(conflicts, c) then
						table.insert(conflicts, c)
					end
				end
			end
		end
	end
	return conflicts
end

local function write(card: string, agent: string, paths: { string })
	local f = root()
	local v = f:FindFirstChild(key(card)) :: StringValue?
	local existing = if v then read(v) else nil
	local merged = if existing then table.clone(existing.paths) else {}
	local ss = if existing and existing.sharedSince then existing.sharedSince else {}
	for _, q in paths do
		if not table.find(merged, q) then
			table.insert(merged, q)
		end
		if Coord.isShared(q) and not ss[q] then
			ss[q] = now()
		end
	end
	local claim: Claim = {
		card = card,
		agent = agent,
		paths = merged,
		since = if existing then existing.since else now(),
		touched = now(),
		sharedSince = ss,
	}
	if not v then
		local nv = Instance.new("StringValue")
		nv.Name = key(card)
		nv.Parent = f
		v = nv
	end
	(v :: StringValue).Value = HttpService:JSONEncode(claim)
	for _, q in paths do
		Coord.unwant(card, q)
	end
	logEvent("claim", card, table.concat(paths, ", "))
end

-- Claim paths for a card. All or nothing: fails (returns false + the conflicting claims) if any path
-- overlaps another card's claim, or if another card is first in line for a path that was just freed
-- (that conflict is a pseudo-claim { card = waiter, agent = ..., paths = { path }, queued = true }).
-- Claiming again for the same card adds paths and refreshes it.
function Coord.claim(card: string, agent: string, paths: { string }): (boolean, { any })
	local conflicts: { any } = conflictsFor(card, paths)
	if #conflicts == 0 then
		for _, q in paths do
			local w = queuedAhead(card, q)
			if w then
				table.insert(conflicts, { card = w.card, agent = w.agent, paths = { w.path }, queued = true })
			end
		end
	end
	if #conflicts > 0 then
		return false, conflicts
	end
	write(card, agent, paths)
	return true, {}
end

-- Claim every path that is free, skip the held ones. For restyle / sweep cards that touch many parts
-- across other cards' areas. Returns (claimed paths, { [path] = holding card }).
function Coord.claimAvailable(card: string, agent: string, paths: { string }): ({ string }, { [string]: string })
	local claimed, refused = {}, {}
	for _, q in paths do
		local c = conflictsFor(card, { q })
		if #c > 0 then
			refused[q] = c[1].card
		else
			local w = queuedAhead(card, q)
			if w then
				refused[q] = w.card .. " (queued)"
			else
				table.insert(claimed, q)
			end
		end
	end
	if #claimed > 0 then
		write(card, agent, claimed)
	end
	return claimed, refused
end

-- Keep a long-running claim alive.
function Coord.touch(card: string)
	local v = root():FindFirstChild(key(card)) :: StringValue?
	local c = if v then read(v) else nil
	if v and c then
		c.touched = now()
		v.Value = HttpService:JSONEncode(c)
	end
end

-- Release all of a card's claims, its waits and its playtest lock. Returns true, plus the cards that
-- were waiting for any of those paths (tell them: they are next).
function Coord.release(card: string): (boolean, { string })
	local v = root():FindFirstChild(key(card)) :: StringValue?
	local waiting = {}
	if v then
		local c = read(v)
		if c then
			for _, p in c.paths do
				for _, w in Coord.waiters(p) do
					if w ~= card and not table.find(waiting, w) then
						table.insert(waiting, w)
					end
				end
				logEvent("release", card, p)
			end
		end
		v:Destroy()
	end
	Coord.unwant(card)
	Coord.unlockPlaytest(card)
	return true, waiting
end

-- Give up one path (for example a shared file after a short edit) and keep the rest.
-- Returns true if the card held that path, plus the cards waiting for it (tell them: they are next).
function Coord.releasePath(card: string, path: string): (boolean, { string })
	local v = root():FindFirstChild(key(card)) :: StringValue?
	local c = if v then read(v) else nil
	if not (v and c) then
		return false, {}
	end
	local i = table.find(c.paths, path)
	if not i then
		return false, {}
	end
	table.remove(c.paths, i)
	if c.sharedSince then
		c.sharedSince[path] = nil
	end
	if #c.paths == 0 then
		v:Destroy()
	else
		c.touched = now()
		v.Value = HttpService:JSONEncode(c)
	end
	logEvent("release", card, path)
	local waiting = {}
	for _, w in Coord.waiters(path) do
		if w ~= card then
			table.insert(waiting, w)
		end
	end
	return true, waiting
end

-- May this card edit this path? true if it holds it, or nobody does.
function Coord.mayEdit(card: string, path: string): (boolean, Claim?)
	local h = Coord.holder(path)
	return h == nil or h.card == card, h
end

---- fresh module copies ----

-- require() caches by instance. This requires a clone parented next to the original (so script.Parent
-- paths resolve), then removes the clone. Only this module is fresh: modules IT requires are still the
-- cached copies, so refresh those first (or use the replace-instance recipe in the skill).
function Coord.fresh(module: ModuleScript): any
	local c = module:Clone()
	c.Name = module.Name .. "_fresh"
	c.Parent = module.Parent
	local ok, res = pcall(require, c)
	c:Destroy()
	if not ok then
		error(res, 2)
	end
	return res
end

---- Playtest lock: only one agent may start play at a time (play takes over the whole Studio) ----

function Coord.playtestHolder(): Lock?
	local raw = tools():GetAttribute("PlaytestLock")
	if typeof(raw) ~= "string" or raw == "" then
		return nil
	end
	local l = decode(raw)
	if not l or now() - (l :: Lock).since > PLAYTEST_TTL then
		tools():SetAttribute("PlaytestLock", nil)
		return nil
	end
	return l :: Lock
end

-- Take the lock. Returns true, or false + the current holder. Also refused while another card holds a
-- shared file (it is in the middle of a short edit that play would cut off): then the "holder" returned
-- is { card, agent, since, sharedEdit = path }. Wait and retry, as for a held lock.
function Coord.lockPlaytest(card: string, agent: string): (boolean, any)
	local h = Coord.playtestHolder()
	if h and h.card ~= card then
		Coord.want(card, agent, PLAY_PATH) -- join (or stay in) the playtest queue
		return false, h
	end
	-- the holder renewing: refused once it has held the lock MAX_HOLD in one go while others queue
	if h and h.card == card and now() - ((h :: any).first or h.since) > MAX_HOLD then
		for _, w in wants() do
			if w.path == PLAY_PATH and w.card ~= card and playQueueFresh(w) then
				-- hand the lock on: the holder must stop play now and queue like everyone else
				tools():SetAttribute("PlaytestLock", nil)
				logEvent("yield", card, "playtest (max hold, " .. w.card .. " waiting)")
				Coord.want(card, agent, PLAY_PATH)
				return false, { card = w.card, agent = w.agent, since = w.since, queued = true, maxHold = true }
			end
		end
	end
	if not h then
		for _, c in Coord.claims() do
			if c.card ~= card and c.sharedSince then
				for p, since in c.sharedSince do
					Coord.want(card, agent, PLAY_PATH)
					return false, { card = c.card, agent = c.agent, since = since, sharedEdit = p }
				end
			end
		end
		for _, w in wants() do
			if w.path == EDIT_PATH and w.card ~= card and now() - w.since <= EDIT_WINDOW then
				Coord.want(card, agent, PLAY_PATH)
				return false, { card = w.card, agent = w.agent, since = w.since, editWindow = true }
			end
		end
		-- cooldown: the card that just released can't grab it straight back
		local lastRaw = tools():GetAttribute("LastUnlock")
		local last = if typeof(lastRaw) == "string" then decode(lastRaw) else nil
		if last and last.card == card and now() - last.t < RELOCK_COOLDOWN then
			Coord.want(card, agent, PLAY_PATH)
			return false, { card = card, agent = agent, since = last.t, cooldown = RELOCK_COOLDOWN - (now() - last.t) }
		end
		-- edit gap: for EDIT_GAP after ANY unlock nobody may lock, so cards that need Edit (big writes) can reach
		-- the Edit datamodel and call editWindow, which then holds the lock off (lead, 2026-11-27: back-to-back
		-- playtests starved boxes#28's writes for 15 minutes)
		if last and now() - last.t < EDIT_GAP then
			Coord.want(card, agent, PLAY_PATH)
			return false, { card = last.card, since = last.t, editGap = EDIT_GAP - (now() - last.t) }
		end
		-- fairness: the first card still retrying in the playtest queue goes first
		for _, w in wants() do
			if w.path == PLAY_PATH and playQueueFresh(w) then
				if w.card ~= card then
					Coord.want(card, agent, PLAY_PATH)
					return false, { card = w.card, agent = w.agent, since = w.since, queued = true }
				end
				break
			end
		end
	end
	Coord.unwant(card, PLAY_PATH)
	tools():SetAttribute("PlaytestLock", HttpService:JSONEncode({ card = card, agent = agent, since = now(), first = if h then ((h :: any).first or h.since) else now() }))
	if not h then
		logEvent("lock", card, "playtest")
	end
	return true, nil
end

-- Returns true if this card held the lock (and now doesn't).
function Coord.unlockPlaytest(card: string): boolean
	local h = Coord.playtestHolder()
	if h and h.card == card then
		tools():SetAttribute("PlaytestLock", nil)
		tools():SetAttribute("LastUnlock", HttpService:JSONEncode({ card = card, t = now() }))
		logEvent("unlock", card, "playtest")
		return true
	end
	return false
end

-- A picture of who holds what and who waits, for agents and for the person reading Explorer.
function Coord.summary(): string
	local lines = {}
	local h = Coord.playtestHolder()
	table.insert(lines, if h then string.format("playtest: %s (%s, %ds)", h.card, h.agent, now() - h.since) else "playtest: free")
	for _, c in Coord.claims() do
		local parts = {}
		for _, p in c.paths do
			local since = c.sharedSince and c.sharedSince[p]
			table.insert(parts, if since then string.format("SHARED %s (%dm)", p, (now() - since) // 60) else p)
		end
		table.insert(lines, string.format("%s (%s): %s", c.card, c.agent, table.concat(parts, ", ")))
	end
	for _, w in wants() do
		table.insert(lines, string.format("waiting: %s -> %s (%ds)", w.card, w.path, now() - w.since))
	end
	return table.concat(lines, "\n")
end

return Coord

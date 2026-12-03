-- Gate plugin, phase 0: the read-only mirror.
--
-- Sends the text of every script in this place to `gate serve` on 127.0.0.1, which commits it
-- to git (branch studio/<placeId>). This plugin never writes to the place: it only reads
-- scripts and Coord claims (ServerStorage.AgentTools.Claims).
--
-- Turn it on or off per place with the Gate toolbar button. It remembers the choice per place.
-- Only one Studio per place needs it: Team Create already brings everyone's edits to that one.

local HttpService = game:GetService("HttpService")
local RunService = game:GetService("RunService")
local StudioService = game:GetService("StudioService")
local ServerStorage = game:GetService("ServerStorage")

if RunService:IsRunning() then
	return -- playtest Server/Client DataModels: nothing to mirror
end

local PROTOCOL = 1
local PORT = tonumber(plugin:GetSetting("GatePort")) or 34880
local BASE = "http://127.0.0.1:" .. PORT .. "/gate/"
local SWEEP_SECONDS = 3
local HEARTBEAT_SECONDS = 10
local CHUNK_BYTES = 1000000
local PER_FRAME = 250
local CLAIM_MEMORY_SECONDS = 120
local SETTING = "GateMirror_" .. tostring(game.PlaceId)
-- Tells gate serve this Studio apart from another one on the same computer.
local CLIENT = HttpService:GenerateGUID(false)

local ROOT_NAMES = {
	"Workspace", "ReplicatedFirst", "ReplicatedStorage", "ServerScriptService", "ServerStorage",
	"StarterGui", "StarterPack", "StarterPlayer", "Lighting", "SoundService", "Teams",
	"TextChatService", "Chat", "MaterialService", "LocalizationService",
}

-- In a fixed order, so ids follow the same order every session.
local rootList: { Instance } = {}
local roots: { [Instance]: boolean } = {}
for _, name in ROOT_NAMES do
	local ok, svc = pcall(function()
		return game:FindFirstChildOfClass(name) or game:FindFirstChild(name)
	end)
	if ok and svc and not roots[svc] then
		roots[svc] = true
		table.insert(rootList, svc)
	end
end

local function isScript(i: Instance): boolean
	return i:IsA("BaseScript") or i:IsA("ModuleScript")
end

-- Per-session instance ids, held strongly so a folder keeps its id while it exists, and pruned
-- after each sweep. First assigned in Studio's child order (see start), so duplicate-named
-- siblings keep their ~2/~3 between sessions.
local ids: { [Instance]: number } = {}
local nextId = 0
local seen: { [Instance]: boolean } = {}
local function idOf(i: Instance): number
	seen[i] = true
	local v = ids[i]
	if not v then
		nextId += 1
		v = nextId
		ids[i] = v
	end
	return v
end

local tracked: { [Instance]: boolean } = {}
local sentSource: { [Instance]: string } = {}
local sentKey: { [Instance]: string } = {}
local sentId: { [Instance]: number } = {}
-- Ids of deleted scripts not yet acknowledged by gate serve; resent until a post succeeds.
local pendingRemoved: { [number]: boolean } = {}

local function runContextOf(s: Instance): string?
	if s.ClassName ~= "Script" then
		return nil
	end
	local ok, rc = pcall(function()
		return (s :: any).RunContext.Name
	end)
	return if ok then rc else nil
end

-- The chain from the service down to the script, and a key that changes whenever anything
-- that decides the script's file changes (ids, names, run context).
local function chainOf(s: Instance): ({ any }?, string?)
	local links = {}
	local node: Instance? = s
	while node and node.Parent ~= game do
		table.insert(links, 1, node)
		node = node.Parent
	end
	if not node or not roots[node] then
		return nil, nil
	end
	table.insert(links, 1, node)
	local chain, keyParts = {}, {}
	for i, inst in links do
		local id = idOf(inst)
		chain[i] = { id = id, name = inst.Name, class = inst.ClassName }
		keyParts[i] = id .. ":" .. inst.Name
	end
	table.insert(keyParts, "rc:" .. (runContextOf(s) or ""))
	return chain, table.concat(keyParts, "\0")
end

local function track(i: Instance)
	if isScript(i) then
		tracked[i] = true
	end
end

-- Coord claims seen recently, so an edit made under a claim released a moment later is still
-- credited. Only well-formed entries are sent.
local recentClaims: { [string]: { claim: any, seen: number } } = {}
local function claimsNow(): { any }
	local tools = ServerStorage:FindFirstChild("AgentTools")
	local folder = tools and tools:FindFirstChild("Claims")
	local now = os.clock()
	if folder then
		for _, v in folder:GetChildren() do
			if v:IsA("StringValue") then
				local ok, c = pcall(HttpService.JSONDecode, HttpService, v.Value)
				if ok and type(c) == "table" and type(c.card) == "string" then
					local paths = {}
					if type(c.paths) == "table" then
						for _, p in c.paths do
							if type(p) == "string" then
								table.insert(paths, p)
							end
						end
					end
					recentClaims[v.Name] = {
						claim = { card = c.card, agent = tostring(c.agent or ""), paths = paths },
						seen = now,
					}
				end
			end
		end
	end
	local list = {}
	for key, r in recentClaims do
		if now - r.seen > CLAIM_MEMORY_SECONDS then
			recentClaims[key] = nil
		else
			table.insert(list, r.claim)
		end
	end
	return list
end

local session: string? = nil
local running = false
local generation = 0
local lastProblem: string? = nil
local lastSent = 0

local function say(msg: string)
	print("[Gate] " .. msg)
end

local function problem(msg: string)
	if msg ~= lastProblem then
		lastProblem = msg
		warn("[Gate] " .. msg)
	end
end

local function request(method: string, path: string, body: any?): (boolean, number, any)
	local encoded = nil
	if body ~= nil then
		local okEnc, e = pcall(HttpService.JSONEncode, HttpService, body)
		if not okEnc then
			return false, -1, "couldn't encode the request: " .. tostring(e)
		end
		encoded = e
	end
	local ok, res = pcall(HttpService.RequestAsync, HttpService, {
		Url = BASE .. path,
		Method = method,
		Headers = { ["Content-Type"] = "application/json" },
		Body = encoded,
	})
	if not ok then
		return false, 0, tostring(res)
	end
	local decoded = nil
	pcall(function()
		decoded = HttpService:JSONDecode(res.Body)
	end)
	return res.Success, res.StatusCode, decoded
end

local function begin(): boolean
	local userId = 0
	pcall(function()
		userId = StudioService:GetUserId()
	end)
	local ok, code, v = request("POST", "begin", {
		protocol = PROTOCOL,
		placeId = game.PlaceId,
		placeName = game.Name,
		userId = userId,
		client = CLIENT,
	})
	if not ok then
		if code == 0 then
			problem("can't reach gate serve on 127.0.0.1:" .. PORT .. " (" .. tostring(v) .. ")")
		else
			problem("gate serve refused this place: " .. tostring(if type(v) == "table" then v.error else v))
		end
		return false
	end
	session = v.session
	table.clear(sentSource)
	table.clear(sentKey)
	table.clear(sentId)
	table.clear(pendingRemoved)
	lastProblem = nil
	return true
end

-- Sends one batch to `forSession`. On success the scripts in it count as sent.
local function post(forSession: string, batch: { any }, insts: { Instance }, keys: { string }, initialDone: boolean): boolean
	if session ~= forSession then
		return false
	end
	local removed = {}
	for id in pendingRemoved do
		table.insert(removed, id)
	end
	local ok, code, v = request("POST", "scripts", {
		session = forSession,
		scripts = batch,
		removed = removed,
		claims = claimsNow(),
		initialDone = initialDone,
	})
	if session ~= forSession then
		return false -- stopped or restarted while the request was out
	end
	if not ok then
		if code == 409 then
			session = nil -- gate restarted: begin again with a full upload
		elseif code == 0 then
			problem("lost gate serve (" .. tostring(v) .. "), retrying")
		else
			problem("gate serve answered " .. code .. ": " .. tostring(if type(v) == "table" then v.error else v))
		end
		return false
	end
	for _, id in removed do
		pendingRemoved[id] = nil
	end
	for i, inst in insts do
		sentSource[inst] = batch[i].source
		sentKey[inst] = keys[i]
		sentId[inst] = batch[i].id
	end
	if type(v) == "table" and v.errors and #v.errors > 0 then
		problem("gate serve skipped scripts: " .. table.concat(v.errors, "; "))
	elseif lastProblem then
		lastProblem = nil
		say("connected again")
	end
	lastSent = os.clock()
	return true
end

-- Finds what changed since the last send and sends it in chunks. Gives up (false) as soon as
-- the run or the session it started with is gone.
local function sweep(myGeneration: number, initial: boolean): boolean
	local forSession = session :: string
	local function current(): boolean
		return running and generation == myGeneration and session == forSession
	end
	local list = {}
	for s in tracked do
		table.insert(list, s)
	end
	local batch, insts, keys, bytes = {}, {}, {}, 0
	local function flush(last: boolean): boolean
		local okSend = post(forSession, batch, insts, keys, initial and last)
		batch, insts, keys, bytes = {}, {}, {}, 0
		return okSend
	end
	local started = os.clock()
	table.clear(seen)
	for n, s in list do
		if n % PER_FRAME == 0 then
			task.wait()
			if not current() then
				return false
			end
		end
		local chain, key = nil, nil
		if s.Parent then
			chain, key = chainOf(s)
		end
		if not chain then
			tracked[s] = nil
			if sentId[s] then
				pendingRemoved[sentId[s]] = true
				sentSource[s], sentKey[s], sentId[s] = nil, nil, nil
			end
		else
			local okSrc, src = pcall(function()
				return (s :: any).Source
			end)
			if okSrc and (src ~= sentSource[s] or key ~= sentKey[s]) then
				table.insert(batch, { id = idOf(s), chain = chain, runContext = runContextOf(s), source = src })
				table.insert(insts, s)
				table.insert(keys, key :: string)
				bytes += #src + 200
				if bytes >= CHUNK_BYTES and not flush(false) then
					return false
				end
			end
		end
	end
	if not current() then
		return false
	end
	-- Forget ids of instances no longer on any script's chain.
	for inst in ids do
		if not seen[inst] then
			ids[inst] = nil
		end
	end
	if initial or #batch > 0 or next(pendingRemoved) ~= nil or os.clock() - lastSent > HEARTBEAT_SECONDS then
		if not flush(true) then
			return false
		end
	end
	if initial then
		local count = 0
		for _ in sentSource do
			count += 1
		end
		say(string.format("mirroring %s: %d scripts sent in %.1fs", game.Name, count, os.clock() - started))
	end
	return true
end

local toolbar = plugin:CreateToolbar("Gate")
local button = toolbar:CreateButton("Gate mirror", "Mirror this place's scripts to git through gate serve", "")
button.ClickableWhenViewportHidden = true

local connections: { RBXScriptConnection } = {}

local function start()
	if running then
		return
	end
	running = true
	generation += 1
	local my = generation
	button:SetActive(true)
	for _, svc in rootList do
		for _, d in svc:GetDescendants() do
			if isScript(d) then
				tracked[d] = true
				chainOf(d) -- hands out ids in Studio's child order
			end
		end
		table.insert(connections, svc.DescendantAdded:Connect(track))
	end
	task.spawn(function()
		while running and generation == my do
			local ok, err = pcall(function()
				if not session then
					if begin() and generation == my and not sweep(my, true) then
						session = nil
					end
				else
					sweep(my, false)
				end
			end)
			if not ok then
				problem("mirror error: " .. tostring(err))
				session = nil
			end
			task.wait(if session then SWEEP_SECONDS else 5)
		end
	end)
end

local function stop()
	running = false
	generation += 1
	session = nil
	button:SetActive(false)
	for _, c in connections do
		c:Disconnect()
	end
	table.clear(connections)
	table.clear(tracked)
end

button.Click:Connect(function()
	if running then
		stop()
		plugin:SetSetting(SETTING, false)
		say("mirror off for this place")
	else
		plugin:SetSetting(SETTING, true)
		start()
	end
end)

plugin.Unloading:Connect(stop)

if plugin:GetSetting(SETTING) == true then
	start()
end

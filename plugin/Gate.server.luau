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

local ROOT_NAMES = {
	"Workspace", "ReplicatedFirst", "ReplicatedStorage", "ServerScriptService", "ServerStorage",
	"StarterGui", "StarterPack", "StarterPlayer", "Lighting", "SoundService", "Teams",
	"TextChatService", "Chat", "MaterialService", "LocalizationService",
}

local roots: { [Instance]: boolean } = {}
for _, name in ROOT_NAMES do
	local ok, svc = pcall(function()
		return game:FindFirstChildOfClass(name) or game:FindFirstChild(name)
	end)
	if ok and svc then
		roots[svc] = true
	end
end

local function isScript(i: Instance): boolean
	return i:IsA("BaseScript") or i:IsA("ModuleScript")
end

-- Per-session instance ids. Assigned in the order the sweep meets instances, which follows
-- Studio's child order, so duplicate-named siblings keep their ~2/~3 between sessions.
local ids: { [Instance]: number } = setmetatable({}, { __mode = "k" }) :: any
local nextId = 0
local function idOf(i: Instance): number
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
	return chain, table.concat(keyParts, "\0")
end

local function runContextOf(s: Instance): string?
	if s.ClassName ~= "Script" then
		return nil
	end
	local ok, rc = pcall(function()
		return (s :: any).RunContext.Name
	end)
	return if ok then rc else nil
end

local function track(i: Instance)
	if isScript(i) then
		tracked[i] = true
	end
end

-- Coord claims seen recently, so an edit made under a claim released a moment later is still credited.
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
					recentClaims[v.Name] = {
						claim = { card = c.card, agent = tostring(c.agent or ""), paths = c.paths or {} },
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
	local ok, res = pcall(HttpService.RequestAsync, HttpService, {
		Url = BASE .. path,
		Method = method,
		Headers = { ["Content-Type"] = "application/json" },
		Body = if body ~= nil then HttpService:JSONEncode(body) else nil,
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
	})
	if not ok then
		if code == 0 then
			problem("can't reach gate serve on 127.0.0.1:" .. PORT .. " (" .. tostring(v) .. ")")
		else
			problem("gate serve refused this place: " .. tostring(v and v.error or code))
		end
		return false
	end
	session = v.session
	table.clear(sentSource)
	table.clear(sentKey)
	table.clear(sentId)
	lastProblem = nil
	return true
end

-- Sends one batch. On success the scripts in it count as sent.
local function post(batch: { any }, insts: { Instance }, keys: { string }, removed: { number }, initialDone: boolean): boolean
	local ok, code, v = request("POST", "scripts", {
		session = session,
		scripts = batch,
		removed = removed,
		claims = claimsNow(),
		initialDone = initialDone,
	})
	if not ok then
		if code == 409 then
			session = nil -- gate restarted: begin again with a full upload
		elseif code == 0 then
			problem("lost gate serve (" .. tostring(v) .. "), retrying")
		else
			problem("gate serve answered " .. code .. ": " .. tostring(v and v.error))
		end
		return false
	end
	for i, inst in insts do
		sentSource[inst] = batch[i].source
		sentKey[inst] = keys[i]
		sentId[inst] = batch[i].id
	end
	if v and v.errors and #v.errors > 0 then
		problem("gate serve skipped scripts: " .. table.concat(v.errors, "; "))
	elseif lastProblem then
		lastProblem = nil
		say("connected again")
	end
	lastSent = os.clock()
	return true
end

-- Finds what changed since the last send and sends it in chunks.
local function sweep(initial: boolean): boolean
	local list = {}
	for s in tracked do
		table.insert(list, s)
	end
	local removed = {}
	local batch, insts, keys, bytes = {}, {}, {}, 0
	local function flush(last: boolean): boolean
		local okSend = post(batch, insts, keys, removed, initial and last)
		batch, insts, keys, bytes, removed = {}, {}, {}, 0, {}
		return okSend
	end
	local started = os.clock()
	for n, s in list do
		if n % PER_FRAME == 0 then
			task.wait()
			if not running or not session then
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
				table.insert(removed, sentId[s])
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
	if initial or #batch > 0 or #removed > 0 or os.clock() - lastSent > HEARTBEAT_SECONDS then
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
	button:SetActive(true)
	for svc in roots do
		for _, d in svc:GetDescendants() do
			track(d)
		end
		table.insert(connections, svc.DescendantAdded:Connect(track))
	end
	task.spawn(function()
		while running do
			if not session then
				if begin() then
					if not sweep(true) then
						session = nil
					end
				end
				task.wait(if session then SWEEP_SECONDS else 5)
			else
				sweep(false)
				task.wait(SWEEP_SECONDS)
			end
		end
	end)
end

local function stop()
	running = false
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

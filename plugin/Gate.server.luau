-- Gate plugin: connects this place to `gate serve` on 127.0.0.1.
--
-- Mirror: sends the text of every script (and its GateHash stamp) to gate serve, which knows
-- what Studio really holds and can commit it to git (branch studio/<placeId>).
-- Delivery: polls gate serve for pushes and applies them script by script. Every write is a
-- compare-and-swap: it lands only if the script's text is still exactly what gate saw, so a
-- teammate's edit is never overwritten (gate merged it in already, or refused that script).
-- Gate only ever deletes scripts it stamped and whose text it saw, and empty folders it created
-- (marked GateFolder) that carry nothing else. A swap (an index file appeared or went, or a
-- script changed class) replaces one of gate's own instances and moves its children across.
--
-- On by default: it connects whenever a gate serve is running, and stays quiet when none is.
-- Turn it off per place with the Gate toolbar button (Plugins tab); it remembers that.
-- Only one Studio per place needs it: Team Create already brings everyone's edits to that one.
--
-- Copies (protocol 5): a local copy gate made carries ServerStorage attributes GateCopy (its id)
-- and GateCopySourcePlace. The plugin then begins a copy session (gate serve pushes the agent's
-- code into it and never commits it to the mirror) and keys its on/off setting by the copy id.
-- It never closes Studio: plugins can't (game:Shutdown() lacks the LocalUser capability), so
-- gate serve stops a copy by killing its Studio.
-- Every request it makes is gate serve's heartbeat for the copy: the outbox poll every 0.5 s,
-- and a scripts post at least every 10 s.
--
-- The landed record (protocol 6, `gate land`): in a real place (never a copy) ServerStorage
-- carries GateLanded_<repoId> (the commit last landed from that repo), GateLandLease_<repoId>
-- (who is landing now) and GateMinGate (the oldest gate allowed to push). The plugin reports
-- them with begin, every scripts post and every record job's report, and runs record jobs:
-- reads and compare-and-swap writes of only these attributes, all in one step (no yield between
-- a check and its write), timed with workspace:GetServerTimeNow().
--
-- Activity (copies only): each scripts post says whether Studio is in a play session
-- (StudioTestService.EditModeActive false, or RunService running for Run) and how many edits it
-- saw since the last post (a change of either posts at the next sweep), and while
-- Play runs the plugin in Play's server DataModel posts /gate/activity every 5 s. gate serve
-- then never counts the copy as idle, so its low-RAM watchdog stops a copy nobody uses first.
--
-- gate test: a test place (copy id test-<n>) gets an outbox answer {test = args}. The plugin
-- then calls StudioTestService:ExecuteRunModeAsync({gate = args}); in the run-mode DataModel
-- this plugin runs Jest (runCLI over args.roots), posts a compact result to /gate/test/result
-- and calls EndTest. The edit-mode side posts what ExecuteRunModeAsync returned as well; gate
-- serve takes the first. The args are under `gate` and never set `test = true`, so other test
-- runner plugins (jest-roblox's) stand down.

local HttpService = game:GetService("HttpService")
local RunService = game:GetService("RunService")
local StudioService = game:GetService("StudioService")
local ScriptEditorService = game:GetService("ScriptEditorService")
local ServerStorage = game:GetService("ServerStorage")
local ChangeHistoryService = game:GetService("ChangeHistoryService")
local StudioTestService = game:GetService("StudioTestService")

-- gate test, run-mode side ---------------------------------------------------------------------

local function gateTestArgs(): any
	local ok, args = pcall(function()
		return StudioTestService:GetTestArgs()
	end)
	if ok and type(args) == "table" and type(args.gate) == "table" then
		return args.gate
	end
	return nil
end

local function cleanMessage(s: any): string
	local text = string.gsub(tostring(s or ""), "\27%[[%d;]*m", "")
	if #text > 4000 then
		text = string.sub(text, 1, 4000) .. "\n..."
	end
	return text
end

local function findPath(path: string): Instance
	local parts = string.split(path, "/")
	local current: Instance? = nil
	pcall(function()
		current = game:FindService(parts[1])
	end)
	current = current or game:FindFirstChild(parts[1])
	assert(current, "the test place has no " .. parts[1])
	for i = 2, #parts do
		current = (current :: Instance):FindFirstChild(parts[i])
		assert(current, "the test place has no " .. table.concat(parts, "/", 1, i))
	end
	return current :: Instance
end

-- Runs Jest over the test roots and returns the compact result gate serve reads.
local function runJest(g: any): { [string]: any }
	if not pcall(function()
		loadstring("return true")
	end) then
		error("loadstring is off in the test place (ServerScriptService.LoadStringEnabled); Jest needs it")
	end
	local jestModule = findPath(g.jestPath)
	local Jest = (require :: any)(jestModule)
	local projects = {}
	for _, r in g.roots do
		table.insert(projects, findPath(r))
	end
	local argv: { [string]: any } = { ci = true, passWithNoTests = true }
	if type(g.testNamePattern) == "string" then
		argv.testNamePattern = g.testNamePattern
	end
	if type(g.testPathPattern) == "table" and #g.testPathPattern > 0 then
		argv.testPathPattern = g.testPathPattern
	end
	local out = Jest.runCLI(script, argv, projects):expect()
	local res = out.results
	local tests, suites = {}, {}
	for _, suite in res.testResults or {} do
		local file = tostring(suite.testFilePath)
		local execError = suite.testExecError
		local err = nil
		if execError ~= nil then
			err = cleanMessage(if type(execError) == "table" then execError.message or suite.failureMessage else execError)
		end
		table.insert(suites, { file = file, error = err })
		for _, t in suite.testResults or {} do
			local msgs = {}
			for _, m in t.failureMessages or {} do
				table.insert(msgs, cleanMessage(m))
			end
			table.insert(tests, {
				file = file,
				name = t.fullName,
				status = t.status,
				failureMessages = msgs,
				durationMs = t.duration,
			})
		end
	end
	return {
		numPassed = res.numPassedTests,
		numFailed = res.numFailedTests,
		numPending = res.numPendingTests,
		numTodo = res.numTodoTests,
		numTotal = res.numTotalTests,
		numSuites = res.numTotalTestSuites,
		numFailedSuites = res.numFailedTestSuites,
		tests = tests,
		suites = suites,
	}
end

local function runGateTest(g: any)
	local port = tonumber(plugin:GetSetting("GatePort")) or 34880
	local ok, result = pcall(runJest, g)
	if not ok then
		result = { error = tostring(result) }
	end
	local okEncode, encoded = pcall(HttpService.JSONEncode, HttpService, { id = g.id, nonce = g.nonce, result = result, via = "run" })
	if not okEncode then
		-- a result Jest filled with something JSON can't carry: still report, never hang the run
		result = { error = "couldn't encode the test result: " .. tostring(encoded) }
		encoded = HttpService:JSONEncode({ id = g.id, nonce = g.nonce, result = result, via = "run" })
	end
	local posted, err = pcall(HttpService.RequestAsync, HttpService, {
		Url = "http://127.0.0.1:" .. port .. "/gate/test/result",
		Method = "POST",
		Headers = { ["Content-Type"] = "application/json" },
		Body = encoded,
	})
	if not posted then
		warn("[Gate] couldn't send the test result to gate serve: " .. tostring(err))
	end
	pcall(function()
		StudioTestService:EndTest({ gateResult = result })
	end)
end

if RunService:IsRunning() or not RunService:IsEdit() then
	-- Playtest Server/Client DataModels: nothing to mirror. In a gate test place's run mode,
	-- run the tests gate serve asked for. The plugin may load before the run-mode DataModel
	-- is running (as jest-roblox's runner allows for): wait for it. In any other gate copy, the
	-- Play server DataModel tells gate serve every few seconds that the copy is playing (the
	-- DataModel, and this loop with it, goes away when the test stops).
	local copyId = ServerStorage:GetAttribute("GateCopy")
	if type(copyId) == "string" and string.match(copyId, "^test%-") then
		local runningBy = os.clock() + 10
		while not RunService:IsRunning() and os.clock() < runningBy do
			task.wait(0.05)
		end
		if not (RunService:IsRunning() and RunService:IsServer()) then
			return
		end
		local args = gateTestArgs()
		local deadline = os.clock() + 5
		while args == nil and os.clock() < deadline do
			task.wait(0.1)
			args = gateTestArgs()
		end
		if args then
			runGateTest(args)
		end
	elseif
		RunService:IsServer()
		and type(copyId) == "string"
		and copyId ~= ""
		and plugin:GetSetting("GateCopy_" .. copyId) ~= false
	then
		local url = "http://127.0.0.1:" .. (tonumber(plugin:GetSetting("GatePort")) or 34880) .. "/gate/activity"
		local body = HttpService:JSONEncode({ id = copyId })
		task.spawn(function()
			while true do
				pcall(HttpService.RequestAsync, HttpService, {
					Url = url,
					Method = "POST",
					Headers = { ["Content-Type"] = "application/json" },
					Body = body,
				})
				task.wait(5)
			end
		end)
	end
	return
end

local PROTOCOL = 6
local STAMP = "GateHash"
-- Set on every container gate creates (or adopts): gate may delete it again once it is empty.
local DIR_MARK = "GateFolder"
-- Studio refuses .Source assignments of this many characters or more; UpdateSourceAsync takes them.
local SOURCE_LIMIT = 200000
local POLL_SECONDS = 0.5
local PORT = tonumber(plugin:GetSetting("GatePort")) or 34880
local BASE = "http://127.0.0.1:" .. PORT .. "/gate/"
local SWEEP_SECONDS = 3
local HEARTBEAT_SECONDS = 10
local CHUNK_BYTES = 1000000
local PER_FRAME = 250
local CLAIM_MEMORY_SECONDS = 120
-- The copy marker gate writes into a copy's file; serve refuses it in a real (published) place.
local COPY_ID = ServerStorage:GetAttribute("GateCopy")
local COPY_SOURCE = ServerStorage:GetAttribute("GateCopySourcePlace")
local IS_COPY = type(COPY_ID) == "string" and COPY_ID ~= ""
-- The landed record's attributes (see the top); record ops touch nothing else.
local MIN_GATE = "GateMinGate"
local RECORD_PREFIXES = { "GateLanded_", "GateLandLease_" }
-- Every copy has PlaceId 0, so a copy's setting is keyed by its id.
local SETTING = if IS_COPY then "GateCopy_" .. COPY_ID else "GateMirror_" .. tostring(game.PlaceId)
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
-- Containers reported to gate serve besides scripts: every one marked DIR_MARK, and every one a
-- dir op found, so serve sees folders that hold no scripts.
local folders: { [Instance]: boolean } = {}
local sentFolderKey: { [Instance]: string } = {}
local sentFolderId: { [Instance]: number } = {}
local sentSource: { [Instance]: string } = {}
local sentKey: { [Instance]: string } = {}
local sentStamp: { [Instance]: string | false } = {} -- false = sent without a stamp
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
	table.insert(keyParts, "st:" .. tostring(s:GetAttribute(STAMP) or ""))
	return chain, table.concat(keyParts, "\0")
end

local function track(i: Instance)
	if isScript(i) then
		tracked[i] = true
	elseif i:GetAttribute(DIR_MARK) == true then
		folders[i] = true
	end
end

-- Attributes (other than DIR_MARK) or tags: things gate never sets on a container.
local function hasExtras(i: Instance): boolean
	for name in i:GetAttributes() do
		if name ~= DIR_MARK then
			return true
		end
	end
	return #i:GetTags() > 0
end

local function isGateFolder(i: Instance): boolean
	return i.ClassName == "Folder" and i:GetAttribute(DIR_MARK) == true
end

-- Whether a folder holds or carries something gate didn't write. Scripts don't count: gate
-- serve sees those itself.
local function foreignOf(f: Instance): boolean
	if hasExtras(f) then
		return true
	end
	for _, c in f:GetChildren() do
		if not isScript(c) and not isGateFolder(c) then
			return true
		end
	end
	return false
end

-- Whether an unmarked container is gate's to take over: no attributes or tags, and nothing in
-- it but stamped scripts and plain folders (gate 0.2.x created folders without marking them).
local function adoptable(i: Instance): boolean
	if hasExtras(i) then
		return false
	end
	for _, d in i:GetDescendants() do
		if isScript(d) then
			if d:GetAttribute(STAMP) == nil then
				return false
			end
		elseif d.ClassName ~= "Folder" or hasExtras(d) then
			return false
		end
	end
	return true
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
-- Edits seen since the last successful scripts post (reported as activity in a copy).
local editCount = 0
local function noteEdit()
	editCount += 1
end
for _, name in { "OnRecordingFinished", "OnUndo", "OnRedo" } do
	pcall(function()
		(ChangeHistoryService :: any)[name]:Connect(noteEdit)
	end)
end

-- True while Studio is in a play session, nil if it can't be read. Play and multiplayer tests
-- run in other DataModels, so this (edit) one sees them only through
-- StudioTestService.EditModeActive (false while a test runs); Run simulates here, so
-- RunService:IsRunning() turns true.
local function playingNow(): boolean?
	if RunService:IsRunning() then
		return true
	end
	local ok, active = pcall(function()
		return (game:GetService("StudioTestService") :: any).EditModeActive
	end)
	if ok and type(active) == "boolean" then
		return not active
	end
	return nil
end
-- The play state the last successful scripts post reported (a change posts at once).
local reportedPlaying: boolean? = nil
local everConnected = false

-- Whether `name` is one of the landed record's attributes (a repoId: 1-40 letters, digits, _).
local function isRecordAttr(name: string): boolean
	if name == MIN_GATE then
		return true
	end
	for _, prefix in RECORD_PREFIXES do
		if string.sub(name, 1, #prefix) == prefix then
			local id = string.sub(name, #prefix + 1)
			return #id >= 1 and #id <= 40 and string.match(id, "^[%w_]+$") ~= nil
		end
	end
	return false
end

-- The record attributes as text, for gate serve; nil in a copy (a copy has no landed record).
local function gateAttrs(): { [string]: string }?
	if IS_COPY then
		return nil
	end
	local out = {}
	for name, value in ServerStorage:GetAttributes() do
		if isRecordAttr(name) and (type(value) == "string" or type(value) == "number") then
			out[name] = tostring(value)
		end
	end
	return out
end

-- Server time in seconds (PC clocks drift from it); the PC clock only if Studio has none.
local function serverNow(): number
	local ok, t = pcall(function()
		return workspace:GetServerTimeNow()
	end)
	if ok and type(t) == "number" and t > 1e9 then
		return t
	end
	return DateTime.now().UnixTimestampMillis / 1000
end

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
	local body: { [string]: any } = {
		protocol = PROTOCOL,
		placeId = game.PlaceId,
		placeName = game.Name,
		userId = userId,
		client = CLIENT,
		gateAttrs = gateAttrs(),
	}
	if IS_COPY then
		body.copy = { id = COPY_ID, sourcePlace = if type(COPY_SOURCE) == "number" then COPY_SOURCE else nil }
	end
	body.features = { "test" }
	local ok, code, v = request("POST", "begin", body)
	if not ok then
		if code == 0 then
			-- No gate serve running is the normal state: only say so after losing one.
			if everConnected then
				problem("can't reach gate serve on 127.0.0.1:" .. PORT .. " (" .. tostring(v) .. ")")
			end
		else
			problem("gate serve refused this place: " .. tostring(if type(v) == "table" then v.error else v))
		end
		return false
	end
	session = v.session
	everConnected = true
	table.clear(sentSource)
	table.clear(sentKey)
	table.clear(sentStamp)
	table.clear(sentId)
	table.clear(sentFolderKey)
	table.clear(sentFolderId)
	table.clear(pendingRemoved)
	lastProblem = nil
	return true
end

-- Sends one batch to `forSession`. On success the scripts and folders in it count as sent.
local function post(
	forSession: string,
	batch: { any },
	insts: { Instance },
	keys: { string },
	initialDone: boolean,
	folderBatch: { any },
	folderInsts: { Instance },
	folderKeys: { string }
): boolean
	if session ~= forSession then
		return false
	end
	local removed = {}
	for id in pendingRemoved do
		table.insert(removed, id)
	end
	local body: { [string]: any } = {
		session = forSession,
		scripts = batch,
		folders = folderBatch,
		removed = removed,
		claims = claimsNow(),
		initialDone = initialDone,
		gateAttrs = gateAttrs(),
	}
	local edits = editCount
	local playing = playingNow()
	if IS_COPY then
		body.activity = { playing = playing, edits = edits }
	end
	local ok, code, v = request("POST", "scripts", body)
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
	editCount = math.max(0, editCount - edits)
	reportedPlaying = playing
	for i, inst in insts do
		sentSource[inst] = batch[i].source
		sentKey[inst] = keys[i]
		sentStamp[inst] = batch[i].stamp or false
		sentId[inst] = batch[i].id
	end
	for i, inst in folderInsts do
		sentFolderKey[inst] = folderKeys[i]
		sentFolderId[inst] = folderBatch[i].id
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
	-- folders go out with the last chunk, after every script they may hold
	local folderBatch, folderInsts, folderKeys = {}, {}, {}
	local function flush(last: boolean): boolean
		local okSend
		if last then
			okSend = post(forSession, batch, insts, keys, initial, folderBatch, folderInsts, folderKeys)
		else
			okSend = post(forSession, batch, insts, keys, false, {}, {}, {})
		end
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
				sentSource[s], sentKey[s], sentStamp[s], sentId[s] = nil, nil, nil, nil
			end
		else
			local okSrc, src = pcall(function()
				return (s :: any).Source
			end)
			local stamp = s:GetAttribute(STAMP)
			stamp = if type(stamp) == "string" then stamp else nil
			-- a push that finds Studio already holding its text changes only the stamp: send that too
			if okSrc and (src ~= sentSource[s] or key ~= sentKey[s] or (stamp or false) ~= sentStamp[s]) then
				table.insert(batch, {
					id = idOf(s),
					chain = chain,
					runContext = runContextOf(s),
					stamp = stamp,
					source = src,
				})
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
	local folderList = {}
	for f in folders do
		table.insert(folderList, f)
	end
	for n, f in folderList do
		if n % PER_FRAME == 0 then
			task.wait()
			if not current() then
				return false
			end
		end
		local chain, key = nil, nil
		if f.Parent then
			chain, key = chainOf(f)
		end
		if not chain or isScript(f) then
			folders[f] = nil
			if sentFolderId[f] then
				pendingRemoved[sentFolderId[f]] = true
				sentFolderKey[f], sentFolderId[f] = nil, nil
			end
		else
			local gate = f:GetAttribute(DIR_MARK) == true
			local foreign = foreignOf(f)
			local extras = hasExtras(f)
			local fkey = (key :: string)
				.. "\0g:"
				.. tostring(gate)
				.. "\0f:"
				.. tostring(foreign)
				.. "\0x:"
				.. tostring(extras)
			if fkey ~= sentFolderKey[f] then
				table.insert(
					folderBatch,
					{ id = idOf(f), chain = chain, gate = gate, foreign = foreign, extras = extras }
				)
				table.insert(folderInsts, f)
				table.insert(folderKeys, fkey)
			end
		end
	end
	-- Forget ids of instances no longer on any script's or reported folder's chain.
	for inst in ids do
		if not seen[inst] then
			ids[inst] = nil
		end
	end
	if
		initial
		or #batch > 0
		or #folderBatch > 0
		or next(pendingRemoved) ~= nil
		or os.clock() - lastSent > HEARTBEAT_SECONDS
		or (IS_COPY and (editCount > 0 or playingNow() ~= reportedPlaying))
	then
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

-- Delivery ---------------------------------------------------------------------------------

local function sourceOf(s: Instance): string?
	local ok, src = pcall(function()
		return (s :: any).Source
	end)
	return if ok then src else nil
end

-- Whether gate wrote `c`: stamped (mark STAMP), marked (mark DIR_MARK), or either (no mark).
local function gateOwned(c: Instance, mark: string?): boolean
	if mark == STAMP then
		return c:GetAttribute(STAMP) ~= nil
	elseif mark == DIR_MARK then
		return c:GetAttribute(DIR_MARK) == true
	end
	return c:GetAttribute(STAMP) ~= nil or c:GetAttribute(DIR_MARK) == true
end

-- The child named `name`; when several share it, the one carrying `mark` (a script op looks
-- for a stamped script, a folder op for a marked folder, a step on the way for either), else
-- the first.
local function childNamed(parent: Instance, name: string, mark: string?): Instance?
	local found = nil
	for _, c in parent:GetChildren() do
		if c.Name == name then
			if gateOwned(c, mark) then
				return c
			end
			found = found or c
		end
	end
	return found
end

-- The instance at path[1..upTo]; `leafMark` picks among same-named siblings at the last step.
local function resolve(path: { string }, upTo: number, leafMark: string?): (Instance?, string?)
	local ok, node = pcall(game.GetService, game, path[1])
	if not ok or not node then
		node = game:FindFirstChild(path[1])
	end
	if not node then
		return nil, "no service " .. path[1]
	end
	for i = 2, upTo do
		node = childNamed(node, path[i], if i == upTo then leafMark else nil)
		if not node then
			return nil, "missing " .. table.concat(path, ".", 1, i)
		end
	end
	return node, nil
end

-- Puts `new` where `old` is under the name `name`, moves every child of `old` into it (they
-- keep their identity) and destroys `old`. Nothing in here yields, so nobody sees both, and
-- nothing lands in `old` meanwhile. If a child won't move, everything goes back and `new` goes.
local function replaceWith(old: Instance, new: Instance, name: string): string?
	local parent = old.Parent
	local okAdd, addErr = pcall(function()
		new.Name = name
		new.Parent = parent
	end)
	if not okAdd then
		new:Destroy()
		return "couldn't add the new " .. new.ClassName .. ": " .. tostring(addErr)
	end
	local moved = {}
	for _, c in old:GetChildren() do
		local okMove, moveErr = pcall(function()
			c.Parent = new
		end)
		if not okMove then
			for _, m in moved do
				pcall(function()
					m.Parent = old
				end)
			end
			new:Destroy()
			return "couldn't move " .. c.Name .. " across: " .. tostring(moveErr)
		end
		table.insert(moved, c)
	end
	old:Destroy()
	return nil
end

-- Why the swap op `op` may not replace `old` (under `parent`) right now, or nil.
local function swapBlocker(op: any, old: Instance, parent: Instance): string?
	if old.Parent ~= parent then
		return "moved or deleted in Studio since gate looked"
	end
	if old.ClassName ~= op.from then
		return "is a " .. old.ClassName .. " in Studio, not a " .. tostring(op.from)
	end
	if op.from == "Folder" then
		if old:GetAttribute(DIR_MARK) ~= true then
			return "gate didn't create it"
		end
		if hasExtras(old) then
			return "has attributes or tags gate didn't set"
		end
		return nil
	end
	if sourceOf(old) ~= op.expect then
		return "changed in Studio since gate looked"
	end
	for name in old:GetAttributes() do
		if name ~= STAMP then
			return "has attributes gate didn't set"
		end
	end
	if #old:GetTags() > 0 then
		return "has tags gate didn't set"
	end
	-- An open document can hold text .Source doesn't show yet: never replace it.
	local okDoc, doc = pcall(ScriptEditorService.FindScriptDocument, ScriptEditorService, old)
	if okDoc and doc then
		return "open in an editor"
	end
	return nil
end

-- One op. Returns nil on success, or why it wasn't applied.
local function applyOp(op: any): (string?, boolean?)
	local path = op.path
	if op.op == "dir" then
		local parent, why = resolve(path, #path - 1)
		if not parent then
			return why
		end
		local there = childNamed(parent, path[#path], DIR_MARK)
		if there then
			if there.ClassName ~= op.class then
				return "is a " .. there.ClassName .. " in Studio, not a " .. tostring(op.class)
			end
			-- Take over an unmarked one that holds only gate's things (made by gate 0.2.x);
			-- anything else stays someone else's. Either way report it from now on.
			if there:GetAttribute(DIR_MARK) ~= true and adoptable(there) then
				there:SetAttribute(DIR_MARK, true)
			end
			folders[there] = true
			return nil, true -- already there
		end
		local okNew, inst = pcall(Instance.new, op.class)
		if not okNew then
			return "can't create a " .. tostring(op.class)
		end
		inst.Name = path[#path]
		inst:SetAttribute(DIR_MARK, true)
		inst.Parent = parent
		folders[inst] = true
		return nil
	elseif op.op == "put" then
		local parent, why = resolve(path, #path - 1)
		if not parent then
			return why
		end
		local existing = childNamed(parent, path[#path], STAMP)
		if existing == nil then
			if op.expect ~= nil then
				return "deleted in Studio since gate looked"
			end
			local okNew, inst = pcall(Instance.new, op.class)
			if not okNew then
				return "can't create a " .. tostring(op.class)
			end
			inst.Name = path[#path]
			if #op.source < SOURCE_LIMIT then
				(inst :: any).Source = op.source
				inst:SetAttribute(STAMP, op.stamp)
				inst.Parent = parent
				-- Track it now: DescendantAdded is deferred, and the sweep right after this push
				-- must already report it, or the next plan creates it again.
				tracked[inst] = true
				return nil
			end
			-- Too big for .Source: parent it empty, then write through ScriptEditorService.
			inst.Parent = parent
			local okBig, bigErr = pcall(function()
				ScriptEditorService:UpdateSourceAsync(inst, function(): string
					return op.source
				end)
			end)
			if okBig and sourceOf(inst) == op.source then
				inst:SetAttribute(STAMP, op.stamp)
				tracked[inst] = true
				return nil
			end
			inst:Destroy()
			return "couldn't write a " .. #op.source .. "-character script: " .. tostring(bigErr)
		end
		if existing.ClassName ~= op.class then
			return "is a " .. existing.ClassName .. " in Studio, not a " .. op.class
		end
		if op.expect == nil then
			return "already exists in Studio"
		end
		local current = sourceOf(existing)
		if current ~= op.expect then
			return "changed in Studio since gate looked"
		end
		if current == op.source then
			existing:SetAttribute(STAMP, op.stamp) -- same text, new stamp
			return nil
		end
		local okDoc, doc = pcall(ScriptEditorService.FindScriptDocument, ScriptEditorService, existing)
		if not (okDoc and doc) and #op.source < SOURCE_LIMIT then
			-- Not open in any editor: a plain compare-and-swap, checked above with no yield
			-- since, so nothing can land in between. (Bigger scripts take the path below.)
			local okSet, setErr = pcall(function()
				(existing :: any).Source = op.source
			end)
			if not okSet then
				return "couldn't write: " .. tostring(setErr)
			end
			existing:SetAttribute(STAMP, op.stamp)
			return nil
		end
		-- Open in an editor, or too big for .Source: compare-and-swap against the document. The callback runs with
		-- the document's text and nothing can land between its compare and its return.
		local changed, wrote = false, false
		local okUpd, err = pcall(function()
			ScriptEditorService:UpdateSourceAsync(existing, function(old: string): string?
				if old ~= op.expect then
					changed = true
					return nil
				end
				wrote = true
				return op.source
			end)
		end)
		if changed then
			return "changed in Studio since gate looked"
		end
		if wrote and okUpd then
			-- The document took op.source. Studio may normalize the text, and a teammate may type
			-- during the yield, so don't compare: the new base is what gate wrote, and anything
			-- typed since counts as an edit on top of it.
			existing:SetAttribute(STAMP, op.stamp)
			return nil
		end
		if wrote then
			-- The callback returned the new text but the call then failed: stamp only if the text
			-- is visibly there, otherwise report it (nothing was overwritten by gate's fallback).
			if sourceOf(existing) == op.source then
				existing:SetAttribute(STAMP, op.stamp)
				return nil
			end
			return "open in an editor; couldn't confirm the write: " .. tostring(err)
		end
		-- The callback never ran. Never set .Source behind an open document: its text may hold
		-- edits that .Source doesn't show yet.
		if not okUpd then
			return "open in an editor; couldn't write safely: " .. tostring(err)
		end
		return "open in an editor; couldn't write safely"
	elseif op.op == "del" then
		local inst = resolve(path, #path, STAMP)
		if not inst then
			return nil -- already gone
		end
		if inst:GetAttribute(STAMP) == nil then
			return "gate didn't write it"
		end
		if sourceOf(inst) ~= op.expect then
			return "changed in Studio since gate looked"
		end
		-- Empty folders left by deeper deletes go with it; anything else under it stays.
		for _, d in inst:GetDescendants() do
			if d.ClassName ~= "Folder" then
				return "has children gate didn't write"
			end
		end
		-- An open document can hold text .Source doesn't show yet: never delete under it.
		local okDoc, doc = pcall(ScriptEditorService.FindScriptDocument, ScriptEditorService, inst)
		if okDoc and doc then
			return "open in an editor"
		end
		inst:Destroy()
		return nil
	elseif op.op == "rmdir" then
		local inst = resolve(path, #path, DIR_MARK)
		if not inst then
			return nil -- already gone
		end
		if inst:GetAttribute(DIR_MARK) ~= true then
			return "gate didn't create it"
		end
		if inst.ClassName ~= "Folder" then
			return "is a " .. inst.ClassName .. ", not a Folder"
		end
		-- Checked and destroyed with no yield in between, so nothing can land in it meanwhile.
		if #inst:GetChildren() > 0 then
			return "isn't empty"
		end
		if hasExtras(inst) then
			return "has attributes or tags gate didn't set"
		end
		inst:Destroy()
		return nil
	elseif op.op == "swap" then
		local parent, why = resolve(path, #path - 1)
		if not parent then
			return why
		end
		local name = path[#path]
		local old = childNamed(parent, name, if op.from == "Folder" then DIR_MARK else STAMP)
		if not old then
			return "deleted in Studio since gate looked"
		end
		local blocked = swapBlocker(op, old, parent)
		if blocked then
			return blocked
		end
		local okNew, new = pcall(Instance.new, op.class)
		if not okNew then
			return "can't create a " .. tostring(op.class)
		end
		if op.class == "Folder" then
			new:SetAttribute(DIR_MARK, true)
			folders[new] = true
		elseif type(op.source) == "string" and #op.source < SOURCE_LIMIT then
			(new :: any).Source = op.source
			new:SetAttribute(STAMP, op.stamp)
			tracked[new] = true
		elseif type(op.source) == "string" then
			-- Too big for .Source: UpdateSourceAsync wants it in the place, and yields. Write it
			-- beside the old one under a name nobody uses, then check the old one again: the
			-- children stay put until that check passes with no yield after it.
			new.Name = name .. " (gate swap)"
			new.Parent = parent
			local okBig, bigErr = pcall(function()
				ScriptEditorService:UpdateSourceAsync(new, function(): string
					return op.source
				end)
			end)
			if not (okBig and sourceOf(new) == op.source) then
				new:Destroy()
				return "couldn't write a " .. #op.source .. "-character script: " .. tostring(bigErr)
			end
			blocked = swapBlocker(op, old, parent)
			if blocked then
				new:Destroy()
				return blocked
			end
			new:SetAttribute(STAMP, op.stamp)
			tracked[new] = true
		else
			new:Destroy()
			return "swap to a " .. tostring(op.class) .. " came without a source"
		end
		-- Script <-> LocalScript: a script someone disabled in Studio stays disabled.
		if old:IsA("BaseScript") and new:IsA("BaseScript") then
			(new :: any).Enabled = (old :: any).Enabled
		end
		return replaceWith(old, new, name)
	end
	return "unknown op " .. tostring(op.op)
end

local function attrText(name: string): string?
	local v = ServerStorage:GetAttribute(name)
	if type(v) == "string" or type(v) == "number" then
		return tostring(v)
	end
	return nil
end

-- A lease's landId, if it is one and holds at `now` (unreadable or expired: free).
local function leaseHolder(text: string?, now: number): string?
	if not text then
		return nil
	end
	local ok, lease = pcall(HttpService.JSONDecode, HttpService, text)
	if not ok or type(lease) ~= "table" or type(lease["until"]) ~= "number" or lease["until"] <= now then
		return nil
	end
	return if type(lease.landId) == "string" then lease.landId else ""
end

-- One record op (`gate land`, see src/record.rs). Never yields. Returns ok and the answer.
local function applyRecordOp(op: any, now: number): (boolean, { [string]: any })
	local function check(name: any): boolean
		return type(name) == "string" and isRecordAttr(name)
	end
	if op.op == "landRead" then
		local values = {}
		for _, name in op.names do
			if check(name) then
				values[name] = attrText(name)
			end
		end
		return true, { values = values }
	elseif op.op == "landLease" then
		if not (check(op.name) and string.sub(op.name, 1, 14) == "GateLandLease_") then
			return false, { reason = "not a lease attribute" }
		end
		local cur = attrText(op.name)
		local holder = leaseHolder(cur, now)
		if holder ~= nil and holder ~= op.landId then
			return false, { reason = "held", value = cur }
		end
		local text = HttpService:JSONEncode({ holder = op.holder, landId = op.landId, ["until"] = now + op.ttl })
		ServerStorage:SetAttribute(op.name, text)
		return true, { value = text }
	elseif op.op == "landRelease" then
		if not (check(op.name) and string.sub(op.name, 1, 14) == "GateLandLease_") then
			return false, { reason = "not a lease attribute" }
		end
		local cur = attrText(op.name)
		if cur == nil then
			return true, {}
		end
		local ok, lease = pcall(HttpService.JSONDecode, HttpService, cur)
		if ok and type(lease) == "table" and lease.landId == op.landId then
			ServerStorage:SetAttribute(op.name, nil)
			return true, {}
		end
		return false, { reason = "not ours", value = cur }
	elseif op.op == "landRecord" then
		if not (check(op.name) and check(op.lease)) or type(op.value) ~= "table" then
			return false, { reason = "bad landRecord" }
		end
		local lease = attrText(op.lease)
		local okL, l = pcall(HttpService.JSONDecode, HttpService, lease or "")
		if not (okL and type(l) == "table" and l.landId == op.landId) then
			return false, { reason = "lease lost", value = lease }
		end
		local cur = attrText(op.name)
		if cur ~= op.expect then
			return false, { reason = "record changed", value = cur }
		end
		local record = op.value
		record.at = now
		local text = HttpService:JSONEncode(record)
		ServerStorage:SetAttribute(op.name, text)
		return true, { value = text }
	elseif op.op == "landMinGate" then
		local cur = attrText(MIN_GATE)
		if cur ~= op.expect then
			return false, { reason = "min gate changed", value = cur }
		end
		ServerStorage:SetAttribute(MIN_GATE, op.value)
		return true, { value = op.value }
	end
	return false, { reason = "unknown record op " .. tostring(op.op) }
end

-- A record job: every op in one step, no yield, stopping at the first that fails.
local function applyRecord(ops: { any }): { any }
	local results = {}
	local now = serverNow()
	local failed = false
	for i, op in ops do
		if failed then
			results[i] = { ok = false, reason = "skipped", now = now }
			continue
		end
		local okCall, ok, answer = pcall(applyRecordOp, op, now)
		if not okCall then
			ok, answer = false, { reason = "error: " .. tostring(ok) }
		end
		answer.ok = ok
		answer.now = now
		results[i] = answer
		failed = not ok
	end
	return results
end

-- Applies a queued push, if any. Returns the job's results to report, or nil.
-- Stops at the first op after Gate is turned off, restarted or loses the session; that op and
-- the rest are reported as not applied.
local function takePush(forSession: string, myGeneration: number): (number?, { any }?, boolean?)
	local ok, code, v = request("GET", "outbox?session=" .. HttpService:UrlEncode(forSession))
	if not ok then
		if code == 409 and session == forSession then
			session = nil
		end
		return nil, nil
	end
	if type(v) == "table" and type(v.test) == "table" then
		-- gate test: run the tests in run mode, beside the poll loop (it is the heartbeat).
		-- Only ever in a test place: never run test code in a real place or an agent's copy.
		if not (IS_COPY and string.match(COPY_ID, "^test%-")) then
			warn("[Gate] ignored a gate test request: this isn't a gate test place")
			return nil, nil
		end
		local args = v.test
		task.spawn(function()
			say("gate test: running Jest in run mode")
			local okRun, res = pcall(function()
				return StudioTestService:ExecuteRunModeAsync({ gate = args })
			end)
			local result = nil
			if not okRun then
				result = { error = "ExecuteRunModeAsync failed: " .. tostring(res) }
			elseif type(res) == "table" and type(res.gateResult) == "table" then
				result = res.gateResult
			end
			if result then
				request("POST", "test/result", { id = args.id, nonce = args.nonce, result = result, via = "edit" })
			end
		end)
		return nil, nil
	end
	if type(v) ~= "table" or type(v.job) ~= "number" or type(v.ops) ~= "table" then
		return nil, nil
	end
	if v.record then
		if IS_COPY or not (running and generation == myGeneration and session == forSession) then
			local results = {}
			for i in v.ops do
				results[i] = { ok = false, reason = if IS_COPY then "a copy has no landed record" else "Gate was turned off" }
			end
			return v.job, results, true
		end
		return v.job, applyRecord(v.ops), true
	end
	local results = {}
	local applied, failed = 0, 0
	local stopped = false
	for i, op in v.ops do
		if not stopped and not (running and generation == myGeneration and session == forSession) then
			stopped = true
		end
		if stopped then
			failed += 1
			results[i] = { ok = false, reason = "Gate was turned off" }
			continue
		end
		local okOp, why, existed = pcall(applyOp, op)
		if not okOp then
			why = "error: " .. tostring(why)
		end
		if why then
			failed += 1
			results[i] = { ok = false, reason = why }
		elseif existed then
			results[i] = { ok = true, existed = true }
		else
			applied += 1
			results[i] = { ok = true }
		end
		if i % PER_FRAME == 0 then
			task.wait()
		end
	end
	say(string.format("push %d: %d applied%s", v.job, applied, if failed > 0 then ", " .. failed .. " not applied" else ""))
	return v.job, results
end

local toolbar = plugin:CreateToolbar("Gate")
local button = toolbar:CreateButton("Gate", "Connect this place to gate serve (mirror + push)", "")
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
			elseif d:GetAttribute(DIR_MARK) == true then
				folders[d] = true
			end
		end
		table.insert(connections, svc.DescendantAdded:Connect(track))
		table.insert(connections, svc.DescendantAdded:Connect(noteEdit))
		table.insert(connections, svc.DescendantRemoving:Connect(noteEdit))
	end
	task.spawn(function()
		local lastSweep = 0
		while running and generation == my do
			local ok, err = pcall(function()
				if not session then
					if begin() and generation == my and not sweep(my, true) then
						session = nil
					end
					lastSweep = os.clock()
					return
				end
				local forSession = session :: string
				local job, results, isRecord = takePush(forSession, my)
				if job and isRecord then
					-- No scripts changed: report at once, with the attributes as they are now.
					if session == forSession then
						request("POST", "applied", { session = forSession, job = job, results = results, gateAttrs = gateAttrs() })
					end
				elseif job then
					-- Mirror the result first (new scripts are already tracked through
					-- DescendantAdded), so gate's view and the next push see the new stamps
					-- before the push counts as done. Retry a failed sweep once; if the mirror
					-- is still behind, say so in the report.
					local swept = false
					if running and generation == my and session == forSession then
						swept = sweep(my, false)
						if not swept and running and generation == my and session == forSession then
							task.wait(POLL_SECONDS)
							if running and generation == my and session == forSession then
								swept = sweep(my, false)
							end
						end
						lastSweep = os.clock()
					end
					-- Report only to the session the job came from: after a restart gate serve
					-- has already failed this job, and a new session never sent it.
					if session == forSession then
						local body: { [string]: any } = { session = forSession, job = job, results = results }
						if not swept then
							body.mirrorStale = true
						end
						request("POST", "applied", body)
					end
				elseif os.clock() - lastSweep >= SWEEP_SECONDS then
					sweep(my, false)
					lastSweep = os.clock()
				end
			end)
			if not ok then
				problem("error: " .. tostring(err))
				session = nil
			end
			task.wait(if session then POLL_SECONDS else 5)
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
	table.clear(folders)
end

button.Click:Connect(function()
	if running then
		stop()
		plugin:SetSetting(SETTING, false)
		say("off for this place")
	else
		plugin:SetSetting(SETTING, true)
		start()
	end
end)

plugin.Unloading:Connect(stop)

if plugin:GetSetting(SETTING) ~= false then
	start()
end

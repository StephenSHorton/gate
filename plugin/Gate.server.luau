-- Gate plugin: connects this place to `gate serve` on 127.0.0.1.
--
-- Mirror: sends the text of every script (and its GateHash stamp) to gate serve, which knows
-- what Studio really holds and can commit it to git (branch studio/<placeId>).
-- Delivery: polls gate serve for pushes and applies them script by script. Every write is a
-- compare-and-swap: it lands only if the script's text is still exactly what gate saw, so a
-- teammate's edit is never overwritten (gate merged it in already, or refused that script).
-- Gate only ever deletes scripts it stamped and whose text it saw, and empty containers it created
-- (marked GateFolder) that carry nothing else. A swap (an index file appeared or went, or a
-- script changed class) replaces one of gate's own instances and moves its children across.
-- Properties (protocol 8): a props op sets properties, attributes and tags, each a compare-and-
-- swap against what gate last delivered, kept in the GateProps attribute; the plugin reports
-- which of those Studio now holds differently, so gate serve keeps or refuses a person's edit.
-- Owned service values (feature "serviceProps", no protocol bump): the same props op on a
-- service itself (Lighting.ClockTime from the project's $properties); a service carrying
-- GateProps is reported in the post's own `services` list, never as a folder. Workspace.Terrain
-- gets the same treatment from serve (a key with no base comes as `any` or not at all).
--
-- On by default: it connects whenever a gate serve is running, and stays quiet when none is.
-- In the real place the Gate toolbar button (Plugins tab) opens the Gate panel, whose switch
-- turns it off per place (remembered); in copies there is no panel and the button is the switch.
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
-- Feature "testStart" (no protocol bump): run mode posts /gate/test/started {id, nonce} once it
-- has its args, and serve ends a run that never says so at once instead of at --timeout. A test
-- place's run mode that never gets running or its args ends itself with {error, notStarted},
-- which the edit side posts; so does a failed ExecuteRunModeAsync.
-- gate test --copy (feature "copyTest", no protocol bump): the same op, carrying copy = <id>,
-- runs in that agent's own copy. The edit DataModel is only asked to start run mode; the specs,
-- Jest, the patched RuntimeLib and the jest.config modules come from GET /gate/test/files and go
-- into the run-mode DataModel alone, which is thrown away when the test ends.
-- gate view --copy (feature "copyRead", no protocol bump): a world job {kind = read, copyRead =
-- true, units = {{id, path}}} serializes the subtree at a dotted path of an agent's own copy and
-- uploads it as the unit (Models.copyRead). It only reads: no GateId, mark, stamp, attribute or
-- recording, and it runs in an agent's copy alone (never a test place or a real place).
--
-- The Gate panel (protocol 7): a dock widget, made only in the real place's edit DataModel
-- (never in copies, test places or Play), showing the connection, the place's mirror and last
-- push, the landed record (read from ServerStorage itself), who is in the place (Players in
-- Team Create), the agents' copies on this PC and a log: this plugin's own lines and serve's
-- events (GET /gate/events). It polls serve only while it is open and Gate is on, on its own
-- task, and writes nothing to the place. Tests: in a copy, ServerStorage attribute
-- GatePanelTest = true makes it there too, open.
--
-- Models and tables (protocol 11, design models.md section 4): a .rbxm/.rbxmx file reaches the
-- place whole. A `model` op deserializes the file gate serve sends, names the root, stamps it
-- GateModel = {blob, fp} (fp: what the plugin serialized right after the write, fingerprinted by
-- serve) and replaces the old root as a compare-and-swap of its settled serialization; `modelDel`
-- deletes an unedited one. A delivered model is opaque: nothing inside it is tracked, reported,
-- adopted or written; only its root is reported, as a container carrying `model`. A world job
-- {kind = read, models = true} (in any place or copy: it only reads) serializes the models gate
-- serve may write, so it can plan. A .csv becomes a LocalizationTable whose entries the `table`
-- op sets whole (GateTable = {blob, fp of the canonical entries}); the report says whether its
-- entries were edited since.

local HttpService = game:GetService("HttpService")
local RunService = game:GetService("RunService")
local StudioService = game:GetService("StudioService")
local ScriptEditorService = game:GetService("ScriptEditorService")
local ServerStorage = game:GetService("ServerStorage")
local ChangeHistoryService = game:GetService("ChangeHistoryService")
local StudioTestService = game:GetService("StudioTestService")

-- The git blob id of the text gate delivered, on every script it wrote.
local STAMP = "GateHash"
-- Studio refuses .Source assignments of this many characters or more; UpdateSourceAsync takes them
-- (in run mode too, measured).
local SOURCE_LIMIT = 200000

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

-- gate test --copy, run-mode side: the test project's modules, as gate serve sends them.
local CopyTest = {}

-- Whether a `test` op or run-mode args (`g`) are for this Studio: a gate test place's own, or,
-- when they name a copy, that very copy. Never a real place, whatever it carries.
function CopyTest.mine(g: any, copyId: any): boolean
	if type(g) ~= "table" or type(copyId) ~= "string" or copyId == "" or game.PlaceId ~= 0 then
		return false
	end
	if string.match(copyId, "^test%-") then
		return g.copy == nil
	end
	return g.copy == copyId
end

function CopyTest.fetch(g: any): any
	local port = tonumber(plugin:GetSetting("GatePort")) or 34880
	local res = HttpService:RequestAsync({
		Url = "http://localhost:" .. port .. "/gate/test/files?id=" .. g.id .. "&nonce=" .. g.nonce,
		Method = "GET",
	})
	if not res.Success then
		error("gate serve didn't hand over the test files: " .. tostring(res.Body))
	end
	return HttpService:JSONDecode(res.Body)
end

function CopyTest.write(module: any, source: string)
	if #source < SOURCE_LIMIT then
		module.Source = source
		return
	end
	ScriptEditorService:UpdateSourceAsync(module, function(): string
		return source
	end)
	if module.Source ~= source then
		error("couldn't write the " .. #source .. "-character module " .. module.Name .. " into run mode")
	end
end

-- Takes out the modules gate once delivered (stamped) at or under `inst` that `wanted` (path keys)
-- no longer has, as a push would; one that still holds something becomes a Folder.
function CopyTest.drop(inst: Instance, key: string, wanted: { [string]: boolean })
	for _, c in inst:GetChildren() do
		CopyTest.drop(c, key .. "\0" .. c.Name, wanted)
	end
	if wanted[key] or not inst:IsA("ModuleScript") or inst:GetAttribute(STAMP) == nil then
		return
	end
	local children, parent = inst:GetChildren(), inst.Parent
	inst.Parent = nil
	if #children > 0 then
		local folder = Instance.new("Folder")
		folder.Name = inst.Name
		for _, c in children do
			c.Parent = folder
		end
		folder.Parent = parent
	end
end

-- Makes the modules under this (run-mode) DataModel those of the test project: missing ones
-- made, different ones rewritten, and taken out: those gate delivered that neither it nor the
-- copy's project (`also`) has now, and any spec under the test roots it doesn't have.
function CopyTest.apply(g: any, payload: any)
	local wanted: { [string]: boolean } = {}
	for _, f in payload.files do
		wanted[table.concat(f.path, "\0")] = true
	end
	for _, path in payload.also do
		wanted[table.concat(path, "\0")] = true
	end
	for _, path in payload.mounts do
		local at: Instance? = game:GetService(path[1])
		for i = 2, #path do
			at = at and at:FindFirstChild(path[i])
		end
		if at then
			CopyTest.drop(at, table.concat(path, "\0"), wanted)
		end
	end
	local kept: { [Instance]: boolean } = {}
	for n, f in payload.files do
		local parent: Instance = game:GetService(f.path[1])
		for i = 2, #f.path - 1 do
			local child = parent:FindFirstChild(f.path[i])
			if not child then
				child = Instance.new("Folder")
				child.Name = f.path[i]
				child.Parent = parent
			end
			parent = child
		end
		local name = f.path[#f.path]
		local current: any = parent:FindFirstChild(name)
		if current and current:IsA("ModuleScript") then
			if current.Source ~= f.source then
				CopyTest.write(current, f.source)
			end
		else
			local made: any = Instance.new("ModuleScript")
			made.Name = name
			CopyTest.write(made, f.source)
			if current then
				for _, c in current:GetChildren() do
					c.Parent = made
				end
				current:Destroy()
			end
			made.Parent = parent
			current = made
		end
		kept[current] = true
		if n % 300 == 0 then
			task.wait()
		end
	end
	for _, r in g.roots do
		for _, d in findPath(r):GetDescendants() do
			if not kept[d] and d:IsA("ModuleScript") and (string.match(d.Name, "%.spec$") or string.match(d.Name, "%.test$")) then
				d.Parent = nil
			end
		end
	end
end

-- Runs Jest over the test roots and returns the compact result gate serve reads.
local function runJest(g: any): { [string]: any }
	if not pcall(function()
		(loadstring("return true") :: any)()
	end) then
		error(
			if g.copy
				then "loadstring is off in this copy (ServerScriptService.LoadStringEnabled), and Jest needs it. Make the copy with gate copy new --tests, or run gate test without --copy"
				else "loadstring is off in the test place (ServerScriptService.LoadStringEnabled); Jest needs it",
			0
		)
	end
	if g.copy then
		CopyTest.apply(g, CopyTest.fetch(g))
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

local function sendGateTest(g: any, result: any)
	local port = tonumber(plugin:GetSetting("GatePort")) or 34880
	local okEncode, encoded = pcall(HttpService.JSONEncode, HttpService, { id = g.id, nonce = g.nonce, result = result, via = "run" })
	if not okEncode then
		-- a result Jest filled with something JSON can't carry: still report, never hang the run
		result = { error = "couldn't encode the test result: " .. tostring(encoded) }
		encoded = HttpService:JSONEncode({ id = g.id, nonce = g.nonce, result = result, via = "run" })
	end
	local posted, err = pcall(HttpService.RequestAsync, HttpService, {
		Url = "http://localhost:" .. port .. "/gate/test/result",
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

local function runGateTest(g: any)
	local over = false
	local function finish(result: any)
		if not over then
			over = true
			sendGateTest(g, result)
		end
	end
	if g.copy then
		-- gate serve never stops an agent's copy, so run mode ends itself at --timeout
		local spent = (DateTime.now().UnixTimestampMillis - (tonumber(g.startedMs) or 0)) / 1000
		local left = if g.startedMs then math.max(g.timeoutSecs - spent, 0) else g.timeoutSecs
		task.delay(left, finish, { error = "the tests didn't finish in time", timedOut = true })
	end
	-- Jest on a thread of its own: should Studio end it without an error reaching the pcall (as a
	-- script timeout of a stretch that never yields might), this one still reports
	local worker = task.spawn(function()
		local ok, result = pcall(runJest, g)
		finish(if ok then result else { error = tostring(result) })
	end)
	while not over do
		if type(worker) ~= "thread" or coroutine.status(worker) == "dead" then
			finish({ error = "the thread running Jest ended without a result (Studio stopped it: a script timeout?)" })
		else
			task.wait(1)
		end
	end
end

-- How long a test place's run mode waits for RunService and its test args, in seconds Studio let
-- it run: each wait counts at most 0.15 s more than it asked for, so a Studio starved of CPU
-- (copies get the smallest share) waits longer in real time. It starts when the plugin loads in run mode. gate serve
-- gives a start 180 s, more while the CPU is busy, and kills that Studio after.
CopyTest.START = 120

-- Tells gate serve run mode has its args and starts the tests (feature testStart): from then on
-- only --timeout ends the run. Runs beside Jest and keeps trying until serve answers: a post lost
-- on a busy PC would otherwise make serve end a run that is going at its start limit (up to
-- 540 s). An older serve has no such route (404); 409: serve no longer has that run.
CopyTest.STARTED_TRIES = 300
function CopyTest.started(g: any)
	local port = tonumber(plugin:GetSetting("GatePort")) or 34880
	for try = 1, CopyTest.STARTED_TRIES do
		local ok, res = pcall(HttpService.RequestAsync, HttpService, {
			Url = "http://localhost:" .. port .. "/gate/test/started",
			Method = "POST",
			Headers = { ["Content-Type"] = "application/json" },
			Body = HttpService:JSONEncode({ id = g.id, nonce = g.nonce }),
		})
		if ok and (res.Success or res.StatusCode == 404 or res.StatusCode == 409) then
			return
		end
		if try < CopyTest.STARTED_TRIES then
			task.wait(2)
		end
	end
end

-- A test place's run mode that won't start: ends it with a result saying so, which the edit side
-- (it has the run's id and nonce) posts to gate serve, so the run ends now, not at --timeout.
function CopyTest.giveUp(why: string)
	warn("[Gate] gate test: " .. why)
	pcall(function()
		StudioTestService:EndTest({ gateResult = { error = "the test run never started: " .. why, notStarted = true } })
	end)
end

-- Waits for run mode and its args, and runs the tests gate serve asked for here, if any.
-- In a test place it gives up after CopyTest.START and says so. In an agent's copy nobody else
-- ends run mode, so it keeps asking until this DataModel goes away: a run that starts past its
-- --timeout ends at once. Asking costs nothing in a play session of the person's or the agent's:
-- it has no such args.
function CopyTest.run(copyId: string)
	local patient = string.match(copyId, "^test%-") == nil
	local spent = 0
	local function wait(s: number)
		spent += math.min(tonumber(task.wait(s)) or s, s + 0.15)
	end
	while not RunService:IsRunning() and (patient or spent < CopyTest.START) do
		wait(0.05)
	end
	if not RunService:IsRunning() then
		CopyTest.giveUp(string.format("run mode wasn't running after %d s", CopyTest.START))
		return
	end
	if not RunService:IsServer() then
		return
	end
	local args = gateTestArgs()
	local quick = spent + 5
	while args == nil and (patient or spent < CopyTest.START) do
		wait(if spent < quick then 0.1 else 1)
		args = gateTestArgs()
	end
	if args == nil then
		CopyTest.giveUp(string.format("run mode had no test args after %d s", CopyTest.START))
	elseif CopyTest.mine(args, copyId) then
		task.spawn(CopyTest.started, args)
		runGateTest(args)
	end
end

if RunService:IsRunning() or not RunService:IsEdit() then
	-- Playtest Server/Client DataModels: nothing to mirror. In a gate test place's run mode,
	-- run the tests gate serve asked for. The plugin may load before the run-mode DataModel
	-- is running (as jest-roblox's runner allows for): wait for it. In any other gate copy, the
	-- Play server DataModel tells gate serve every few seconds that the copy is playing (the
	-- DataModel, and this loop with it, goes away when the test stops).
	local copyId = ServerStorage:GetAttribute("GateCopy")
	if type(copyId) == "string" and string.match(copyId, "^test%-") then
		-- on its own thread, so the plugin's load ends at once
		task.spawn(CopyTest.run, copyId)
	elseif
		RunService:IsServer()
		and type(copyId) == "string"
		and copyId ~= ""
		and plugin:GetSetting("GateCopy_" .. copyId) ~= false
	then
		local url = "http://localhost:" .. (tonumber(plugin:GetSetting("GatePort")) or 34880) .. "/gate/activity"
		local body = HttpService:JSONEncode({ id = copyId })
		task.spawn(CopyTest.run, copyId)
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

local PROTOCOL = 11
-- `<repoId>:<sha>` of the gate land that last wrote a script (protocol 9, world design Layer 3).
-- Only lands set it; serve refuses a land over a script another land wrote from history it lacks.
local LAND_STAMP = "GateLand"
-- Set on every container gate creates (or adopts): gate may delete it again once it is empty.
local DIR_MARK = "GateFolder"
-- Set on every instance gate delivered properties, attributes or tags to: what it delivered.
local PROPS = "GateProps"
-- On a delivered model's root, and on a LocalizationTable whose entries gate set: {blob, fp}
-- (protocol 11). Gate's own attributes, like the ones above.
local MODEL, TABLE = "GateModel", "GateTable"
local POLL_SECONDS = 0.5
local PORT = tonumber(plugin:GetSetting("GatePort")) or 34880
-- `localhost`, never 127.0.0.1: since 2026-12-16 Studio refuses plugin requests to raw IP addresses
-- ("Request to private/reserved IP addresses is not allowed"). Serve still listens on 127.0.0.1 only.
local BASE = "http://localhost:" .. PORT .. "/gate/"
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
-- Services carrying GateProps (or that did): the report key last sent, per service.
local sentServiceKey: { [Instance]: string } = {}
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
	table.insert(keyParts, "gl:" .. tostring(s:GetAttribute(LAND_STAMP) or ""))
	return chain, table.concat(keyParts, "\0")
end

local function num(x: any): number
	if type(x) == "number" then
		return x
	elseif x == "inf" then
		return math.huge
	elseif x == "-inf" then
		return -math.huge
	elseif x == "nan" then
		return 0 / 0
	end
	return assert(tonumber(x), "not a number: " .. tostring(x))
end

-- A tagged value (see src/world/value.rs) as a Luau value; refs through `live` (GateId -> the
-- copy's instance).
local function decodeValue(tv: any, live: { [string]: Instance }): any
	if tv == nil then
		return nil
	end
	local t, v = tv.t, tv.v
	if t == "bool" or t == "str" or t == "int" then
		return v
	elseif t == "num" then
		return num(v)
	elseif t == "content" then
		return if v == nil then Content.none else Content.fromUri(v)
	elseif t == "V2" then
		return Vector2.new(num(v[1]), num(v[2]))
	elseif t == "V3" then
		return Vector3.new(num(v[1]), num(v[2]), num(v[3]))
	elseif t == "V2i16" then
		return Vector2int16.new(v[1], v[2])
	elseif t == "V3i16" then
		return Vector3int16.new(v[1], v[2], v[3])
	elseif t == "CF" then
		local c = {}
		for i = 1, 12 do
			c[i] = num(v[i])
		end
		return CFrame.new(table.unpack(c))
	elseif t == "C3" then
		return Color3.new(num(v[1]), num(v[2]), num(v[3]))
	elseif t == "C3u8" then
		return Color3.fromRGB(v[1], v[2], v[3])
	elseif t == "BC" then
		return BrickColor.new(v)
	elseif t == "enum" then
		return (Enum :: any)[tv.e]:FromValue(v)
	elseif t == "UD" then
		return UDim.new(num(v[1]), v[2])
	elseif t == "UD2" then
		return UDim2.new(num(v[1]), v[2], num(v[3]), v[4])
	elseif t == "Rect" then
		return Rect.new(num(v[1]), num(v[2]), num(v[3]), num(v[4]))
	elseif t == "NR" then
		return NumberRange.new(num(v[1]), num(v[2]))
	elseif t == "NS" then
		local k = {}
		for _, p in v do
			table.insert(k, NumberSequenceKeypoint.new(num(p[1]), num(p[2]), num(p[3])))
		end
		return NumberSequence.new(k)
	elseif t == "CS" then
		local k = {}
		for _, p in v do
			table.insert(k, ColorSequenceKeypoint.new(num(p[1]), Color3.new(num(p[2]), num(p[3]), num(p[4]))))
		end
		return ColorSequence.new(k)
	elseif t == "Font" then
		return Font.new(v[1], Enum.FontWeight:FromValue(v[2]), Enum.FontStyle:FromValue(v[3]))
	elseif t == "PP" then
		if v == nil then
			return nil
		end
		local ok, pp = pcall(PhysicalProperties.new, num(v[1]), num(v[2]), num(v[3]), num(v[4]), num(v[5]), num(v[6]))
		return if ok then pp else PhysicalProperties.new(num(v[1]), num(v[2]), num(v[3]), num(v[4]), num(v[5]))
	elseif t == "ref" then
		if v == nil then
			return nil
		end
		return assert(live[v], "the reference target " .. tostring(v) .. " isn't in the copy's unit")
	elseif t == "tags" then
		return v or {}
	end
	error("unknown value type " .. tostring(t), 0)
end

local function keypointsSame(a: any, b: any, fields: { string }): boolean
	if #a.Keypoints ~= #b.Keypoints then
		return false
	end
	for i, k in a.Keypoints do
		for _, f in fields do
			if k[f] ~= b.Keypoints[i][f] then
				return false
			end
		end
	end
	return true
end

-- Whether `cur` (read from Studio) is exactly what the tagged `tv` describes (`want` decoded).
-- (A world op's assembly CFrame expect goes through sameSettled instead.)
local function sameAs(cur: any, tv: any, want: any): boolean
	local t = tv.t
	if t == "any" then
		return true
	elseif t == "C3u8" then
		return typeof(cur) == "Color3" and math.round(cur.R * 255) == tv.v[1] and math.round(cur.G * 255) == tv.v[2] and math.round(cur.B * 255) == tv.v[3]
	elseif t == "enum" then
		return typeof(cur) == "EnumItem" and cur.Value == tv.v
	elseif t == "num" then
		return cur == want or (cur ~= cur and want ~= want)
	elseif t == "content" then
		return typeof(cur) == "Content" and cur.Uri == want.Uri
	elseif t == "NS" then
		return typeof(cur) == "NumberSequence" and keypointsSame(cur, want, { "Time", "Value", "Envelope" })
	elseif t == "CS" then
		return typeof(cur) == "ColorSequence" and keypointsSame(cur, want, { "Time", "Value" })
	elseif t == "PP" then
		if cur == nil or want == nil then
			return cur == want
		end
		return cur.Density == want.Density and cur.Friction == want.Friction and cur.Elasticity == want.Elasticity
			and cur.FrictionWeight == want.FrictionWeight and cur.ElasticityWeight == want.ElasticityWeight
	elseif t == "Font" then
		return typeof(cur) == "Font" and cur.Family == want.Family and cur.Weight == want.Weight and cur.Style == want.Style
	elseif t == "tags" then
		return type(cur) == "table" and table.concat(cur, "\0") == table.concat(want, "\0")
	end
	return cur == want
end


-- Delivered properties (protocol 8, docs/design/models.md). PROPS holds JSON {key: tagged base}:
-- a property by name, an attribute as "@Name", the tag set as "Tags"; a long string's base is
-- {t = "hash"} (gate serve compares those itself, from the text this plugin reports).
local function propsOf(i: Instance): { [string]: any }?
	local raw = i:GetAttribute(PROPS)
	if type(raw) ~= "string" then
		return nil
	end
	local ok, t = pcall(HttpService.JSONDecode, HttpService, raw)
	return if ok and type(t) == "table" then t else nil
end

-- A key's live value (tags sorted).
local function readKey(i: Instance, key: string): (boolean, any)
	if key == "Tags" then
		local t = i:GetTags()
		table.sort(t)
		return true, t
	elseif string.sub(key, 1, 1) == "@" then
		return true, i:GetAttribute(string.sub(key, 2))
	end
	return pcall(function()
		return (i :: any)[key]
	end)
end

-- Sets a key (tags: exactly the list given).
local function writeKey(i: Instance, key: string, value: any)
	if key == "Tags" then
		local keep = {}
		for _, t in value do
			keep[t] = true
		end
		for _, t in i:GetTags() do
			if not keep[t] then
				i:RemoveTag(t)
			end
		end
		for _, t in value do
			if not i:HasTag(t) then
				i:AddTag(t)
			end
		end
	elseif string.sub(key, 1, 1) == "@" then
		i:SetAttribute(string.sub(key, 2), value)
	else
		(i :: any)[key] = value
	end
end

-- Whether `cur` is what the tagged `tv` describes, for a delivered key (the props op and its
-- report); anything that can't be compared isn't. sameAs, and a Color3 also counts as the
-- project's value when each channel rounds to the same 0-255 step: a colour picked or typed in
-- Studio's colour fields is n/255 and a project's decimals round to it (0.047 for 12/255). This
-- only decides "already holds the project's value"; a write still sets the project's numbers.
-- World ops keep sameAs, exact like the Rust world diff (src/world/value.rs). (No local of its
-- own for the step compare: the plugin's top level is at Luau's 200-local limit in tests.)
local function sameTagged(cur: any, tv: any): boolean
	local ok, same = pcall(function()
		local want = decodeValue(tv, {})
		if sameAs(cur, tv, want) then
			return true
		end
		if tv.t ~= "C3" or typeof(cur) ~= "Color3" or typeof(want) ~= "Color3" then
			return false
		end
		return math.round(cur.R * 255) == math.round(want.R * 255)
			and math.round(cur.G * 255) == math.round(want.G * 255)
			and math.round(cur.B * 255) == math.round(want.B * 255)
	end)
	return ok and same == true
end

-- Two Luau values read from instances (a fresh one's default and a live one).
local function sameLuau(a: any, b: any): boolean
	if type(a) == "table" and type(b) == "table" then
		return table.concat(a, "\0") == table.concat(b, "\0")
	end
	return a == b or (a ~= a and b ~= b)
end

-- The keys of `i`'s stamp Studio holds differently now (hash keys are serve's to compare).
local function editedKeys(i: Instance, stamp: { [string]: any }): { string }
	local edited = {}
	for k, tv in stamp do
		if type(tv) ~= "table" or tv.t ~= "hash" then
			local okRead, cur = readKey(i, k)
			if not okRead or not sameTagged(cur, tv) then
				table.insert(edited, k)
			end
		end
	end
	table.sort(edited)
	return edited
end

-- `editedKeys` but the keys `op.dropEdited` lists (edits gate serve saw and --force drops).
local function editedBeyond(i: Instance, op: any): { string }
	local drop = {}
	for _, k in (if type(op.dropEdited) == "table" then op.dropEdited else {}) do
		drop[k] = true
	end
	local out = {}
	for _, k in editedKeys(i, propsOf(i) or {}) do
		if not drop[k] then
			table.insert(out, k)
		end
	end
	return out
end

-- What a scripts post says about `i`'s stamp, and a key that changes whenever that does.
local function propsReport(i: Instance): (any?, string)
	local raw = i:GetAttribute(PROPS)
	if type(raw) ~= "string" then
		return nil, ""
	end
	local stamp = propsOf(i) or {}
	local edited = editedKeys(i, stamp)
	local texts, textKeys = nil, {}
	for k, tv in stamp do
		if type(tv) == "table" and tv.t == "hash" then
			local okRead, cur = readKey(i, k)
			-- a text that isn't UTF-8 can't go in the JSON report; serve counts it as edited
			if okRead and type(cur) == "string" and utf8.len(cur) ~= nil then
				texts = texts or {}
				texts[k] = cur
				table.insert(textKeys, k .. "=" .. cur)
			end
		end
	end
	-- an edited key's live value when it is a string, number or bool, so serve can see Studio
	-- already holds what the project now wants (then nothing clashes)
	local values, valueKeys = nil, {}
	for _, k in edited do
		local okRead, cur = readKey(i, k)
		local kind = type(cur)
		-- (a string that isn't UTF-8 can't go in the JSON report; it just isn't compared)
		if okRead and ((kind == "string" and utf8.len(cur) ~= nil) or kind == "boolean" or (kind == "number" and cur == cur and math.abs(cur) ~= math.huge)) then
			values = values or {}
			values[k] = cur
			table.insert(valueKeys, k .. "=" .. tostring(cur))
		end
	end
	table.sort(textKeys)
	table.sort(valueKeys)
	return { stamp = raw, edited = edited, texts = texts, values = values },
		raw .. "\0" .. table.concat(edited, ",") .. "\0" .. table.concat(textKeys, "\0") .. "\0" .. table.concat(valueKeys, "\0")
end

-- FNV-1a over the bytes, and the length: tells a changed serialization apart.
local function fingerprint(b: buffer): string
	local h = 2166136261
	for i = 0, buffer.len(b) - 1 do
		h = bit32.bxor(h, buffer.readu8(b, i))
		-- h * 16777619 mod 2^32, without losing bits in a double
		h = (bit32.lshift(h, 24) + h * 403) % 4294967296
	end
	return string.format("%08x-%d", h, buffer.len(b))
end

-- Delivered models and tables (protocol 11, see the top). `session`/`job`: the push job being
-- applied (a model op downloads its file from it and uploads what it wrote).
local Models: { [string]: any } = { session = nil, job = 0 }
-- resolve's answer when a path goes through a delivered model's root
Models.INSIDE = "is inside the model gate delivered from a file at "

-- `why` when it is resolve's refusal to go through a model's root, else nil (just missing).
function Models.through(why: string?): string?
	return if why and string.sub(why, 1, #Models.INSIDE) == Models.INSIDE then why else nil
end

-- Whether an ancestor of `i` (not `i` itself) carries MODEL: gate never looks inside a model.
function Models.inside(i: Instance): boolean
	local p = i.Parent
	while p and p ~= game do
		if p:GetAttribute(MODEL) ~= nil then
			return true
		end
		p = p.Parent
	end
	return false
end

local ENTRY_ORDER = { 1, 3, 2, 4 } -- Key, Context, Source, Example
-- LocalizationTable entries as one deterministic text (design 4.7): each entry's four fields
-- ("" when missing) and its non-empty texts sorted by locale, entries sorted; arrays only, so
-- JSONEncode writes the same text for the same entries whatever their order.
function Models.canonical(list: any): string
	local function str(x: any): string
		return if type(x) == "string" then x else ""
	end
	local rows = {}
	for _, e in (if type(list) == "table" then list else {}) do
		if type(e) ~= "table" then
			continue
		end
		local values = {}
		if type(e.Values) == "table" then
			for locale, text in e.Values do
				if type(text) == "string" and text ~= "" then
					table.insert(values, { tostring(locale), text })
				end
			end
		end
		table.sort(values, function(a, b)
			return a[1] < b[1]
		end)
		table.insert(rows, { str(e.Key), str(e.Source), str(e.Context), str(e.Example), values })
	end
	table.sort(rows, function(a, b)
		for _, k in ENTRY_ORDER do
			if a[k] ~= b[k] then
				return a[k] < b[k]
			end
		end
		return false
	end)
	return HttpService:JSONEncode(rows)
end

function Models.canonicalFp(list: any): string
	return fingerprint(buffer.fromstring(Models.canonical(list)))
end

-- The canonical fp of what the table holds now; nil when GetEntries errors.
function Models.liveFp(t: Instance): string?
	local ok, list = pcall(function()
		return (t :: any):GetEntries()
	end)
	return if ok then Models.canonicalFp(list) else nil
end

-- A GateModel/GateTable stamp's {blob, fp}; nil when it doesn't parse as that (edited).
function Models.stamp(raw: any): any?
	if type(raw) ~= "string" then
		return nil
	end
	local ok, t = pcall(HttpService.JSONDecode, HttpService, raw)
	if ok and type(t) == "table" and type(t.blob) == "string" and type(t.fp) == "string" then
		return t
	end
	return nil
end

-- Whether a table's entries differ from what gate set (an unreadable stamp counts as edited).
function Models.tableEdited(t: Instance): boolean
	local st = Models.stamp(t:GetAttribute(TABLE))
	if not st then
		return true
	end
	local fp = Models.liveFp(t)
	return fp == nil or fp ~= st.fp
end

-- A LocalizationTable with no TABLE that holds entries, or whose entries can't be read: gate
-- didn't set them (its table op failed or never ran), so they are a person's.
function Models.unstampedEntries(t: Instance): boolean
	if t.ClassName ~= "LocalizationTable" or t:GetAttribute(TABLE) ~= nil then
		return false
	end
	local ok, list = pcall(function()
		return (t :: any):GetEntries()
	end)
	return not ok or #list > 0
end

-- The folder entry's `table` for a LocalizationTable carrying TABLE, and a key for it.
function Models.tableReport(i: Instance): (any?, string)
	local raw = i:GetAttribute(TABLE)
	if raw == nil or i.ClassName ~= "LocalizationTable" then
		return nil, ""
	end
	local edited = Models.tableEdited(i)
	return { stamp = tostring(raw), edited = edited }, tostring(raw) .. "\0" .. tostring(edited)
end

-- Attributes or tags on `i` other than `mark`, PROPS and what PROPS lists: things gate never set.
local function extrasBeyond(i: Instance, mark: string): boolean
	local stamp = propsOf(i) or {}
	for name in i:GetAttributes() do
		if name ~= mark and name ~= PROPS and name ~= LAND_STAMP and name ~= MODEL and name ~= TABLE and stamp["@" .. name] == nil then
			return true
		end
	end
	local mine = {}
	local tags = stamp.Tags
	if type(tags) == "table" and type(tags.v) == "table" then
		for _, t in tags.v do
			mine[t] = true
		end
	end
	for _, t in i:GetTags() do
		if not mine[t] then
			return true
		end
	end
	return false
end

-- `known`: the caller already knows no ancestor carries MODEL. Nothing inside a delivered model
-- is ever tracked; its root is reported as a container, even a ModuleScript one.
local function track(i: Instance, known: boolean?)
	if not known and Models.inside(i) then
		return
	end
	if i:GetAttribute(MODEL) ~= nil then
		folders[i] = true
	elseif isScript(i) then
		tracked[i] = true
	elseif
		i:GetAttribute(DIR_MARK) == true
		or i:GetAttribute(PROPS) ~= nil
		or (i:GetAttribute(TABLE) ~= nil and i.ClassName == "LocalizationTable")
	then
		folders[i] = true
	end
end

-- The first look at a root: what `track` picks up later (a person's instance gate delivered
-- values to carries PROPS but no DIR_MARK, and must be reported after a restart too). Never
-- goes below a delivered model's root, so nothing in it gets an id.
local function scanRoot(svc: Instance)
	local function walk(p: Instance)
		for _, d in p:GetChildren() do
			track(d, true)
			if tracked[d] then
				chainOf(d) -- hands out ids in Studio's child order
			end
			if d:GetAttribute(MODEL) == nil then
				walk(d)
			end
		end
	end
	walk(svc)
end

-- Attributes or tags gate didn't set on a container (it sets DIR_MARK, PROPS and what PROPS lists).
local function hasExtras(i: Instance): boolean
	return extrasBeyond(i, DIR_MARK)
end

local function isGateFolder(i: Instance): boolean
	return i.ClassName == "Folder" and i:GetAttribute(DIR_MARK) == true
end

-- Whether a folder holds or carries something gate didn't write. Scripts and containers gate
-- marked don't count: gate serve sees those itself.
local function foreignOf(f: Instance): boolean
	if hasExtras(f) then
		return true
	end
	for _, c in f:GetChildren() do
		if not isScript(c) and c:GetAttribute(DIR_MARK) ~= true and c:GetAttribute(MODEL) == nil then
			return true
		end
	end
	return false
end

-- Whether an unmarked container is gate's to take over: no attributes or tags, and nothing in
-- it but stamped scripts and plain folders (gate 0.2.x created folders without marking them).
local function adoptable(i: Instance): boolean
	if hasExtras(i) or i:GetAttribute(MODEL) ~= nil then
		return false
	end
	for _, d in i:GetDescendants() do
		if d:GetAttribute(MODEL) ~= nil then
			return false
		elseif isScript(d) then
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

-- The world mirror (src/world/mirror.rs, feature "worldMirror"): filled in below, next to findUnit.
local WorldMirror: { [string]: any } = { units = {}, dirty = {}, key = nil }
-- Reclaim's world check (feature worldCheck, src/world/unpulled.rs), in this table since the
-- chunk is near Luau's 200 locals: `base` is the baseline of the declared units, boxes and
-- slots, taken at the Studio launch's first begin (`begun`) and never later: after a lost session,
-- edits made since would read as the copy's file. Defined further down.
-- untrusted: units whose stamp this Studio set when a pull or adopt read them, before any file
-- was written (a CLI without stampAfter asked): the files may never have been written (another
-- unit failed), so check reads say `stampTrusted = false` and reclaim doesn't take the stamp as
-- pulled. Any other stamp (a push, an apply, stampUnits after the files are written) clears it.
WorldMirror.check = { base = nil, begun = false, untrusted = {} } :: { [string]: any }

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
-- What a copy that plays answers a push or world job (feature playGuard).
local PLAY_REFUSAL = "playing: the copy is playing; gate doesn't push or run world jobs into it until the play stops"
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

-- The panel's shared state: its log ring (this plugin's lines, then serve's events) and the
-- widget once made. The UI lives in makePanel at the bottom.
-- `serveEvents`: serve's event log is reaching the panel, so lines serve logs too (pushes,
-- world jobs, reconnects) stay out of the panel's ring (their Output prints stay).
local Panel: { [string]: any } = { lines = {}, widget = nil, onLine = nil, serveEvents = false }
local LOG_KEEP = 300
Panel.count = 0
function Panel.log(level: string, text: string, at: number?, dup: boolean?)
	Panel.count += 1
	local entry = { at = at or DateTime.now().UnixTimestampMillis / 1000, level = level, text = text, n = Panel.count, dup = dup }
	table.insert(Panel.lines, entry)
	-- `merging`: a first fetch sorts and trims the whole ring itself
	if #Panel.lines > LOG_KEEP and not Panel.merging then
		table.remove(Panel.lines, 1)
	end
	if Panel.onLine then
		-- never let the panel break the push or connect path that logged this
		pcall(Panel.onLine, entry)
	end
end

-- `servedToo`: serve's event log says the same, so the panel shows serve's line instead.
local function say(msg: string, servedToo: boolean?)
	print("[Gate] " .. msg)
	if not (servedToo and Panel.serveEvents) then
		Panel.log("info", msg, nil, servedToo)
	end
end

local function problem(msg: string)
	if msg ~= lastProblem then
		lastProblem = msg
		warn("[Gate] " .. msg)
		Panel.log("warn", msg)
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
	body.features = { "test", "testStart", "world", "worldLand", "regen", "serviceProps", "modelOpen", "terrain", "terrainLand", "copyTest", "terrainMerge", "liveRead", "pullShared", "worldMirror", "refreshPaths", "copyRead", "studioVersion", "assets", "playGuard", "worldCheck", "stampAfter" }
	-- feature "studioVersion" (no protocol bump): Studio's version(), which serve records per copy
	-- for gate world status --shared and shows in gate status for a place.
	pcall(function()
		local v = version()
		if type(v) == "string" and v ~= "" then
			body.studioVersion = v
		end
	end)
	local ok, code, v = request("POST", "begin", body)
	if not ok then
		if code == 0 then
			-- No gate serve running is the normal state in a real place: only say so after losing one.
			-- A copy's Studio is started by a running serve, so there it is always a fault: name it, and
			-- the boot timeout shows it (it quotes the last lines of Studio's log).
			if everConnected or IS_COPY then
				problem("can't reach gate serve on 127.0.0.1:" .. PORT .. " (" .. tostring(v) .. ")")
			end
		else
			problem("gate serve refused this place: " .. tostring(if type(v) == "table" then v.error else v))
		end
		return false
	end
	session = v.session
	everConnected = true
	-- the world baseline: at the launch's first begin only (a later one, after a lost session,
	-- would take the agent's edits for the file), before the first sweep, so before any job
	if IS_COPY and not WorldMirror.check.begun then
		WorldMirror.check.begun = true
		if type(v.worldBase) == "table" then
			local okBase, errBase = pcall(WorldMirror.check.takeBase, v.worldBase, v.session)
			if not okBase then
				problem("couldn't take the world baseline (reclaim then goes by the files alone): " .. cleanMessage(errBase))
			end
		end
	end
	table.clear(sentSource)
	table.clear(sentKey)
	table.clear(sentStamp)
	table.clear(sentId)
	table.clear(sentFolderKey)
	table.clear(sentFolderId)
	table.clear(sentServiceKey)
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
	folderKeys: { string },
	services: { any }?,
	serviceInsts: { Instance }?,
	serviceKeys: { string }?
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
		services = if services and #services > 0 then services else nil,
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
	-- the world mirror's dirty units go with the post; back in the set if it fails
	local dirtyUnits = WorldMirror.take()
	if #dirtyUnits > 0 then
		body.worldDirty = dirtyUnits
	end
	local ok, code, v = request("POST", "scripts", body)
	if not ok or session ~= forSession then
		WorldMirror.restore(dirtyUnits)
	end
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
	for i, inst in serviceInsts or {} do
		sentServiceKey[inst] = (serviceKeys :: { string })[i]
	end
	-- serve says which landed units to watch while the world mirror is on; nothing: watch none
	WorldMirror.set(if type(v) == "table" then v.worldMirror else nil)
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
	-- services carrying GateProps go with the last chunk too (their own list: not folders)
	local serviceBatch, serviceInsts, serviceKeys = {}, {}, {}
	local function flush(last: boolean): boolean
		local okSend
		if last then
			okSend = post(forSession, batch, insts, keys, initial, folderBatch, folderInsts, folderKeys, serviceBatch, serviceInsts, serviceKeys)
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
		local isModel = s:GetAttribute(MODEL) ~= nil
		if not chain or isModel or Models.inside(s) then
			-- gone, or now inside a delivered model (moved in, or an ancestor got the stamp), or a
			-- model root itself (reported as a container from now on, under a new id)
			tracked[s] = nil
			if sentId[s] then
				pendingRemoved[sentId[s]] = true
				sentSource[s], sentKey[s], sentStamp[s], sentId[s] = nil, nil, nil, nil
			end
			if chain and isModel and not Models.inside(s) then
				ids[s] = nil
				folders[s] = true
			end
		else
			local okSrc, src = pcall(function()
				return (s :: any).Source
			end)
			local stamp = s:GetAttribute(STAMP)
			stamp = if type(stamp) == "string" then stamp else nil
			local props, propsKey = propsReport(s)
			key = (key :: string) .. "\0p:" .. propsKey
			local landStamp = s:GetAttribute(LAND_STAMP)
			-- a push that finds Studio already holding its text changes only the stamp: send that too
			if okSrc and (src ~= sentSource[s] or key ~= sentKey[s] or (stamp or false) ~= sentStamp[s]) then
				table.insert(batch, {
					id = idOf(s),
					chain = chain,
					runContext = runContextOf(s),
					stamp = stamp,
					land = if landStamp == nil then nil else tostring(landStamp),
					source = src,
					props = props,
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
		local modelRaw = f:GetAttribute(MODEL)
		local inside = chain ~= nil and Models.inside(f)
		if not chain or (isScript(f) and modelRaw == nil) or inside then
			folders[f] = nil
			if sentFolderId[f] then
				pendingRemoved[sentFolderId[f]] = true
				sentFolderKey[f], sentFolderId[f] = nil, nil
			end
			if chain and not inside and isScript(f) then
				-- a model root whose stamp went: a script again, under a new id
				ids[f] = nil
				tracked[f] = true
			end
		else
			local model = if modelRaw == nil then nil else tostring(modelRaw)
			local gate = f:GetAttribute(DIR_MARK) == true
			-- a model root holds nothing gate looks at, and its stamp is gate's
			local foreign = model == nil and foreignOf(f)
			local extras = model == nil and hasExtras(f)
			local props, propsKey = propsReport(f)
			local tbl, tableKey = Models.tableReport(f)
			local loose = Models.unstampedEntries(f)
			local fkey = (key :: string)
				.. "\0g:"
				.. tostring(gate)
				.. "\0f:"
				.. tostring(foreign)
				.. "\0x:"
				.. tostring(extras)
				.. "\0p:"
				.. propsKey
				.. "\0m:"
				.. (model or "")
				.. "\0t:"
				.. tableKey
				.. "\0e:"
				.. tostring(loose)
			if fkey ~= sentFolderKey[f] then
				table.insert(folderBatch, {
					id = idOf(f),
					chain = chain,
					gate = gate,
					foreign = foreign,
					extras = extras,
					props = props,
					model = model,
					table = tbl,
					unstamped_entries = if loose then true else nil,
				})
				table.insert(folderInsts, f)
				table.insert(folderKeys, fkey)
			end
		end
	end
	-- Services: reported while they carry GateProps, and once more when it goes (props nil).
	-- Each child read in its own pcall (as Regen.find): one a plugin can't read is passed over,
	-- never the whole sweep.
	for _, svc in game:GetChildren() do
		local okRead, entry, skey = pcall(function()
			if svc:GetAttribute(PROPS) == nil and sentServiceKey[svc] == nil then
				return nil, nil
			end
			local props, propsKey = propsReport(svc)
			local key = if props then "p:" .. propsKey else ""
			if key == sentServiceKey[svc] then
				return nil, nil
			end
			return { name = svc.Name, class = svc.ClassName, props = props }, key
		end)
		if okRead and entry then
			table.insert(serviceBatch, entry)
			table.insert(serviceInsts, svc)
			table.insert(serviceKeys, skey)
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
		or #serviceBatch > 0
		or next(pendingRemoved) ~= nil
		or os.clock() - lastSent > HEARTBEAT_SECONDS
		or (IS_COPY and (editCount > 0 or playingNow() ~= reportedPlaying))
		or next(WorldMirror.dirty) ~= nil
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

-- Stamps a script gate just wrote: GateHash, and GateLand when the op comes from a land.
local function stampScript(inst: Instance, op: any)
	inst:SetAttribute(STAMP, op.stamp)
	if type(op.land) == "string" then
		inst:SetAttribute(LAND_STAMP, op.land)
	end
end

-- Whether gate wrote `c`: stamped (mark STAMP), marked (mark DIR_MARK), or any of those or
-- PROPS (no mark).
local function gateOwned(c: Instance, mark: string?): boolean
	if mark == STAMP then
		return c:GetAttribute(STAMP) ~= nil
	elseif mark == DIR_MARK then
		return c:GetAttribute(DIR_MARK) == true
	elseif mark == MODEL then
		return c:GetAttribute(MODEL) ~= nil
	end
	return c:GetAttribute(STAMP) ~= nil or c:GetAttribute(DIR_MARK) == true or c:GetAttribute(PROPS) ~= nil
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
-- Never steps into a delivered model's root on the way to something deeper in `path`.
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
		if i < #path and node:GetAttribute(MODEL) ~= nil then
			return nil, Models.INSIDE .. table.concat(path, ".", 1, i)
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
	local edited = editedBeyond(old, op)
	if #edited > 0 then
		return table.concat(edited, ", ") .. " edited in Studio since gate set it"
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
	if extrasBeyond(old, STAMP) then
		return "has attributes or tags gate didn't set"
	end
	-- An open document can hold text .Source doesn't show yet: never replace it.
	local okDoc, doc = pcall(ScriptEditorService.FindScriptDocument, ScriptEditorService, old)
	if okDoc and doc then
		return "open in an editor"
	end
	return nil
end

-- World blobs (also a push's model files, protocol 11) ------------------------------------------

local SerializationService = game:GetService("SerializationService")

local function requestRaw(method: string, path: string, body: string?): (boolean, number, string)
	local ok, res = pcall(HttpService.RequestAsync, HttpService, {
		Url = BASE .. path,
		Method = method,
		Headers = { ["Content-Type"] = "application/octet-stream" },
		Body = body,
	})
	if not ok then
		return false, 0, tostring(res)
	end
	return res.Success, res.StatusCode, res.Body
end

local function serializeSettled(root: Instance): buffer
	local prev = SerializationService:SerializeInstancesAsync({ root })
	for _ = 1, 20 do
		task.wait(0.5)
		local cur = SerializationService:SerializeInstancesAsync({ root })
		if buffer.tostring(cur) == buffer.tostring(prev) then
			return cur
		end
		prev = cur
	end
	return prev
end

-- Uploads `b` as `unit` in 1 MB parts; returns gate serve's decoded answer to the last part (a
-- model's `<key>~written` upload into a push job is answered with its fingerprint).
local function upload(forSession: string, job: number, unit: string, b: buffer): any
	local s = buffer.tostring(b)
	local parts = math.max(1, math.ceil(#s / CHUNK_BYTES))
	local answer = nil
	for p = 0, parts - 1 do
		local q = string.format("world/blob?session=%s&job=%d&unit=%s&part=%d&parts=%d", HttpService:UrlEncode(forSession), job, HttpService:UrlEncode(unit), p, parts)
		local ok, code, body = requestRaw("POST", q, string.sub(s, p * CHUNK_BYTES + 1, (p + 1) * CHUNK_BYTES))
		if not ok then
			error("uploading unit " .. unit .. " to gate serve failed (" .. tostring(code) .. "): " .. tostring(body), 0)
		end
		if p == parts - 1 then
			pcall(function()
				answer = HttpService:JSONDecode(body)
			end)
		end
	end
	return answer
end

-- The file gate serve holds for `unit` in this job, deserialized (not parented): every root.
function Models.files(forSession: string, job: number, unit: string): { Instance }
	local q = string.format("world/blob?session=%s&job=%d&unit=%s", HttpService:UrlEncode(forSession), job, HttpService:UrlEncode(unit))
	local ok, code, body = requestRaw("GET", q, nil)
	if not ok then
		error("fetching unit " .. unit .. "'s file from gate serve failed (" .. tostring(code) .. "): " .. tostring(body), 0)
	end
	return SerializationService:DeserializeInstancesAsync(buffer.fromstring(body))
end

local function modelStampText(blob: any, fp: string): string
	return HttpService:JSONEncode({ blob = tostring(blob), fp = fp })
end

-- Is `s` a script that is open in an editor? Its document can hold text .Source and the
-- serialization don't show yet. Doesn't yield. Only this Studio's editors are seen.
function Models.isOpen(s: Instance): boolean
	if not isScript(s) then
		return false
	end
	local okDoc, doc = pcall(ScriptEditorService.FindScriptDocument, ScriptEditorService, s)
	return okDoc and doc ~= nil
end

-- Why a model at `root` may not be replaced or deleted now: a script in it (or the root itself)
-- is open in an editor (design 4.6, like put/del/swap; plugin feature `modelOpen`).
function Models.openInside(root: Instance): string?
	local open = Models.openUnder(root)
	return if open then open .. ", then push again" else nil
end

-- The same for a unit or an op of one: what runs again (a land, push or merge) says that itself.
-- `leaves`: what goes out from under `root` first, with all in it, doesn't count.
function Models.openUnder(root: Instance, leaves: { [Instance]: boolean }?): string?
	local all = root:GetDescendants()
	table.insert(all, 1, root)
	for _, d in all do
		if Models.isOpen(d) then
			local at = d
			while at ~= root and not (leaves and leaves[at]) do
				at = at.Parent :: Instance
			end
			if at == root then
				return d:GetFullName() .. " is open in an editor in Studio; close it there"
			end
		end
	end
	return nil
end

-- The first editor a unit's `ops` would close, in the same words: that of a script main changed
-- (a replace), or of one in what main deleted that no move takes out first. nil: none. `live`: the
-- unit by GateId; it gains what a `pair` finds (added by hand, main's too, and replaced as such).
function Models.openFor(live: { [string]: Instance }, ops: { any }): string?
	local leaves: { [Instance]: boolean } = {}
	for _, op in ops do
		if op.op == "move" and live[op.gid] then
			leaves[live[op.gid]] = true
		elseif op.op == "pair" and live[op.parent] and not live[op.gid] then
			for _, c in live[op.parent]:GetChildren() do
				if c.Name == op.name and c.ClassName == op.class and c:GetAttribute("GateId") == nil then
					live[op.gid] = c
				end
			end
		end
	end
	for _, op in ops do
		local inst = live[op.gid]
		local open = nil
		if inst and op.op == "delete" then
			open = Models.openUnder(inst, leaves)
		elseif inst and op.op == "replace" and Models.isOpen(inst) then
			open = Models.openUnder(inst)
		end
		if open then
			return open
		end
	end
	return nil
end

-- `model` (design 4.6): the file's one root replaces what is at op.path whole, as a compare-and-
-- swap of the old root's settled serialization (op.expect.fp), or lands where nothing is
-- (op.expect null). Returns nil and {fp} or {warning} on success, else why.
function Models.model(op: any): (string?, any?)
	local path = op.path
	local where = table.concat(path, ".")
	local name = path[#path]
	local parent, why = resolve(path, #path - 1)
	if not parent then
		return why
	end
	local okGet, list = pcall(Models.files, Models.session, Models.job, tostring(op.key))
	if not okGet then
		return cleanMessage(list)
	end
	if #list ~= 1 then
		for _, r in list do
			pcall(r.Destroy, r)
		end
		return "the file holds " .. #list .. " root instances, not one"
	end
	local new = list[1]
	-- named and stamped before it is parented, so nothing in it is ever tracked
	local okStamp, stampErr = pcall(function()
		new.Name = name
		new:SetAttribute(MODEL, modelStampText(op.blob, ""))
	end)
	if not okStamp then
		new:Destroy()
		return "couldn't stamp the model: " .. cleanMessage(stampErr)
	end
	local adopt = op.adopt == true
	local old: Instance? = nil
	if op.expect == nil then
		if parent:FindFirstChild(name) then
			new:Destroy()
			return "something is already at " .. where .. " in Studio (gate didn't put it there); push again"
		end
	else
		old = resolve(path, #path, MODEL)
		local okSer, bytes = false, nil
		if old and (old:GetAttribute(MODEL) ~= nil or adopt) then
			okSer, bytes = pcall(serializeSettled, old)
		end
		-- no yield from the last serialization to the write
		if
			not old
			or not okSer
			or old.Parent ~= parent
			or (old:GetAttribute(MODEL) == nil and not adopt)
			or type(op.expect) ~= "table"
			or fingerprint(bytes) ~= op.expect.fp
		then
			new:Destroy()
			return "changed in Studio since gate read it; push again"
		end
		local open = Models.openInside(old :: Instance)
		if open then
			new:Destroy()
			return open
		end
	end
	local okAdd, addErr = pcall(function()
		new.Parent = parent
	end)
	if not okAdd then
		new:Destroy()
		return "couldn't add the model: " .. cleanMessage(addErr)
	end
	if old then
		old:Destroy()
	end
	folders[new] = true
	-- the stamp's fp: what Studio holds right after the write, fingerprinted by serve
	local okUp, answer = pcall(function()
		return upload(Models.session, Models.job, tostring(op.key) .. "~written", SerializationService:SerializeInstancesAsync({ new }))
	end)
	if okUp and type(answer) == "table" and type(answer.fp) == "string" and answer.fp ~= "" then
		new:SetAttribute(MODEL, modelStampText(op.blob, answer.fp))
		return nil, { fp = answer.fp }
	end
	local reason = if not okUp
		then cleanMessage(answer)
		elseif type(answer) == "table" and type(answer.fpError) == "string" then answer.fpError
		else "gate serve's answer held no fingerprint"
	return nil, { warning = "written, but not fingerprinted (" .. reason .. "): the next change to it is refused until --force" }
end

-- `modelDel`: deletes the model gate delivered at op.path while it is unedited.
function Models.modelDel(op: any): string?
	local path = op.path
	local inst, why = resolve(path, #path, MODEL)
	if not inst then
		return Models.through(why) -- already gone, unless the path goes through a model
	end
	local raw = inst:GetAttribute(MODEL)
	local st = Models.stamp(raw)
	if not st or st.blob ~= op.blob then
		return "changed in Studio since gate looked"
	end
	local parent = inst.Parent
	local okSer, bytes = pcall(serializeSettled, inst)
	if not okSer then
		return "couldn't serialize it: " .. cleanMessage(bytes)
	end
	-- no yield from here to the delete
	if inst.Parent ~= parent or inst:GetAttribute(MODEL) ~= raw or type(op.expect) ~= "table" or fingerprint(bytes) ~= op.expect.fp then
		return "edited in Studio since gate read it; left in place"
	end
	local open = Models.openInside(inst)
	if open then
		return open
	end
	inst:Destroy()
	return nil
end

-- `table`: sets a LocalizationTable's entries whole (design 4.6), checked against op.expect.
function Models.table(op: any): string?
	local path = op.path
	local t, why = resolve(path, #path)
	if not t then
		return why
	end
	if t.ClassName ~= "LocalizationTable" then
		return "is a " .. t.ClassName .. " in Studio, not a LocalizationTable"
	end
	local e = if type(op.expect) == "table" then op.expect else {}
	-- from the read to the write nothing yields
	local okGet, old = pcall(function()
		return (t :: any):GetEntries()
	end)
	if not okGet then
		return "couldn't read its entries: " .. cleanMessage(old)
	end
	if type(e.fp) == "string" then
		if Models.canonicalFp(old) ~= e.fp then
			return "entries edited in Studio since gate looked"
		end
	elseif e.t == "new" then
		if #old > 0 and not op.adopt and Models.canonicalFp(old) ~= Models.canonicalFp(op.entries) then
			return "already has entries gate didn't set (gate push --adopt replaces them)"
		end
	elseif e.t ~= "any" then
		return "a table op came without an expect gate knows"
	end
	local okSet, setErr = pcall(function()
		(t :: any):SetEntries(op.entries)
	end)
	if not okSet then
		pcall(function()
			(t :: any):SetEntries(old)
		end)
		return "Studio refused the entries: " .. cleanMessage(setErr)
	end
	-- read back, so the stamp is what Studio holds
	t:SetAttribute(TABLE, modelStampText(op.blob, Models.liveFp(t) or ""))
	folders[t] = true
	return nil
end

-- One op. Returns nil on success, or why it wasn't applied (and whether it was there already, and
-- for a model op its result's fp or warning).
local function applyOp(op: any): (string?, boolean?, any?)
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
			-- Take over an unmarked Folder that holds only gate's things (made by gate 0.2.x);
			-- anything else stays someone else's (since gate deletes containers of any class it
			-- marked, a person's StringValue or RemoteEvent is never marked). Either way report it.
			if there:GetAttribute(DIR_MARK) ~= true and there.ClassName == "Folder" and adoptable(there) then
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
				stampScript(inst, op)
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
				stampScript(inst, op)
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
			stampScript(existing, op) -- same text, new stamp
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
			stampScript(existing, op)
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
			stampScript(existing, op)
			return nil
		end
		if wrote then
			-- The callback returned the new text but the call then failed: stamp only if the text
			-- is visibly there, otherwise report it (nothing was overwritten by gate's fallback).
			if sourceOf(existing) == op.source then
				stampScript(existing, op)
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
		local inst, why = resolve(path, #path, STAMP)
		if not inst then
			return Models.through(why) -- already gone, unless the path goes through a model
		end
		if inst:GetAttribute(STAMP) == nil then
			return "gate didn't write it"
		end
		if sourceOf(inst) ~= op.expect then
			return "changed in Studio since gate looked"
		end
		local edited = editedBeyond(inst, op)
		if #edited > 0 then
			return table.concat(edited, ", ") .. " edited in Studio since gate set it"
		end
		-- Plain empty folders (gate 0.2.x left them unmarked) go with it; anything else under it
		-- stays, so it does too: a folder gate marked is still there only because serve kept it
		-- or its rmdir just failed, and attributes or tags are someone's.
		for _, d in inst:GetDescendants() do
			if d.ClassName ~= "Folder" then
				return "has children gate didn't write"
			end
			if next(d:GetAttributes()) ~= nil or #d:GetTags() > 0 then
				return d.Name .. " under it stays"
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
		local inst, why = resolve(path, #path, DIR_MARK)
		if not inst then
			return Models.through(why) -- already gone, unless the path goes through a model
		end
		if inst:GetAttribute(DIR_MARK) ~= true then
			return "gate didn't create it"
		end
		local want = if type(op.class) == "string" then op.class else "Folder"
		if inst.ClassName ~= want then
			return "is a " .. inst.ClassName .. ", not a " .. want
		end
		local edited = editedKeys(inst, propsOf(inst) or {})
		if #edited > 0 then
			return table.concat(edited, ", ") .. " edited in Studio since gate looked"
		end
		if inst.ClassName == "LocalizationTable" and inst:GetAttribute(TABLE) ~= nil and Models.tableEdited(inst) then
			return "entries edited in Studio since gate looked"
		end
		if Models.unstampedEntries(inst) then
			return "holds entries gate didn't set"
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
			stampScript(new, op)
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
			stampScript(new, op)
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
	elseif op.op == "props" then
		local inst, why = resolve(path, #path, nil)
		if not inst then
			return why
		end
		if inst.ClassName ~= op.class then
			return "is a " .. inst.ClassName .. " in Studio, not a " .. tostring(op.class)
		end
		-- a fresh instance of the class gives a property's default, for keys gate has no base for
		local fresh: Instance? = nil
		local function default(key: string): (boolean, any)
			if key == "Tags" then
				return true, {}
			elseif string.sub(key, 1, 1) == "@" then
				return true, nil
			end
			if not fresh then
				local okNew, f = pcall(Instance.new, op.class)
				if not okNew then
					return false, nil
				end
				fresh = f
			end
			return readKey(fresh :: Instance, key)
		end
		-- check every key first; nothing is written unless all pass. Every `new` key Studio
		-- already holds another value of is named, not only the first.
		local writes = {}
		local blocked: string? = nil
		local alreadySet = {}
		for _, s in op.set do
			local okRead, cur = readKey(inst, s.key)
			if not okRead then
				blocked = "can't read " .. tostring(s.key)
				break
			end
			local want = decodeValue(s.value, {})
			local e = s.expect
			if e.t == "new" then
				if not op.adopt and not sameTagged(cur, s.value) then
					local okDef, def = default(s.key)
					if not okDef or not sameLuau(cur, def) then
						table.insert(alreadySet, s.key)
						continue
					end
				end
			elseif e.t ~= "any" and not sameTagged(cur, e) then
				blocked = s.key .. " changed in Studio since gate looked"
				break
			end
			table.insert(writes, { key = s.key, value = want, old = cur })
		end
		if not blocked and #alreadySet > 0 then
			blocked = if #alreadySet == 1
				then alreadySet[1] .. " is already set in Studio and gate didn't set it (gate push --adopt sets it)"
				else table.concat(alreadySet, ", ") .. " are already set in Studio and gate didn't set them (gate push --adopt sets them)"
		end
		if not blocked then
			for _, u in op.unset do
				local okRead, cur = readKey(inst, u.key)
				if not okRead or not sameTagged(cur, u.expect) then
					blocked = u.key .. " changed in Studio since gate looked"
					break
				end
				table.insert(writes, { key = u.key, value = nil, old = cur })
			end
		end
		if fresh then
			fresh:Destroy()
		end
		if blocked then
			return blocked
		end
		-- write every key with no yield in between; a failure puts back what was written
		local done = {}
		for _, w in writes do
			local okSet, setErr = pcall(writeKey, inst, w.key, w.value)
			if not okSet then
				for j = #done, 1, -1 do
					pcall(writeKey, inst, done[j].key, done[j].old)
				end
				return "couldn't set " .. w.key .. ": " .. cleanMessage(setErr)
			end
			table.insert(done, w)
		end
		inst:SetAttribute(PROPS, if op.stamp == "{}" then nil else op.stamp)
		-- a service is never a folder: the sweep reports it in `services` from its stamp
		if not isScript(inst) and inst.Parent ~= game then
			folders[inst] = true
		end
		return nil
	elseif op.op == "model" then
		local why, extra = Models.model(op)
		return why, nil, extra
	elseif op.op == "modelDel" then
		return Models.modelDel(op)
	elseif op.op == "table" then
		return Models.table(op)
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

-- Why a write into the real place under the land lease may not go on: `lease` ({name, landId})
-- isn't the land lease the place holds now. Nil when it is. Never yields. (`gate world pull
-- --from shared` sets ids only under it; terrain has its own words, TerrainBoxes.leaseLost.)
local function landLeaseLost(lease: any): string?
	local name = if type(lease) == "table" then lease.name else nil
	if type(name) ~= "string" or string.sub(name, 1, 14) ~= "GateLandLease_" or type(lease.landId) ~= "string" or lease.landId == "" then
		return "a pull from the shared place writes ids only under the land lease, and this job names none: run gate world pull <unit> --from shared"
	end
	if leaseHolder(attrText(name), serverNow()) ~= lease.landId then
		return "the land lease isn't this pull's any more (it ran out, or a land took it), so no ids were set: pull again"
	end
	return nil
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
		-- every repo's landed record name, so a land from another repo is refused by name
		local landed = {}
		for name in ServerStorage:GetAttributes() do
			if string.sub(name, 1, 11) == "GateLanded_" then
				table.insert(landed, name)
			end
		end
		table.sort(landed)
		return true, { values = values, landed = landed }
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

-- ChangeHistory: every push, record and world job that writes runs in its own recording
-- (W-S10), so it is one undo step of its own and never folds into someone's open recording.
-- Waits up to 3 s for another recording (an MCP call's, say) to finish; then writes without one.
local function recorded(name: string, fn: () -> ...any): ...any
	local id = nil
	local t0 = os.clock()
	while true do
		local ok, r = pcall(ChangeHistoryService.TryBeginRecording, ChangeHistoryService, name)
		if not ok then
			break
		end
		id = r
		if id or os.clock() - t0 > 3 then
			break
		end
		task.wait(0.1)
	end
	local res = table.pack(pcall(fn))
	if id then
		pcall(ChangeHistoryService.FinishRecording, ChangeHistoryService, id, Enum.FinishRecordingOperation.Commit)
	end
	if not res[1] then
		error(res[2], 0)
	end
	return table.unpack(res, 2, res.n)
end

-- World (`gate world`, design world.md W2/W3; copies only). A unit is an instance tree whose
-- root carries attribute and tag GateUnit = <unit id>; every instance in it carries GateId.
-- Jobs come as the outbox's {job, world = {kind, units}}:
--   read:  per unit, the settled serialization (uploaded to world/blob), its fingerprint and
--          the copy's stamp (ServerStorage.GateWorld attribute Stamps, JSON {unit: fp}: the
--          fingerprint after the last pull or push, so gate tells edits made in the copy).
--   pull:  marks the instance at the unit's path if no instance is marked yet, gives ids
--          (POST world/ids with the scan; gate decides), serializes, uploads, stamps.
--   apply: ops (insert, move, replace, set, attr, tags, delete; each a compare-and-swap), or the
--          whole unit (whole, insertUnit) from the file gate sends (GET world/blob); then points
--          the unit's references out of it again (u.refs, by target path), serializes, uploads
--          and stamps.
--   apply with u.refresh (`gate copy refresh --paths`, feature "refreshPaths"): the shared
--          place's live subtree (GET world/blob) replaces the copy's whole (the marked unit, or
--          with u.byPath the instance at the path), or goes in at the path; joints and
--          references as above; stamped unless u.noStamp (a subtree that isn't a unit).
-- The serialization counts once two in a row agree (0.5 s apart), as W-S1 found.
-- `gate land` sends world units to the real place (W4a, W4) as {kind = read | apply | adopt,
-- shared = true}, never in a copy, never stamped here (gate keeps the stamps in the landed
-- record), all of one land in one ChangeHistory recording:
--   read:  as in a copy, plus u.inbound: the references from elsewhere in the place into those
--          instances (a land refuses to delete what something still points at).
--   apply: whole (insertUnit, whole) or u.merge (u.pivotMerge: with pivot ops): the unit's fingerprint must still be expectFp,
--          then the ops (plus pair: a hand-added instance takes main's id), the ~written upload,
--          the settle wait, then joints (u.joints: Weld/Motor6D to outside parts, which
--          serialization drops) and references. A replace re-points inbound references.
--          An attr op marked afterRefs (a removal on a model whose Generator the land
--          re-points) runs after the references, and the settle is waited again before the
--          read-back; its result says late = true.
--   adopt: `gate world adopt --shared`: marks and gives ids like a pull in a copy.
-- Derived subtrees (DERIVED: a GeneratedFolder under a ProceduralModel, which Studio regenerates)
-- are never scanned, given ids or merged; they stay in the bytes.
local CollectionService = game:GetService("CollectionService")
local GATE_ID = "GateId"
local GATE_UNIT = "GateUnit"
local WORLD_FOLDER = "GateWorld"
-- Written together with the joints off, so welded parts don't drag each other (W-S2 step 3).
local ASSEMBLY = { CFrame = true, C0 = true, C1 = true, PivotOffset = true, WorldPivot = true }
-- How far Studio may settle an assembly CFrame from the value it was given and still hold that
-- value: studs per position component, and per rotation-matrix entry (src/world/tree.rs
-- SETTLE_POSITION, SETTLE_ROTATION). A welded unanchored part re-solves when a joint toggles
-- (~2.5e-4 studs), PivotTo leaves ulps: neither is a person's edit.
local SETTLE_POSITION, SETTLE_ROTATION = 1e-3, 1e-5

-- sameAs for a world op's expect, read from Studio: an assembly prop's CFrame within the settle
-- tolerance counts as the same. Everything else (and anything that isn't a CFrame) exactly.
local function sameSettled(prop: string?, cur: any, tv: any, want: any): boolean
	if sameAs(cur, tv, want) then
		return true
	end
	if tv.t ~= "CF" or prop == nil or not ASSEMBLY[prop] or type(tv.v) ~= "table" then
		return false
	end
	local ok, c = pcall(function()
		return { (cur :: any):GetComponents() }
	end)
	if not ok or #c ~= 12 then
		return false
	end
	for i = 1, 12 do
		local tol = if i <= 3 then SETTLE_POSITION else SETTLE_ROTATION
		if type(c[i]) ~= "number" or not (math.abs(c[i] - num(tv.v[i])) <= tol) then
			return false
		end
	end
	return true
end
-- Reference properties re-pointed after inserts and replaces (from the file's instances, or
-- from a replaced instance, to the copy's instance with the same GateId).
local REF_PROPS = { "Part0", "Part1", "PrimaryPart", "Attachment0", "Attachment1", "Adornee", "Value", "Generator" }
-- The references by which a joint holds its parts.
local JOINT_REFS = { Part0 = true, Part1 = true, Attachment0 = true, Attachment1 = true }
-- parent class -> child class whose subtree is derived (src/world/tree.rs DERIVED)
local DERIVED = { ProceduralModel = { GeneratedFolder = true } }

local function derivedRoot(i: Instance): boolean
	local p = i.Parent
	local kids = p and DERIVED[p.ClassName]
	return kids ~= nil and kids[i.ClassName] == true
end

local function pathOf(i: Instance): string
	local names = {}
	local at: Instance? = i
	while at and at ~= game do
		table.insert(names, 1, at.Name)
		at = at.Parent
	end
	return table.concat(names, ".")
end


local function stamps(): { [string]: string }
	local f = ServerStorage:FindFirstChild(WORLD_FOLDER)
	local text = f and f:GetAttribute("Stamps")
	local t = nil
	if type(text) == "string" then
		pcall(function()
			t = HttpService:JSONDecode(text)
		end)
	end
	return if type(t) == "table" then t else {}
end

local function setStamp(unit: string, fp: string)
	WorldMirror.check.untrusted[unit] = nil
	local f = ServerStorage:FindFirstChild(WORLD_FOLDER)
	if not f then
		f = Instance.new("Configuration")
		f.Name = WORLD_FOLDER
		f.Parent = ServerStorage
	end
	local t = stamps()
	t[unit] = fp
	f:SetAttribute("Stamps", HttpService:JSONEncode(t))
end

local function resolveUnitPath(path: string): (Instance?, string?)
	local parts = string.split(path, ".")
	local cur: Instance? = nil
	pcall(function()
		cur = game:FindService(parts[1])
	end)
	cur = cur or game:FindFirstChild(parts[1])
	if not cur then
		return nil, nil
	end
	for i = 2, #parts do
		local hits, found = 0, nil
		for _, c in (cur :: Instance):GetChildren() do
			if c.Name == parts[i] then
				hits += 1
				found = c
			end
		end
		if hits == 0 then
			return nil, nil
		elseif hits > 1 then
			return nil, hits .. " instances are at " .. table.concat(parts, ".", 1, i) .. ": rename all but one"
		end
		cur = found
	end
	return cur, nil
end

-- The unit's root in this place: the one instance marked with its id, else (with `adopt`) the
-- instance at its path, which it then marks.
local function findUnit(u: any, adopt: boolean): (Instance?, string?)
	local marked = {}
	for _, i in CollectionService:GetTagged(GATE_UNIT) do
		if i:GetAttribute(GATE_UNIT) == u.id and i:IsDescendantOf(game) then
			table.insert(marked, i)
		end
	end
	if #marked > 1 then
		local paths = {}
		for _, i in marked do
			table.insert(paths, pathOf(i))
		end
		return nil, "several instances are marked as unit " .. u.id .. " (" .. table.concat(paths, ", ") .. "): remove the extra ones (or their GateUnit tag)"
	elseif #marked == 1 then
		return marked[1], nil
	end
	local at, why = resolveUnitPath(u.path)
	if why or not at then
		return nil, why
	end
	local other = at:GetAttribute(GATE_UNIT)
	if type(other) == "string" and other ~= "" and other ~= u.id then
		return nil, u.path .. " is marked as unit " .. other .. ", not " .. u.id
	end
	if not adopt then
		return nil, "the instance at " .. u.path .. " isn't marked as unit " .. u.id .. " yet: gate world pull " .. u.id .. " marks it and pulls it"
	end
	at:SetAttribute(GATE_UNIT, u.id)
	CollectionService:AddTag(at, GATE_UNIT)
	return at, nil
end

-- The world mirror (src/world/mirror.rs, plugin feature "worldMirror"). Only in the real place's
-- edit DataModel, and only while serve hands this plugin the landed units to watch (the mirror is
-- switched on for the place: `gate.worldMirror` in its project): otherwise nothing is connected
-- and nothing tracked. A unit is marked dirty from signals on its own instances (Changed and
-- AttributeChanged on each, DescendantAdded/Removing on its root): Team Create edits from other
-- Studios replicate in without undo recordings, so ChangeHistoryService can't see them. The
-- handlers only set a flag; nothing is serialized here. Dirty ids go out with the next scripts
-- post (`worldDirty`), and serve asks for a read (a live read with `live.mirror`) once the unit
-- has been quiet. A unit with more instances than the budget gets only its root's signals: serve
-- never serializes it anyway.
function WorldMirror.mark(id: string)
	WorldMirror.dirty[id] = true
end

-- The dirty ids, cleared (the post that carries them puts them back if it fails).
function WorldMirror.take(): { string }
	local list = {}
	for id in WorldMirror.dirty do
		table.insert(list, id)
	end
	table.sort(list)
	table.clear(WorldMirror.dirty)
	return list
end

function WorldMirror.restore(list: { string })
	for _, id in list do
		WorldMirror.dirty[id] = true
	end
end

function WorldMirror.unwatch(id: string)
	local w = WorldMirror.units[id]
	if not w then
		return
	end
	for _, c in w.conns do
		c:Disconnect()
	end
	for _, list in w.inst do
		for _, c in list do
			c:Disconnect()
		end
	end
	WorldMirror.units[id] = nil
end

-- Signals on one landed unit; its root found as a land finds it (the GateUnit mark), never marked.
function WorldMirror.watch(u: any, limit: number)
	local id = tostring(u.id)
	-- `count`: instances with signals; `total`: all of them; `over`: some have none (over `limit`)
	local w = { path = tostring(u.path), conns = {}, inst = {}, root = nil, count = 0, total = 0, over = false }
	WorldMirror.units[id] = w
	local ok, root = pcall(findUnit, u, false)
	if not ok or not root then
		return
	end
	w.root = root
	local function mark()
		WorldMirror.dirty[id] = true
	end
	local function hook(i: Instance)
		if w.inst[i] then
			return
		elseif w.count >= limit then
			w.over = true
			return
		end
		w.count += 1
		local list = { i.Changed:Connect(mark), i.AttributeChanged:Connect(mark) }
		if i:IsA("ValueBase") then
			-- a value object's Changed fires for Value only: its name is a change too
			pcall(function()
				table.insert(list, i:GetPropertyChangedSignal("Name"):Connect(mark))
			end)
		end
		w.inst[i] = list
	end
	local all = root:GetDescendants()
	w.total = #all + 1
	if w.total <= limit then
		hook(root)
		for _, d in all do
			hook(d)
		end
	else
		-- over the budget: the mirror never reads it, so no signal per instance (its root's moves only)
		w.inst[root] = { root.Changed:Connect(mark) }
		w.count = limit
		w.over = true
	end
	table.insert(w.conns, root.DescendantAdded:Connect(function(d)
		WorldMirror.dirty[id] = true
		w.total += 1
		hook(d)
	end))
	table.insert(w.conns, root.DescendantRemoving:Connect(function(d)
		WorldMirror.dirty[id] = true
		w.total -= 1
		local list = w.inst[d]
		if list then
			w.inst[d] = nil
			w.count -= 1
			for _, c in list do
				c:Disconnect()
			end
		end
	end))
end

-- What serve said in its last scripts answer: `{units = {{id, path}}, budget = {instances}}`, or
-- nil (the mirror is off, or serve is older): then everything is let go. A unit whose root
-- wasn't there, has left the place, isn't the one marked instance any more, or got back under
-- the budget is looked for again; found, it is dirty: nothing watched it meanwhile.
function WorldMirror.set(spec: any)
	if IS_COPY or game.PlaceId == 0 or type(spec) ~= "table" or type(spec.units) ~= "table" then
		for id in WorldMirror.units do
			WorldMirror.unwatch(id)
		end
		table.clear(WorldMirror.dirty)
		WorldMirror.key = nil
		return
	end
	local limit = if type(spec.budget) == "table" and type(spec.budget.instances) == "number" then spec.budget.instances else 10000
	local want = {}
	for _, u in spec.units do
		if type(u) == "table" and type(u.id) == "string" and type(u.path) == "string" then
			want[u.id] = u
		end
	end
	-- the instances that carry each unit's mark: a duplicate, or another one than the watched root
	local marked: { [string]: { Instance } } = {}
	for _, i in CollectionService:GetTagged(GATE_UNIT) do
		local id = i:GetAttribute(GATE_UNIT)
		if type(id) == "string" and want[id] and i:IsDescendantOf(game) then
			marked[id] = marked[id] or {}
			table.insert(marked[id], i)
		end
	end
	for id in WorldMirror.units do
		if not want[id] then
			WorldMirror.unwatch(id)
		end
	end
	for id, u in want do
		local w = WorldMirror.units[id]
		if not w then
			WorldMirror.watch(u, limit)
			continue
		end
		local at = marked[id] or {}
		local same = w.root ~= nil and w.root:IsDescendantOf(game) and (#at == 0 or (#at == 1 and at[1] == w.root))
		if not same or u.path ~= w.path or (w.over and w.total <= limit) then
			WorldMirror.unwatch(id)
			WorldMirror.watch(u, limit)
			if WorldMirror.units[id].root then
				WorldMirror.mark(id)
			end
		end
	end
end

-- Whether a land lease holds in the place now: a mirror read then serializes nothing (serve reads
-- again after the next quiet spell). Never yields.
function WorldMirror.leaseHeld(): boolean
	local now = serverNow()
	for name, value in ServerStorage:GetAttributes() do
		if string.sub(name, 1, 14) == "GateLandLease_" and leaseHolder(if type(value) == "string" then value else nil, now) ~= nil then
			return true
		end
	end
	return false
end

-- The unit as the worktree's file has it, deserialized (not parented).
local function download(forSession: string, job: number, unit: string): Instance
	local list = Models.files(forSession, job, unit)
	assert(#list == 1, "the file of unit " .. unit .. " holds " .. #list .. " root instances, not one")
	return list[1]
end

-- The instances that serialize (Archivable ones under Archivable parents), parent first.
local function scan(root: Instance): ({ any }, { Instance })
	local nodes, insts = {}, {}
	local function visit(i: Instance, parent: number)
		if not i.Archivable or derivedRoot(i) then
			return
		end
		table.insert(insts, i)
		local idx = #insts - 1
		local g = i:GetAttribute(GATE_ID)
		table.insert(nodes, { name = i.Name, class = i.ClassName, gid = if type(g) == "string" then g else nil, parent = parent })
		for _, c in i:GetChildren() do
			visit(c, idx)
		end
	end
	visit(root, -1)
	return nodes, insts
end

-- How many instances serializing `root` writes: every archivable one under archivable parents,
-- derived subtrees included (they serialize too; the freeze budget counts them, as Rust's Tree
-- does). Never yields.
local function countSerialized(root: Instance): number
	local n = 0
	local function visit(i: Instance)
		if not i.Archivable then
			return
		end
		n += 1
		for _, c in i:GetChildren() do
			visit(c)
		end
	end
	visit(root)
	return n
end

-- `i` and its descendants, derived subtrees left out (as `scan` and src/world/tree.rs do: a
-- generator's clones may carry GateIds of their templates, and must never stand in for them).
local function eachOwnInstance(i: Instance, fn: (Instance) -> ())
	if derivedRoot(i) then
		return
	end
	fn(i)
	for _, c in i:GetChildren() do
		eachOwnInstance(c, fn)
	end
end

local function byGid(root: Instance): { [string]: Instance }
	local m = {}
	eachOwnInstance(root, function(i)
		local g = i:GetAttribute(GATE_ID)
		if type(g) == "string" and m[g] == nil then
			m[g] = i
		end
	end)
	return m
end

local function gidOf(i: Instance?): string?
	if not i then
		return nil
	end
	local g = i:GetAttribute(GATE_ID)
	return if type(g) == "string" then g else nil
end

-- What in the place may hold a reference: one look through the place's own services (RefWalk.IN:
-- what a saved place holds), shared by everything
-- in a world job that asks who points at an instance (the inbound scan of a read, the replaces of
-- a land). Never one look per instance: 193 replaces once froze Studio that way.
-- `open` yields every few ms and keeps the instances whose class has a reference property;
-- DescendantAdded adds the ones made later, until `close`. `find` then reads just those.
local RefWalk: { [string]: any } = {
	SLICE = 0.008, -- seconds of work before it yields
	BEAT = HEARTBEAT_SECONDS,
	LIMIT = 60, -- seconds before it gives up (serve gives a job 120)
	props = {} :: { [string]: { string } },
	-- The services looked through, by class: those a saved place holds instances in. Never the
	-- rest of `game` (W-S9): Studio's dragger outline, CoreGui.DraggerUI.Outline, holds an Adornee
	-- into the part a person hovers or selects, which made a land refuse that part's delete. A list
	-- of what counts, as Studio has hundreds of services of its own and new ones come.
	IN = { TestService = true, JointsService = true } :: { [string]: boolean },
}
for _, name in ROOT_NAMES do
	RefWalk.IN[name] = true
end

-- The place's own services in `game` now. One whose class can't be read is Studio's.
function RefWalk.services(): { Instance }
	local out = {}
	for _, svc in game:GetChildren() do
		local ok, class = pcall(RefWalk.read, svc, "ClassName")
		if ok and RefWalk.IN[class] then
			table.insert(out, svc)
		end
	end
	return out
end

-- Whether `d` is one of those services or under one.
function RefWalk.inPlace(d: Instance): boolean
	local at: Instance? = d
	while at and at.Parent ~= game do
		at = at.Parent
	end
	return at ~= nil and RefWalk.IN[at.ClassName] == true
end

function RefWalk.read(d: any, prop: string): any
	return d[prop]
end

-- The REF_PROPS `d` has, by class: asking for one it lacks errors, and a failed read is slow
-- (0.6 ms on a Mac). Never ask every instance for all of REF_PROPS: a gym's 100,000 instances
-- froze a copy's Studio for minutes that way. (A value that isn't an instance, like a
-- StringValue's, never becomes one.)
function RefWalk.propsOf(d: Instance): { string }
	local class = d.ClassName
	local known = RefWalk.props[class]
	if known then
		return known
	end
	local list, sure = {}, true
	for _, prop in REF_PROPS do
		local ok, v = pcall(RefWalk.read, d, prop)
		if ok and (v == nil or typeof(v) == "Instance") then
			table.insert(list, prop)
			-- a child of that name reads like a property: says nothing about the class
			if v ~= nil and v.Parent == d and v.Name == prop then
				sure = false
			end
		end
	end
	if sure then
		RefWalk.props[class] = list
	end
	return list
end

-- Errors once Gate was turned off, or lost the session a job came from, while the job yielded.
function RefWalk.connected(forSession: string)
	if session ~= forSession then
		error("Gate was turned off or lost gate serve meanwhile, so this wasn't written", 0)
	end
end

-- Yields when the slice is used up. A long look (a Studio running slowly) takes bigger slices,
-- and keeps the session alive: the poll loop waits for the job.
function RefWalk.breathe(t: { [string]: any })
	local now = os.clock()
	local took = now - t.started
	if now - t.slice <= (if took > 5 then RefWalk.SLICE * 5 else RefWalk.SLICE) then
		return
	end
	if took > RefWalk.LIMIT then
		error("looking through the place for references took over " .. RefWalk.LIMIT .. " s; nothing was written. Run the command again when Studio is less busy", 0)
	end
	if now - t.beat > RefWalk.BEAT then
		post(t.session, {}, {}, {}, false, {}, {}, {})
		t.beat = os.clock()
	end
	task.wait()
	RefWalk.connected(t.session)
	t.slice = os.clock()
end

function RefWalk.timer(forSession: string): { [string]: any }
	local now = os.clock()
	return { session = forSession, started = now, slice = now, beat = now }
end

function RefWalk.close(walk: any)
	if walk and walk.conn then
		walk.conn:Disconnect()
		walk.conn = nil
	end
end

function RefWalk.open(forSession: string): any
	local holders: { Instance } = {}
	local seen: { [Instance]: boolean } = {}
	local walk: { [string]: any } = { holders = holders }
	local function add(d: Instance)
		-- (one that can't be read at all is skipped)
		local ok, list = pcall(RefWalk.propsOf, d)
		if ok and #list > 0 and not seen[d] then
			seen[d] = true
			table.insert(holders, d)
		end
	end
	walk.conn = game.DescendantAdded:Connect(function(d)
		local okIn, here = pcall(RefWalk.inPlace, d)
		if okIn and here then
			add(d)
		end
	end)
	local ok, err = pcall(function()
		local t = RefWalk.timer(forSession)
		-- every list before the first yield: a holder moved between services meanwhile is in one
		local lists = {}
		for _, svc in RefWalk.services() do
			-- (Workspace holds a PrimaryPart itself)
			table.insert(lists, { svc })
			local okList, list = pcall(svc.GetDescendants, svc)
			if not okList then
				-- it may hold a reference: never passed over
				error("couldn't look through " .. svc.Name .. " for references (" .. cleanMessage(list) .. "); nothing was written", 0)
			end
			table.insert(lists, list)
		end
		for _, list in lists do
			for _, d in list do
				add(d)
				RefWalk.breathe(t)
			end
		end
	end)
	if not ok then
		RefWalk.close(walk)
		error(err, 0)
	end
	return walk
end

-- Every reference held in the place now to an instance `targets` has as a key: {holder, prop,
-- target}. Yields only with `t` (a timer).
function RefWalk.find(walk: any, targets: { [Instance]: any }, t: any?): { any }
	local out = {}
	local function look(d: Instance)
		for _, prop in RefWalk.propsOf(d) do
			local v = (d :: any)[prop]
			if v ~= nil and targets[v] then
				table.insert(out, { holder = d, prop = prop, target = v })
			end
		end
	end
	local n = 1
	while n <= #walk.holders do
		pcall(look, walk.holders[n])
		n += 1
		if t then
			RefWalk.breathe(t)
		end
	end
	return out
end

-- References from instances outside the unit (anywhere in the place's own services) to the instances with
-- GateIds `gids` or anything under them: {holder, property, target = gid, targetPath}. Yields
-- (a read job); only asked for when a land deletes or replaces.
local function inboundRefs(root: Instance, gids: { string }, walk: any, forSession: string): { any }
	local live = byGid(root)
	local targets: { [Instance]: string } = {}
	for _, g in gids do
		local inst = live[g]
		if inst then
			targets[inst] = g
			for _, d in inst:GetDescendants() do
				targets[d] = targets[d] or g
			end
		end
	end
	local out = {}
	for _, x in RefWalk.find(walk, targets, RefWalk.timer(forSession)) do
		local d = x.holder
		if d ~= root and not d:IsDescendantOf(root) and d:IsDescendantOf(game) then
			table.insert(out, { holder = pathOf(d), property = x.prop, target = targets[x.target], targetPath = pathOf(x.target) })
		end
	end
	return out
end

local function cfText(cf: CFrame): any
	local v = {}
	for _, x in { cf:GetComponents() } do
		table.insert(v, string.format("%.17g", x))
	end
	return { t = "CF", v = v }
end

-- Makes again the recorded joints whose parent is in the unit and holds no joint of that name
-- and class (an inserted instance comes without them). Returns warnings.
local function restoreJoints(root: Instance, joints: any): { string }
	local warnings = {}
	if type(joints) ~= "table" then
		return warnings
	end
	local live = byGid(root)
	local function part(x: string): (Instance?, boolean)
		if x == "" then
			return nil, true
		end
		local g = string.match(x, "^gid:(.*)$")
		if g then
			return live[g], live[g] ~= nil
		end
		local t = resolveUnitPath(x)
		return t, t ~= nil
	end
	for _, j in joints do
		local parent = live[tostring(j.parent)]
		if not parent then
			table.insert(warnings, "joint " .. tostring(j.name) .. ": its parent " .. tostring(j.parent) .. " isn't in the unit")
			continue
		end
		local have = false
		for _, c in parent:GetChildren() do
			if c.Name == j.name and c.ClassName == j.class then
				have = true
			end
		end
		if have then
			continue
		end
		local p0, ok0 = part(tostring(j.part0))
		local p1, ok1 = part(tostring(j.part1))
		if not (ok0 and ok1) then
			table.insert(warnings, pathOf(parent) .. "." .. tostring(j.name) .. ": " .. (if ok0 then tostring(j.part1) else tostring(j.part0)) .. " isn't in the place, so the joint wasn't made")
			continue
		end
		local ok, err = pcall(function()
			local w = Instance.new(j.class) :: any
			w.Name = j.name
			w.C0 = decodeValue(j.c0, live)
			w.C1 = decodeValue(j.c1, live)
			w.Part0 = p0
			w.Part1 = p1
			w.Enabled = j.enabled ~= false
			w.Parent = parent
		end)
		if not ok then
			table.insert(warnings, pathOf(parent) .. "." .. tostring(j.name) .. ": " .. cleanMessage(err))
		end
	end
	return warnings
end

-- A ProceduralModel's pivot set to `to`, and what it generated with it, by the same move: Studio
-- only does that itself in PivotTo (which would also move the model's own children, whose CFrames
-- are ops of their own) and when it generates again. Returns the writes {instance, property,
-- value}: absolute targets, all read before anything is written, since what is generated may be
-- welded (the caller has the joints off).
local function pivotWrites(model: any, to: CFrame): { any }
	local delta = to * model.WorldPivot:Inverse()
	local writes: { any } = { { model, "WorldPivot", to } }
	for _, c in model:GetChildren() do
		if derivedRoot(c) then
			for _, d in c:GetDescendants() do
				if d:IsA("BasePart") then
					table.insert(writes, { d, "CFrame", delta * d.CFrame })
				elseif d:IsA("Model") then
					table.insert(writes, { d, "WorldPivot", delta * (d :: any).WorldPivot })
				end
			end
		end
	end
	return writes
end

local function isJoint(d: Instance): boolean
	return d:IsA("JointInstance") or d:IsA("WeldConstraint") or d:IsA("RigidConstraint")
end

-- Whether `j` (a joint or constraint) is on and holds an unanchored part at either end. Unsure
-- (a property that doesn't read) is yes.
local function holdsLoosePart(j: Instance): boolean
	local okE, enabled = pcall(function()
		return (j :: any).Enabled
	end)
	if okE and enabled == false then
		return false
	end
	-- (only what its class has: a joint has two of the four)
	local okP, props = pcall(RefWalk.propsOf, j)
	if not okP then
		return true
	end
	for _, prop in props do
		if JOINT_REFS[prop] then
			local ok, v = pcall(RefWalk.read, j, prop)
			if ok and typeof(v) == "Instance" then
				local p = if v:IsA("Attachment") then v.Parent else v
				if p and p:IsA("BasePart") then
					local okA, anchored = pcall(function()
						return (p :: any).Anchored
					end)
					if not okA or anchored ~= true then
						return true
					end
				end
			end
		end
	end
	return false
end

-- Whether taking `c` out of the Workspace and back could make Studio settle a part: an enabled
-- joint in it, or one anywhere that joins a part in it, that holds an unanchored part (the moved
-- one or the one it is joined to). Studio re-activates such a joint when it comes back and may
-- put the part up to about 2.5e-4 studs away, which gate's exact compares read as a person's
-- edit. Unsure is yes.
local function weldedLoose(c: Instance): boolean
	local all = c:GetDescendants()
	table.insert(all, c)
	for _, d in all do
		if isJoint(d) then
			if holdsLoosePart(d) then
				return true
			end
		elseif d:IsA("BasePart") then
			local ok, joints = pcall(function()
				return (d :: any):GetJoints()
			end)
			if not ok or type(joints) ~= "table" then
				return true
			end
			for _, j in joints do
				if holdsLoosePart(j) then
					return true
				end
			end
		end
	end
	return false
end

-- When a child leaves, Studio keeps the order of the others only under a parent with at most this
-- many children. Under one with more, the last child takes the freed slot.
local ORDERED_CHILDREN = 20

-- Studio clears a Model's PrimaryPart when its part leaves the model, even for a moment, and then
-- writes the pivot the model had into it (over a person's own), which reads as a person's edit.
-- Cleared first, it writes none: call this before `i` leaves its parent. `cleared` gets each such
-- Model and its part, for Models.setPrimary once they are back.
function Models.clearPrimary(i: Instance, cleared: { [Instance]: Instance })
	local over = i.Parent
	while over and over ~= game do
		local model = over :: any
		if model:IsA("Model") then
			pcall(function()
				local part = model.PrimaryPart
				if part and (part == i or part:IsDescendantOf(i)) then
					model.PrimaryPart = nil
					cleared[model] = part
				end
			end)
		end
		over = model.Parent
	end
end

-- (one that isn't back in its Model stays cleared: Studio would take it)
function Models.setPrimary(cleared: { [Instance]: Instance })
	for model, part in cleared do
		pcall(function()
			if part:IsDescendantOf(model) then
				(model :: any).PrimaryPart = part
			end
		end)
	end
end

-- An `order` op: `parent`'s children named in `op.expect` (by GateId, in the order they are now)
-- put in the order of `op.children` (the same ids), in the slots those ids hold now. The rest (a
-- person's instance without an id, what a generator made) keep their slots. Returns why not
-- (nothing moves then), else nil and, when it left the order as it is on purpose, why (the op
-- counts as done). gate plans it three-way (src/world/merge.rs plan_order), so it never undoes a
-- person's reorder: anything else that moved the children since fails it. `was`: the children
-- before the job's first op.
local function orderChildren(parent: Instance, op: any, was: { Instance }?): (string?, string?)
	local want, expect = op.children, op.expect
	if type(want) ~= "table" or type(expect) ~= "table" or #want ~= #expect then
		return "the order op lists no children"
	end
	local named = {}
	for n, g in expect do
		named[tostring(g)] = n
	end
	for _, g in want do
		if not named[tostring(g)] then
			return "the order op lists " .. tostring(g) .. " in one list only"
		end
	end
	-- (a generated subtree is the generator's: never moved)
	local real, left = {}, {}
	for _, c in parent:GetChildren() do
		if not derivedRoot(c) then
			table.insert(real, c)
			left[c] = true
		end
	end
	-- The children as the plan counts them: those there before the first op, in that order, then
	-- those the ops put in, in the plan's. Studio's own order can't tell (ORDERED_CHILDREN).
	local kids = {}
	for _, c in was or real do
		if left[c] then
			left[c] = nil
			table.insert(kids, c)
		end
	end
	local came = {}
	for _, c in real do
		if left[c] then
			table.insert(came, c)
		end
	end
	table.sort(came, function(a, b)
		return (named[gidOf(a) or ""] or math.huge) < (named[gidOf(b) or ""] or math.huge)
	end)
	table.move(came, 1, #came, #kids + 1, kids)
	local at, now = {}, {}
	for _, c in kids do
		local g = gidOf(c)
		if g and named[g] then
			if at[g] then
				return "two of its children hold GateId " .. g
			end
			at[g] = c
			table.insert(now, g)
		end
	end
	if table.concat(now, "\0") ~= table.concat(expect, "\0") then
		return "its children were added, taken away or reordered meanwhile"
	end
	-- main's order may already stand: under many children a replaced one took the old one's slot
	local stands = {}
	for _, c in real do
		local g = gidOf(c)
		if g and named[g] then
			table.insert(stands, g)
		end
	end
	if table.concat(stands, "\0") == table.concat(want, "\0") then
		return nil
	end
	local final, k = {}, 0
	for _, c in kids do
		local g = gidOf(c)
		if g and named[g] then
			k += 1
			table.insert(final, at[tostring(want[k])])
		else
			table.insert(final, c)
		end
	end
	-- A re-parent puts a child last, so the children that stay are the longest start of `final`
	-- already in that order; the rest go out and back in, in order. With more than ORDERED_CHILDREN
	-- only those already in their slots can stay, and the last one after them: it is the one that
	-- takes a freed slot, and every freed slot is behind theirs.
	local many = #parent:GetChildren() > ORDERED_CHILDREN
	local kept = 0
	for n, c in real do
		if final[kept + 1] == c and (not many or n == kept + 1 or n == #real) then
			kept += 1
		end
	end
	if kept == #final then
		return nil
	end
	-- out of the Workspace and back re-activates a joint: with an unanchored part in it, Studio
	-- may settle that part a little away, which reads as a person's edit. Then the order stays.
	for n = kept + 1, #final do
		if weldedLoose(final[n]) then
			return nil, "welded unanchored parts; child order left as is"
		end
	end
	local cleared: { [Instance]: Instance } = {}
	for n = kept + 1, #final do
		Models.clearPrimary(final[n], cleared)
	end
	-- All out before the first goes back, so that no freed slot changes the order they go back in.
	-- They wait in the place: of what leaves it, even for this one step, Studio closes the
	-- scripts' editors and replicates new instances.
	local aside = Instance.new("Folder")
	aside.Name = "GateOrder"
	aside.Parent = game:GetService("ServerStorage")
	local ok, err = pcall(function()
		for n = kept + 1, #final do
			final[n].Parent = aside
		end
	end)
	-- every one goes back, whatever happened to another; one that can't is what the reason names
	for n = kept + 1, #final do
		local okBack, errBack = pcall(function()
			final[n].Parent = parent
		end)
		if not okBack then
			ok, err = false, errBack
		end
	end
	Models.setPrimary(cleared)
	local why = if ok then nil else "error: " .. cleanMessage(err)
	if #aside:GetChildren() > 0 then
		return tostring(why) .. " (" .. pathOf(aside) .. " holds what couldn't go back)"
	end
	aside:Destroy()
	return why
end

-- Applies a unit's ops (in the order gate planned them: inserts, moves, replaces, sets, deletes,
-- then `order`; the sets' expects all checked before any is written; the assembly sets written
-- together; the joints the ops can drag off throughout). Returns one result per op. No yield.
-- `walk` (a land whose ops replace): a replace points what points at the old instance at the new.
local function applyWorldOps(root: Instance, ops: { any }, ours: Instance?, shared: boolean?, walk: any?): { any }
	local here = if shared then "the place" else "the copy"
	local live = byGid(root)
	local file = if ours then byGid(ours) else {}
	local results = {}
	-- the children of each parent to reorder, before the first op (see orderChildren)
	local was: { [string]: { Instance } } = {}
	for _, op in ops do
		if op.op == "order" and live[op.gid] then
			was[op.gid] = live[op.gid]:GetChildren()
		end
	end
	-- The joints the ops can drag are off from before the first op until the references are
	-- pointed again at the end: one whose part or attachment is (or is under) what a replace,
	-- move or assembly op changes, or that such an op changes itself. On, one pulls its other part
	-- while a replace carries its attachments to the new instance, or once a replace points an
	-- outside weld at the new part, and that part's assembly expect then fails. Only those: each
	-- toggle can make Studio settle an unanchored part a few ulps away.
	local drag: { [Instance]: boolean } = {}
	for _, op in ops do
		local k = op.op
		local inst = if k == "replace" or k == "move" or k == "pivot" or (k == "set" and ASSEMBLY[op.prop]) then live[op.gid] else nil
		if inst and not drag[inst] then
			drag[inst] = true
			for _, d in inst:GetDescendants() do
				drag[d] = true
			end
		end
	end
	-- joint -> it was on (it is off now); `final`: an Enabled set's value, written at the end
	local wasOn: { [Instance]: boolean } = {}
	local final: { [Instance]: any } = {}
	local off: { Instance } = {}
	local newModels: { string } = {} -- the GateIds of the models a replace made
	local moved: { [Instance]: Instance } = {} -- a Model and the PrimaryPart a move took along
	local became: { [Instance]: Instance } = {} -- an instance a replace took away, and the new one
	local function turnOff(d: Instance)
		if wasOn[d] then
			return
		end
		local ok, enabled = pcall(function()
			return (d :: any).Enabled
		end)
		if ok and enabled == true and pcall(function()
			(d :: any).Enabled = false
		end) then
			wasOn[d] = true
			table.insert(off, d)
		end
	end
	local function drags(d: Instance): boolean
		if drag[d] then
			return true
		end
		local okP, props = pcall(RefWalk.propsOf, d)
		for _, prop in if okP then props else {} do
			if JOINT_REFS[prop] then
				local ok, v = pcall(RefWalk.read, d, prop)
				if ok and v ~= nil and drag[v] then
					return true
				end
			end
		end
		return false
	end
	-- the joints go back on (an Enabled set's value instead), still in the same step
	local function turnOn()
		for _, d in off do
			pcall(function()
				if d:IsDescendantOf(game) then
					local v = final[d];
					(d :: any).Enabled = if v == nil then true else v
				end
			end)
		end
	end
	-- old instance -> the references to it. Read here, with no yield before the ops, so one
	-- pointed at it or away while the job yielded counts as it is now. The same look finds the
	-- outside joints the ops can drag (without a walk, those stay as they are).
	local inbound: { [Instance]: { any } } = {}
	local okPre, errPre = pcall(function()
		if next(drag) then
			for _, d in root:GetDescendants() do
				if isJoint(d) and drags(d) then
					turnOff(d)
				end
			end
		end
		if not walk then
			return
		end
		local targets: { [Instance]: boolean } = {}
		for _, op in ops do
			local old = if op.op == "replace" then live[op.gid] else nil
			if old then
				inbound[old] = {}
				targets[old] = true
			end
		end
		for d in drag do
			targets[d] = true
		end
		for _, x in if next(targets) then RefWalk.find(walk, targets) else {} do
			-- the unit's own joints wait for the loop at the end: pointed at a moved replacement
			-- before the assembly sets, an enabled one drags its other part there
			local d = x.holder
			local inUnit = d == root or d:IsDescendantOf(root)
			local joint = isJoint(d)
			if joint and not inUnit and JOINT_REFS[x.prop] and drag[x.target] and d:IsDescendantOf(game) then
				turnOff(d)
			end
			if inbound[x.target] and not (joint and inUnit) then
				table.insert(inbound[x.target], x)
			end
		end
	end)
	if not okPre then
		turnOn()
		error(errPre, 0)
	end
	local function track(i: Instance)
		eachOwnInstance(i, function(d)
			local g = gidOf(d)
			if g then
				live[g] = d
			end
		end)
	end
	-- a joint turned off above reads as it was, and so does a PrimaryPart a move took along
	local function read(inst: Instance, prop: string): any
		if prop == "Enabled" and wasOn[inst] then
			return true
		elseif prop == "PrimaryPart" and moved[inst] then
			return moved[inst]
		end
		local v = (inst :: any)[prop]
		if typeof(v) == "Instance" and not v:IsDescendantOf(game) then
			-- it names one that went: what a replace put in its place (the unit's own joints name the
			-- old one until the end), else none, as the plan read it (a person cut or deleted it)
			return became[v]
		end
		return v
	end
	local function setOne(op: any): string?
		local inst = live[op.gid]
		if not inst then
			return "not in " .. here .. "'s unit"
		end
		local okRead, cur = pcall(read, inst, op.prop)
		if not okRead then
			return "can't read " .. op.prop
		end
		-- `any`: the copy's file has no value for it (decodeValue doesn't know `any`)
		-- (an assembly CFrame Studio settled a hair away from the plan's read is still it)
		if op.expect.t ~= "any" and not sameSettled(op.prop, cur, op.expect, decodeValue(op.expect, live)) then
			return op.prop .. " changed in " .. here .. " meanwhile"
		end
		return nil
	end
	-- A plain set's, attr's or tags' compare-and-swap. "skip" (plain set and attr only): the
	-- place doesn't hold what the plan read, but already holds what the op writes.
	local function checkOne(op: any): (string?, boolean?)
		local inst = live[op.gid]
		if not inst then
			return "not in " .. here .. "'s unit"
		end
		local cur, why
		if op.op == "set" then
			why = setOne(op)
			if why then
				cur = read(inst, op.prop)
			end
		elseif op.op == "attr" then
			cur = inst:GetAttribute(op.name)
			if op.expect == nil then
				if cur ~= nil then
					why = "attribute " .. op.name .. " was added in " .. here .. " meanwhile"
				end
			elseif not sameAs(cur, op.expect, decodeValue(op.expect, live)) then
				why = "attribute " .. op.name .. " changed in " .. here .. " meanwhile"
			end
		else
			local tags = inst:GetTags()
			table.sort(tags)
			if table.concat(tags, "\0") ~= table.concat(op.expect or {}, "\0") then
				return "tags changed in " .. here .. " meanwhile"
			end
			return nil
		end
		if why and why ~= "can't read " .. tostring(op.prop) then
			local there
			if op.value == nil then
				there = cur == nil
			else
				there = sameAs(cur, op.value, decodeValue(op.value, live))
			end
			if there then
				return nil, true
			end
		end
		return why
	end
	local function one(op: any): (string?, string?)
		local kind = op.op
		local inst = live[op.gid]
		if kind == "pair" then
			-- the instance a person added by hand that main has too: it takes main's id
			if inst then
				return "already in " .. here .. "'s unit"
			end
			local parent = live[op.parent]
			if not parent then
				return "its parent " .. tostring(op.parent) .. " isn't in " .. here .. "'s unit"
			end
			local found = {}
			for _, c in parent:GetChildren() do
				if c.Name == op.name and c.ClassName == op.class and c:GetAttribute(GATE_ID) == nil then
					table.insert(found, c)
				end
			end
			if #found ~= 1 then
				return #found .. " instances without a GateId are at " .. pathOf(parent) .. "." .. tostring(op.name) .. " now (the plan read 1)"
			end
			found[1]:SetAttribute(GATE_ID, op.gid)
			live[op.gid] = found[1]
		elseif kind == "insert" then
			if inst then
				return "already in " .. here .. "'s unit"
			end
			local src, parent = file[op.gid], live[op.parent]
			if not src then
				return "the file has no instance " .. op.gid
			elseif not parent then
				return "its parent " .. tostring(op.parent) .. " isn't in " .. here .. "'s unit"
			end
			local c = src:Clone()
			if not c then
				return "can't clone it (not Archivable)"
			end
			-- off until the end, like the place's own (its references are the file's until then)
			local all = c:GetDescendants()
			table.insert(all, c)
			for _, d in all do
				if isJoint(d) then
					turnOff(d)
				end
			end
			c.Parent = parent
			track(c)
		elseif not inst then
			return "not in " .. here .. "'s unit"
		elseif kind == "move" then
			if gidOf(inst.Parent) ~= op.expect then
				return "moved in " .. here .. " meanwhile"
			end
			local parent = live[op.parent]
			if not parent then
				return "the new parent " .. tostring(op.parent) .. " isn't in " .. here .. "'s unit"
			end
			Models.clearPrimary(inst, moved)
			inst.Parent = parent
		elseif kind == "replace" then
			local src = file[op.gid]
			if not src then
				return "the file has no instance " .. op.gid
			end
			-- (a script under it stays open: it goes straight from the old one to the new one)
			if Models.isOpen(inst) then
				return Models.openUnder(inst)
			end
			local new = src:Clone()
			if not new then
				return "can't clone it (not Archivable)"
			end
			for _, c in new:GetChildren() do
				Models.clearPrimary(c, {})
				c:Destroy()
			end
			if isJoint(new) then
				turnOff(new)
			end
			new.Parent = inst.Parent
			for _, c in inst:GetChildren() do
				c.Parent = new
			end
			-- before the Destroy: a Model's PrimaryPart is cleared when the part leaves it
			for _, x in inbound[inst] or {} do
				pcall(function()
					if x.holder[x.prop] == inst then
						x.holder[x.prop] = new
					end
				end)
			end
			-- (a copy's apply has no walk: ask the models over it, the only ones it can be that of)
			local over = new.Parent
			while over and over ~= game do
				local model = over :: any
				pcall(function()
					if model:IsA("Model") and model.PrimaryPart == inst then
						model.PrimaryPart = new
					end
				end)
				over = model.Parent
			end
			-- (one that can't be a PrimaryPart: cleared here, main has another there, or none)
			Models.clearPrimary(inst, moved)
			for model, part in moved do
				if part == inst then
					moved[model] = new
				end
			end
			became[inst] = new
			if walk then
				walk.now = walk.now or {} -- (see pointRefs)
				walk.now[inst] = new
			end
			inst:Destroy()
			live[op.gid] = new
			if new:IsA("Model") then
				table.insert(newModels, op.gid)
			end
		elseif kind == "set" then
			-- set, attr, tags: checkOne checked the expect before any of them was written
			local v = decodeValue(op.value, live)
			if op.prop == "Enabled" and (wasOn[inst] or (v == true and isJoint(inst))) then
				-- written when the joints go back on: turned on now, a joint main turns on would
				-- drag its parts through the writes that follow
				if not wasOn[inst] and final[inst] == nil then
					table.insert(off, inst)
				end
				final[inst] = v
			else
				(inst :: any)[op.prop] = v
				if op.prop == "PrimaryPart" then
					moved[inst] = nil -- main's now
				end
			end
		elseif kind == "attr" then
			inst:SetAttribute(op.name, decodeValue(op.value, live))
		elseif kind == "tags" then
			local cur = inst:GetTags()
			local keep = {}
			for _, t in op.value do
				keep[t] = true
			end
			for _, t in cur do
				if not keep[t] then
					inst:RemoveTag(t)
				end
			end
			for _, t in op.value do
				if not inst:HasTag(t) then
					inst:AddTag(t)
				end
			end
		elseif kind == "order" then
			return orderChildren(inst, op, was[op.gid])
		elseif kind == "delete" then
			if inst.ClassName ~= op.class or inst.Name ~= op.name or gidOf(inst.Parent) ~= op.parent then
				return "changed in " .. here .. " meanwhile"
			end
			-- `keep`: instances main keeps that this land moved out first; one still inside (its
			-- move failed) would go with the delete
			if type(op.keep) == "table" and #op.keep > 0 then
				local keep = {}
				for _, g in op.keep do
					keep[g] = true
				end
				for _, d in inst:GetDescendants() do
					local g = gidOf(d)
					if g and keep[g] then
						return pathOf(d) .. " (which main keeps) is still inside it, so it wasn't deleted"
					end
				end
			end
			local open = Models.openUnder(inst)
			if open then
				return open
			end
			Models.clearPrimary(inst, {})
			inst:Destroy()
			live[op.gid] = nil
		else
			return "unknown op " .. tostring(kind)
		end
		return nil
	end
	-- `skipped`: done by leaving things as they are on purpose (an order op), and why
	local function run(i: number, op: any)
		local ok, why, skipped = pcall(one, op)
		if not ok then
			why = "error: " .. cleanMessage(why)
		end
		results[i] = if why then { ok = false, reason = why } else { ok = true, skipped = skipped }
	end
	local assembly, deletes, plain, orders = {}, {}, {}, {}
	for i, op in ops do
		if op.op == "pivot" or (op.op == "set" and ASSEMBLY[op.prop]) then
			table.insert(assembly, i)
		elseif op.op == "delete" then
			table.insert(deletes, i)
		elseif op.op == "order" then
			table.insert(orders, i)
		elseif op.op == "set" or op.op == "attr" or op.op == "tags" then
			table.insert(plain, i)
		else
			run(i, op)
		end
	end
	-- Every set, attr, tags and assembly expect is checked before any of them is written, with no
	-- yield until the writes are done. A value one of these writes changes as Studio's own side
	-- effect (TextScaled = true sets TextWrapped) isn't taken for a person's edit, and a person's
	-- edit is still caught: the checks read the state the plan judged against.
	local failed: { [number]: string } = {}
	local skip: { [number]: boolean } = {}
	for _, i in plain do
		local ok, why, there = pcall(checkOne, ops[i])
		if not ok then
			failed[i] = "error: " .. cleanMessage(why)
		elseif why then
			failed[i] = why
		elseif there then
			skip[i] = true
		end
	end
	-- an assembly op never skips: a pivot also moves what was generated, and a pivot already at
	-- its target doesn't mean those are
	for _, i in assembly do
		local ok, why = pcall(setOne, ops[i])
		if not ok then
			failed[i] = "error: " .. cleanMessage(why)
		elseif why then
			failed[i] = why
		end
	end
	for _, i in plain do
		if failed[i] then
			results[i] = { ok = false, reason = failed[i] }
		elseif skip[i] then
			results[i] = { ok = true }
		else
			run(i, ops[i])
		end
	end
	if #assembly > 0 then
		-- write all or none (the joints they can drag are off)
		local why = nil
		for _, i in assembly do
			why = why or failed[i]
		end
		local writes: { [number]: { any } } = {}
		for _, i in if why then {} else assembly do
			local op = ops[i]
			local ok, err = pcall(function()
				local v = decodeValue(op.value, live)
				writes[i] = if op.op == "pivot" then pivotWrites(live[op.gid], v) else { { live[op.gid], op.prop, v } }
			end)
			why = why or (if ok then nil else "error: " .. cleanMessage(err))
		end
		if why then
			for _, i in assembly do
				results[i] = { ok = false, reason = "assembly group not written: " .. why }
			end
		else
			for _, i in assembly do
				local ok, err = pcall(function()
					for _, w in writes[i] do
						w[1][w[2]] = w[3]
					end
				end)
				results[i] = if ok then { ok = true } else { ok = false, reason = "error: " .. cleanMessage(err) }
			end
		end
	end
	for _, i in deletes do
		run(i, ops[i])
	end
	-- main's child order, after everything that moves children (a replace or insert puts its
	-- instance last)
	for _, i in orders do
		run(i, ops[i])
	end
	-- references still pointing at the file's instances or at replaced ones
	local okRefs, errRefs = pcall(function()
		local all = root:GetDescendants()
		table.insert(all, root)
		for _, d in all do
			for _, prop in RefWalk.propsOf(d) do
				pcall(function()
					local v = (d :: any)[prop]
					if typeof(v) == "Instance" and not v:IsDescendantOf(game) then
						local target = live[gidOf(v) or ""]
						if target then
							(d :: any)[prop] = target
						end
					end
				end)
			end
		end
		-- a PrimaryPart that moved is still in its model, or in it again
		Models.setPrimary(moved)
		-- a new model came without the file's children, so without its PrimaryPart (one that its
		-- generator made is the generator's to set: `file` leaves it out, but not what it was
		-- cloned from, which has the same GateId)
		for _, g in newModels do
			pcall(function()
				local pp = (file[g] :: any).PrimaryPart
				local id = if pp then gidOf(pp) or "" else ""
				local target = if pp and file[id] == pp then live[id] else nil
				if target and target:IsDescendantOf(live[g]) then
					(live[g] :: any).PrimaryPart = target
				end
			end)
		end
	end)
	turnOn()
	if not okRefs then
		error(errRefs, 0)
	end
	return results
end

-- `i`'s path from the unit's root, the root's name first.
local function pathInUnit(root: Instance, i: Instance): string
	local names = {}
	local at: Instance? = i
	while at and at ~= root do
		table.insert(names, 1, at.Name)
		at = at.Parent
	end
	table.insert(names, 1, root.Name)
	return table.concat(names, ".")
end

-- Why a dot path can't name `i` again (from the DataModel, or below `top` when given): a name on
-- the way holds a dot, or a sibling has the same name. Nil when it can.
local function pathProblem(i: Instance, top: Instance?): string?
	local at: Instance? = i
	while at and at ~= (top or game) do
		local here = at :: Instance
		if string.find(here.Name, ".", 1, true) then
			return string.format("the name %q holds a dot", here.Name)
		end
		local p = here.Parent
		if p then
			local n = 0
			for _, c in p:GetChildren() do
				if c.Name == here.Name then
					n += 1
				end
			end
			if n > 1 then
				return n .. " instances are at " .. pathOf(here)
			end
		end
		at = p
	end
	return nil
end

-- The instance at `rel` (root's name first) below the unit's root, and why not when ambiguous.
local function findInUnit(root: Instance, rel: string): (Instance?, string?)
	local parts = string.split(rel, ".")
	local at = root
	for k = 2, #parts do
		local hits, found = 0, nil
		for _, c in at:GetChildren() do
			if c.Name == parts[k] then
				hits += 1
				found = c
			end
		end
		if hits == 0 then
			return nil, nil
		elseif hits > 1 then
			return nil, hits .. " instances are at " .. table.concat(parts, ".", 1, k)
		end
		at = found
	end
	return at, nil
end

-- References from the unit's instances (derived subtrees left out) to instances outside it:
-- serialization writes them as nil, so gate records them at pull (units/<id>.refs.json), and a
-- land stamps them. One whose target or holder no dot path names alone is left out (a warning
-- into `warnings`, when given).
local function outsideRefs(root: Instance, insts: { Instance }, warnings: { string }?): { any }
	local out = {}
	local function outside(p: any): boolean
		return typeof(p) == "Instance" and p ~= root and not p:IsDescendantOf(root)
	end
	for _, i in insts do
		-- a joint across the unit's edge travels whole in the joints sidecar (outsideJoints)
		if i:IsA("JointInstance") and (outside((i :: any).Part0) or outside((i :: any).Part1)) then
			continue
		end
		for _, prop in RefWalk.propsOf(i) do
			local ok, v = pcall(function()
				return (i :: any)[prop]
			end)
			if ok and typeof(v) == "Instance" and v ~= root and not v:IsDescendantOf(root) and v:IsDescendantOf(game) then
				local holder = gidOf(i)
				local problem = pathProblem(v)
				if not holder then
					problem = problem or pathProblem(i, root)
					holder = "path:" .. pathInUnit(root, i)
				end
				if problem then
					if warnings then
						table.insert(warnings, pathOf(i) .. "." .. prop .. " -> " .. pathOf(v) .. " isn't recorded: " .. problem .. " (rename so the path names one instance)")
					end
				else
					table.insert(out, { instance = holder, property = prop, target = pathOf(v) })
				end
			end
		end
	end
	return out
end

-- Joints inside the unit whose other part is outside it: serialization drops them whole (design
-- 5.4), so a pull records them (units/<id>.joints.json). One whose parent has no GateId or whose
-- outside part no dot path names alone is left out, with a warning.
local function outsideJoints(root: Instance, insts: { Instance }, warnings: { string }): { any }
	local out = {}
	for _, i in insts do
		if i:IsA("JointInstance") then
			local j = i :: any
			local p0, p1 = j.Part0, j.Part1
			local function outside(p: Instance?): boolean
				return p ~= nil and p ~= root and not p:IsDescendantOf(root)
			end
			if outside(p0) or outside(p1) then
				local function ref(p: Instance?): string?
					if p == nil then
						return ""
					elseif not outside(p) then
						local g = gidOf(p)
						return if g then "gid:" .. g else nil
					elseif pathProblem(p :: Instance) then
						return nil
					end
					return pathOf(p :: Instance)
				end
				local parent, a, b = gidOf(i.Parent), ref(p0), ref(p1)
				if parent and a and b then
					table.insert(out, { class = i.ClassName, name = i.Name, parent = parent, part0 = a, part1 = b, c0 = cfText(j.C0), c1 = cfText(j.C1), enabled = j.Enabled })
				else
					table.insert(warnings, pathOf(i) .. " joins parts across the unit's edge but isn't recorded (its parent has no GateId, or a part's path names more than one instance): it won't travel")
				end
			end
		end
	end
	return out
end

-- The instance holding recorded reference `x` in the unit, and why not.
local function refHolder(root: Instance, live: { [string]: Instance }, x: any): (Instance?, string?)
	local rel = if type(x.instance) == "string" then string.match(x.instance, "^path:(.*)$") else nil
	if rel then
		return findInUnit(root, rel)
	end
	return live[tostring(x.instance)], nil
end

-- Adds to `refs` and `joints` the recorded ones (`u.oldRefs`, `u.oldJoints`: the unit's refs.json
-- and joints.json) this place can't hold: the holder is there and empty (no joint of that name and
-- class), and the target (the outside part) isn't in the place, so a push or land left it out. One
-- whose holder is gone, or that was cleared, deleted or re-pointed while its target stands, isn't
-- added. `retiring`: a unit main dropped, whose target this land or an earlier one deleted. (In a
-- table: the chunk is near Luau's 200 locals.)
function RefWalk.keepRecorded(root: Instance, u: any, refs: { any }, joints: { any }, warnings: { string }, where: string, retiring: boolean?)
	local live = byGid(root)
	for _, j in (if type(u.oldJoints) == "table" then u.oldJoints else {}) do
		local parent = live[tostring(j.parent)]
		local lacks: string? = nil
		for _, x in { tostring(j.part0), tostring(j.part1) } do
			local g = string.match(x, "^gid:(.*)$")
			if g then
				parent = if live[g] then parent else nil
			elseif x ~= "" and not resolveUnitPath(x) then
				lacks = x
			end
		end
		for _, c in if parent then (parent :: Instance):GetChildren() else {} do
			if c.Name == j.name and c.ClassName == j.class then
				parent = nil
				break
			end
		end
		if parent and lacks then
			table.insert(joints, j)
			table.insert(warnings, pathOf(parent :: Instance) .. "." .. tostring(j.name) .. ": kept the recorded joint to " .. lacks .. ", which isn't in " .. where)
		end
	end
	for _, x in (if type(u.oldRefs) == "table" then u.oldRefs else {}) do
		local holder = refHolder(root, live, x)
		if holder then
			local okRead, cur = pcall(function()
				return (holder :: any)[x.property]
			end)
			local empty = okRead and (cur == nil or (typeof(cur) == "Instance" and not cur:IsDescendantOf(game)))
			local at, why = resolveUnitPath(tostring(x.target))
			local keep = not at
			if retiring and cur ~= nil then
				-- it still names the instance that went, whatever has its place now. With one of its kind
				-- there the model named another: a person's copy of the script, gone since
				keep = empty and not why and cur.Name == string.match(tostring(x.target), "[^%.]*$") and not (at and at.ClassName == cur.ClassName)
			elseif retiring then
				keep = not at and not why
			end
			if empty and keep then
				table.insert(refs, { instance = x.instance, property = x.property, target = x.target })
				table.insert(warnings, pathOf(holder) .. "." .. tostring(x.property) .. ": kept the recorded reference to " .. tostring(x.target) .. ", which isn't in " .. where)
			end
		end
	end
end

-- What `v`, the value of a reference in the unit, reads as in outsideRefs: the path of an instance
-- outside the unit, else nil.
function RefWalk.outside(root: Instance, v: any): string?
	local out = typeof(v) == "Instance" and v ~= root and not v:IsDescendantOf(root) and v:IsDescendantOf(game)
	return if out then pathOf(v) else nil
end

-- What each reference a job checks (`check`, see pointRefs) names before the job's first write, and
-- whether that is what the plan read (`expect`): reference -> { holder, cur, same }. Looked at then,
-- not at the end: the job itself renames, moves, replaces and deletes what references name.
function RefWalk.before(units: { any }): { [any]: any }
	local was: { [any]: any } = {}
	for _, u in units do
		local root: any, live: any = nil, nil
		for _, x in if type(u.refs) == "table" then u.refs else {} do
			if not x.check then
				continue
			end
			if not live then
				root = if u.byPath == true then resolveUnitPath(tostring(u.path)) else findUnit(u, false)
				live = if root then byGid(root) else {}
			end
			local holder = if root then refHolder(root, live, x) else nil
			if not holder then
				continue
			end
			local ok, cur = pcall(RefWalk.read, holder, x.property)
			if ok then
				local same = RefWalk.outside(root, cur) == x.expect
				if not same and x.expect ~= nil and cur ~= nil and not cur:IsDescendantOf(game) then
					-- the code this land wrote before the units took it away: only its name is left to go by
					same = cur.Name == string.match(tostring(x.expect), "[^%.]*$")
				end
				was[x] = { holder = holder, cur = cur, same = same }
			end
		end
	end
	return was
end

-- Points the unit's outside references again after an insert or replace (with `onlyBroken`, just
-- the ones left pointing at an instance a replace destroyed: a unit that refers into a replaced
-- one). A land's merge also sends ones to clear (no `target`) and compare-and-swaps (`check`:
-- before the job's first write the reference must point at `expect`, the path the plan read, or be
-- empty without one, and now still name that instance, or what the job's replace put in its place;
-- else it is left as a person set it and reported in `contended`, unless that is as main has it).
-- `job`: the job's own, with `was` from RefWalk.before. Returns warnings for the ones it can't
-- (their target isn't in the place) and the contended ones.
local function pointRefs(root: Instance, refs: any, onlyBroken: boolean?, job: any?): ({ string }, { any })
	local warnings, contended = {}, {}
	if type(refs) ~= "table" then
		return warnings, contended
	end
	local live = byGid(root)
	local before = if job and job.was then job.was else {}
	local replaced = if job and job.walk and job.walk.now then job.walk.now else {}
	for _, x in refs do
		local holder, hwhy = refHolder(root, live, x)
		if not holder then
			table.insert(warnings, tostring(x.property) .. " of " .. tostring(x.instance) .. ": " .. (hwhy or "no such instance in the unit"))
			continue
		end
		if onlyBroken then
			local okRead, cur = pcall(function()
				return (holder :: any)[x.property]
			end)
			if not (okRead and typeof(cur) == "Instance" and not cur:IsDescendantOf(game)) then
				continue
			end
		end
		if x.check then
			local okRead, cur = pcall(function()
				return (holder :: any)[x.property]
			end)
			local was = before[x]
			local main = if x.target ~= nil then resolveUnitPath(tostring(x.target)) else nil
			local edited
			if not okRead then
				edited = true
			elseif cur == main and (cur ~= nil or x.target == nil) then
				edited = false -- as main has it
			elseif was and was.holder == holder then
				-- (Studio leaves a reference as it was when its target goes, so an empty one was cleared)
				local new = if was.cur ~= nil then replaced[was.cur] else nil
				edited = not (was.same and (cur == was.cur or (new ~= nil and cur == new)))
			else
				-- (one a person added by hand, which this job gave its id)
				edited = RefWalk.outside(root, cur) ~= x.expect
			end
			if edited then
				local now = "(can't read it)"
				if okRead then
					now = if cur == nil then "(empty)" elseif cur:IsDescendantOf(game) then pathOf(cur) else cur.Name .. " (gone)"
				end
				table.insert(contended, {
					instance = x.instance,
					property = x.property,
					path = pathOf(holder :: Instance),
					ours = if x.target ~= nil then tostring(x.target) else "(empty)",
					now = now,
				})
				continue
			end
		end
		if x.target == nil then
			local ok, err = pcall(function()
				(holder :: any)[x.property] = nil
			end)
			if not ok then
				table.insert(warnings, pathOf(holder :: Instance) .. "." .. tostring(x.property) .. ": " .. cleanMessage(err))
			end
			continue
		end
		local target, why = resolveUnitPath(tostring(x.target))
		if not target then
			table.insert(warnings, pathOf(holder :: Instance) .. "." .. tostring(x.property) .. ": " .. tostring(x.target) .. (if why then " can't be found (" .. why .. ")" else " isn't in the place") .. ", so it stays as it is")
		else
			local ok, err = pcall(function()
				(holder :: any)[x.property] = target
			end)
			if not ok then
				table.insert(warnings, pathOf(holder :: Instance) .. "." .. tostring(x.property) .. ": " .. cleanMessage(err))
			end
		end
	end
	return warnings, contended
end

-- Copy-made meshes and images (gate world assets: world W9-assets route A, feature "assets", no
-- protocol bump; src/world/assets.rs). A MeshPart built from an EditableMesh, or any content
-- property holding an EditableImage or a CreateDataModelContentAsync handle, serializes as
-- nothing another Studio can load (MeshContent comes back None; W-S3). In a copy, `Assets.run`
-- uploads each with AssetService:CreateAssetAsync as the creator gate names (W-S11: a hidden
-- copy uploads with no prompt, ~1.5 s each, as a user or a group) and swaps in the asset id.
local Assets = {}
-- Content properties per class, and what they upload as (src/world/assets.rs UPLOADS lists the
-- same ones: a land's refusal sends only those here). A name a class doesn't have is skipped.
Assets.PROPS = {
	MeshPart = { { "MeshContent", "Mesh" }, { "TextureContent", "Image" } },
	SpecialMesh = { { "MeshContent", "Mesh" }, { "TextureContent", "Image" } },
	Decal = {
		{ "ColorMapContent", "Image" },
		{ "NormalMapContent", "Image" },
		{ "MetalnessMapContent", "Image" },
		{ "RoughnessMapContent", "Image" },
		{ "EmissiveMaskContent", "Image" },
	},
	SurfaceAppearance = {
		{ "ColorMapContent", "Image" },
		{ "NormalMapContent", "Image" },
		{ "MetalnessMapContent", "Image" },
		{ "RoughnessMapContent", "Image" },
		{ "EmissiveMaskContent", "Image" },
	},
	ParticleEmitter = { { "TextureContent", "Image" } },
	Beam = { { "TextureContent", "Image" } },
	Trail = { { "TextureContent", "Image" } },
	ImageLabel = { { "ImageContent", "Image" } },
	ImageButton = { { "ImageContent", "Image" }, { "HoverImageContent", "Image" }, { "PressedImageContent", "Image" } },
}
Assets.PROPS.Texture = Assets.PROPS.Decal
-- Seconds one upload may take before the job moves on (the call's thread is left to end: it
-- may still create an asset nobody records, which shows on the Creator Dashboard).
Assets.TIMEOUT = 30
-- Seconds of uploads one job starts at most; the rest count in `left` for the next job. With
-- TIMEOUT that keeps a job inside serve's 120 s for a sent job.
Assets.BUDGET = 50
-- Uploads per job by default (the CLI asks again for the rest): keeps a job well inside serve's
-- and the CLI's job waits.
Assets.MAX = 40
-- Stand-ins in plugin tests; else the services.
Assets.service = nil :: any
Assets.studio = nil :: any

-- Keeps the session alive while a job uploads (the poll loop waits for the job, as RefWalk's).
function Assets.beat(t: { [string]: any })
	if t.session and os.clock() - t.beat > HEARTBEAT_SECONDS then
		pcall(post, t.session, {}, {}, {}, false, {}, {}, {})
		t.beat = os.clock()
	end
end

local function assetService(): any
	return Assets.service or game:GetService("AssetService")
end

-- "Object" or "Opaque" for a content value that isn't an uploaded asset (None and Uri: nil).
function Assets.kind(c: any): string?
	if c == nil or type(c) == "string" or type(c) == "number" then
		return nil
	end
	local ok, st = pcall(function()
		return c.SourceType
	end)
	if not ok or st == nil then
		return nil
	end
	local name = tostring(if type(st) == "table" or typeof(st) == "EnumItem" then st.Name else st)
	if name == "None" or name == "Uri" then
		return nil
	end
	return if name == "Object" then "Object" else "Opaque"
end

-- Every such content value under `root` (itself included), over the instances that travel (as
-- `scan`: Archivable, derived subtrees left out), parent first. `path` names one instance: the
-- second and later of same-named siblings read `Rock[2]`, `Rock[3]` (src/world/assets.rs counts
-- them the same way).
function Assets.find(root: Instance): { any }
	local out, names = {}, {}
	local function visit(i: Instance, name: string)
		table.insert(names, name)
		for _, pt in Assets.PROPS[i.ClassName] or {} do
			local ok, c = pcall(function()
				return (i :: any)[pt[1]]
			end)
			local k = if ok then Assets.kind(c) else nil
			if k then
				local gid = i:GetAttribute(GATE_ID)
				table.insert(out, { inst = i, path = table.concat(names, "."), class = i.ClassName, property = pt[1], type = pt[2], kind = k, content = c, gid = if type(gid) == "string" then gid else nil })
			end
		end
		local seen: { [string]: number } = {}
		for _, c in i:GetChildren() do
			if c.Archivable and not derivedRoot(c) then
				local n = (seen[c.Name] or 0) + 1
				seen[c.Name] = n
				visit(c, if n == 1 then c.Name else c.Name .. "[" .. n .. "]")
			end
		end
		table.remove(names)
	end
	visit(root, root.Name)
	return out
end

-- The list a result carries as `unuploaded` (no instances): what the serialization can't keep.
-- `gid` is for gate world assets --dry-run, which matches earlier uploads as `Assets.known` does.
function Assets.listed(found: { any }): { any }
	local out = {}
	for _, f in found do
		table.insert(out, { path = f.path, gid = f.gid, class = f.class, property = f.property, kind = f.kind })
	end
	return out
end

-- `found` in words, for a gate that doesn't know `unuploaded` (it prints the result's `error`).
function Assets.words(found: { any }): string
	local out = {}
	for k = 1, math.min(#found, 10) do
		local f = found[k]
		table.insert(out, f.kind .. " " .. f.property .. " at " .. f.path)
	end
	if #found > 10 then
		table.insert(out, "and " .. (#found - 10) .. " more")
	end
	return table.concat(out, ", ")
end

-- The editable object behind a content value: Object's own, or one read from an Opaque handle.
function Assets.editable(f: any): any
	if f.kind == "Object" then
		local o = f.content.Object
		assert(o ~= nil, "the content's object is gone")
		return o
	end
	local svc = assetService()
	if f.type == "Mesh" then
		return svc:CreateEditableMeshAsync(f.content)
	end
	return svc:CreateEditableImageAsync(f.content)
end

-- A fingerprint of the source: the mesh's vertex positions and faces, or the image's pixels.
function Assets.source(obj: any, t: string): string
	local ok, r = pcall(function()
		if t == "Mesh" then
			local index, parts = {}, {}
			for n, v in obj:GetVertices() do
				index[v] = n
				local p = obj:GetPosition(v)
				table.insert(parts, string.format("%.9g,%.9g,%.9g", p.X, p.Y, p.Z))
			end
			table.insert(parts, "|")
			for _, f in obj:GetFaces() do
				local ids = {}
				for _, v in obj:GetFaceVertices(f) do
					table.insert(ids, tostring(index[v]))
				end
				table.insert(parts, table.concat(ids, " "))
			end
			return fingerprint(buffer.fromstring(table.concat(parts, ";")))
		end
		return fingerprint(obj:ReadPixelsBuffer(Vector2.zero, obj.Size))
	end)
	return if ok then r else "unread"
end

-- One upload, waited on for at most TIMEOUT seconds: the asset id, or why not.
function Assets.upload(obj: any, t: string, params: any, timer: any?): (number?, string?)
	local svc = assetService()
	local done, okCall, a, b = false, false, nil, nil
	task.spawn(function()
		okCall, a, b = pcall(function()
			return svc:CreateAssetAsync(obj, (Enum :: any).AssetType[t], params)
		end)
		done = true
	end)
	local t0 = os.clock()
	while not done and os.clock() - t0 < Assets.TIMEOUT do
		task.wait(0.1)
		if timer then
			Assets.beat(timer)
		end
	end
	if not done then
		return nil, string.format("CreateAssetAsync timed out after %d s", Assets.TIMEOUT)
	end
	if not okCall then
		return nil, cleanMessage(a)
	end
	if a ~= (Enum :: any).CreateAssetResult.Success then
		return nil, "CreateAssetAsync answered " .. tostring(a)
	end
	local id = tonumber(b)
	if not id or id <= 0 then
		return nil, "CreateAssetAsync gave no asset id (" .. tostring(b) .. ")"
	end
	return id, nil
end

-- What ApplyMesh copies from the other MeshPart besides its mesh and MeshSize.
Assets.APPLIED = { "CollisionFidelity", "RenderFidelity", "FluidFidelity", "TextureContent" }

-- Puts asset `id` where the copy-made content was. A MeshPart's mesh: a MeshPart made from the
-- asset (CreateMeshPartAsync) applied to the same instance (ApplyMesh), so its identity, GateId,
-- children and properties stay; else the property set to the asset's content. ApplyMesh copies the
-- texture and the three fidelities along with the mesh, so the new MeshPart is made with this
-- one's, and one that still changed is set back (said when it can't be).
-- Returns how, or errors.
function Assets.swap(f: any, id: number): string
	local content = (Content :: any).fromAssetId(id)
	local inst = f.inst :: any
	local how = "set"
	if f.class == "MeshPart" and f.property == "MeshContent" then
		local keep: { [string]: any }, options: { [string]: any } = {}, {}
		for _, prop in Assets.APPLIED do
			pcall(function()
				keep[prop] = inst[prop]
			end)
			if prop ~= "TextureContent" then
				options[prop] = keep[prop]
			end
		end
		local ok = pcall(function()
			local made = assetService():CreateMeshPartAsync(content, options)
			pcall(function()
				made.TextureContent = keep.TextureContent
			end)
			inst:ApplyMesh(made)
			pcall(function()
				made:Destroy()
			end)
		end)
		if ok and Assets.kind(inst[f.property]) == nil then
			how = "ApplyMesh"
			for _, prop in Assets.APPLIED do
				local okSet, why = pcall(function()
					if keep[prop] ~= nil and inst[prop] ~= keep[prop] then
						inst[prop] = keep[prop]
					end
				end)
				if not okSet then
					how ..= ", but " .. prop .. " couldn't be set back: " .. cleanMessage(why)
				end
			end
		end
	end
	if how == "set" then
		inst[f.property] = content
	end
	assert(Assets.kind(inst[f.property]) == nil, f.property .. " still holds the copy-made content after the swap")
	return how
end

-- Why a creator can't be uploaded as from this Studio, or nil. A user creator must be the
-- signed-in Studio user (a second account's Studio can't upload as the first).
function Assets.creatorProblem(creator: any): string?
	if type(creator) ~= "table" or (creator.type ~= "Group" and creator.type ~= "User") or type(creator.id) ~= "number" then
		return "the job names no creator (gate world assets passes one)"
	end
	if creator.type == "User" then
		local ok, me = pcall(function()
			return (Assets.studio or StudioService):GetUserId()
		end)
		if ok and type(me) == "number" and me ~= 0 and me ~= creator.id then
			return string.format("this Studio is signed in as user %d, not user %d, so it can't upload as them: on a group-owned experience set the group as creator (gate.assetCreator {\"group\": <id>}), else sign this Studio in as user %d", me, creator.id, creator.id)
		end
	end
	return nil
end

-- Whether the job's `skip` list (what failed earlier in this run) names this content.
function Assets.skipped(skip: any, f: any): boolean
	for _, k in (if type(skip) == "table" then skip else {}) do
		if type(k) == "table" and k.path == f.path and k.property == f.property then
			return true
		end
	end
	return false
end

-- The asset id gate recorded for this content with the same source (`known`: the unit's
-- uploads whose swap failed), or nil: that id is swapped in again, nothing uploaded twice.
function Assets.known(known: any, f: any, source: string): number?
	if source == "unread" then
		return nil
	end
	for _, k in (if type(known) == "table" then known else {}) do
		if type(k) ~= "table" then
			continue
		end
		local same = if type(k.gid) == "string" and f.gid then k.gid == f.gid else k.path == f.path
		if same and k.property == f.property and k.source == source and type(k.assetId) == "number" and k.assetId > 0 then
			return k.assetId
		end
	end
	return nil
end

-- One unit of an assets job.
function Assets.unit(u: any, timer: any): { [string]: any }
	local r: { [string]: any } = { unit = u.id, uploads = {}, left = 0 }
	local root, why = findUnit(u, false)
	if not root and why and string.find(why, "isn't marked as unit", 1, true) then
		-- declared and never pulled; a unit marked twice, or another unit at the path, stays
		-- refused (the pull after the uploads would fail, and an upload can't be undone)
		root, why = resolveUnitPath(u.path)
	end
	if not root then
		r.found = false
		r.why = why
		return r
	end
	r.found = true
	r.path = pathOf(root)
	local problem = Assets.creatorProblem(u.creator)
	if problem then
		r.refused = problem
		return r
	end
	local found = Assets.find(root)
	local max = if type(u.max) == "number" and u.max > 0 then u.max else Assets.MAX
	local creatorType = (Enum :: any).AssetCreatorType[u.creator.type]
	local tried = 0
	for _, f in found do
		if Assets.skipped(u.skip, f) then
			continue
		end
		tried += 1
		if tried > max or os.clock() - timer.started > Assets.BUDGET then
			r.left += 1
			continue
		end
		local up: { [string]: any } = { path = f.path, gid = f.gid, class = f.class, property = f.property, type = f.type, kind = f.kind }
		table.insert(r.uploads, up)
		local okObj, obj = pcall(Assets.editable, f)
		if not okObj then
			up.error = "couldn't read the " .. string.lower(f.kind) .. " content back: " .. cleanMessage(obj)
			continue
		end
		up.source = Assets.source(obj, f.type)
		local known = Assets.known(u.known, f, up.source)
		local id, err = known, nil
		if known then
			up.reused = true
		else
			id, err = Assets.upload(obj, f.type, {
				Name = string.sub((f.inst :: Instance).Name, 1, 50),
				Description = "gate world assets: unit " .. tostring(u.id) .. ", " .. f.path .. "." .. f.property,
				CreatorId = u.creator.id,
				CreatorType = creatorType,
			}, timer)
		end
		if not id then
			up.error = err
		else
			up.assetId = id
			local okSwap, how = pcall(Assets.swap, f, id)
			if okSwap then
				up.swapped = true
				up.how = how
			else
				up.error = (if known then "asset " .. id .. " (uploaded before)" else "uploaded as asset " .. id) .. ", but the swap failed: " .. cleanMessage(how) .. " (recorded: the next gate world assets swaps it in again, nothing uploaded twice)"
			end
		end
		-- a yield between uploads, and a heartbeat now and then (the poll loop waits for the job)
		task.wait()
		Assets.beat(timer)
	end
	return r
end

-- An assets job: one result per unit, every swap in one "Gate world assets" recording.
function Assets.run(forSession: string, units: { any }): { any }
	local results = {}
	local now = os.clock()
	local timer = { session = forSession, started = now, beat = now }
	recorded("Gate world assets", function()
		for k, u in units do
			local ok, r = pcall(Assets.unit, u, timer)
			results[k] = if ok then r else { unit = u.id, error = cleanMessage(r) }
		end
	end)
	local n = 0
	for _, r in results do
		n += if type(r.uploads) == "table" then #r.uploads else 0
	end
	say(string.format("world assets: %d upload(s) in %d unit(s)", n, #results), true)
	return results
end

-- Retirement reads never mark a root. A copied mark at the same path is not the
-- same instance. The keys are strong: Studio's collector takes an instance out of a weak
-- table once nothing else in Luau holds it, though it still stands in the place. A root that
-- left goes with the next new one. Only the last removal candidate's bytes are kept.
RefWalk.identities = {} :: { [Instance]: string }
RefWalk.serial = 0
function RefWalk.identity(root: Instance): string
	if not RefWalk.identities[root] then
		for other in RefWalk.identities do
			if not other:IsDescendantOf(game) then
				RefWalk.identities[other] = nil
			end
		end
		RefWalk.serial += 1
		RefWalk.identities[root] = CLIENT .. "/" .. tostring(RefWalk.serial)
	end
	return RefWalk.identities[root]
end

-- References as one text: whether two reads found the same ones.
function RefWalk.refsText(refs: { any }): string
	local lines = {}
	for _, x in refs do
		table.insert(lines, tostring(x.instance) .. "\0" .. tostring(x.property) .. "\0" .. tostring(x.target))
	end
	table.sort(lines)
	return table.concat(lines, "\n")
end

-- Whether what stands at the path of a dropped unit may still be that unit, though nothing in the
-- place is marked as it: half the mark, or GateIds on it or right under it. Cleaning up tags or
-- attributes, or grouping it anew, takes the mark off.
function RefWalk.lostMark(u: any): boolean
	local above, name = string.match(u.path, "^(.+)%.([^%.]+)$")
	local parent = if above then (resolveUnitPath(above)) else nil
	local at = parent
	while at do
		if at:GetAttribute(GATE_UNIT) ~= nil then
			return false -- it stands in another unit: that one's
		end
		at = at.Parent
	end
	for _, i in if parent then parent:GetChildren() else {} do
		local mark = i:GetAttribute(GATE_UNIT)
		if i.Name == name and (mark == nil or mark == "" or mark == u.id) then
			if mark ~= nil or i:HasTag(GATE_UNIT) or gidOf(i) then
				return true
			end
			for _, c in i:GetChildren() do
				if gidOf(c) and c:GetAttribute(GATE_UNIT) == nil then
					return true
				end
			end
		end
	end
	return false
end

-- What another repository landed at, above or under unit `u`'s path, in words; nil when nothing.
-- `u.record`: this project's own landed record.
function RefWalk.landedElse(u: any): string?
	for name, value in ServerStorage:GetAttributes() do
		if string.sub(name, 1, 11) == "GateLanded_" and name ~= u.record then
			local ok, other = pcall(function()
				return HttpService:JSONDecode(value)
			end)
			if not ok then
				return "ServerStorage." .. name .. " doesn't read, so gate can't tell what another repository landed here"
			end
			for id, managed in (other.world and other.world.units) or {} do
				local at = tostring(managed.path)
				if id == u.id or string.find(at .. ".", u.path .. ".", 1, true) == 1 or string.find(u.path .. ".", at .. ".", 1, true) == 1 then
					return "another repository landed unit " .. id .. " at " .. at .. " too (ServerStorage." .. name .. ")"
				end
			end
		end
	end
	return nil
end

-- Why unit `u` may not be removed at `root`, in words for whoever asked; nil when it may.
-- `properties`: the reference properties of every class gate knows (src/world/retire.rs). Never
-- yields: it is asked for the plan, and again right before the removal.
function RefWalk.blockRemoval(root: Instance, u: any, properties: any): string?
	local there, twice = resolveUnitPath(u.path)
	if findUnit(u, false) ~= root or there ~= root or pathOf(root) ~= u.path then
		return twice or "it isn't the one thing at " .. u.path .. " any more (moved or renamed): put it back"
	end
	if root.Parent == game or not RefWalk.inPlace(root) or not gidOf(root) or derivedRoot(root) then
		return "it has no GateId, or stands where gate removes nothing (a service, or something generated)"
	end
	local open = Models.openInside(root)
	if open then
		return (string.gsub(open, "then push again$", "then land again"))
	end
	local made = Assets.find(root)
	if #made > 0 then
		return "it holds content that isn't uploaded, so Git can't have it: " .. Assets.words(made)
	end
	local inside: { [Instance]: boolean } = {}
	local all = root:GetDescendants()
	table.insert(all, root)
	for _, d in all do
		if d ~= root and (d:HasTag(GATE_UNIT) or d:GetAttribute(GATE_UNIT) ~= nil) then
			return "another unit's root is in it: " .. pathOf(d) .. ". Move that one out first, then land again"
		end
		-- StarterGui points at one in two properties no plugin may read.
		if d.ClassName == "StyleSheet" then
			return "it holds a StyleSheet (" .. pathOf(d) .. "), and Studio lets no plugin see whether StarterGui uses it"
		end
		if d.ClassName == "MaterialVariant" and d:IsDescendantOf(game:GetService("MaterialService")) then
			return "it holds a MaterialVariant (" .. pathOf(d) .. "): parts and terrain use one by its name, and gate sees only references"
		end
		inside[d] = true
	end
	-- (gate 1.13.0 doesn't say which record is its own; the removal itself always knows)
	local other = if type(u.record) == "string" then RefWalk.landedElse(u) else nil
	if other then
		return other
	end
	-- What a ProceduralModel built goes with it, without ids of its own (it may carry its templates').
	-- Only while the model names what built it (a script that went too, until the place is opened
	-- anew): clearing Generator is how Roblox says to keep hand work, and nobody would see a change.
	local ids, stray = {}, nil :: string?
	eachOwnInstance(root, function(d)
		local id = gidOf(d) or ""
		if stray then
			return
		elseif not d.Archivable then
			stray = pathOf(d) .. " is never saved (its Archivable is off), so Git can't have it"
		elseif d:GetAttribute(LAND_STAMP) ~= nil then
			stray = pathOf(d) .. " is a script that a land's code put there, so gate won't remove this unit. Take the script's mapping out of its project (or a land puts it back), delete the unit by hand in the shared Studio (with the person's yes) and land again"
		elseif id == "" then
			stray = pathOf(d) .. " has no GateId, so Git doesn't have it"
		elseif ids[id] then
			local first = pathOf(ids[id])
			stray = pathOf(d) .. " has the GateId of " .. (if first == pathOf(d) then "another of that name" else first) .. ", so Git has only one of them"
		elseif d.ClassName == "ProceduralModel" and RefWalk.read(d, "Generator") == nil then
			for _, c in d:GetChildren() do
				if derivedRoot(c) and #c:GetChildren() > 0 then
					stray = pathOf(d) .. " has generated parts but no Generator: nothing would make them again, and gate can't tell whether someone changed them"
				end
			end
		end
		ids[id] = d
	end)
	if stray then
		return stray
	end
	-- Nothing else may point into it, and it may point at nothing else in the place, but for the
	-- script that built a model in it: removing the model only ends that use. A class gate doesn't
	-- know, or a property Studio won't read, can't prove that.
	local at: Instance, prop: string? = root, nil
	local okLook, tie = pcall(function(): string?
		for _, service in RefWalk.services() do
			local holders = service:GetDescendants()
			table.insert(holders, service)
			for _, holder in holders do
				at, prop = holder, nil
				local names = properties[holder.ClassName]
				if type(names) ~= "table" then
					return pathOf(holder) .. " is a " .. holder.ClassName .. ", a class this gate doesn't know, so it can't tell whether that uses the unit (a newer gate may)"
				end
				for _, name in names do
					prop = name
					local target = RefWalk.read(holder, name)
					if target == nil or inside[holder] == inside[target] then
						continue
					elseif inside[target] then
						return pathOf(holder) .. "." .. name .. " points into the unit, at " .. pathOf(target)
					elseif name == "Generator" and holder.ClassName == "ProceduralModel" then
						continue
					elseif target:IsDescendantOf(game) then
						return pathOf(holder) .. "." .. name .. " points out of the unit, at " .. pathOf(target)
					elseif holder:IsA("JointInstance") then
						-- (`outsideJoints` counts it all the same)
						return pathOf(holder) .. "." .. name .. " points out of the unit, at " .. target.Name .. ", which isn't in the place any more"
					end
				end
			end
		end
		return nil
	end)
	if not okLook then
		return pathOf(at) .. (if prop then "." .. prop else "") .. " can't be read, so gate can't tell whether it uses the unit: " .. cleanMessage(tie)
	elseif tie then
		return tie
	end
	-- (once more by a land's own rules, which also name what no path finds alone)
	local _, insts = scan(root)
	local warnings = {}
	for _, x in outsideRefs(root, insts, warnings) do
		if x.property ~= "Generator" then
			return "its " .. x.property .. " (" .. x.instance .. ") points out of the unit, at " .. x.target
		end
	end
	local joint = outsideJoints(root, insts, warnings)[1]
	return if joint then "joint " .. joint.name .. " ties it to a part outside the unit" else warnings[1]
end

function RefWalk.retire(forSession: string, u: any, st: any): any
	-- (not `assert`: that puts the script's name and line in front of the words)
	local function must(ok: any, why: string?)
		if not ok then
			error(why, 0)
		end
	end
	local candidate = RefWalk.candidate
	RefWalk.candidate = nil
	local root = findUnit(u, false) :: Instance
	must(root and candidate and candidate.session == forSession and candidate.id == u.id
		and candidate.identity == u.identity and RefWalk.identity(root) == u.identity, "another instance stands there than the one gate read")
	local now = serializeSettled(root)
	must(buffer.tostring(now) == candidate.bytes and fingerprint(now) == u.expectFp, "it was changed right after gate read it")
	-- No yield from the last serialization through the identity, references and lease checks.
	local own = "GateLanded_" .. string.sub(st.lease.name, 15)
	local blocked = RefWalk.blockRemoval(root, { id = u.id, path = u.path, record = own }, candidate.properties)
	must(not blocked, blocked)
	local _, insts = scan(root)
	local refs = outsideRefs(root, insts)
	RefWalk.keepRecorded(root, { oldRefs = candidate.oldRefs }, refs, {}, {}, "the place", true)
	must(RefWalk.refsText(refs) == candidate.refs, "a Generator in it was pointed elsewhere right after gate read it")
	RefWalk.connected(forSession)
	must(not landLeaseLost(st.lease), "the land lease isn't this land's any more")
	local record = attrText(own)
	must(record and record == st.lease.record, "the place's landed record changed meanwhile")
	local stamp = HttpService:JSONDecode(record).world.units[u.id]
	must(stamp and stamp.path == u.path, "the place's landed record has no unit " .. u.id .. " at " .. u.path)
	root:Destroy()
	st.written = true
	local left, why = findUnit(u, false)
	return { unit = u.id, removed = not left and not why, written = true }
end

-- The units of an apply job that wait (index -> why), looked at before any is written: one that
-- would close an open script's editor (worldUnit looks again right before it writes), and one with
-- a reference or joint to what such a unit brings. Written now, that would point at nothing, or
-- at what is about to go, and still count as landed or pushed, so nothing would point it later.
function Models.held(units: { any }): { [number]: string }
	local held: { [number]: string } = {}
	for k, u in units do
		local root = if u.byPath == true then resolveUnitPath(tostring(u.path)) else findUnit(u, false)
		if root and (u.whole or u.refresh) then
			held[k] = Models.openUnder(root) :: any
		elseif root and type(u.ops) == "table" and #u.ops > 0 then
			held[k] = Models.openFor(byGid(root), u.ops) :: any
		end
	end
	-- Whether the waiting unit `k` brings what stands at `name`, a path in it: nothing does now, or
	-- what does goes (its ops delete, move, rename or replace it, or what holds it; a replace takes
	-- main's name along).
	local goes: { [number]: { [Instance]: boolean } } = {}
	local function brings(k: number, name: string): boolean
		local at: Instance? = resolveUnitPath(name)
		if not at then
			return true
		end
		if not goes[k] then
			goes[k] = {}
			local ops = if type(units[k].ops) == "table" then units[k].ops else {}
			local root = if #ops > 0 then findUnit(units[k], false) else nil
			local live = if root then byGid(root) else {}
			for _, op in ops do
				local takes = op.op == "delete" or op.op == "move" or op.op == "replace"
				if live[op.gid] and (takes or (op.op == "set" and op.prop == "Name")) then
					goes[k][live[op.gid]] = true
				end
			end
		end
		while at do
			if goes[k][at] then
				return true
			end
			at = at.Parent
		end
		return false
	end
	local function needs(u: any): string?
		local names: { string } = {}
		for _, x in if type(u.refs) == "table" then u.refs else {} do
			table.insert(names, tostring(x.target))
		end
		for _, j in if type(u.joints) == "table" then u.joints else {} do
			table.insert(names, tostring(j.part0))
			table.insert(names, tostring(j.part1))
		end
		for from, why in held do
			local top = tostring(units[from].path) .. "."
			for _, name in names do
				-- (its root too: a new unit brings that)
				if string.sub(name .. ".", 1, #top) == top and brings(from, name) then
					return name .. " comes with unit " .. tostring(units[from].id) .. ", which waits: " .. why
				end
			end
		end
		return nil
	end
	local more = next(held) ~= nil
	while more do
		more = false
		for k, u in units do
			local why = if held[k] or u.refsOnly then nil else needs(u)
			if why then
				held[k] = why
				more = true
			end
		end
	end
	return held
end

-- The first half of one unit of a world job: find it, write it (apply), give it ids (pull).
-- Returns its result so far; `st.root` is the unit for the second half (`finishUnit`), which
-- runs once every unit of the job is written, so references between units resolve.
-- `st.written`: something of the unit was written (so an error after it isn't "nothing").
-- `shared`: gate land in the real place (no stamps here; the landed record keeps them).
local function worldUnit(forSession: string, job: number, kind: string, u: any, shared: boolean, st: any): { [string]: any }
	local where = if shared then "the place" else "the copy"
	local r: { [string]: any } = { unit = u.id }
	if shared and kind == "apply" and u.retire == true then
		return RefWalk.retire(forSession, u, st)
	end
	if kind == "apply" and u.refsOnly then
		-- a unit this job doesn't write, whose references point into one it replaces
		local root, why = findUnit(u, false)
		if not root then
			r.refWarnings = { "unit " .. u.id .. " isn't in " .. where .. (if why then " (" .. why .. ")" else "") .. ", so its references into replaced units weren't pointed again" }
			return r
		end
		st.root = root
		st.refsOnly = true
		return r
	end
	local pulls = kind == "pull" or kind == "adopt"
	-- a pull marks an unmarked instance at the path only in a copy: in the shared place that is
	-- adopt's job (with the person's yes)
	local root, why
	if shared and kind == "read" and st.live and u.byPath == true then
		-- a live read of a subtree that needn't be a unit (copy refresh --paths): never marked
		root, why = resolveUnitPath(tostring(u.path))
	else
		root, why = findUnit(u, kind == "pull" and not shared)
		if kind == "adopt" and not root and why and string.find(why, "isn't marked as unit", 1, true) then
			-- marked below, once nothing refuses the unit
			root, why = resolveUnitPath(tostring(u.path))
		end
		if kind == "read" and not shared and u.byPath == true and not root and why and string.find(why, "isn't marked as unit", 1, true) then
			-- copy refresh --paths reads a unit this copy never marked too (its edits count); one
			-- marked twice, or another unit at the path, stays refused
			root, why = resolveUnitPath(tostring(u.path))
			r.unmarked = if root then true else nil
		end
	end
	if shared and kind == "read" and u.retirement == true then
		r.retirement = true
		if root then
			-- (by its mark, wherever it stands now: only a removal minds)
			r.identity = RefWalk.identity(root)
			if u.checkRemoval then
				local ok, reason = pcall(RefWalk.blockRemoval, root, u, u.referenceProperties)
				r.blocked = if ok then reason else cleanMessage(reason)
				r.isolated = ok and reason == nil
			end
		else
			r.lostMark = RefWalk.lostMark(u)
		end
	end
	if shared and kind == "pull" and not root and why and string.find(why, "isn't marked as unit", 1, true) then
		why = "the instance at " .. tostring(u.path) .. " isn't marked as unit " .. tostring(u.id) .. " in the shared place: no land put it there. With the person's yes, gate world adopt " .. tostring(u.id) .. " --shared takes it over"
	end
	-- the parent an inserted unit goes under: the path's folders, made where missing (marked
	-- DIR_MARK); returns it and the root's name
	local function insertParent(path: string): (Instance, string)
		local parts = string.split(path, ".")
		local parent: Instance? = nil
		pcall(function()
			parent = game:FindService(parts[1])
		end)
		parent = parent or game:FindFirstChild(parts[1])
		assert(parent, "the place has no " .. parts[1])
		for i = 2, #parts - 1 do
			local nextOne = (parent :: Instance):FindFirstChild(parts[i])
			if not nextOne then
				nextOne = Instance.new("Folder")
				nextOne.Name = parts[i];
				(nextOne :: Instance):SetAttribute(DIR_MARK, true)
				nextOne.Parent = parent
			end
			parent = nextOne
		end
		return parent :: Instance, parts[#parts]
	end
	if kind == "apply" and u.refresh == true and not shared then
		-- gate copy refresh --paths (feature refreshPaths): the shared place's subtree, read live,
		-- swapped in whole. A unit marked here is replaced where it is; else (u.byPath: a subtree
		-- that isn't a unit, or a unit this copy never marked) the instance at the path, marked
		-- or not, never marked by this; nothing there: inserted at the path.
		local ours = download(forSession, job, u.id)
		local target: Instance? = root
		if u.byPath == true then
			target, why = resolveUnitPath(tostring(u.path))
		end
		if why then
			ours:Destroy()
			error(why, 0)
		end
		if target then
			local stop = if u.expectFp and fingerprint(serializeSettled(target :: Instance)) ~= u.expectFp
				then tostring(u.path) .. " changed in the copy since gate read it; run the command again"
				else Models.openUnder(target :: Instance)
			if stop then
				ours:Destroy()
				error(stop, 0)
			end
			ours.Parent = (target :: Instance).Parent;
			(target :: Instance):Destroy()
		else
			local parent, name = insertParent(tostring(u.path))
			ours.Name = name
			ours.Parent = parent
		end
		st.written = true
		root = ours
		r.results = {}
	elseif kind == "apply" and (u.insertUnit or u.whole) then
		local ours = download(forSession, job, u.id)
		if u.insertUnit then
			if root or why then
				error(why or ("unit " .. u.id .. " is already in " .. where .. " at " .. pathOf(root :: Instance)), 0)
			end
			local parent, name = insertParent(u.path)
			ours.Name = name
			ours.Parent = parent
		else
			if not root then
				error(why or ("unit " .. u.id .. " isn't in " .. where), 0)
			end
			-- a replace puts ours where the live unit is: never somewhere gate didn't read it
			if shared and pathOf(root :: Instance) ~= u.path then
				error("unit " .. u.id .. " is at " .. pathOf(root :: Instance) .. " now, not " .. u.path .. "; land again", 0)
			end
			local stop = if u.expectFp and fingerprint(serializeSettled(root :: Instance)) ~= u.expectFp
				then "unit " .. u.id .. " changed in " .. where .. " since gate read it; run the command again"
				else Models.openUnder(root :: Instance)
			if stop then
				ours:Destroy()
				error(stop, 0)
			end
			ours.Parent = (root :: Instance).Parent;
			(root :: Instance):Destroy()
		end
		st.written = true
		root = ours
		r.results = {}
		if shared then
			-- what gate wrote, before an edit can get in: the land stamps this (src/world/land.rs);
			-- references out of the unit serialize as nil, so re-pointing them changes nothing here.
			-- A failure here must not skip the second half (references, the settled upload): the
			-- land then stamps the settled serialization, with a warning.
			local okNow, errNow = pcall(function()
				upload(forSession, job, u.id .. "~written", SerializationService:SerializeInstancesAsync({ ours }))
			end)
			if not okNow then
				r.writtenWarning = cleanMessage(errNow)
			end
		end
	elseif not root then
		r.found = false
		r.why = why
		return r
	elseif pulls then
		local nodes, insts = scan(root :: Instance)
		-- path: serve refuses a script the project delivers at its path (code belongs to the
		-- project), and a refused pull leaves the stamp as it was
		local ok, code, v = request("POST", "world/ids", { session = forSession, job = job, unit = u.id, nodes = nodes, path = pathOf(root :: Instance) })
		if not ok or type(v) ~= "table" then
			error("gate serve didn't give ids (" .. tostring(code) .. "): " .. tostring(if type(v) == "table" then v.error else v), 0)
		end
		if shared then
			-- content made in this Studio and never uploaded serializes as None: the pull or adopt
			-- is refused, checked with no yield before its first write into everyone's place
			local made = Assets.find(root :: Instance)
			if #made > 0 then
				r.found = true
				r.path = pathOf(root :: Instance)
				r.unuploaded = Assets.listed(made)
				r.error = "unit " .. u.id .. " holds meshes or images made in the shared place's Studio that aren't uploaded (" .. Assets.words(made) .. "); nothing was written in the place"
				return r
			end
		end
		if kind == "adopt" then
			-- marked only when it is still the instance read above (no yield in between)
			local at, whyNot = findUnit(u, false)
			if not at and whyNot and string.find(whyNot, "isn't marked as unit", 1, true) then
				at, whyNot = resolveUnitPath(tostring(u.path))
			end
			if at ~= root then
				error(whyNot or ("unit " .. u.id .. " moved while gate read it; run the command again"), 0)
			end
			findUnit(u, true)
		end
		local sharedPull = shared and kind == "pull"
		if sharedPull and #(v.set or {}) > 0 then
			-- ids go into everyone's place: only under the land lease, checked with no yield
			-- before the writes; and nothing of a unit the pull refuses (duplicates, code)
			local lost = landLeaseLost(st.lease)
			if lost then
				error(lost, 0)
			end
			if #(v.refused or {}) > 0 then
				v.set = {}
			end
		end
		for _, pair in v.set or {} do
			insts[pair[1] + 1]:SetAttribute(GATE_ID, pair[2])
		end
		local refused = {}
		for _, pair in v.refused or {} do
			table.insert(refused, { path = pathOf(insts[pair[1] + 1]), why = pair[2] })
		end
		r.idsSet = #(v.set or {})
		r.refused = refused
		local _, after = scan(root :: Instance)
		local warnings = {}
		local refs = outsideRefs(root :: Instance, after, warnings)
		r.joints = outsideJoints(root :: Instance, after, warnings)
		-- (an adopt takes what the place holds: finishUnit reads it)
		if kind == "pull" then
			RefWalk.keepRecorded(root :: Instance, u, refs, r.joints, warnings, if shared then "the shared place" else "this copy")
		end
		r.refs = refs
		r.warnings = warnings
	elseif kind == "apply" then
		-- the whole unit as gate read it, or nothing: an edit made in the copy since the read
		-- (on a property no op touches) would otherwise be stamped as pushed, or replaced by the
		-- whole-unit pass that follows a drift. Nor is any of it written while an op would close
		-- someone's editor: what the others put in would read as a person's edits at the next land.
		-- (the file is fetched first: nothing yields between the check and the ops)
		local ours = if u.blob then download(forSession, job, u.id) else nil
		local stop = if u.expectFp and fingerprint(serializeSettled(root :: Instance)) ~= u.expectFp
			then "unit " .. u.id .. " changed in " .. where .. " since gate read it; run the command again"
			else Models.openFor(byGid(root :: Instance), u.ops or {})
		if stop then
			if ours then
				ours:Destroy()
			end
			error(stop, 0)
		end
		st.written = true
		-- `afterRefs`: an attribute removal on a model whose Generator this land re-points. Run
		-- now, the old generator would put the attribute back, so it waits for pointUnit. Its
		-- result slot says so until then (results stay one per op, in the plan's order).
		local all = u.ops or {}
		local first, late = {}, {}
		for i, op in all do
			if type(op) == "table" and op.afterRefs == true then
				table.insert(late, i)
			else
				table.insert(first, i)
			end
		end
		if #late == 0 then
			r.results = applyWorldOps(root :: Instance, all, ours, shared, st.refs and st.refs.walk)
		else
			local ops = {}
			for _, i in first do
				table.insert(ops, all[i])
			end
			local res = applyWorldOps(root :: Instance, ops, ours, shared, st.refs and st.refs.walk)
			-- (filled in order, so it encodes as a JSON array)
			local at = {}
			for n, i in first do
				at[i] = res[n]
			end
			r.results = {}
			for i = 1, #all do
				table.insert(r.results, at[i] or { ok = false, late = true, reason = "held until the references were pointed, and not run" })
			end
			st.late = late
		end
		if ours then
			ours:Destroy()
		end
		if shared then
			-- what gate wrote, before an edit can get in (a land stamps it; contended reads it)
			local okNow, errNow = pcall(function()
				upload(forSession, job, u.id .. "~written", SerializationService:SerializeInstancesAsync({ root :: Instance }))
			end)
			if not okNow then
				r.writtenWarning = cleanMessage(errNow)
			end
		end
	end
	st.root = root
	return r
end

-- The second half of an apply, part one: joints and references pointed again, then the removals
-- held for after them (`st.late`, see worldUnit), each through the same compare-and-swap. A held
-- removal runs only on a model whose Generator now points where the land meant it to (a person
-- re-pointed it, or the module is missing: left, and reported failed).
local function pointUnit(u: any, shared: boolean, st: any, r: { [string]: any })
	local root = st.root :: Instance
	-- joints first: an inserted instance comes without its joints across the unit's edge
	local warnings = if st.refsOnly then {} else restoreJoints(root, u.joints)
	local pointWarnings, contended = pointRefs(root, u.refs, st.refsOnly, st.refs)
	for _, w in pointWarnings do
		table.insert(warnings, w)
	end
	r.refWarnings = warnings
	if #contended > 0 then
		r.refsContended = contended
	end
	if not st.late then
		return
	end
	local live = byGid(root)
	local run, runAt = {}, {}
	for _, i in st.late do
		local op = u.ops[i]
		local target, holder = nil, live[tostring(op.gid)]
		for _, x in if type(u.refs) == "table" then u.refs else {} do
			if x.instance == op.gid and x.property == "Generator" and x.target ~= nil then
				target = resolveUnitPath(tostring(x.target))
			end
		end
		local okRead, cur = pcall(function()
			return (holder :: any).Generator
		end)
		if holder and target and okRead and cur == target then
			table.insert(run, op)
			table.insert(runAt, i)
		else
			r.results[i] = { ok = false, late = true, reason = "its Generator isn't where this land pointed it, so attribute " .. tostring(op.name) .. " was left" }
		end
	end
	if #run > 0 then
		local res = applyWorldOps(root, run, nil, shared, nil)
		for n, i in runAt do
			local x = res[n] or { ok = false, reason = "no result" }
			r.results[i] = { ok = x.ok, reason = x.reason, late = true }
		end
	end
end

-- The second half, part two: the unit serialized and uploaded, stamped (copies).
local function finishUnit(forSession: string, job: number, kind: string, u: any, shared: boolean, st: any, r: { [string]: any })
	local root = st.root :: Instance
	if st.refsOnly then
		return
	end
	if kind == "read" and shared and type(u.inbound) == "table" and #u.inbound > 0 then
		st.refs.walk = st.refs.walk or RefWalk.open(forSession)
		r.inbound = inboundRefs(root, u.inbound, st.refs.walk, forSession)
	end
	-- a live read (src/world/live.rs): over the budget's instance count it isn't serialized
	-- at all (the freeze is the cost), over its bytes it isn't uploaded
	local budget = if type(st.live) == "table" and type(st.live.budget) == "table" then st.live.budget else nil
	if shared then
		-- what this plugin can do that an older one can't (src/world/land.rs PIVOT_FEATURE)
		-- (`unuploaded`: its adopts, pulls and live reads list content that isn't uploaded;
		-- `removeUnits`: it removes a landed unit, with what a ProceduralModel built, and knows its
		-- root for as long as that stands, src/world/retire.rs; `openScripts`: it writes nothing of
		-- a unit while that would close someone's editor)
		r.features = { "pivot", "order", "unuploaded", "removeUnits", "openScripts" }
		-- the outside references the place holds now: a land stamps them, and the next one
		-- compares (they serialize as nil, so the fingerprint can't see a person re-point one)
		if budget and type(budget.instances) == "number" then
			local n = countSerialized(root)
			if n > budget.instances then
				r.found = true
				r.path = pathOf(root)
				r.overBudget = { instances = n, limit = budget.instances }
				return
			end
		end
		local _, insts = scan(root)
		local warnings = if type(r.warnings) == "table" then r.warnings else {}
		-- (a pull's first half listed them, with the recorded ones it keeps)
		if kind ~= "pull" or r.refs == nil then
			r.refs = outsideRefs(root, insts, if st.live then warnings else nil)
		end
		if r.retirement then
			-- the script that built a model in it may be gone already, deleted by the same land:
			-- the model still points at it, which is nobody's edit
			RefWalk.keepRecorded(root, u, r.refs, {}, {}, "the place", true)
		end
		if st.live then
			-- the joints sidecar too (a pull's first half reads them already)
			r.joints = outsideJoints(root, insts, warnings)
			r.warnings = warnings
		end
	elseif kind == "read" and u.byPath == true then
		-- copy refresh --paths compares the sidecars too: the bytes hold neither
		local _, insts = scan(root)
		r.refs = outsideRefs(root, insts)
		r.joints = outsideJoints(root, insts, {})
		-- (apart: gate counts one as held only where the shared place holds it)
		r.keptRefs, r.keptJoints = {}, {}
		RefWalk.keepRecorded(root, u, r.keptRefs, r.keptJoints, {}, "this copy")
	end
	-- copy-made meshes and images serialize as None, so a result names them (`unuploaded`): the
	-- CLI refuses the unit (pull, adopt, copy refresh --paths) and the mirror holds it. Looked for
	-- before the serialization and after it: content uploaded meanwhile is still None in the bytes.
	local names = kind == "pull" or kind == "adopt" or (kind == "read" and (st.live ~= nil or u.byPath == true))
	local made = if names then Assets.find(root) else {}
	local b = serializeSettled(root)
	if budget and type(budget.bytes) == "number" and buffer.len(b) > budget.bytes then
		r.found = true
		r.path = pathOf(root)
		r.overBudget = { bytes = buffer.len(b), limit = budget.bytes }
		return
	end
	if r.retirement and r.isolated then
		RefWalk.candidate = { properties = u.referenceProperties, session = forSession, id = u.id, identity = r.identity, bytes = buffer.tostring(b), oldRefs = u.oldRefs, refs = RefWalk.refsText(r.refs) }
	end
	upload(forSession, job, u.id, b)
	local fp = fingerprint(b)
	r.found = true
	r.blob = true
	r.fp = fp
	r.path = pathOf(root)
	-- The stamp says "the copy holds what gate last pulled or pushed". After refused ids
	-- (nothing is written to the worktree) the old stamp stays, so the copy's edits aren't
	-- blessed for the next push. (An apply's ops can't race an edit: the unit check above runs
	-- with no yield before them, so a failed op is gate's own and the copy holds what it wrote.)
	local clean = not (r.refused and #r.refused > 0)
	if names and #made == 0 then
		made = Assets.find(root)
	end
	if #made > 0 then
		-- (a pull in a copy: gate world assets first, and the copy's stamp stays as it was)
		r.unuploaded = Assets.listed(made)
		clean = false
	end
	if shared then
		return
	elseif kind == "read" then
		r.stamp = stamps()[u.id]
	elseif clean and u.noStamp ~= true then
		-- (noStamp: a refreshed subtree that isn't a unit; its id is only the job's key)
		if (kind == "pull" or kind == "adopt") and u.stampAfter == true then
			-- (feature stampAfter) the CLI stamps once it has written the files (WorldMirror.check.stampUnits)
			r.stampAfter = true
		else
			setStamp(u.id, fp)
			if kind == "pull" or kind == "adopt" then
				-- stamped at read time by an older CLI's pull: not proof the files were written
				WorldMirror.check.untrusted[tostring(u.id)] = true
			end
		end
	end
end

-- A world job: one result per unit, in the order asked.
-- A models read (protocol 11, design 4.4 step 3): per unit {id, modelPath}, the settled
-- serialization of the instance at modelPath (the sibling carrying MODEL first), uploaded as the
-- unit, with its FNV and its stamp. It only reads, so it runs in any place or copy.
-- Every root settled at once (k -> buffer, or the error text): one shared 0.5 s wait per round
-- and only the ones still changing serialized again, so a read of many models costs about one
-- settle, not one per model (serve waits at most 40 s for the whole read).
function Models.settleAll(roots: { [number]: Instance }): { [number]: any }
	local out, prev, pending = {}, {}, {}
	local function ser(k: number): buffer?
		local ok, b = pcall(function()
			return SerializationService:SerializeInstancesAsync({ roots[k] })
		end)
		if not ok then
			out[k] = cleanMessage(b)
			return nil
		end
		return b
	end
	for k in roots do
		local b = ser(k)
		if b then
			prev[k], pending[k] = b, true
		end
	end
	for _ = 1, 20 do
		if next(pending) == nil then
			break
		end
		task.wait(0.5)
		local still = {}
		for k in pending do
			table.insert(still, k)
		end
		for _, k in still do
			local b = ser(k)
			if not b then
				pending[k] = nil
			elseif buffer.tostring(b) == buffer.tostring(prev[k]) then
				out[k], pending[k] = b, nil
			else
				prev[k] = b
			end
		end
	end
	for k in pending do
		out[k] = prev[k]
	end
	return out
end

function Models.read(forSession: string, job: number, kind: string, units: { any }): { any }
	local results = {}
	local roots: { [number]: Instance } = {}
	for k, u in units do
		if kind ~= "read" then
			results[k] = { unit = u.id, error = "a models job only reads models, it doesn't " .. kind }
			continue
		end
		local ok, r = pcall(function()
			local mp = u.modelPath
			if type(mp) ~= "table" or #mp == 0 then
				error("the unit came without a modelPath", 0)
			end
			local root, why = resolve(mp, #mp, MODEL)
			if not root then
				if Models.through(why) then
					error(why, 0)
				end
				return { unit = u.id, found = false }
			end
			roots[k] = root
			return nil
		end)
		if not ok then
			results[k] = { unit = u.id, error = cleanMessage(r) }
		elseif r then
			results[k] = r
		end
	end
	local settled = Models.settleAll(roots)
	for k = 1, #units do
		local root = roots[k]
		if not root then
			continue
		end
		local u = units[k]
		local ok, r = pcall(function()
			local bytes = settled[k]
			if type(bytes) == "string" then
				error(bytes, 0)
			end
			upload(forSession, job, tostring(u.id), bytes)
			local raw = root:GetAttribute(MODEL)
			return {
				unit = u.id,
				found = true,
				path = pathOf(root),
				class = root.ClassName,
				stamp = if raw == nil then nil else tostring(raw),
				fp = fingerprint(bytes),
				blob = true,
			}
		end)
		results[k] = if ok then r else { unit = u.id, error = cleanMessage(r) }
	end
	say(string.format("models %s %d: %d model(s)", kind, job, #results), true)
	return results
end

-- gate view --copy (feature "copyRead", no protocol bump): per unit {id, path}, the settled
-- serialization of the instance at the dotted `path` of this copy, uploaded as the unit. Reads
-- only (no ids, marks, stamps, attributes or recording), and only in an agent's own copy: a test
-- place or a real place answers every unit with an error and uploads nothing.
function Models.copyRead(forSession: string, job: number, w: any): { any }
	local results = {}
	local units = if type(w.units) == "table" then w.units else {}
	local refusal = nil
	if w.shared == true or not IS_COPY or string.match(COPY_ID, "^test%-") or game.PlaceId ~= 0 then
		refusal = "gate view --copy reads only an agent's own copy, never a test place or the shared place"
	elseif w.kind ~= "read" then
		refusal = "gate view --copy only reads"
	end
	if refusal then
		for k, u in units do
			results[k] = { unit = u.id, error = refusal }
		end
		return results
	end
	local roots: { [number]: Instance } = {}
	for k, u in units do
		local path = u.path
		if type(path) ~= "string" or path == "" then
			results[k] = { unit = u.id, error = "the unit came without a path" }
			continue
		end
		local root, why = resolveUnitPath(path)
		if why then
			results[k] = { unit = u.id, error = why }
		elseif not root then
			results[k] = { unit = u.id, found = false }
		else
			roots[k] = root
		end
	end
	-- what comes out empty in the picture (content made here and never uploaded), named
	local made = {}
	for k, root in roots do
		made[k] = Assets.find(root)
	end
	local settled = Models.settleAll(roots)
	for k, root in roots do
		local u = units[k]
		local ok, r = pcall(function()
			local bytes = settled[k]
			if type(bytes) == "string" then
				error(bytes, 0)
			end
			upload(forSession, job, tostring(u.id), bytes)
			return { unuploaded = if #made[k] > 0 then Assets.listed(made[k]) else nil, unit = u.id, found = true, path = pathOf(root), class = root.ClassName, instances = 1 + #root:GetDescendants(), bytes = buffer.len(bytes), blob = true }
		end)
		results[k] = if ok then r else { unit = u.id, error = cleanMessage(r) }
	end
	say(string.format("copy read %d: %d subtree(s)", job, #units), true)
	return results
end

-- Terrain boxes in copies (design world.md section 6, W7; feature "terrain", no protocol bump;
-- `src/world/terrain.rs` has the files and the .vox layout). A world job whose `terrain` is set
-- (and `units` empty) reads or writes boxes of 32x32x32 voxels (128 studs) instead of units:
--   read:  per box its packed channels' fingerprint and the copy's stamp (`terrain:<box>` in
--          GateWorld's Stamps); the .vox is uploaded only when the fingerprint isn't `have`.
--   pull:  per box CopyRegion's serialization (.rbxm) uploaded, and the .vox unless its
--          fingerprint is `have`. Stamps nothing: the
--          CLI writes the files first, then an apply with `stamp`/`slotsStamp` stamps what the
--          copy still holds (a failed pull leaves the stamps, so a push still refuses edits).
--   apply: slot ops first (each a compare-and-swap against what the read saw), then per box
--          the region from the job's .rbxm (refused unless it is 32x32x32 cells, TerrainBoxes.badSize),
--          a check that the box still has `expectFp`,
--          PasteRegion(region, corner, true), the read-back stamped and uploaded. Between the
--          check and the stamp nothing yields; the job yields between boxes.
-- `slots: true` (read, pull) answers the slot table as unit "~slots" (its stamp `terrain:slots`
-- is the table as JSON). An apply with slot ops carries `stampSlots`, the table to stamp: each
-- slot an op wrote goes in as it reads back, so one slot that failed doesn't make the others
-- look edited in the copy.
--
-- In the real place only for gate land and `gate world adopt --shared` (`shared`, feature
-- "terrainLand"): `read` as above without stamps (`have` is a list, or true for the fingerprint
-- alone), `adopt` = pull, and `apply`
-- = TerrainBoxes.land (or TerrainBoxes.merge for a box with `merge`, W8: only main's voxels live
-- didn't change, feature "terrainMerge"). Nothing is stamped there (the stamps live in the landed record), and an
-- apply or adopt names the land lease it holds (`lease` = {name, landId}): without it, or once
-- it is another land's, nothing is written.
local TerrainBoxes = {}
TerrainBoxes.VOXELS = 32 * 32 * 32
TerrainBoxes.CHANNELS = { "SolidMaterialIndex", "SolidOccupancy", "LiquidOccupancy" }
TerrainBoxes.SLOTS = "~slots"

function TerrainBoxes.terrain(): any
	local t = game:GetService("Workspace"):FindFirstChildOfClass("Terrain")
	if not t then
		error("this place has no Workspace.Terrain", 0)
	end
	return t
end

-- The box's first voxel.
function TerrainBoxes.corner(b: any): (number, number, number)
	local c = if type(b.corner) == "table" then b.corner else error("a terrain box without a corner", 0)
	return c[1], c[2], c[3]
end

-- ReadVoxelChannels' answer packed as a .vox: three planes (SolidMaterialIndex u8,
-- SolidOccupancy f32, LiquidOccupancy f32, little-endian), voxel (x, y, z) of the box (0-31,
-- world X, Y, Z) at entry x + 32*y + 1024*z of each.
function TerrainBoxes.pack(ch: any): buffer
	local V = TerrainBoxes.VOXELS
	local out = buffer.create(V * 9)
	local mats, solid, liquid = ch.SolidMaterialIndex, ch.SolidOccupancy, ch.LiquidOccupancy
	for x = 1, 32 do
		local mx, sx, lx = mats[x], solid[x], liquid[x]
		for y = 1, 32 do
			local my, sy, ly = mx[y], sx[y], lx[y]
			local row = (x - 1) + 32 * (y - 1)
			for z = 1, 32 do
				local i = row + 1024 * (z - 1)
				buffer.writeu8(out, i, my[z])
				buffer.writef32(out, V + 4 * i, sy[z])
				buffer.writef32(out, 5 * V + 4 * i, ly[z])
			end
		end
	end
	return out
end

-- The box's channels now, packed.
function TerrainBoxes.read(t: any, b: any): buffer
	local x, y, z = TerrainBoxes.corner(b)
	local region = Region3.new(Vector3.new(x * 4, y * 4, z * 4), Vector3.new((x + 32) * 4, (y + 32) * 4, (z + 32) * 4))
	return TerrainBoxes.pack(t:ReadVoxelChannels(region, 4, TerrainBoxes.CHANNELS))
end

-- The box in cells, for CopyRegion (both corners inclusive).
function TerrainBoxes.cells(b: any): any
	local x, y, z = TerrainBoxes.corner(b)
	return Region3int16.new(Vector3int16.new(x, y, z), Vector3int16.new(x + 31, y + 31, z + 31))
end

-- Why `region` can't be pasted as one box, nil when it can: PasteRegion writes every cell it
-- holds, so a region of another size would write over the terrain next to the box, where the
-- read-back (the box alone) never looks. Never yields.
function TerrainBoxes.badSize(region: any): string?
	local ok, x, y, z = pcall(function()
		local size = region.SizeInCells
		return size.X, size.Y, size.Z
	end)
	if not ok or type(x) ~= "number" or type(y) ~= "number" or type(z) ~= "number" then
		return "holds a region whose size can't be read, so it isn't pasted"
	elseif x == 32 and y == 32 and z == 32 then
		return nil
	end
	return string.format("holds a region of %dx%dx%d cells, not one box (32x32x32): pasting it would write over the terrain next to the box", x, y, z)
end

-- Slot n (2-63) as {slot, material, variant, color}, nil when empty.
function TerrainBoxes.slot(t: any, n: number): any
	local ok, m, variant, color = pcall(t.GetMaterialSlot, t, n)
	if not ok or m == nil or m == Enum.Material.Air or color == nil then
		return nil
	end
	return { slot = n, material = m.Name, variant = if type(variant) == "string" then variant else "", color = { color.R, color.G, color.B } }
end

function TerrainBoxes.slots(t: any): { any }
	local list = {}
	for n = 2, 63 do
		local s = TerrainBoxes.slot(t, n)
		if s then
			table.insert(list, s)
		end
	end
	return list
end

-- Same material, variant and colour (colours within 1e-6), or both empty.
function TerrainBoxes.same(a: any, b: any): boolean
	if a == nil or b == nil then
		return a == nil and b == nil
	end
	if a.material ~= b.material or (a.variant or "") ~= (b.variant or "") then
		return false
	end
	for k = 1, 3 do
		if math.abs(a.color[k] - b.color[k]) > 1e-6 then
			return false
		end
	end
	return true
end

-- A slot op as a compare-and-swap: `expect` (nil: empty) must still hold; then `set` (nil:
-- ResetMaterialSlot). Returns nil when done, else why not, and whether the slot is now what
-- this op made of it.
function TerrainBoxes.setSlot(t: any, op: any): (string?, boolean)
	local n = op.slot
	if type(n) ~= "number" or n < 2 or n > 63 then
		return "gate sets only slots 2-63", false
	end
	local want = if type(op.set) == "table" then op.set else nil
	local expect = if type(op.expect) == "table" then op.expect else nil
	if not TerrainBoxes.same(TerrainBoxes.slot(t, n), expect) then
		return "it changed since gate read it", false
	end
	local ok, err = pcall(function()
		if want then
			local c = want.color
			t:SetMaterialSlot(n, Enum.Material[want.material], want.variant or "", Color3.new(c[1], c[2], c[3]))
		else
			t:ResetMaterialSlot(n)
		end
	end)
	local now = TerrainBoxes.slot(t, n)
	local wrote = not TerrainBoxes.same(now, expect)
	if not ok then
		return cleanMessage(err), wrote
	end
	if not TerrainBoxes.same(now, want) then
		return "set, but it reads back otherwise (a MaterialVariant missing in this place?)", wrote
	end
	return nil, true
end

-- Stamps the slot table: `base` (a list of slots), with the slots in `wrote` as they are now.
function TerrainBoxes.stampSlots(t: any, base: { any }, wrote: { [number]: boolean })
	local list = {}
	for _, s in base do
		if not wrote[s.slot] then
			table.insert(list, s)
		end
	end
	for n in wrote do
		local s = TerrainBoxes.slot(t, n)
		if s then
			table.insert(list, s)
		end
	end
	table.sort(list, function(a, b)
		return a.slot < b.slot
	end)
	setStamp("terrain:slots", HttpService:JSONEncode(list))
end

-- One box of a terrain job. `st.written` once the box was pasted.
function TerrainBoxes.box(forSession: string, job: number, kind: string, t: any, b: any, failedSlots: { [number]: string }, st: any): any
	local id = tostring(b.id)
	if kind == "read" then
		local vox = TerrainBoxes.read(t, b)
		local fp = fingerprint(vox)
		local base = if IS_COPY and WorldMirror.check.base then WorldMirror.check.base.boxes[id] else nil
		local r = { unit = id, fp = fp, stamp = if IS_COPY then stamps()["terrain:" .. id] else nil, base = base }
		if not (b.have == true or fp == b.have or type(b.have) == "table" and table.find(b.have, fp)) then
			upload(forSession, job, id .. ".vox", vox)
			r.blob = true
		end
		return r
	elseif kind == "pull" or kind == "adopt" then
		local vox = TerrainBoxes.read(t, b)
		local region = t:CopyRegion(TerrainBoxes.cells(b))
		local bytes = SerializationService:SerializeInstancesAsync({ region })
		region:Destroy()
		local fp = fingerprint(vox)
		local differs = fp ~= b.have
		if differs then
			upload(forSession, job, id .. ".vox", vox)
		end
		upload(forSession, job, id .. ".rbxm", bytes)
		return { unit = id, fp = fp, blob = if differs then true else nil }
	end
	for _, n in if type(b.uses) == "table" then b.uses else {} do
		if failedSlots[n] then
			error(string.format("not written: the box uses slot %d, which wasn't set (%s)", n, failedSlots[n]), 0)
		end
	end
	local roots = Models.files(forSession, job, id .. ".rbxm")
	local region = roots[1]
	if #roots ~= 1 or not region:IsA("TerrainRegion") then
		error("the box's .rbxm doesn't hold one TerrainRegion: pull the box again, or take its files from main", 0)
	end
	local bad = TerrainBoxes.badSize(region)
	if bad then
		error("the box's .rbxm " .. bad .. "; nothing was written: pull the box again, or take its files from main", 0)
	end
	-- the check, the paste and the read-back in one step (nothing yields)
	local before = TerrainBoxes.read(t, b)
	if b.expectFp ~= nil and fingerprint(before) ~= b.expectFp then
		error("the copy's box changed since gate read it; nothing was written: push again", 0)
	end
	local x, y, z = TerrainBoxes.corner(b)
	t:PasteRegion(region, Vector3int16.new(x, y, z), true)
	st.written = true
	local after = TerrainBoxes.read(t, b)
	local fp = fingerprint(after)
	setStamp("terrain:" .. id, fp)
	region:Destroy()
	upload(forSession, job, id .. ".vox", after)
	return { unit = id, fp = fp, written = true, blob = true }
end

-- After a pull wrote its files: stamps each box in `spec.stamp` ({id, corner, fp}) that still
-- holds `fp`, and the slot table when it still is `spec.slotsStamp`. A copy changed meanwhile
-- keeps its old stamp, so its edits still read as made in the copy.
function TerrainBoxes.stamp(t: any, spec: any, results: { any })
	for k, b in if type(spec.stamp) == "table" then spec.stamp else {} do
		if k > 1 then
			task.wait()
		end
		local ok, same = pcall(function()
			return fingerprint(TerrainBoxes.read(t, b)) == b.fp
		end)
		if ok and same then
			setStamp("terrain:" .. tostring(b.id), b.fp)
		end
		table.insert(results, { unit = b.id, stamped = ok and same, error = if ok then nil else cleanMessage(same) })
	end
	if type(spec.slotsStamp) == "table" then
		local now = TerrainBoxes.slots(t)
		local want = {}
		for _, s in spec.slotsStamp do
			want[s.slot] = s
		end
		local same = #now == #spec.slotsStamp
		for _, s in now do
			same = same and TerrainBoxes.same(s, want[s.slot])
		end
		if same then
			setStamp("terrain:slots", HttpService:JSONEncode(now))
		end
		table.insert(results, { unit = TerrainBoxes.SLOTS, stamped = same })
	end
end

-- Why this land may not write: `lease` ({name, landId}) isn't the land lease the place holds
-- now. Nil when it is. Never yields.
function TerrainBoxes.leaseLost(lease: any): string?
	local name = if type(lease) == "table" then lease.name else nil
	if type(name) ~= "string" or string.sub(name, 1, 14) ~= "GateLandLease_" or type(lease.landId) ~= "string" or lease.landId == "" then
		return "terrain in the real place is written only by a gate land that names the land lease it holds"
	end
	if leaseHolder(attrText(name), serverNow()) ~= lease.landId then
		return "the land lease isn't this land's any more, so nothing more was written: land again"
	end
	return nil
end

-- Why a shared terrain job is refused, nil when it isn't.
function TerrainBoxes.landRefusal(kind: string, spec: any): string?
	if IS_COPY or game.PlaceId == 0 then
		return "gate land's terrain jobs run only in the real place, never in a copy"
	elseif kind ~= "read" and kind ~= "apply" and kind ~= "adopt" then
		return "gate land only reads, adopts and lands terrain in the real place"
	elseif spec.stamp ~= nil or spec.slotsStamp ~= nil or spec.stampSlots ~= nil then
		return "a land's terrain stamps live in the landed record, not in the place"
	elseif kind ~= "read" then
		return TerrainBoxes.leaseLost(spec.lease)
	end
	return nil
end

-- The slots a land's box uses (`uses`) still hold what the plan read (`expectSlots`), and none is
-- empty: Studio refuses to write a voxel with an empty slot's index (W8 spike). Never yields.
function TerrainBoxes.checkSlots(t: any, b: any, spec: any)
	local want: { [number]: any } = {}
	for _, s in if type(spec.expectSlots) == "table" then spec.expectSlots else {} do
		want[s.slot] = s
	end
	for _, n in if type(b.uses) == "table" then b.uses else {} do
		local now = TerrainBoxes.slot(t, n)
		if not TerrainBoxes.same(now, want[n]) then
			error(string.format("material slot %d, which the box uses, changed since gate read it; nothing of the box was written: land again", n), 0)
		elseif now == nil then
			error(string.format("material slot %d, which the box uses, is empty in this place; nothing of the box was written: land again (gate sets main's slots before the boxes)", n), 0)
		end
	end
end

-- The bytes gate serve holds for `unit` in this job, as they are.
function TerrainBoxes.fetch(forSession: string, job: number, unit: string): buffer
	local q = string.format("world/blob?session=%s&job=%d&unit=%s", HttpService:UrlEncode(forSession), job, HttpService:UrlEncode(unit))
	local ok, code, body = requestRaw("GET", q, nil)
	if not ok then
		error("fetching " .. unit .. " from gate serve failed (" .. tostring(code) .. "): " .. tostring(body), 0)
	end
	return buffer.fromstring(body)
end

-- A merge's write set (`<box>.runs`, `world::terrain_merge::runs`): runs of voxels along z, each
-- [x, y, z, k] (box-local, u8) and k voxels [material u8, solid f32, liquid f32]. Answers per run
-- its region in studs (box `b` placed) and WriteVoxelChannels' channels (1 x 1 x k arrays), and
-- the slot indices (2-63) the voxels use.
function TerrainBoxes.runs(b: any, bytes: buffer): ({ any }, { [number]: boolean })
	local cx, cy, cz = TerrainBoxes.corner(b)
	local out, used = {}, {}
	local at, len = 0, buffer.len(bytes)
	while at < len do
		if at + 4 > len then
			error("the box's write set is cut short; nothing of it was written: land again", 0)
		end
		local x, y, z, n = buffer.readu8(bytes, at), buffer.readu8(bytes, at + 1), buffer.readu8(bytes, at + 2), buffer.readu8(bytes, at + 3)
		at += 4
		if x > 31 or y > 31 or n == 0 or z + n > 32 or at + 9 * n > len then
			error("the box's write set doesn't read; nothing of it was written: land again", 0)
		end
		local m, so, lo = {}, {}, {}
		for k = 1, n do
			m[k], so[k], lo[k] = buffer.readu8(bytes, at), buffer.readf32(bytes, at + 1), buffer.readf32(bytes, at + 5)
			if m[k] >= 2 then
				used[m[k]] = true
			end
			at += 9
		end
		local lo3 = Vector3.new((cx + x) * 4, (cy + y) * 4, (cz + z) * 4)
		local hi3 = Vector3.new((cx + x + 1) * 4, (cy + y + 1) * 4, (cz + z + n) * 4)
		table.insert(out, { region = Region3.new(lo3, hi3), channels = { SolidMaterialIndex = { { m } }, SolidOccupancy = { { so } }, LiquidOccupancy = { { lo } } } })
	end
	return out, used
end

-- One box of a gate land that merges (W8, feature "terrainMerge"): main's voxels live didn't
-- change (`<box>.runs`) into the live box, which the plan read as `expectFp`; the box must read
-- back as `mergedFp`. After the file is here nothing yields: lease, slots (also every slot the
-- runs use, GetMaterialSlot) and voxels are checked, the box is copied (CopyRegion), the runs are
-- written (WriteVoxelChannels each) and the box read back. A write that throws partway or a
-- read-back that isn't `mergedFp` pastes the copy back: the box is never left half written.
function TerrainBoxes.merge(forSession: string, job: number, t: any, b: any, spec: any, st: any)
	local id = tostring(b.id)
	local runs, used = TerrainBoxes.runs(b, TerrainBoxes.fetch(forSession, job, id .. ".runs"))
	RefWalk.connected(forSession)
	local lost = TerrainBoxes.leaseLost(spec.lease)
	if lost then
		error(lost, 0)
	end
	if type(b.expectFp) ~= "string" or type(b.mergedFp) ~= "string" then
		error("a land's merged terrain box comes with expectFp and mergedFp; nothing of it was written", 0)
	end
	TerrainBoxes.checkSlots(t, b, spec)
	for n in used do
		if TerrainBoxes.slot(t, n) == nil then
			error(string.format("material slot %d, which main's voxels in the box use, is empty in this place; nothing of the box was written: land again (gate sets main's slots before the boxes)", n), 0)
		end
	end
	if fingerprint(TerrainBoxes.read(t, b)) ~= b.expectFp then
		error("the box changed since gate read it (someone painted it while the land ran); nothing of it was written: land again", 0)
	end
	local x, y, z = TerrainBoxes.corner(b)
	local corner = Vector3int16.new(x, y, z)
	local old = t:CopyRegion(TerrainBoxes.cells(b))
	st.written = true
	local ok, err = pcall(function()
		for _, r in runs do
			t:WriteVoxelChannels(r.region, 4, r.channels)
		end
	end)
	if ok and fingerprint(TerrainBoxes.read(t, b)) == b.mergedFp then
		old:Destroy()
		return
	end
	t:PasteRegion(old, corner, true)
	old:Destroy()
	local why = if ok then "main's voxels didn't read back as written" else "writing main's voxels failed (" .. cleanMessage(err) .. ")"
	if fingerprint(TerrainBoxes.read(t, b)) == b.expectFp then
		st.written = false
		error(why .. ", so the box was put back as it was: land again", 0)
	end
	error(why .. ", and putting the box back left it different: look at it in Studio", 0)
end

-- One box of a gate land: main's region over the live box. `expectFp` is the fingerprint the
-- plan read, `oursFp` main's .vox's, `uses` the slots main's .vox uses and `expectSlots` what
-- the plan says they hold. After the file is here nothing yields: lease, slots and voxels are
-- checked, the region is pasted and read back in one step, so nobody paints in between. A
-- region that doesn't hold its .vox (two files from two commits) is taken out again.
function TerrainBoxes.land(forSession: string, job: number, t: any, b: any, spec: any, st: any)
	local id = tostring(b.id)
	local roots = Models.files(forSession, job, id .. ".rbxm")
	local region = roots[1]
	if #roots ~= 1 or not region:IsA("TerrainRegion") then
		error("main's " .. id .. ".rbxm doesn't hold one TerrainRegion; nothing of the box was written: pull the box again in a copy, commit and land again", 0)
	end
	local bad = TerrainBoxes.badSize(region)
	if bad then
		error("main's " .. id .. ".rbxm " .. bad .. "; nothing of the box was written: pull the box again in a copy (gate world pull terrain:" .. id .. "), commit and land again", 0)
	end
	RefWalk.connected(forSession)
	local lost = TerrainBoxes.leaseLost(spec.lease)
	if lost then
		error(lost, 0)
	end
	if type(b.expectFp) ~= "string" or type(b.oursFp) ~= "string" then
		error("a land's terrain box comes with expectFp and oursFp; nothing of it was written", 0)
	end
	TerrainBoxes.checkSlots(t, b, spec)
	if fingerprint(TerrainBoxes.read(t, b)) ~= b.expectFp then
		error("the box changed since gate read it (someone painted it while the land ran); nothing of it was written: land again", 0)
	end
	local x, y, z = TerrainBoxes.corner(b)
	local corner = Vector3int16.new(x, y, z)
	local old = t:CopyRegion(TerrainBoxes.cells(b))
	t:PasteRegion(region, corner, true)
	st.written = true
	if fingerprint(TerrainBoxes.read(t, b)) ~= b.oursFp then
		t:PasteRegion(old, corner, true)
		if fingerprint(TerrainBoxes.read(t, b)) == b.expectFp then
			st.written = false
			error("main's " .. id .. ".rbxm doesn't paste as its .vox (the two come from different commits?), so the box was put back as it was: pull the box in a copy (gate world pull terrain:" .. id .. " writes both files), commit and land again", 0)
		end
		error("main's " .. id .. ".rbxm doesn't paste as its .vox, and putting the box back left it different: look at it in Studio", 0)
	end
	region:Destroy()
	old:Destroy()
end

-- A slot op that failed and changed the slot all the same (it read back otherwise): the old value
-- goes back, in the step that set it. Returns `why` with what became of the slot.
function TerrainBoxes.slotBack(t: any, op: any, why: string): string
	local old = if type(op.expect) == "table" then op.expect else nil
	pcall(function()
		if old then
			t:SetMaterialSlot(op.slot, Enum.Material[old.material], old.variant or "", Color3.new(old.color[1], old.color[2], old.color[3]))
		else
			t:ResetMaterialSlot(op.slot)
		end
	end)
	if TerrainBoxes.same(TerrainBoxes.slot(t, op.slot), old) then
		return why .. "; the slot was put back as it was"
	end
	return why .. "; putting the slot back left it different: look at it in Studio"
end

-- The slot ops of a land's apply job (a job without boxes, sent before the boxes' ones): each a
-- compare-and-swap under the lease, then one settle wait, then the table as it is.
function TerrainBoxes.landSlots(forSession: string, t: any, spec: any, results: { any })
	local rs = {}
	for k, op in spec.slots do
		local why = if session ~= forSession then "Gate was turned off or lost gate serve meanwhile, so this wasn't written" else TerrainBoxes.leaseLost(spec.lease)
		if not why then
			local wrote
			why, wrote = TerrainBoxes.setSlot(t, op)
			if why and wrote then
				why = TerrainBoxes.slotBack(t, op, why)
			end
		end
		rs[k] = if why then { ok = false, reason = why } else { ok = true }
	end
	task.wait(TerrainBoxes.settle(spec))
	table.insert(results, { unit = TerrainBoxes.SLOTS, results = rs, slots = TerrainBoxes.slots(t) })
end

-- Seconds a land's job waits after its writes before it reads them again.
function TerrainBoxes.settle(spec: any): number
	return if type(spec.settle) == "number" then math.clamp(spec.settle, 0, 10) else 2
end

-- Every box of a land's apply job: each pasted (yielding between them), then one settle wait,
-- then each read back: voxels that aren't main's any more were someone else's write meanwhile
-- (the .vox is uploaded, the land says `contended`).
function TerrainBoxes.landAll(forSession: string, job: number, t: any, spec: any, boxes: { any }, results: { any })
	local pasted = {}
	for k, b in boxes do
		if k > 1 then
			task.wait()
		end
		local st = { written = false }
		local ok, err = pcall(if b.merge == true then TerrainBoxes.merge else TerrainBoxes.land, forSession, job, t, b, spec, st)
		if ok then
			table.insert(pasted, b)
		else
			table.insert(results, { unit = b.id, error = cleanMessage(err), written = if st.written then true else nil })
		end
	end
	if #pasted == 0 then
		return
	end
	task.wait(TerrainBoxes.settle(spec))
	for k, b in pasted do
		if k > 1 then
			task.wait()
		end
		local ok, r = pcall(function()
			local vox = TerrainBoxes.read(t, b)
			local fp = fingerprint(vox)
			local want = if b.merge == true then b.mergedFp else b.oursFp
			if fp ~= want then
				upload(forSession, job, tostring(b.id) .. ".vox", vox)
			end
			return { unit = b.id, fp = fp, written = true, blob = if fp ~= want then true else nil }
		end)
		table.insert(results, if ok then r else { unit = b.id, error = cleanMessage(r), written = true })
	end
end

function TerrainBoxes.run(forSession: string, job: number, w: any): { any }
	local spec = w.terrain
	local boxes = if type(spec.boxes) == "table" then spec.boxes else {}
	local kind = tostring(w.kind)
	local results = {}
	local refusal = nil
	local shared = w.shared == true
	if shared then
		refusal = TerrainBoxes.landRefusal(kind, spec)
		if not refusal and type(w.units) == "table" and #w.units > 0 then
			refusal = "a terrain job carries no units"
		end
	elseif not IS_COPY or string.match(COPY_ID, "^test%-") or game.PlaceId ~= 0 then
		refusal = "world jobs run only in an agent's copy"
	elseif kind ~= "read" and kind ~= "pull" and kind ~= "apply" then
		refusal = "unknown terrain job " .. kind
	elseif type(w.units) == "table" and #w.units > 0 then
		refusal = "a terrain job carries no units"
	end
	local okT, t = pcall(TerrainBoxes.terrain)
	if not refusal and not okT then
		refusal = cleanMessage(t)
	end
	if refusal then
		for _, b in boxes do
			table.insert(results, { unit = b.id, error = refusal })
		end
		if spec.slots ~= nil then
			table.insert(results, { unit = TerrainBoxes.SLOTS, error = refusal })
		end
		return results
	end
	local function body()
		if shared and kind == "apply" then
			if type(spec.slots) == "table" then
				TerrainBoxes.landSlots(forSession, t, spec, results)
			end
			TerrainBoxes.landAll(forSession, job, t, spec, boxes, results)
			return
		end
		local failedSlots: { [number]: string } = {}
		if kind == "apply" and type(spec.slots) == "table" then
			-- slots before any box: a paste writes slot indices whatever the slot holds
			local rs = {}
			local wrote: { [number]: boolean } = {}
			for k, op in spec.slots do
				local why, changed = TerrainBoxes.setSlot(t, op)
				if changed then
					wrote[op.slot] = true
				end
				rs[k] = if why then { ok = false, reason = why } else { ok = true }
				if why and type(op.slot) == "number" then
					failedSlots[op.slot] = why
				end
			end
			if type(spec.stampSlots) == "table" then
				TerrainBoxes.stampSlots(t, spec.stampSlots, wrote)
			end
			table.insert(results, { unit = TerrainBoxes.SLOTS, results = rs, slots = TerrainBoxes.slots(t) })
		elseif spec.slots == true then
			local list = TerrainBoxes.slots(t)
			-- `features`: what this plugin does in a land, read before the plan (an older serve
			-- passes it through)
			local base = if IS_COPY and WorldMirror.check.base then WorldMirror.check.base.slots else nil
			table.insert(results, { unit = TerrainBoxes.SLOTS, slots = list, stamp = if IS_COPY then stamps()["terrain:slots"] else nil, base = base, features = if shared then { "terrainMerge" } else nil })
		end
		if kind == "apply" and (type(spec.stamp) == "table" or type(spec.slotsStamp) == "table") then
			TerrainBoxes.stamp(t, spec, results)
		end
		for k, b in boxes do
			if k > 1 then
				task.wait()
			end
			local st = { written = false }
			local ok, r = pcall(TerrainBoxes.box, forSession, job, kind, t, b, failedSlots, st)
			table.insert(results, if ok then r else { unit = b.id, error = cleanMessage(r), written = if st.written then true else nil })
		end
	end
	if kind == "read" or kind == "adopt" then
		body()
	else
		recorded(if shared then "Gate land terrain" else "Gate world terrain " .. kind, body)
	end
	say(string.format("world terrain %s %d: %d box(es)", kind, job, #boxes), true)
	return results
end

-- Reclaim's world check (WorldMirror.check: feature worldCheck, src/world/unpulled.rs) ----------

-- A declared unit's root here: the one marked with its id, else the instance at its path
-- (`unmarked`). Nil with why when something there isn't one root it can take.
function WorldMirror.check.root(u: any): (Instance?, string?, boolean)
	local root, why = findUnit(u, false)
	if not root and why and string.find(why, "isn't marked as unit", 1, true) then
		local at, atWhy = resolveUnitPath(tostring(u.path))
		return at, atWhy, at ~= nil
	end
	return root, why, false
end

-- A value as text with its keys in order, so the same references and joints read the same.
function WorldMirror.check.canon(v: any): string
	if type(v) ~= "table" then
		return typeof(v) .. ":" .. tostring(v)
	end
	local keys = {}
	for k in v do
		table.insert(keys, k)
	end
	table.sort(keys, function(a, b)
		return tostring(a) < tostring(b)
	end)
	local parts = {}
	for _, k in keys do
		table.insert(parts, tostring(k) .. "=" .. WorldMirror.check.canon(v[k]))
	end
	return "{" .. table.concat(parts, ",") .. "}"
end

-- One unsettled look at a unit: its fingerprint, its outside references and joints (which
-- serialize as nil) and their fingerprint (`side`).
function WorldMirror.check.look(root: Instance): { [string]: any }
	local b = SerializationService:SerializeInstancesAsync({ root })
	local _, insts = scan(root)
	local refs = outsideRefs(root, insts)
	local joints = outsideJoints(root, insts, {})
	return { fp = fingerprint(b), refs = refs, joints = joints, side = fingerprint(buffer.fromstring(WorldMirror.check.canon({ refs, joints }))) }
end

-- The baseline (`spec` = serve's worldBase: {units = {id, path}, terrain = {boxes}}): what the
-- copy's file holds, which a stop loses nothing of. Set first, so a failure part way never
-- leads to a second one. Says it is alive to serve every few seconds (the poll loop waits).
function WorldMirror.check.takeBase(spec: any, forSession: string)
	local base = { units = {}, boxes = {}, slots = nil }
	WorldMirror.check.base = base
	local beat = os.clock()
	local function alive()
		task.wait()
		if os.clock() - beat >= 5 then
			beat = os.clock()
			request("POST", "scripts", { session = forSession })
		end
	end
	for _, u in if type(spec.units) == "table" then spec.units else {} do
		local root = WorldMirror.check.root(u)
		if root then
			local ok, look = pcall(WorldMirror.check.look, root :: Instance)
			if ok then
				base.units[tostring(u.id)] = { fp = look.fp, side = look.side }
			end
		end
		alive()
	end
	if type(spec.terrain) == "table" then
		local okT, t = pcall(TerrainBoxes.terrain)
		if okT then
			for _, b in if type(spec.terrain.boxes) == "table" then spec.terrain.boxes else {} do
				local ok, fp = pcall(function()
					return fingerprint(TerrainBoxes.read(t, b))
				end)
				if ok then
					base.boxes[tostring(b.id)] = fp
				end
				alive()
			end
			local ok, list = pcall(TerrainBoxes.slots, t)
			if ok then
				base.slots = list
			end
		end
	end
end

-- A check read: per unit one unsettled serialization, nothing uploaded, written or marked.
function WorldMirror.check.read(units: { any }): { any }
	local results = {}
	local base = WorldMirror.check.base
	for k, u in units do
		if k > 1 then
			task.wait()
		end
		local ok, r = pcall(function()
			local root, why, unmarked = WorldMirror.check.root(u)
			if not root then
				return { unit = u.id, found = false, why = why }
			end
			local look = WorldMirror.check.look(root :: Instance)
			local rec = if base then base.units[tostring(u.id)] else nil
			return {
				unit = u.id,
				found = true,
				path = pathOf(root :: Instance),
				fp = look.fp,
				side = look.side,
				refs = look.refs,
				joints = look.joints,
				unmarked = if unmarked then true else nil,
				stamp = if unmarked then nil else stamps()[u.id],
				stampTrusted = if WorldMirror.check.untrusted[tostring(u.id)] then false else nil,
				base = if rec then rec.fp else nil,
				baseSide = if rec then rec.side else nil,
			}
		end)
		results[k] = if ok then r else { unit = u.id, error = cleanMessage(r) }
	end
	return results
end

-- Whether an apply only stamps (every unit carries `stamp`, the fingerprint a pull read).
function WorldMirror.check.stampsOnly(units: { any }): boolean
	if #units == 0 then
		return false
	end
	for _, u in units do
		if type(u.stamp) ~= "string" then
			return false
		end
	end
	return true
end

-- After a pull wrote its files (feature stampAfter): stamps each unit that still holds the
-- fingerprint the pull read. A unit changed meanwhile keeps its old stamp, so its edits still
-- read as made in the copy.
function WorldMirror.check.stampUnits(units: { any }): { any }
	local results = {}
	for k, u in units do
		if k > 1 then
			task.wait()
		end
		local ok, r = pcall(function()
			local root, why = findUnit(u, false)
			if not root then
				return { unit = u.id, stamped = false, why = why or ("unit " .. tostring(u.id) .. " isn't in the copy") }
			end
			local same = fingerprint(SerializationService:SerializeInstancesAsync({ root })) == u.stamp
			if not same then
				same = fingerprint(serializeSettled(root :: Instance)) == u.stamp
			end
			if same then
				setStamp(u.id, u.stamp)
			end
			return { unit = u.id, stamped = same }
		end)
		results[k] = if ok then r else { unit = u.id, stamped = false, why = cleanMessage(r) }
	end
	return results
end

local function runWorld(forSession: string, job: number, w: any): { any }
	local results = {}
	local units = if type(w.units) == "table" then w.units else {}
	local shared = w.shared == true
	-- play guard (feature playGuard): a copy that plays takes no world job; serve refuses them
	-- too, this closes the gap after its hand-out
	if IS_COPY and not shared and playingNow() == true then
		for _, u in units do
			table.insert(results, { unit = u.id, error = PLAY_REFUSAL })
		end
		local spec = if type(w.terrain) == "table" then w.terrain else nil
		for _, b in (if spec and type(spec.boxes) == "table" then spec.boxes else {}) do
			table.insert(results, { unit = b.id, error = PLAY_REFUSAL })
		end
		if spec and spec.slots ~= nil then
			table.insert(results, { unit = TerrainBoxes.SLOTS, error = PLAY_REFUSAL })
		end
		return results
	end
	if w.copyRead == true then
		return Models.copyRead(forSession, job, w)
	end
	if type(w.terrain) == "table" then
		return TerrainBoxes.run(forSession, job, w)
	end
	if w.models == true then
		return Models.read(forSession, job, tostring(w.kind), units)
	end
	-- gate world: only in an agent's copy (a copy is never published: gate serve refuses a
	-- GateCopy marker in a place with a PlaceId). gate land: only in the real place, read and
	-- whole-unit apply only.
	local refusal = nil
	if shared then
		if IS_COPY or game.PlaceId == 0 then
			refusal = "gate land's world jobs run only in the real place, never in a copy"
		elseif w.kind ~= "read" and w.kind ~= "apply" and w.kind ~= "adopt" and w.kind ~= "pull" then
			refusal = "in the real place gate only reads, adopts, pulls and lands units"
		end
	elseif not IS_COPY or string.match(COPY_ID, "^test%-") or game.PlaceId ~= 0 then
		refusal = "world jobs run only in an agent's copy"
	end
	if refusal then
		for _, u in units do
			table.insert(results, { unit = u.id, error = refusal })
		end
		return results
	end
	local kind = tostring(w.kind)
	if not shared and kind == "read" and w.check == true then
		return WorldMirror.check.read(units)
	end
	if not shared and kind == "apply" and WorldMirror.check.stampsOnly(units) then
		return WorldMirror.check.stampUnits(units)
	end
	-- a world mirror read (serve's own, src/world/mirror.rs) never runs beside a land
	local mirrorRead = shared and kind == "read" and type(w.live) == "table" and w.live.mirror == true
	if mirrorRead and WorldMirror.leaseHeld() then
		for _, u in units do
			table.insert(results, { unit = u.id, found = false, leased = true, why = "a land holds the lease" })
		end
		return results
	end
	if kind == "assets" then
		return Assets.run(forSession, units)
	end
	local function failed(u: any, st: any, err: any): { [string]: any }
		return { unit = u.id, error = cleanMessage(err), written = if st.written then true else nil }
	end
	-- the job's one look through the place (RefWalk): before anything is checked or written, and
	-- outside the recording, when a land replaces; else when a read asks for inbound references
	local refs: { [string]: any } = {}
	if shared and kind == "apply" then
		local replaces = false
		for _, u in units do
			for _, op in if (u.merge or u.pivotMerge) and type(u.ops) == "table" then u.ops else {} do
				replaces = replaces or op.op == "replace"
			end
		end
		if replaces then
			local ok, walk = pcall(RefWalk.open, forSession)
			if not ok then
				for k, u in units do
					results[k] = failed(u, {}, walk)
				end
				return results
			end
			refs.walk = walk
		end
	end
	local function body()
		local states = {}
		local held = if kind == "apply" then Models.held(units) else {}
		refs.was = if kind == "apply" then RefWalk.before(units) else nil
		-- every unit written first ...
		for k, u in units do
			-- `live`: a live read's options (src/world/live.rs); `lease`: the land lease a shared
			-- pull holds
			local st = { refs = refs, live = if shared and type(w.live) == "table" then w.live else nil, lease = w.lease }
			states[k] = st
			local ok, r
			if shared and kind == "apply" and not (u.retire == true or u.insertUnit or u.whole or u.refsOnly or u.merge or u.pivotMerge) then
				ok, r = false, "gate land lands whole units or merges"
			elseif held[k] then
				ok, r = false, held[k]
			else
				ok, r = pcall(function()
					if shared and kind == "apply" then
						RefWalk.connected(forSession)
					end
					return worldUnit(forSession, job, kind, u, shared, st)
				end)
			end
			if ok then
				results[k] = r
			else
				st.root = nil
				results[k] = failed(u, st, r)
			end
		end
		-- a land waits the settle time before reading back what it wrote (design 5.6: a value
		-- someone else's write replaced meanwhile is `contended`)
		local settle = 0
		if shared and kind == "apply" then
			for _, u in units do
				if type(u.settle) == "number" then
					settle = math.max(settle, math.min(u.settle, 10))
				end
			end
			if settle > 0 then
				task.wait(settle)
			end
		end
		-- ... then references (into units written above too) and the removals held for after them
		if kind == "apply" then
			local late = false
			for k, u in units do
				local st = states[k]
				if st.root then
					local ok, err = pcall(pointUnit, u, shared, st, results[k])
					if not ok then
						results[k] = failed(u, st, err)
						st.root = nil
					end
					late = late or st.late ~= nil
				end
			end
			-- removals held for after the references: the settle again, so a value put back
			-- meanwhile reads back as `contended`, not stamped as gone
			if late and settle > 0 then
				task.wait(settle)
			end
		end
		-- ... then serializations
		for k, u in units do
			local st = states[k]
			if st.root and mirrorRead and WorldMirror.leaseHeld() then
				-- a land took the lease while this read ran: nothing more is serialized
				results[k] = { unit = u.id, found = false, leased = true, why = "a land holds the lease" }
			elseif st.root then
				local ok, err = pcall(finishUnit, forSession, job, kind, u, shared, st, results[k])
				if not ok then
					results[k] = failed(u, st, err)
				end
			end
		end
	end
	local okRun, errRun = pcall(function()
		if kind == "read" then
			body()
		else
			recorded(if shared and kind == "pull" then "Gate world pull from shared" elseif shared then "Gate land world" else "Gate world " .. kind, body)
		end
	end)
	RefWalk.close(refs.walk)
	if not okRun then
		error(errRun, 0)
	end
	say(string.format("world %s %d: %d unit(s)", kind, job, #results), true)
	return results
end

-- Doubled ProceduralModels (`gate land` after it wrote; feature "regen", no protocol bump).
-- When a land changes the ModuleScript a ProceduralModel's Generator points at, more than one
-- Team Create Studio may regenerate it and both outputs stay in its GeneratedFolders: every
-- generated part twice, same Name, CFrame and Size. ForceGeneration() leaves them; Generator =
-- nil, a yield, then the very same module again regenerates it once (proven live 12-05). Only
-- Generator is touched and always restored. Not a record job: it yields between models.
local Regen = {}

-- How many BaseParts the model's GeneratedFolder children hold, and whether two share Name,
-- CFrame and Size.
function Regen.scan(model: Instance): (boolean, number)
	local seen = {}
	local n = 0
	local doubled = false
	for _, folder in model:GetChildren() do
		if folder.ClassName ~= "GeneratedFolder" then
			continue
		end
		for _, d in folder:GetDescendants() do
			if d:IsA("BasePart") then
				local p: any = d
				local key = p.ClassName .. "|" .. p.Name .. "|" .. tostring(p.CFrame) .. "|" .. tostring(p.Size)
				n += 1
				if seen[key] then
					doubled = true
				end
				seen[key] = true
			end
		end
	end
	return doubled, n
end

-- Every ProceduralModel in the place whose generated parts are doubled, a service per step
-- (one a plugin can't read is passed over).
function Regen.find(): { Instance }
	local out = {}
	for _, svc in game:GetChildren() do
		pcall(function()
			for _, i in svc:GetDescendants() do
				if i:IsA("ProceduralModel") then
					local okScan, doubled = pcall(Regen.scan, i)
					if okScan and doubled then
						table.insert(out, i)
					end
				end
			end
		end)
		task.wait()
	end
	return out
end

-- The regen job: re-points each doubled model's Generator (one model per step, each in its own
-- short ChangeHistory recording), then waits spec.settle seconds, the whole of it (another
-- Studio's regeneration arriving late is what doubles them), and looks again: still doubled, or
-- empty (nothing generated). The restore is a compare-and-swap: if someone set Generator during
-- the yield, or the module went away, gate leaves the model (skipped, with why). Never while
-- Studio plays (Stop would throw the change away). `keepGoing` false stops before the next
-- model (never between the nil and the restore).
function Regen.run(spec: any, keepGoing: (() -> boolean)?): { [string]: any }
	local settle = math.clamp(tonumber(type(spec) == "table" and spec.settle) or 5, 0, 15)
	local result: { [string]: any } = { doubled = 0, repaired = {}, stillDoubled = {}, skipped = {}, empty = {} }
	if RunService:IsRunning() then
		result.error = "Studio is playing a test; stop it, then land again (or re-point the doubled models by hand)"
		return result
	end
	local found = Regen.find()
	result.doubled = #found
	if #found == 0 then
		return result
	end
	local touched = {}
	for _, m in found do
		local path = m:GetFullName()
		if keepGoing and not keepGoing() then
			table.insert(result.skipped, path .. " (Gate was turned off)")
			continue
		end
		if RunService:IsRunning() then
			table.insert(result.skipped, path .. " (Studio started playing)")
			continue
		end
		local pm: any = m
		local gen = pm.Generator
		if not gen then
			table.insert(result.skipped, path .. " (no Generator)")
			continue
		end
		local why: string? = nil
		recorded("Gate regen", function()
			local okNil, e = pcall(function()
				pm.Generator = nil
			end)
			if not okNil then
				why = tostring(e)
				return
			end
			task.wait()
			if pm.Generator ~= nil or gen.Parent == nil or m.Parent == nil then
				why = "its Generator changed meanwhile, left as it is"
				return
			end
			local okBack, e2 = pcall(function()
				pm.Generator = gen
			end)
			if not okBack then
				why = "couldn't set its Generator back: " .. tostring(e2)
			end
		end)
		if why then
			table.insert(result.skipped, path .. " (" .. why .. ")")
		else
			table.insert(touched, m)
		end
		task.wait()
	end
	if #touched == 0 then
		return result
	end
	local t0 = os.clock()
	while os.clock() - t0 < settle do
		task.wait(math.min(0.5, settle - (os.clock() - t0)))
	end
	for _, m in touched do
		if m.Parent == nil then
			continue
		end
		local ok, d, n = pcall(Regen.scan, m)
		local list = if not ok or d then result.stillDoubled elseif n == 0 then result.empty else result.repaired
		table.insert(list, m:GetFullName())
	end
	return result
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
		-- Only ever in a test place, or in an agent's copy when the op names it (serve sends
		-- that for `gate test --copy` from the copy's own worktree): never in a real place.
		local args = v.test
		if not (IS_COPY and CopyTest.mine(args, COPY_ID)) then
			warn("[Gate] ignored a gate test request: this isn't a gate test place, nor the copy it names")
			return nil, nil
		end
		if args.copy and playingNow() then
			request("POST", "test/result", { id = args.id, nonce = args.nonce, result = { error = "the copy is playing; stop that first" }, via = "edit" })
			return nil, nil
		end
		args.startedMs = DateTime.now().UnixTimestampMillis
		task.spawn(function()
			say("gate test: running Jest in run mode")
			local okRun, res = pcall(function()
				return StudioTestService:ExecuteRunModeAsync({ gate = args })
			end)
			local result
			if not okRun then
				result = { error = "Studio didn't start run mode (ExecuteRunModeAsync failed: " .. tostring(res) .. ")", notStarted = true }
			elseif type(res) == "table" and type(res.gateResult) == "table" then
				-- run mode's own result, or why it never started (CopyTest.giveUp): it has no id or
				-- nonce to post that itself
				result = res.gateResult
			else
				-- serve waits for this: in a copy, that it is back in edit mode; in a test place, that
				-- nothing will come (run mode's post, when there was one, went first)
				result = { error = "run mode ended without a result" }
			end
			request("POST", "test/result", { id = args.id, nonce = args.nonce, result = result, via = "edit" })
		end)
		return nil, nil
	end
	if type(v) == "table" and type(v.job) == "number" and type(v.world) == "table" then
		return v.job, runWorld(forSession, v.job, v.world)
	end
	if type(v) == "table" and type(v.job) == "number" and type(v.regen) == "table" then
		local result: { [string]: any }
		if IS_COPY then
			result = { doubled = 0, repaired = {}, stillDoubled = {}, skipped = {}, empty = {}, error = "a copy gets no regen job" }
		else
			local okRun, r = pcall(Regen.run, v.regen, function()
				return running and generation == myGeneration and session == forSession
			end)
			result = if okRun then r else { doubled = 0, repaired = {}, stillDoubled = {}, skipped = {}, empty = {}, error = "error: " .. tostring(r) }
		end
		if result.doubled > 0 or result.error then
			say(string.format("regen %d: %d doubled ProceduralModel(s), %d regenerated", v.job, result.doubled, #result.repaired), true)
		end
		return v.job, { result }, true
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
		return v.job, recorded("Gate land record", function()
			return applyRecord(v.ops)
		end), true
	end
	local results = {}
	local applied, failed = 0, 0
	local stopped = false
	-- play guard (feature playGuard): checked once, before the first op
	if IS_COPY and playingNow() == true then
		for i in v.ops do
			results[i] = { ok = false, reason = PLAY_REFUSAL }
		end
		say(string.format("push %d refused: the copy is playing", v.job), true)
		return v.job, results, true
	end
	Models.session, Models.job = forSession, v.job
	recorded("Gate push", function()
		for i, op in v.ops do
			if not stopped and not (running and generation == myGeneration and session == forSession) then
				stopped = true
			end
			if stopped then
				failed += 1
				results[i] = { ok = false, reason = "Gate was turned off" }
				continue
			end
			local okOp, why, existed, extra = pcall(applyOp, op)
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
				-- a model op's result carries the stamp's fp, or a warning that it has none
				results[i] = { ok = true, fp = extra and extra.fp, warning = extra and extra.warning }
			end
			if i % PER_FRAME == 0 then
				task.wait()
			end
		end
	end)
	say(string.format("push %d: %d applied%s", v.job, applied, if failed > 0 then ", " .. failed .. " not applied" else ""), true)
	return v.job, results
end

local toolbar = plugin:CreateToolbar("Gate")
local button = toolbar:CreateButton(
	"Gate",
	if IS_COPY then "Connect this place to gate serve (mirror + push)" else "Gate panel",
	""
)
button.ClickableWhenViewportHidden = true

local connections: { RBXScriptConnection } = {}

local function start()
	if running then
		return
	end
	running = true
	generation += 1
	local my = generation
	if not Panel.widget then
		button:SetActive(true)
	end
	for _, svc in rootList do
		scanRoot(svc)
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
	if not Panel.widget then
		button:SetActive(false)
	end
	for _, c in connections do
		c:Disconnect()
	end
	table.clear(connections)
	table.clear(tracked)
	table.clear(folders)
	WorldMirror.set(nil)
end

-- Gate on or off for this place (remembered).
local function setOn(on: boolean)
	if not on then
		stop()
		plugin:SetSetting(SETTING, false)
		say("off for this place")
	else
		plugin:SetSetting(SETTING, true)
		start()
	end
end

button.Click:Connect(function()
	if Panel.widget then
		Panel.widget.Enabled = not Panel.widget.Enabled
	else
		setOn(not running)
	end
end)

plugin.Unloading:Connect(function()
	Panel.unloading = true
	stop()
end)

-- The Gate panel ---------------------------------------------------------------------------------
-- A dock widget for the person at the real place. Reads only: serve's status and events (while
-- open and on), the place's own landed record and Players. Writes nothing to the place.

local function makePanel()
	local Players = game:GetService("Players")
	local studio = settings().Studio
	local info = DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Right, false, false, 320, 420, 240, 200)
	local widget = plugin:CreateDockWidgetPluginGui("GatePanel", info)
	widget.Title = "Gate"
	widget.Name = "GatePanel"
	widget.ZIndexBehavior = Enum.ZIndexBehavior.Sibling

	-- Colours come from Studio's theme, and are painted again when it changes.
	local FALLBACK = {
		MainBackground = Color3.fromRGB(46, 46, 46),
		DiffTextAddition = Color3.fromRGB(92, 184, 92),
		WarningText = Color3.fromRGB(255, 196, 0),
		ErrorText = Color3.fromRGB(255, 68, 68),
	}
	local function color(name: string, modifier: string?): Color3
		local ok, c = pcall(function()
			local mod = if modifier
				then (Enum.StudioStyleGuideModifier :: any)[modifier]
				else Enum.StudioStyleGuideModifier.Default
			return studio.Theme:GetColor((Enum.StudioStyleGuideColor :: any)[name], mod)
		end)
		if ok and typeof(c) == "Color3" then
			return c
		end
		return FALLBACK[name] or Color3.fromRGB(204, 204, 204)
	end
	-- Strong keys: whatever is destroyed leaves through `drop`.
	local painted: { [Instance]: { [string]: { any } } } = {}
	local function paint(inst: Instance, prop: string, name: string, modifier: string?)
		local props = painted[inst]
		if not props then
			props = {}
			painted[inst] = props
		end
		props[prop] = { name, modifier }
		(inst :: any)[prop] = color(name, modifier)
	end
	local function repaint()
		for inst, props in painted do
			for prop, p in props do
				pcall(function()
					(inst :: any)[prop] = color(p[1], p[2])
				end)
			end
		end
	end

	local function drop(inst: Instance)
		painted[inst] = nil
		for _, d in inst:GetDescendants() do
			painted[d] = nil
		end
		inst:Destroy()
	end

	local function new(class: string, props: { [string]: any }, parent: Instance?): any
		local i = Instance.new(class)
		for k, v in props do
			(i :: any)[k] = v
		end
		if parent then
			i.Parent = parent
		end
		return i
	end
	local function text(parent: Instance, props: { [string]: any }?, colorName: string?): any
		local l = new("TextLabel", {
			BackgroundTransparency = 1,
			Size = UDim2.new(1, 0, 0, 0),
			AutomaticSize = Enum.AutomaticSize.Y,
			Font = Enum.Font.SourceSans,
			TextSize = 14,
			TextXAlignment = Enum.TextXAlignment.Left,
			TextYAlignment = Enum.TextYAlignment.Top,
			TextWrapped = true,
			Text = "",
		})
		for k, v in props or {} do
			(l :: any)[k] = v
		end
		paint(l, "TextColor3", colorName or "MainText")
		l.Parent = parent
		return l
	end
	local function vbox(parent: Instance, gap: number, order: number): any
		local f = new("Frame", {
			BackgroundTransparency = 1,
			Size = UDim2.new(1, 0, 0, 0),
			AutomaticSize = Enum.AutomaticSize.Y,
			LayoutOrder = order,
		}, parent)
		new("UIListLayout", { SortOrder = Enum.SortOrder.LayoutOrder, Padding = UDim.new(0, gap) }, f)
		return f
	end
	local function pad(parent: Instance, px: number)
		new("UIPadding", {
			PaddingLeft = UDim.new(0, px),
			PaddingRight = UDim.new(0, px),
			PaddingTop = UDim.new(0, px),
			PaddingBottom = UDim.new(0, px),
		}, parent)
	end
	local function smallButton(parent: Instance, label: string, props: { [string]: any }): any
		local b = new("TextButton", {
			Text = label,
			Font = Enum.Font.SourceSans,
			TextSize = 13,
			BorderSizePixel = 0,
			AutoButtonColor = true,
		}, nil)
		for k, v in props do
			(b :: any)[k] = v
		end
		new("UICorner", { CornerRadius = UDim.new(0, 3) }, b)
		local stroke = new("UIStroke", { ApplyStrokeMode = Enum.ApplyStrokeMode.Border, Thickness = 1 }, b)
		paint(stroke, "Color", "ButtonBorder")
		paint(b, "BackgroundColor3", "Button")
		paint(b, "TextColor3", "ButtonText")
		b.Parent = parent
		return b
	end

	local bg = new("Frame", { Size = UDim2.fromScale(1, 1), BorderSizePixel = 0 }, widget)
	paint(bg, "BackgroundColor3", "MainBackground")
	local body = new("ScrollingFrame", {
		Size = UDim2.fromScale(1, 1),
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		CanvasSize = UDim2.new(),
		AutomaticCanvasSize = Enum.AutomaticSize.Y,
		ScrollBarThickness = 6,
		ScrollingDirection = Enum.ScrollingDirection.Y,
		VerticalScrollBarInset = Enum.ScrollBarInset.ScrollBar,
	}, bg)
	paint(body, "ScrollBarImageColor3", "ScrollBar")
	pad(body, 8)
	local bodyList = new("UIListLayout", { SortOrder = Enum.SortOrder.LayoutOrder, Padding = UDim.new(0, 12) }, body)
	-- The log fills what the sections leave (they take at most 55% and scroll past that), so
	-- its newest lines are always in view.
	local logArea = new("Frame", { BackgroundTransparency = 1, BorderSizePixel = 0 }, bg)
	new("UIPadding", {
		PaddingLeft = UDim.new(0, 8),
		PaddingRight = UDim.new(0, 8),
		PaddingBottom = UDim.new(0, 8),
	}, logArea)
	local function fit()
		local h = bg.AbsoluteSize.Y
		local top = math.min(bodyList.AbsoluteContentSize.Y + 16, math.floor(h * 0.55))
		body.Size = UDim2.new(1, 0, 0, top)
		logArea.Position = UDim2.fromOffset(0, top)
		logArea.Size = UDim2.new(1, 0, 1, -top)
	end
	bg:GetPropertyChangedSignal("AbsoluteSize"):Connect(fit)
	bodyList:GetPropertyChangedSignal("AbsoluteContentSize"):Connect(fit)

	-- Header: state, version, the on/off switch, and the current problem.
	local header = vbox(body, 2, 1)
	local top = new("Frame", { BackgroundTransparency = 1, Size = UDim2.new(1, 0, 0, 24), LayoutOrder = 1 }, header)
	local dot = new("Frame", { Size = UDim2.fromOffset(10, 10), Position = UDim2.new(0, 0, 0.5, -5), BorderSizePixel = 0 }, top)
	new("UICorner", { CornerRadius = UDim.new(1, 0) }, dot)
	local stateLabel = text(top, {
		Font = Enum.Font.SourceSansBold,
		TextSize = 17,
		Position = UDim2.fromOffset(17, 0),
		Size = UDim2.new(1, -77, 1, 0),
		AutomaticSize = Enum.AutomaticSize.None,
		TextYAlignment = Enum.TextYAlignment.Center,
		TextWrapped = false,
		TextTruncate = Enum.TextTruncate.AtEnd,
	})
	local switch = smallButton(top, "", {
		Size = UDim2.fromOffset(52, 22),
		Position = UDim2.new(1, -52, 0.5, -11),
		Font = Enum.Font.SourceSansBold,
		TextSize = 14,
	})
	local sub = text(header, { LayoutOrder = 2, TextSize = 13 }, "DimmedText")
	local problemLine = text(header, { LayoutOrder = 3, Visible = false }, "ErrorText")

	-- Sections: a title (with a count or a button at its right) over rows.
	local function section(title: string, order: number, parent: Instance?): (any, any, any, any)
		local f = vbox(parent or body, 4, order)
		local head = new("Frame", { BackgroundTransparency = 1, Size = UDim2.new(1, 0, 0, 18), LayoutOrder = 1 }, f)
		local t = text(head, {
			Font = Enum.Font.SourceSansBold,
			TextSize = 14,
			Text = title,
			Size = UDim2.new(1, -60, 1, -2),
			AutomaticSize = Enum.AutomaticSize.None,
			TextYAlignment = Enum.TextYAlignment.Center,
			TextWrapped = false,
		}, "DimmedText")
		local rule = new("Frame", { Size = UDim2.new(1, 0, 0, 1), Position = UDim2.new(0, 0, 1, -1), BorderSizePixel = 0 }, head)
		paint(rule, "BackgroundColor3", "Border")
		local content = vbox(f, 2, 2)
		return f, t, content, head
	end
	-- Rows {key, value, colour?}; key "" makes a full-width line. Rebuilt only when they change.
	local sigs: { [Instance]: string } = {}
	local function setRows(content: Instance, rows: { { any } })
		local parts = {}
		for _, r in rows do
			table.insert(parts, tostring(r[1]) .. "\1" .. tostring(r[2]) .. "\1" .. tostring(r[3]))
		end
		local sig = table.concat(parts, "\2")
		if sigs[content] == sig then
			return
		end
		sigs[content] = sig
		for _, c in content:GetChildren() do
			if c:IsA("GuiObject") then
				drop(c)
			end
		end
		for i, r in rows do
			local row = new("Frame", {
				BackgroundTransparency = 1,
				Size = UDim2.new(1, 0, 0, 0),
				AutomaticSize = Enum.AutomaticSize.Y,
				LayoutOrder = i,
			}, content)
			if r[1] == "" then
				text(row, { Text = tostring(r[2]) }, r[3] or "MainText")
			else
				text(row, {
					Text = tostring(r[1]),
					Size = UDim2.new(0, 92, 0, 0),
					TextWrapped = false,
					TextTruncate = Enum.TextTruncate.AtEnd,
				}, "DimmedText")
				text(row, { Text = tostring(r[2]), Position = UDim2.fromOffset(96, 0), Size = UDim2.new(1, -96, 0, 0) }, r[3] or "MainText")
			end
		end
	end

	local placeSection, _, placeRows = section("Place", 2)
	local landedSection, _, landedRows = section("Landed", 3)
	local peopleSection, peopleTitle, peopleRows = section("People here", 4)
	local agentsSection, agentsTitle, agentsRows = section("Agents on this PC", 5)
	local logSection, _, logContent, logHead = section("Log", 1, logArea)
	logSection.AutomaticSize = Enum.AutomaticSize.None
	logSection.Size = UDim2.fromScale(1, 1)
	logContent.AutomaticSize = Enum.AutomaticSize.None
	logContent.Size = UDim2.new(1, 0, 1, -22)
	fit()

	-- Log: newest at the bottom; follows new lines unless scrolled up.
	local clear = smallButton(logHead, "Clear", { Size = UDim2.fromOffset(44, 16), Position = UDim2.new(1, -44, 0, 0) })
	local logFrame = new("ScrollingFrame", {
		Size = UDim2.fromScale(1, 1),
		BorderSizePixel = 0,
		CanvasSize = UDim2.new(),
		AutomaticCanvasSize = Enum.AutomaticSize.Y,
		ScrollBarThickness = 6,
		ScrollingDirection = Enum.ScrollingDirection.Y,
		VerticalScrollBarInset = Enum.ScrollBarInset.ScrollBar,
	}, logContent)
	paint(logFrame, "BackgroundColor3", "InputFieldBackground")
	paint(logFrame, "ScrollBarImageColor3", "ScrollBar")
	pad(logFrame, 4)
	new("UIListLayout", { SortOrder = Enum.SortOrder.LayoutOrder, Padding = UDim.new(0, 1) }, logFrame)
	local logLabels: { Instance } = {}
	local logOrder = 0
	local stick = true
	local function bottom(): number
		return math.max(0, logFrame.AbsoluteCanvasSize.Y - logFrame.AbsoluteWindowSize.Y)
	end
	local function addLine(e: { [string]: any })
		logOrder += 1
		local stamp = os.date("%H:%M:%S", math.floor(tonumber(e.at) or os.time()))
		local l = text(logFrame, {
			Font = Enum.Font.Code,
			TextSize = 12,
			LayoutOrder = logOrder,
			Text = tostring(stamp) .. "  " .. tostring(e.text),
		}, if e.level == "warn" then "WarningText" else "MainText")
		table.insert(logLabels, l)
		while #logLabels > LOG_KEEP do
			drop(table.remove(logLabels, 1) :: Instance)
		end
	end
	logFrame:GetPropertyChangedSignal("CanvasPosition"):Connect(function()
		stick = logFrame.CanvasPosition.Y >= bottom() - 4
	end)
	logFrame:GetPropertyChangedSignal("AbsoluteCanvasSize"):Connect(function()
		if stick then
			logFrame.CanvasPosition = Vector2.new(0, bottom())
		end
	end)
	local function clearLabels()
		for _, l in logLabels do
			drop(l)
		end
		table.clear(logLabels)
		stick = true
	end
	clear.Activated:Connect(function()
		clearLabels()
		table.clear(Panel.lines)
	end)

	-- What the panel knows ------------------------------------------------------------------
	local status: any = nil
	local serveDown = false
	local nextSeq = 0
	local serveId: any = nil
	local dirty = true
	local me = 0
	pcall(function()
		me = StudioService:GetUserId()
	end)
	local names: { [number]: string | false } = {}
	local function nameOf(userId: number): string?
		local n = names[userId]
		if n == nil then
			names[userId] = false
			task.spawn(function()
				local ok, got = pcall(Players.GetNameFromUserIdAsync, Players, userId)
				names[userId] = if ok and type(got) == "string" then got else "user " .. userId
				dirty = true
			end)
			return nil
		end
		return if n then n else nil
	end
	local function nowUnix(): number
		return DateTime.now().UnixTimestampMillis / 1000
	end
	local function ago(secs: number): string
		secs = math.max(0, math.floor(secs))
		if secs < 5 then
			return "just now"
		elseif secs < 60 then
			return secs .. "s ago"
		elseif secs < 3600 then
			return math.floor(secs / 60) .. "m ago"
		elseif secs < 86400 then
			return math.floor(secs / 3600) .. "h ago"
		end
		return math.floor(secs / 86400) .. "d ago"
	end
	local function short(path: any): string
		if type(path) ~= "string" then
			return ""
		end
		local parts = string.split(string.gsub(path, "\\", "/"), "/")
		if #parts >= 2 then
			return parts[#parts - 1] .. "/" .. parts[#parts]
		end
		return path
	end
	local function decode(textValue: string?): any
		if not textValue then
			return nil
		end
		local ok, v = pcall(HttpService.JSONDecode, HttpService, textValue)
		return if ok and type(v) == "table" then v else nil
	end
	-- A push report in one line, and whether it needs a look.
	local function pushLine(p: any): (string, boolean)
		local failed = if type(p.failed) == "table" then #p.failed else 0
		local refused = if type(p.refused) == "table" then #p.refused else 0
		local line = "#" .. tostring(p.job) .. " " .. tostring(p.state)
		if p.state == "done" then
			line ..= ", " .. tostring(p.applied or 0) .. " changed"
		end
		if failed > 0 then
			line ..= ", " .. failed .. " not applied"
		end
		if refused > 0 then
			line ..= ", " .. refused .. " refused"
		end
		local at = tonumber(p.finishedAt) or tonumber(p.queuedAt)
		if at then
			line ..= ", " .. ago(nowUnix() - at)
		end
		return line, failed > 0 or refused > 0 or p.state == "failed"
	end

	local function fetchEvents(): boolean
		-- an older serve has no event log (404): it just shows none
		local okE, _, e = request("GET", "events?since=" .. nextSeq)
		if not (okE and type(e) == "table" and type(e.events) == "table") then
			Panel.serveEvents = false
			return true
		end
		if e.serve ~= nil and e.serve ~= serveId then
			local restarted = serveId ~= nil
			serveId = e.serve
			if restarted and nextSeq ~= 0 then
				-- a new serve: our `since` was the old one's, ask it from the start
				nextSeq = 0
				return false
			end
		end
		local first = nextSeq == 0
		Panel.serveEvents = true
		if first then
			Panel.onLine = nil -- one rebuild below, not a label per event
			Panel.merging = true
		end
		for _, ev in e.events do
			if type(ev) == "table" and type(ev.text) == "string" then
				Panel.log(if ev.level == "warn" then "warn" else "info", ev.text, tonumber(ev.at))
			end
		end
		if type(e.next) == "number" then
			nextSeq = e.next
		end
		if first then
			-- serve's history came after this plugin's newer lines: put the log in time order,
			-- without this plugin's lines that serve logged too
			local kept = {}
			for _, entry in Panel.lines do
				if not entry.dup then
					table.insert(kept, entry)
				end
			end
			table.sort(kept, function(a, b)
				if a.at ~= b.at then
					return a.at < b.at
				end
				return a.n < b.n
			end)
			while #kept > LOG_KEEP do
				table.remove(kept, 1)
			end
			Panel.lines = kept
			Panel.merging = false
			clearLabels()
			for _, entry in kept do
				addLine(entry)
			end
			Panel.onLine = addLine
		end
		return true
	end
	local function pollOnce()
		local ok, code, v = request("GET", "status")
		if ok and type(v) == "table" then
			status = v
			serveDown = false
			if not fetchEvents() then
				fetchEvents()
			end
		else
			status = nil
			serveDown = code == 0
		end
	end
	-- One at a time (the loop and a reopen can both ask); never throws.
	local polling = false
	local function poll()
		if polling then
			return
		end
		polling = true
		pcall(pollOnce)
		Panel.merging = false
		Panel.onLine = addLine
		polling = false
		dirty = true
	end

	-- Drawing --------------------------------------------------------------------------------
	local function refresh()
		dirty = false
		if not running then
			-- what serve said before going off is stale; the place's own record and Players stay
			status = nil
			serveDown = false
		end
		-- header
		local word, tone
		local live = session ~= nil and not lastProblem
		-- serve unreachable and no live session: the state word says it, once
		local noServe = running and serveDown and not live
		if not running then
			word, tone = "Off", "DimmedText"
		elseif live then
			word, tone = "Connected", "DiffTextAddition"
		elseif noServe then
			word, tone = "Not running", "DimmedText"
		elseif lastProblem then
			word, tone = "Problem", "ErrorText"
		else
			word, tone = "Connecting", "WarningText"
		end
		stateLabel.Text = word
		paint(dot, "BackgroundColor3", tone)
		switch.Text = if running then "On" else "Off"
		paint(switch, "BackgroundColor3", if running then "MainButton" else "Button")
		paint(switch, "TextColor3", if running then "BrightText" else "ButtonText")
		local subParts = {}
		if noServe then
			table.insert(subParts, "no gate serve")
		elseif running and status then
			local v = "gate " .. tostring(status.gate) .. ", protocol " .. tostring(status.protocol)
			if status.protocol ~= PROTOCOL then
				v ..= " (plugin " .. PROTOCOL .. ")"
			end
			table.insert(subParts, v)
		end
		table.insert(subParts, game.Name)
		sub.Text = table.concat(subParts, "  |  ")
		-- with serve down the state word already says it
		problemLine.Visible = running and lastProblem ~= nil and not noServe
		problemLine.Text = lastProblem or ""

		-- place: serve's view of this place (or, in a test copy, of the copy)
		local entry: any = nil
		if status then
			if IS_COPY then
				for _, c in status.copies or {} do
					if c.id == COPY_ID then
						entry = if type(c.session) == "table" then c.session else {}
						entry.push = c.push
						entry.project = c.project
					end
				end
			else
				for _, p in status.places or {} do
					if p.placeId == game.PlaceId then
						entry = p
					end
				end
			end
		end
		local rows = {}
		local count = 0
		for _ in tracked do
			count += 1
		end
		table.insert(rows, { "Scripts", if entry and entry.scripts then entry.scripts else count })
		if entry and not IS_COPY then
			local commits = tostring(entry.commits or 0)
			if type(entry.lastCommit) == "string" then
				commits ..= ", last " .. string.sub(entry.lastCommit, 1, 7)
			end
			table.insert(rows, { "Mirror", commits })
		end
		if entry and type(entry.push) == "table" then
			local line, bad = pushLine(entry.push)
			table.insert(rows, { "Last push", line, if bad then "WarningText" else nil })
		end
		if entry and entry.project then
			table.insert(rows, { "Project", short(entry.project) })
		end
		if entry and type(entry.lastError) == "string" then
			table.insert(rows, { "Mirror error", entry.lastError, "ErrorText" })
		end
		if status and type(status.lastError) == "string" and not (entry and entry.lastError == status.lastError) then
			table.insert(rows, { "Serve error", status.lastError, "ErrorText" })
		end
		placeSection.Visible = running
		setRows(placeRows, rows)

		-- landed: the place's own record
		rows = {}
		local now = serverNow()
		local repos = {}
		for name in ServerStorage:GetAttributes() do
			local repo = string.match(name, "^GateLanded_(.+)$")
			if repo and isRecordAttr(name) then
				table.insert(repos, repo)
			end
		end
		table.sort(repos)
		for _, repo in repos do
			local r = decode(attrText("GateLanded_" .. repo))
			if #repos > 1 then
				table.insert(rows, { "Repo", repo })
			end
			if r then
				local what = string.sub(tostring(r.sha or "?"), 1, 7)
				if type(r.branch) == "string" then
					what ..= " " .. r.branch
				end
				if type(r.at) == "number" then
					what ..= ", " .. ago(now - r.at)
				end
				table.insert(rows, { "Landed", what })
				local by = type(r.by) == "table" and r.by or {}
				local who = if type(by.userId) == "number" and by.userId ~= 0 then nameOf(by.userId) or "..." else nil
				if type(by.machine) == "string" then
					who = (if who then who .. " on " else "") .. by.machine
				end
				if who then
					table.insert(rows, { "By", who })
				end
				if type(r.project) == "string" then
					table.insert(rows, { "Project", r.project })
				end
			else
				table.insert(rows, { "Landed", "unreadable record", "WarningText" })
			end
			local lease = decode(attrText("GateLandLease_" .. repo))
			if lease and type(lease["until"]) == "number" and lease["until"] > now then
				table.insert(rows, { "Landing now", tostring(lease.holder or lease.landId or "?"), "WarningText" })
			end
		end
		local minGate = attrText(MIN_GATE)
		if minGate then
			table.insert(rows, { "Min gate", minGate })
		end
		landedSection.Visible = #rows > 0
		setRows(landedRows, rows)

		-- people in the place (Team Create collaborators are Players in edit)
		rows = {}
		local people = Players:GetPlayers()
		for _, p in people do
			local n = if p.DisplayName ~= "" and p.DisplayName ~= p.Name then p.DisplayName .. " (@" .. p.Name .. ")" else p.Name
			if p.UserId == me then
				n ..= "  (you)"
			end
			table.insert(rows, { "", n })
		end
		peopleTitle.Text = "People here  " .. #people
		peopleSection.Visible = #people > 0
		setRows(peopleRows, rows)

		-- agents: copy Studios serve holds on this PC
		rows = {}
		local agents = 0
		for _, c in (status and status.copies) or {} do
			-- only copies serve holds a Studio for (not resting or orphaned ones)
			if type(c) == "table" and (c.state == "booting" or c.state == "up" or c.state == "stuck") then
				agents += 1
				local parts = { tostring(c.state) }
				if c.playing == true then
					table.insert(parts, "playing")
				elseif type(c.lastActivity) == "string" then
					table.insert(parts, c.lastActivity)
				end
				if type(c.worktree) == "string" then
					local folders = string.split(string.gsub(c.worktree, "\\", "/"), "/")
					table.insert(parts, folders[#folders])
				end
				if type(c.session) == "table" and c.session.connected == false then
					table.insert(parts, "plugin quiet")
				end
				if type(c.push) == "table" then
					table.insert(parts, "push " .. (pushLine(c.push)))
				end
				local rowTone = if c.state == "stuck" then "WarningText" else nil
				table.insert(rows, { tostring(c.id), table.concat(parts, ", "), rowTone })
			end
		end
		agentsTitle.Text = "Agents on this PC  " .. agents
		agentsSection.Visible = agents > 0
		setRows(agentsRows, rows)
	end

	-- Wiring -----------------------------------------------------------------------------------
	switch.Activated:Connect(function()
		setOn(not running)
		refresh()
		if running then
			task.spawn(poll)
		end
	end)
	studio.ThemeChanged:Connect(function()
		repaint()
		dirty = true
	end)
	ServerStorage.AttributeChanged:Connect(function(name)
		if isRecordAttr(name) then
			dirty = true
		end
	end)
	Players.PlayerAdded:Connect(function()
		dirty = true
	end)
	Players.PlayerRemoving:Connect(function()
		task.defer(function()
			dirty = true
		end)
	end)
	widget:BindToClose(function()
		widget.Enabled = false
	end)
	widget:GetPropertyChangedSignal("Enabled"):Connect(function()
		button:SetActive(widget.Enabled)
		dirty = true
		if widget.Enabled and running then
			-- what it showed when last open is old: ask serve now, not at the next tick
			task.spawn(poll)
		end
	end)

	for _, e in Panel.lines do
		addLine(e)
	end
	Panel.onLine = addLine
	Panel.widget = widget
	button:SetActive(widget.Enabled)

	-- Serve, every 2 s while open and on, on its own task (never the push loop's).
	task.spawn(function()
		while not Panel.unloading do
			if widget.Enabled and running then
				poll()
			end
			task.wait(2)
		end
	end)
	-- Drawing: at once on changes, else every second (ages, the problem line) while open.
	task.spawn(function()
		local last = 0
		local lastErr = nil
		while not Panel.unloading do
			if widget.Enabled and (dirty or os.clock() - last >= 1) then
				last = os.clock()
				local ok, err = pcall(refresh)
				if not ok then
					if tostring(err) ~= lastErr then
						lastErr = tostring(err)
						warn("[Gate] panel: " .. lastErr)
					end
					task.wait(5)
				else
					lastErr = nil
				end
			end
			task.wait(0.2)
		end
	end)
end

-- Only in the real place (this is its edit DataModel: Play returned at the top). In a copy only
-- for tests (ServerStorage.GatePanelTest = true), never in a gate test place.
local function tryPanel()
	if Panel.widget then
		return
	end
	local ok, err = pcall(makePanel)
	if not ok then
		warn("[Gate] couldn't make the Gate panel: " .. tostring(err))
	end
end
if not IS_COPY then
	tryPanel()
elseif not string.match(COPY_ID, "^test%-") then
	local function panelTest()
		if ServerStorage:GetAttribute("GatePanelTest") == true and not Panel.widget then
			tryPanel()
			if Panel.widget then
				Panel.widget.Enabled = true
			end
		end
	end
	ServerStorage:GetAttributeChangedSignal("GatePanelTest"):Connect(panelTest)
	panelTest()
end

if plugin:GetSetting(SETTING) ~= false then
	start()
end

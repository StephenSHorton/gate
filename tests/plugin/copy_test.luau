-- Runs after the plugin (see prelude.luau): gate test --copy. A fake ExecuteRunModeAsync plays
-- Studio: the run-mode DataModel is a clone of the edit one, gone when the test ends. Checks
-- who may run tests, what run mode holds, and that the edit DataModel stays as it was.

local FILES = {
	{ path = { "ReplicatedStorage", "TS", "a" }, source = "return 'built'" }, -- the copy holds an older text
	{ path = { "ReplicatedStorage", "TS", "a.spec" }, source = "return 'spec'" }, -- the copy has none
	{ path = { "ReplicatedStorage", "TS", "jest.config" }, source = "return {}" },
	{ path = { "ReplicatedStorage", "TS", "was_folder" }, source = "return 'mod'" },
	{ path = { "ReplicatedStorage", "TS", "split", "part" }, source = "return 'part'" }, -- split.luau became split/
	{ path = { "ReplicatedStorage", "TS", "big" }, source = "big new " .. string.rep("x", 200000) },
	{ path = { "ReplicatedStorage", "TS", "bigger" }, source = "big made " .. string.rep("y", 200000) }, -- the copy has none
	{ path = { "ReplicatedStorage", "inc", "RuntimeLib" }, source = "patched" },
	{ path = { "ReplicatedStorage", "inc", "node_modules", "@rbxts", "jest", "src" }, source = "jest" },
}
local RS = game:GetService("ReplicatedStorage")
local ts = make("Folder", "TS", RS)
make("ModuleScript", "a", ts, { Source = "return 'old'" })
make("ModuleScript", "gone.spec", ts, { Source = "a spec the project no longer has" })
make("ModuleScript", "kept", ts, { Source = "not in the project, not a spec" })
make("ModuleScript", "big", ts, { Source = "old big" })
-- modules gate delivered (stamped) that the build no longer has, pushed or not
local function delivered(name, parent, source)
	local m = make("ModuleScript", name, parent, { Source = source })
	m:SetAttribute("GateHash", "h")
	return m
end
delivered("deleted", ts, "stale deleted")
delivered("also", ts, "only the copy's project has it")
delivered("inside", delivered("split", ts, "stale split"), "stale inside")
make("ModuleScript", "theirs", delivered("emptied", ts, "stale emptied"), { Source = "a person's, under it" })
delivered("elsewhere", RS, "stamped, outside the project's mounts")
make("ModuleScript", "child", make("Folder", "was_folder", ts), { Source = "c" })
make("ModuleScript", "RuntimeLib", make("Folder", "inc", RS), { Source = "original" })
game:GetService("ServerStorage"):SetAttribute("GateCopy", "a")

local http = game:GetService("HttpService")
local sts = game:GetService("StudioTestService")
local runs = game:GetService("RunService")
local RESULTS, FETCHED, OPS = {}, {}, {}
http._extra.RequestAsync = function(_, req)
	local path = string.match(req.Url, "/gate/(.*)$")
	if string.match(path, "^outbox") then
		return { Success = true, StatusCode = 200, Body = http:JSONEncode({ test = table.remove(OPS, 1) }) }
	elseif string.match(path, "^test/files") then
		table.insert(FETCHED, path)
		return { Success = true, StatusCode = 200, Body = http:JSONEncode({ files = FILES, also = { { "ReplicatedStorage", "TS", "also" } }, mounts = { { "ReplicatedStorage", "TS" }, { "ReplicatedStorage", "not", "there" } } }) }
	elseif path == "test/result" then
		table.insert(RESULTS, http:JSONDecode(req.Body))
		return { Success = true, StatusCode = 200, Body = '{"ok":true}' }
	elseif path == "test/started" then
		return { Success = true, StatusCode = 200, Body = '{"ok":true}' }
	end
	error("unexpected request " .. path)
end
-- as Studio: .Source takes less than 200000 characters, UpdateSourceAsync any number
ON_SET = function(_, k, v)
	if k == "Source" and #v >= 200000 then
		error("Unable to assign property Source. Provided string length (" .. #v .. ") is greater than or equal to max length (200000)")
	end
end
game:GetService("ScriptEditorService")._extra.UpdateSourceAsync = function(_, s, f)
	s._props.Source = f(s.Source)
end
task.spawn = function(f, ...)
	f(...)
end
local DELAYED = {}
task.delay = function(s, f, ...)
	table.insert(DELAYED, { s = s, f = f, args = { ... } })
end
rawset(http._extra, "UrlEncode", function(_, s)
	return s
end)

local SEEN, REQUIRED, RAN, ENDED = nil, nil, 0, nil
local LOADSTRING = loadstring
require = function(m)
	REQUIRED = m.Source
	return {
		runCLI = function(_, argv, projects)
			RAN += 1
			SEEN = { tree = SERIALIZE_TEXT(projects), runtime = RS:FindFirstChild("inc"):FindFirstChild("RuntimeLib").Source, argv = argv }
			local split = RS:FindFirstChild("TS"):FindFirstChild("split")
			SEEN.split, SEEN.elsewhere = split and split.ClassName, RS:FindFirstChild("elsewhere") ~= nil
			return {
				expect = function()
					return { results = { numPassedTests = 3, numFailedTests = 0, numPendingTests = 0, numTodoTests = 0, numTotalTests = 3, numTotalTestSuites = 1, numFailedTestSuites = 0, testResults = {} } }
				end,
			}
		end,
	}
end
local ARGS = nil
sts._extra.GetTestArgs = function()
	return ARGS
end
sts._extra.EndTest = function(_, v)
	ENDED = v
end
local STARTED = 0
sts._extra.ExecuteRunModeAsync = function(_, args)
	STARTED += 1
	ARGS, ENDED = args, nil
	-- the run-mode DataModel: clones in place of the edit instances
	local edit = RS:GetChildren()
	local clones = {}
	for _, c in edit do
		table.insert(clones, c:Clone())
	end
	for _, c in edit do
		c.Parent = nil
	end
	for _, c in clones do
		c.Parent = RS
	end
	PLAYING = true
	runs._extra.IsServer = function()
		return true
	end
	CopyTest.run("a")
	PLAYING = false
	for _, c in RS:GetChildren() do
		c.Parent = nil
	end
	for _, c in edit do
		c.Parent = RS
	end
	return ENDED
end

IS_COPY, COPY_ID, session = true, "a", "s"
local function op(copy)
	return { id = "run-1", nonce = "n", roots = { "ReplicatedStorage/TS" }, jestPath = "ReplicatedStorage/inc/node_modules/@rbxts/jest/src", timeoutSecs = 60, copy = copy }
end
local function ask(o)
	table.clear(RESULTS)
	table.clear(WARNINGS)
	table.insert(OPS, o)
	return takePush("s", 0)
end

-- 1. The guard: only the copy the op names, never another copy, never a real place.
do
	for _, o in { op(nil), op("b") } do
		ask(o)
		check(STARTED == 0 and #RESULTS == 0 and #WARNINGS == 1, "an op that doesn't name this copy is ignored")
	end
	IS_COPY = false
	ask(op("a"))
	IS_COPY = true
	check(STARTED == 0, "not a copy: ignored")
	rawset(game, "PlaceId", 5)
	ask(op("a"))
	check(STARTED == 0, "a published place carrying the marker: ignored")
	rawset(game, "PlaceId", 0)
	check(CopyTest.mine(op(nil), "test-1") and not CopyTest.mine(op("a"), "test-1"), "a test place takes its own op only")
	PLAYING = true
	ask(op("a"))
	PLAYING = false
	check(STARTED == 0 and #RESULTS == 1 and string.find(RESULTS[1].result.error, "playing", 1, true) ~= nil and RESULTS[1].via == "edit", "a playing copy starts nothing and says so")
end

-- 2. A run: run mode holds the test project, the edit DataModel is what it was.
do
	local before = SERIALIZE_TEXT({ RS })
	local job = ask(op("a"))
	check(job == nil and STARTED == 1 and RAN == 1, "the op starts one run, and is no job")
	check(FETCHED[1] == "test/files?id=run-1&nonce=n", "run mode asks for its own run's files " .. tostring(FETCHED[1]))
	check(REQUIRED == "jest" and SEEN ~= nil and SEEN.runtime == "patched", "Jest and the patched RuntimeLib are in run mode")
	local tree = SEEN.tree
	for _, want in { "return 'built'", "return 'spec'", "jest.config", "not in the project, not a spec", "return 'mod'", "return 'part'", "big new ", "big made ", "only the copy's project has it", "a person's, under it" } do
		check(string.find(tree, want, 1, true) ~= nil, "run mode holds " .. want)
	end
	for _, gone in { "return 'old'", "old big", "gone.spec", "stale " } do
		check(string.find(tree, gone, 1, true) == nil, "run mode doesn't hold " .. gone)
	end
	check(SEEN.split == "Folder" and SEEN.elsewhere, "a module that became a folder is one; outside the mounts nothing goes")
	check(string.find(tree, '"child"', 1, true) ~= nil, "a folder that became a module keeps its children")
	check(SERIALIZE_TEXT({ RS }) == before, "the edit DataModel is unchanged")
	check(#RESULTS == 2 and RESULTS[1].via == "run" and RESULTS[1].result.numPassed == 3 and RESULTS[2].via == "edit" and RESULTS[2].nonce == "n", "both sides report, run mode first")
end

-- 3. --timeout: run mode ends itself, once.
do
	local last = DELAYED[#DELAYED]
	check(last ~= nil and last.s == 60, "run mode's own deadline is --timeout")
	local realDelay = task.delay
	task.delay = function(_, f, ...)
		f(...)
	end
	ask(op("a"))
	task.delay = realDelay
	check(#RESULTS == 2 and RESULTS[1].result.timedOut == true and ENDED ~= nil, "a late run reports timedOut and ends the test, once " .. #RESULTS)
end

-- 4. A copy without loadstring: says how to get one, and Jest doesn't run.
do
	local ran = RAN
	table.clear(FETCHED)
	loadstring = function()
		error("loadstring() is not available")
	end
	ask(op("a"))
	loadstring = LOADSTRING
	check(RAN == ran and #FETCHED == 0 and string.find(RESULTS[1].result.error, "gate copy new --tests", 1, true) ~= nil, "loadstring off: the error names gate copy new --tests")
end

-- 5. A play session that isn't a gate test: no tests, however long it goes. Run mode whose state
-- and args come late (past 10 s and 5 s): the run still starts, its time is up, and it ends.
do
	local ran, realWait, realOs, t = RAN, task.wait, os, 0
	local onWait
	os = setmetatable({ clock = function()
		return t
	end }, { __index = os })
	task.wait = function(s)
		t += s or 0
		onWait()
		return s or 0
	end
	ARGS, PLAYING = nil, true
	onWait = function()
		if t > 600 then
			error("the play ended")
		end
	end
	local ok, err = pcall(CopyTest.run, "a")
	check(not ok and string.find(err, "the play ended", 1, true) ~= nil, "asks until the play ends " .. tostring(err))
	ARGS = { gate = op("b") }
	CopyTest.run("a")
	check(RAN == ran, "an ordinary play, or another copy's args, runs nothing")

	ARGS, PLAYING, ENDED, t = nil, false, nil, 0
	table.clear(RESULTS)
	onWait = function()
		PLAYING = t > 12
		if t > 30 then
			ARGS = { gate = op("a") }
			ARGS.gate.startedMs = -1000000 -- long ago (the fake clock says 0)
		end
		if t > 100 then
			error("never took the args")
		end
	end
	local realDelay, left = task.delay, nil
	task.delay = function(s, f, ...)
		left = s
		f(...)
	end
	local before = {}
	for _, c in RS:GetChildren() do
		before[c] = c:Clone()
	end
	ok, err = pcall(CopyTest.run, "a")
	for c, clone in before do -- this run wrote here: put the edit tree back
		c.Parent = nil
		clone.Parent = RS
	end
	task.delay = realDelay
	check(ok and left == 0 and ENDED ~= nil and RESULTS[1] ~= nil and RESULTS[1].result.timedOut == true, "a run that starts late ends run mode at once " .. tostring(err))
	ARGS, PLAYING, os, task.wait = nil, false, realOs, realWait
end

-- 6. A gate test place (plain gate test) runs as before: its own op, nothing fetched, no
-- deadline of its own (serve kills it); an op for a copy is ignored.
do
	COPY_ID = "test-1"
	local run = CopyTest.run
	CopyTest.run = function()
		run("test-1")
	end
	local started, ran, delayed = STARTED, RAN, #DELAYED
	table.clear(FETCHED)
	ask(op("test-1"))
	check(STARTED == started and #RESULTS == 0, "a test place ignores an op that names a copy")
	local before = SERIALIZE_TEXT({ RS })
	-- the push puts Jest there itself
	local inc = RS:FindFirstChild("inc")
	local jest = make("ModuleScript", "src", make("Folder", "jest", make("Folder", "@rbxts", make("Folder", "node_modules", inc))), { Source = "jest" })
	ask(op(nil))
	check(STARTED == started + 1 and RAN == ran + 1 and RESULTS[1].via == "run" and RESULTS[1].result.numPassed == 3, "plain gate test runs Jest once and reports")
	check(#FETCHED == 0 and #DELAYED == delayed and SEEN.runtime == "original", "it fetches and changes nothing")
	jest.Parent.Parent.Parent:Destroy()
	check(SERIALIZE_TEXT({ RS }) == before, "the place is as it was")
end

-- 7. A test place's run mode that won't start says so at once, through the edit side (run mode
-- has no id or nonce before its args); a late start on a starved Studio still runs; run mode that
-- begins tells serve; a Jest thread Studio ends without a result is still reported.
do
	local realWait, realSpawn, realRequest = task.wait, task.spawn, http._extra.RequestAsync
	local STARTS, startFails = {}, 0
	http._extra.RequestAsync = function(self, req)
		if string.match(req.Url, "/gate/test/started$") then
			table.insert(STARTS, http:JSONDecode(req.Body))
			if startFails > 0 then
				startFails -= 1
				return { Success = false, StatusCode = 503, Body = "busy" }
			end
			return { Success = true, StatusCode = 200, Body = '{"ok":true}' }
		end
		return realRequest(self, req)
	end
	-- the fake clock: real seconds passed; a starved Studio's frames take 5 s each
	local t, frame, onWait = 0, nil, function() end
	task.wait = function(s)
		local dt = frame or s or 0
		t += dt
		onWait()
		return dt
	end
	-- run mode as the scenario has it: running from `runningAt`, args from `argsAt` (nil: never)
	local runningAt, argsAt, throw = 0, 0, nil
	sts._extra.ExecuteRunModeAsync = function(_, args)
		if throw then
			error(throw)
		end
		STARTED += 1
		ARGS, ENDED, PLAYING, t = nil, nil, false, 0
		onWait = function()
			PLAYING = runningAt ~= nil and t >= runningAt
			if argsAt and t >= argsAt then
				ARGS = args -- {gate = op}, as takePush asked
			end
		end
		onWait()
		CopyTest.run("test-1")
		PLAYING, onWait = false, function() end
		return ENDED
	end
	local inc = RS:FindFirstChild("inc")
	local jest = make("ModuleScript", "src", make("Folder", "jest", make("Folder", "@rbxts", make("Folder", "node_modules", inc))), { Source = "jest" })

	-- starved: running after 300 s and args after 400 s of real time, far past the old 10 s + 5 s
	local ran = RAN
	frame, runningAt, argsAt = 5, 300, 400
	table.clear(STARTS)
	ask(op(nil))
	check(RAN == ran + 1 and RESULTS[1].via == "run" and RESULTS[1].result.numPassed == 3, "a slow start on a starved Studio still runs " .. tostring(RESULTS[1] and RESULTS[1].result.error))
	check(#STARTS == 1 and STARTS[1].id == "run-1" and STARTS[1].nonce == "n", "run mode tells serve it began, before the result")

	-- serve too busy to answer the first posts: run mode keeps telling it (a lost post would end
	-- a run that is going at serve's start limit), far past the old 5 tries, and Jest still runs
	ran = RAN
	frame, runningAt, argsAt, startFails = nil, 0, 0, 12
	table.clear(STARTS)
	ask(op(nil))
	check(RAN == ran + 1 and RESULTS[1].via == "run" and RESULTS[1].result.numPassed == 3, "Jest runs while the started post is retried")
	check(#STARTS == 13 and startFails == 0, "the started post is retried until serve answers: " .. #STARTS)

	-- never running: gives up after CopyTest.START counted seconds, and the edit side says so
	frame, runningAt, argsAt = nil, nil, nil
	table.clear(STARTS)
	ask(op(nil))
	check(RAN == ran + 1 and #STARTS == 0, "no run, no started")
	check(t >= CopyTest.START and t < CopyTest.START + 5, "it waits CopyTest.START seconds " .. t)
	check(#RESULTS == 1 and RESULTS[1].via == "edit" and RESULTS[1].nonce == "n" and RESULTS[1].result.notStarted == true, "the edit side posts notStarted")
	check(string.find(RESULTS[1].result.error, "never started: run mode wasn't running", 1, true) ~= nil, RESULTS[1].result.error)

	-- running, but no args: the same
	runningAt, argsAt = 0, nil
	ask(op(nil))
	check(#RESULTS == 1 and RESULTS[1].result.notStarted == true and string.find(RESULTS[1].result.error, "no test args", 1, true) ~= nil, "no args: notStarted " .. tostring(RESULTS[1] and RESULTS[1].result.error))

	-- ExecuteRunModeAsync fails: notStarted
	throw = "busy"
	ask(op(nil))
	throw = nil
	check(#RESULTS == 1 and RESULTS[1].via == "edit" and RESULTS[1].result.notStarted == true and string.find(RESULTS[1].result.error, "busy", 1, true) ~= nil, "a failed ExecuteRunModeAsync is notStarted")

	-- Studio ends the Jest thread without a result reaching the pcall: run mode still reports
	runningAt, argsAt = 0, 0
	local n = 0
	task.spawn = function(f, ...)
		if f == CopyTest.started then -- the started post runs beside Jest: not counted
			return realSpawn(f, ...)
		end
		n += 1
		if n == 2 then -- runGateTest's: ended before it finished
			local co = coroutine.create(function() end)
			coroutine.resume(co)
			return co
		end
		return realSpawn(f, ...)
	end
	ask(op(nil))
	task.spawn = realSpawn
	check(RAN == ran + 1 and #RESULTS == 2 and RESULTS[1].via == "run" and string.find(RESULTS[1].result.error, "ended without a result", 1, true) ~= nil and RESULTS[1].result.notStarted == nil, "a killed Jest thread is reported, as a failure to run " .. tostring(RESULTS[1] and RESULTS[1].result.error))
	check(ENDED ~= nil, "and run mode is ended")

	jest.Parent.Parent.Parent:Destroy()
	task.wait, http._extra.RequestAsync = realWait, realRequest
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

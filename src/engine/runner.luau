--!nocheck
-- gate test --tier engine: gate's own runner (MIT, like the rest of gate). r-engine runs it as
-- the harness of one batch job, given as text, so no file is written. It runs Jest over one
-- spec file in this job's own DataModel, the way the Gate plugin's runJest does in a test
-- Studio, and prints one result line that carries this run's nonce, then `@done`.
--
-- Context fields (from gate, `--context`): Root, Pattern, NamePattern (optional), JestPath,
-- Anchor, Patch, PatchedMark, JestConfig, Nonce. Context.ReadSource and Context.StandIn are
-- r-engine's own.

local HttpService = game:GetService("HttpService")
local ReplicatedStorage = game:GetService("ReplicatedStorage")

local MARK = "@@GATE-RESULT-"

local function findPath(p: string): Instance
	local parts = string.split(p, "/")
	local ok, at = pcall(game.GetService, game, parts[1])
	if not ok then
		at = game:FindFirstChild(parts[1])
	end
	for i = 2, #parts do
		at = at and at:FindFirstChild(parts[i])
	end
	if not at then
		error(p .. " isn't in r-engine's DataModel: check the test project file", 0)
	end
	return at
end

-- Jest's messages carry terminal colour codes.
local function cleanMessage(m: any): string
	local s = tostring(m)
	s = string.gsub(s, "\27%[[%d;]*[A-Za-z]", "")
	return s
end

local function run(Context): { [string]: any }
	if
		not pcall(function()
			(loadstring("return true") :: any)()
		end)
	then
		error("loadstring doesn't work in this r-engine run, and Jest needs it (gate passes --load-string)", 0)
	end
	-- roblox-ts#3011: each Jest sandbox runs RuntimeLib again, and its "multiple TS runtimes"
	-- check then fails every spec after the first. gate already checked the anchor is there.
	local include = ReplicatedStorage:FindFirstChild("rbxts_include")
	if include then
		for _, d in include:GetDescendants() do
			if d:IsA("ModuleScript") and d.Name == "RuntimeLib" then
				local src = Context.ReadSource(d)
				if not string.find(src, Context.PatchedMark, 1, true) then
					local a, b = string.find(src, Context.Anchor, 1, true)
					if a then
						Context.StandIn(d, string.sub(src, 1, a - 1) .. Context.Patch .. string.sub(src, b + 1))
					end
				end
			end
		end
	end
	local root = findPath(Context.Root)
	if not root:FindFirstChild("jest.config") then
		local cfg = Instance.new("ModuleScript")
		cfg.Name = "jest.config"
		Context.StandIn(cfg, Context.JestConfig)
		cfg.Parent = root
	end
	local Jest = (require :: any)(findPath(Context.JestPath))
	local argv: { [string]: any } = { ci = true, passWithNoTests = true, testPathPattern = { Context.Pattern } }
	if type(Context.NamePattern) == "string" then
		argv.testNamePattern = Context.NamePattern
	end
	local out = Jest.runCLI(script, argv, { root }):expect()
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

return function(Context)
	local ok, result = pcall(run, Context)
	if not ok then
		result = { error = cleanMessage(result) }
	end
	local okEncode, encoded = pcall(HttpService.JSONEncode, HttpService, result)
	if not okEncode then
		-- a result Jest filled with something JSON can't carry: still report
		encoded = HttpService:JSONEncode({ error = "couldn't encode the test result: " .. tostring(encoded) })
	end
	print(MARK .. tostring(Context.Nonce) .. "@@" .. encoded)
	print("@done")
end

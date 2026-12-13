-- How the viewer runs code (docs: ProceduralModel, "Execution process"). Chunk arguments:
-- compile (a script's function, `script` its first argument), quiet (counts a call that did
-- nothing), the mode and its instances.
local compile, quiet, mode, a, b, c = ...

local loaded = {}
function require(m)
	if typeof(m) ~= "Instance" or not m:IsA("ModuleScript") then
		error("require wants a ModuleScript in this tree (the viewer reads no files and no asset ids)", 2)
	end
	local hit = loaded[m]
	if hit == false then
		error("require loop at " .. m:GetFullName(), 2)
	end
	if hit then
		return hit[1]
	end
	loaded[m] = false
	local out = compile(m)(m)
	loaded[m] = { out }
	return out
end

-- Nothing waits: task.wait returns at once, delayed work runs after the code, at most 1000.
local later = {}
local function run(f, ...)
	local co = if type(f) == "thread" then f else coroutine.create(f)
	local ok, e = coroutine.resume(co, ...)
	if not ok then
		warn(tostring(e))
	end
	return co
end
local function queue(f, ...)
	if #later < 1000 then
		table.insert(later, table.pack(f, ...))
	else
		quiet("task.defer past 1000")
	end
	return f
end
task = {
	wait = function(n)
		quiet("task.wait")
		return n or 0
	end,
	spawn = run,
	defer = queue,
	delay = function(_, f, ...)
		return queue(f, ...)
	end,
	cancel = function() end,
	synchronize = function() end,
	desynchronize = function() end,
}
wait = function(n)
	quiet("wait")
	return n or 0, 0
end
delay = task.delay
spawn = function(f)
	return queue(f)
end

if mode == "generate" then
	local gen = require(c)
	if type(gen) ~= "table" or type(gen.OnGenerate) ~= "function" then
		error(c:GetFullName() .. " doesn't return a generator (a table with an OnGenerate function)", 0)
	end
	local given, attrs = a:GetAttributes(), {}
	if type(gen.Attributes) == "table" then
		for k, v in gen.Attributes do
			if given[k] ~= nil then
				attrs[k] = given[k]
			else
				attrs[k] = v
			end
		end
	else
		attrs = given
	end
	local params = {
		Size = a.Size,
		Attributes = attrs,
		Pause = function()
			quiet("Pause")
		end,
	}
	gen.OnGenerate(params, b)
elseif mode == "module" then
	require(a)
else
	compile(a)(a)
end

local i = 1
while later[i] do
	local job = later[i]
	run(table.unpack(job, 1, job.n))
	i += 1
end

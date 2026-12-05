-- Runs after the plugin (see prelude.luau): the regen job (Regen.run) on stand-in
-- ProceduralModels. ON_SET plays Studio: pointing a Generator at a module regenerates the
-- model once (one GeneratedFolder, one copy of its parts). Every check prints ok/FAIL.

local RS = game:GetService("ReplicatedStorage")
local WS = game:GetService("Workspace")
local gen = make("ModuleScript", "BoxGenerator", RS, { Source = "return {}\n" })

local SETS = {}
local stubborn = {}
local broken = {}
local function generate(m)
	local f = make("GeneratedFolder", "GeneratedFolder", m)
	make("Part", "Side", f, { CFrame = "1, 0, 0", Size = "4, 1, 2" })
	make("Part", "Lid", f, { CFrame = "1, 2, 0", Size = "4, 1, 2" })
	return f
end
ON_SET = function(i, k, v)
	if i.ClassName ~= "ProceduralModel" or k ~= "Generator" then
		return
	end
	table.insert(SETS, { model = i, to = if v == nil then "nil" else v })
	if v and i.Parent and not stubborn[i] then
		for _, c in i:GetChildren() do
			if c.ClassName == "GeneratedFolder" then
				c:Destroy()
			end
		end
		if not broken[i] then
			generate(i)
		end
	end
end
local function setsOf(m)
	local out = {}
	for _, s in SETS do
		if s.model == m then
			table.insert(out, s.to)
		end
	end
	return out
end
local function folders(m)
	local n = 0
	for _, c in m:GetChildren() do
		if c.ClassName == "GeneratedFolder" then
			n += 1
		end
	end
	return n
end
-- A model as Team Create leaves it after two Studios regenerated: two GeneratedFolders.
local function doubled(name, parent, generator)
	local m = make("ProceduralModel", name, parent)
	m.Generator = generator
	if not generator then
		generate(m)
	end
	generate(m) -- the second Studio's output
	return m
end

local function listed(list, prefix)
	for _, s in list do
		if string.sub(s, 1, #prefix) == prefix then
			return s
		end
	end
	return nil
end

-- 1. Detection: same Name, CFrame and Size under the GeneratedFolders, in one folder or two.
do
	local m = make("ProceduralModel", "One", WS)
	local f = generate(m)
	check(Regen.scan(m) == false, "scan: one copy isn't doubled")
	make("Part", "Side", f, { CFrame = "1, 0, 5", Size = "4, 1, 2" })
	check(Regen.scan(m) == false, "scan: same name at another CFrame isn't doubled")
	make("Part", "Side", f, { CFrame = "1, 0, 0", Size = "4, 1, 2" })
	check(Regen.scan(m) == true, "scan: a repeat inside one folder is doubled")
	local w = make("ProceduralModel", "Kinds", WS)
	local wf = generate(w)
	make("MeshPart", "Side", wf, { CFrame = "1, 0, 0", Size = "4, 1, 2" })
	check(Regen.scan(w) == false, "scan: another class at the same place isn't doubled")
	w:Destroy()
	m:Destroy()
	local n = make("ProceduralModel", "Two", WS)
	generate(n)
	generate(n)
	local d, parts = Regen.scan(n)
	check(d == true and parts == 4, "scan: two folders with the same parts are doubled")
	local plain = make("Model", "Plain", WS)
	generate(plain)
	generate(plain)
	check(#Regen.find() == 1 and Regen.find()[1] == n, "find: only ProceduralModels count")
	n:Destroy()
	plain:Destroy()
end

-- 2. The repair: re-point Generator (nil, then the same module) on the doubled ones only.
do
	local boxes = make("Folder", "Boxes", WS)
	local box1 = doubled("Box1", boxes, gen)
	local nested = doubled("Rack", make("Model", "Shelf", RS), gen)
	local clean = make("ProceduralModel", "Clean", boxes)
	clean.Generator = gen
	local loose = doubled("Loose", boxes, nil)
	local stuck = make("ProceduralModel", "Stuck", boxes)
	stubborn[stuck] = true
	stuck.Generator = gen
	generate(stuck)
	generate(stuck)
	local failing = doubled("Failing", boxes, gen)
	broken[failing] = true
	table.clear(SETS)

	local r = Regen.run({ settle = 0 })
	check(r.doubled == 5, "run: 5 doubled (" .. tostring(r.doubled) .. ")")
	check(json(r.empty) == json({ "Workspace.Boxes.Failing" }), "run: empty " .. json(r.empty))
	table.sort(r.repaired)
	check(json(r.repaired) == json({ "ReplicatedStorage.Shelf.Rack", "Workspace.Boxes.Box1" }), "run: repaired " .. json(r.repaired))
	check(json(r.stillDoubled) == json({ "Workspace.Boxes.Stuck" }), "run: still doubled " .. json(r.stillDoubled))
	check(json(r.skipped) == json({ "Workspace.Boxes.Loose (no Generator)" }), "run: skipped " .. json(r.skipped))
	check(r.error == nil, "run: no error " .. tostring(r.error))
	check(box1.Generator == gen and nested.Generator == gen and stuck.Generator == gen, "run: Generator is the same module again")
	check(folders(box1) == 1 and Regen.scan(box1) == false, "run: Box1 has one GeneratedFolder, nothing doubled")
	local s = setsOf(box1)
	check(#s == 2 and s[1] == "nil" and s[2] == gen, "run: Box1's Generator went nil, then back")
	check(#setsOf(clean) == 0 and clean.Generator == gen, "run: a clean model is left alone")
	check(#setsOf(loose) == 0 and folders(loose) == 2, "run: one with no Generator is left alone")

	-- turned off: nothing re-pointed, every doubled one still doubled
	local again = doubled("Again", boxes, gen)
	table.clear(SETS)
	r = Regen.run({ settle = 0 }, function()
		return false
	end)
	check(#setsOf(again) == 0 and #r.repaired == 0 and (listed(r.skipped, "Workspace.Boxes.Again (Gate was turned off") ~= nil), "run: Gate off re-points nothing " .. json(r.skipped))
	again:Destroy()

	-- someone points Generator elsewhere during the yield: gate leaves it (compare-and-swap)
	local other = make("ModuleScript", "OtherGenerator", RS, { Source = "return {}\n" })
	local raced = doubled("Raced", boxes, gen)
	table.clear(SETS)
	local realWait = task.wait
	local raceOnce = true
	task.wait = function(...)
		if raceOnce and raced.Generator == nil then
			raceOnce = false
			raced.Generator = other
		end
		return realWait(...)
	end
	r = Regen.run({ settle = 0 })
	task.wait = realWait
	check(raced.Generator == other and #r.repaired == 0 and (listed(r.skipped, "Workspace.Boxes.Raced (its Generator changed meanwhile") ~= nil), "run: a Generator changed during the yield is left " .. json(r.skipped))
	raced:Destroy()

	-- Studio playing: nothing touched, an error to warn with
	local played = doubled("Played", boxes, gen)
	table.clear(SETS)
	PLAYING = true
	r = Regen.run({ settle = 0 })
	PLAYING = false
	check(#SETS == 0 and r.error ~= nil and folders(played) == 2, "run: nothing while Studio plays")
	boxes:Destroy()
end

-- 3. Nothing doubled: no recording, no write.
do
	table.clear(SETS)
	local r = Regen.run({ settle = 0 })
	check(r.doubled == 0 and #SETS == 0, "run: nothing doubled writes nothing")
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

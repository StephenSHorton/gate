-- Runs after the plugin (see prelude.luau), with CASE set by tests/plugin_luau.rs: a land that
-- re-points a ProceduralModel's Generator and removes an attribute only the old generator
-- declares. The removal waits until the Generator is pointed (`afterRefs`), and the read-back
-- waits the settle again after it. Every check prints ok/FAIL.

do
	local WS = game:GetService("Workspace")
	local RS = game:GetService("ReplicatedStorage")
	rawset(game, "PlaceId", 1)
	session = "s"
	game:GetService("CollectionService")._extra.GetTagged = function(_, tag)
		local out = {}
		for _, d in game:GetDescendants() do
			if d:HasTag(tag) then
				table.insert(out, d)
			end
		end
		return out
	end

	local gens = make("Folder", "Generators", RS)
	local old = make("ModuleScript", "Old", gens)
	local new = make("ModuleScript", "New", gens)
	-- Studio gives the model what its generator declares: Old declares Wear (default 0.15)
	GENERATOR_DECLARES = { [old] = { Wear = 0.15 } }
	local shelf = make("ProceduralModel", "Shelf", WS, { Generator = old }, { GateUnit = "shelf", GateId = "root", Wear = 0.25 })
	shelf:AddTag("GateUnit")
	make("Part", "Sign", shelf, nil, { GateId = "sign" })

	local settle = 3
	local function land()
		return runWorld("s", 1, {
			kind = "apply",
			shared = true,
			units = {
				{
					id = "shelf",
					path = "Workspace.Shelf",
					merge = true,
					settle = settle,
					ops = {
						{ op = "attr", gid = "root", name = "Wear", expect = { t = "num", v = 0.25 }, afterRefs = true },
						{ op = "set", gid = "sign", prop = "Transparency", value = { t = "num", v = 0.5 }, expect = { t = "num", v = 0 } },
					},
					refs = {
						{ instance = "root", property = "Generator", check = true, expect = "ReplicatedStorage.Generators.Old", target = "ReplicatedStorage.Generators.New" },
					},
				},
			},
		})[1]
	end

	if CASE == "switch" then
		local r = land()
		check(r.error == nil, "applied: " .. tostring(r.error))
		check(shelf.Generator == new, "the Generator points at the new module")
		check(shelf:GetAttribute("Wear") == nil, "Wear is gone after the switch (got " .. tostring(shelf:GetAttribute("Wear")) .. ")")
		check(type(r.results) == "table" and #r.results == 2, "one result per op, in the plan's order")
		local late = r.results and r.results[1]
		check(late and late.ok == true and late.late == true, "the held removal is reported, late and applied: " .. json(late))
		check(r.results and r.results[2] and r.results[2].ok == true and r.results[2].late == nil, "the set ran in the first pass")
		check(r.refsContended == nil, "no reference contended")
		local written = UPLOADS["shelf~written"] or ""
		check(string.find(written, '"Wear"\t0.25', 1, true) ~= nil, "~written was taken before the re-point: it still holds Wear 0.25")
		check(string.find(UPLOADS.shelf or "", '"Wear"', 1, true) == nil, "the read-back has no Wear")
	elseif CASE == "settle" then
		-- a put-back that arrives later than the serialization's own short waits: only a wait
		-- of the whole settle after the late removal sees it
		local waits, removedAt = {}, nil
		task.wait = function(n)
			table.insert(waits, n)
			if n == settle and shelf.Generator == new and shelf:GetAttribute("Wear") == nil then
				removedAt = removedAt or #waits
				shelf._attrs.Wear = 0.15
			end
			return 0
		end
		local r = land()
		check(r.error == nil, "applied: " .. tostring(r.error))
		local n = 0
		for _, w in waits do
			if w == settle then
				n += 1
			end
		end
		check(n == 2, "the settle is waited twice (got " .. n .. ")")
		check(removedAt ~= nil, "a settle wait came after the late removal")
		check(string.find(UPLOADS.shelf or "", '"Wear"\t0.15', 1, true) ~= nil, "the read-back sees the put-back Wear, so the land reports it")
	else
		check(false, "unknown CASE " .. tostring(CASE))
	end
	GENERATOR_DECLARES = nil
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

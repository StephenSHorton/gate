-- Runs after the plugin (see prelude.luau) and `referenceProperties` (tests/plugin_luau.rs): a
-- unit whose ProceduralModels built something goes with what they built, and with the script that
-- built it named from inside only. Every check prints ok/FAIL.

do
	CLASS_PROPS.ProceduralModel = { Generator = NONE, PrimaryPart = NONE }
	CLASS_PROPS.StyleSheet = {}
	local WS = game:GetService("Workspace")
	local SS = game:GetService("ServerStorage")
	local RS = game:GetService("ReplicatedStorage")
	rawset(game, "PlaceId", 1)
	IS_COPY = false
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
	local lease = { name = "GateLandLease_abc", landId = "retire", record = encodeJson({ world = { units = { shelf = { path = "Workspace.Shelf" } } } }) }
	SS:SetAttribute("GateLanded_abc", lease.record)
	SS:SetAttribute(lease.name, encodeJson({ landId = "retire", ["until"] = 1e12 }))

	local builder = make("ModuleScript", "Shelf", RS)
	local recorded = { { instance = "root", property = "Generator", target = "ReplicatedStorage.Shelf" } }
	-- a shelf, its boards (two of them clones of a template that has a GateId) and a sign
	local function build()
		local shelf = make("ProceduralModel", "Shelf", WS, { Generator = builder }, { GateUnit = "shelf", GateId = "root" })
		shelf:AddTag("GateUnit")
		local made = make("GeneratedFolder", "Generated", shelf)
		make("Part", "Board", made, nil, { GateId = "template" })
		make("Part", "Board", made, nil, { GateId = "template" })
		make("Part", "Nail", made).Archivable = false
		make("Part", "Sign", shelf, nil, { GateId = "sign" })
		return shelf, made
	end
	local function read(oldRefs, keep)
		local u = { id = "shelf", path = "Workspace.Shelf", retirement = true, checkRemoval = not keep, referenceProperties = referenceProperties, record = "GateLanded_abc", oldRefs = oldRefs or recorded }
		return runWorld("s", 1, { kind = "read", shared = true, live = {}, units = { u } })[1]
	end
	local function remove(r)
		local u = { id = "shelf", path = "Workspace.Shelf", retire = true, identity = r.identity, expectFp = r.fp }
		return runWorld("s", 2, { kind = "apply", shared = true, lease = lease, units = { u } })[1]
	end
	local others = #WS:GetChildren()
	local shelf, made = build()

	local r = read()
	check(r.isolated and r.blocked == nil and r.error == nil, "a model with what it built is safe to remove: " .. tostring(r.error or r.blocked))
	check(table.find(r.features, "removeUnits") ~= nil, "the answer says this plugin can")
	check(json(r.refs) == json(recorded) and #r.warnings == 0, "its one reference out is the script that built it: " .. json(r.refs) .. json(r.warnings))

	-- each of these keeps it: seen by the plan's read, and again when it comes only after that
	local function keeps(what, words, tie)
		local before = read()
		check(before.isolated, what .. ": safe before it (" .. tostring(before.blocked) .. ")")
		local undo = tie()
		local now = read()
		check(not now.isolated and string.find(now.blocked or "", words, 1, true) ~= nil, what .. ": " .. tostring(now.blocked))
		undo()
		before = read()
		undo = tie()
		local e = tostring(remove(before).error)
		check(shelf.Parent == WS and (string.find(e, words, 1, true) or string.find(e, "it was changed right after gate read it", 1, true)) ~= nil, what .. ", made after the read: " .. e)
		undo()
	end
	local function link(parent, target)
		return function()
			local v = make("ObjectValue", "Link", parent, { Value = target })
			return function()
				v:Destroy()
			end
		end
	end
	local function own(class, name, attrs, change)
		return function()
			local i = make(class, name, shelf, nil, attrs)
			if change then
				change(i)
			end
			return function()
				i:Destroy()
			end
		end
	end
	keeps("something outside points at a board", "Workspace.Link.Value points into the unit, at Workspace.Shelf.Generated.Board", link(WS, made:GetChildren()[1]))
	keeps("something built points outside", "Workspace.Shelf.Generated.Link.Value points out of the unit, at ReplicatedStorage.Shelf", link(made, builder))
	keeps("the sign's own value points outside", "Workspace.Shelf.Link.Value points out of the unit, at ReplicatedStorage.Shelf", own("ObjectValue", "Link", { GateId = "link" }, function(v)
		v.Value = builder
	end))
	keeps("a model outside is built by a script in the unit", "Workspace.Other.Generator points into the unit, at Workspace.Shelf.Inner", function()
		local inner = make("ModuleScript", "Inner", shelf, nil, { GateId = "inner" })
		local other = make("ProceduralModel", "Other", WS, { Generator = inner })
		return function()
			other:Destroy()
			inner:Destroy()
		end
	end)
	keeps("a StyleSheet among what was built", "it holds a StyleSheet (Workspace.Shelf.Generated.Style)", function()
		local s = make("StyleSheet", "Style", made)
		return function()
			s:Destroy()
		end
	end)
	keeps("two of the unit's own with one id", "Workspace.Shelf.Twin has the GateId of Workspace.Shelf.Sign", own("Part", "Twin", { GateId = "sign" }))
	keeps("a copy of one of its own", "Workspace.Shelf.Sign has the GateId of another of that name, so Git has only one of them", own("Part", "Sign", { GateId = "sign" }))
	keeps("one of its own without an id", "Workspace.Shelf.New has no GateId", own("Part", "New"))
	keeps("one of its own that Studio never saves", "Workspace.Shelf.Unsaved is never saved", own("Part", "Unsaved", { GateId = "unsaved" }, function(p)
		p.Archivable = false
	end))
	keeps("a script in it open in an editor", "Workspace.Shelf.Open is open in an editor in Studio; close it there, then land again", function()
		local s = make("ModuleScript", "Open", shelf, nil, { GateId = "open" })
		OPEN_DOCS[s] = true
		return function()
			OPEN_DOCS[s] = nil
			s:Destroy()
		end
	end)
	keeps("a picture in it that isn't uploaded", "it holds content that isn't uploaded, so Git can't have it: Object ColorMapContent at Shelf.Picture", own("Decal", "Picture", { GateId = "picture" }, function(d)
		d.ColorMapContent = { SourceType = { Name = "Object" } }
	end))
	keeps("another unit's root in it", "another unit's root is in it: Workspace.Shelf.Rack. Move that one out first", own("Folder", "Rack", { GateId = "rack", GateUnit = "rack" }, function(f)
		f:AddTag("GateUnit")
	end))
	keeps("another of its name beside it", "2 instances are at Workspace.Shelf: rename all but one", function()
		local f = make("Folder", "Shelf", WS)
		return function()
			f:Destroy()
		end
	end)
	-- what another repository landed: units at, above and under the path, and code
	local function record(path, id)
		return function()
			SS:SetAttribute("GateLanded_def", encodeJson({ world = { units = { [id or "rack"] = { path = path } } } }))
			return function()
				SS:SetAttribute("GateLanded_def", nil)
			end
		end
	end
	for _, path in { "Workspace.Shelf", "Workspace.Shelf.Rack", "Workspace" } do
		keeps("another repository's unit at " .. path, "another repository landed unit rack at " .. path .. " too (ServerStorage.GateLanded_def)", record(path))
	end
	keeps("another repository's unit of its id", "another repository landed unit shelf at Workspace.Hall too", record("Workspace.Hall", "shelf"))
	local undo = record("Workspace.Shelf2")()
	check(read().isolated, "another repository's unit beside it doesn't keep it: " .. tostring(read().blocked))
	SS:SetAttribute("GateLanded_def", "{")
	check(string.find(read().blocked or "", "ServerStorage.GateLanded_def doesn't read", 1, true) ~= nil, "a record that doesn't read: " .. tostring(read().blocked))
	undo()
	keeps("a script the code landed in it", "Workspace.Shelf.Till is a script that a land's code put there, so gate won't remove this unit. Take the script's mapping out of its project (or a land puts it back), delete the unit by hand", own("Script", "Till", { GateId = "till", GateLand = "abc:123" }))
	keeps("something of a class gate doesn't know", "Workspace.Thing is a Newcomer, a class this gate doesn't know", function()
		CLASS_PROPS.Newcomer = {}
		local n = make("Newcomer", "Thing", WS)
		return function()
			n:Destroy()
		end
	end)
	keeps("a second script of the generator's name", "isn't recorded: 2 instances are at ReplicatedStorage.Shelf", function()
		local s = make("ModuleScript", "Shelf", RS)
		return function()
			s:Destroy()
		end
	end)
	-- a model of the unit's own that nothing makes again: a change in it would go unseen
	local function hand(change)
		return function()
			local m = make("ProceduralModel", "Hand", shelf, nil, { GateId = "hand" })
			local f = make("GeneratedFolder", "Generated", m)
			make("Part", "Carved", f).Archivable = false
			change(m)
			return function()
				m:Destroy()
			end
		end
	end
	keeps("generated parts without a generator", "Workspace.Shelf.Hand has generated parts but no Generator", hand(function() end))
	undo = hand(function(m)
		m.Generator = builder
	end)()
	check(read().isolated, "with a generator what it built goes with it: " .. tostring(read().blocked))
	undo()
	-- a reference to something that is in the place no more ties it to nothing
	local gone = make("Part", "Gone", WS)
	undo = own("ObjectValue", "Link", { GateId = "link" }, function(v)
		v.Value = gone
	end)()
	gone:Destroy()
	check(read().isolated, "its value names something that is gone: " .. tostring(read().blocked))
	undo()
	-- (a joint to it still counts as one to the outside: the words say that the part went)
	local cf = { GetComponents = function()
		return 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1
	end }
	CLASS_PROPS.Weld = { Part0 = NONE, Part1 = NONE, C0 = cf, C1 = cf, Enabled = true }
	gone = make("Part", "Gone", WS)
	undo = own("Weld", "Weld", { GateId = "weld" }, function(w)
		w.Part0, w.Part1 = shelf:FindFirstChild("Sign"), gone
	end)()
	check(read().blocked == "Workspace.Shelf.Weld.Part1 points out of the unit, at Workspace.Gone", "a joint to a part outside: " .. tostring(read().blocked))
	gone:Destroy()
	check(read().blocked == "Workspace.Shelf.Weld.Part1 points out of the unit, at Gone, which isn't in the place any more", "and to one that went: " .. tostring(read().blocked))
	undo()
	-- Studio's own trees hold references into what a person points at: no reason to keep it
	CLASS_PROPS.StudioOnly = { Adornee = NONE }
	local outline = make("StudioOnly", "Outline", game:GetService("CoreGui"), { Adornee = made:GetChildren()[1] })
	check(read().isolated, "Studio's own outline over a board doesn't keep it: " .. tostring(read().blocked))
	outline:Destroy()

	-- what only the removal itself looks at: nothing here ties the unit to anything
	local function late(what, words, change)
		local before = read()
		local back = change()
		local e = tostring(remove(before).error)
		check(shelf.Parent == WS and string.find(e, words, 1, true) ~= nil, what .. ": " .. e)
		back()
		-- one look is good for one try: put back, it takes another
		check(remove(before).error ~= nil and shelf.Parent == WS, what .. ", put back: another look first")
	end
	late("a person's edit after the last look", "it was changed right after gate read it", function()
		local sign = shelf:FindFirstChild("Sign")
		sign.Transparency = 0.5
		return function()
			sign.Transparency = 0
		end
	end)
	local elsewhere = make("ModuleScript", "Elsewhere", RS)
	for what, to in { ["another generator after the last look"] = elsewhere, ["the generator cleared after the last look"] = NONE } do
		late(what, if to == NONE then "Workspace.Shelf has generated parts but no Generator" else "a Generator in it was pointed elsewhere right after gate read it", function()
			shelf.Generator = if to == NONE then nil else to
			return function()
				shelf.Generator = builder
			end
		end)
	end
	elsewhere:Destroy()
	late("another land's record", "the place's landed record changed meanwhile", function()
		SS:SetAttribute("GateLanded_abc", encodeJson({ sha = "newer", world = { units = { shelf = { path = "Workspace.Shelf" } } } }))
		return function()
			SS:SetAttribute("GateLanded_abc", lease.record)
		end
	end)

	-- letting go of it asks for none of this: found by its mark, wherever it stands and whatever is
	-- tied to it, and never a candidate for a removal
	for what, change in {
		renamed = function()
			shelf.Name = "Rack"
			return function()
				shelf.Name = "Shelf"
			end
		end,
		["moved into a folder"] = function()
			local f = make("Folder", "Room", WS)
			shelf.Parent = f
			return function()
				shelf.Parent = WS
				f:Destroy()
			end
		end,
		["beside another of its name"] = function()
			local f = make("Folder", "Shelf", WS)
			return function()
				f:Destroy()
			end
		end,
	} do
		local back = change()
		local kept, asked = read(nil, true), read()
		check(kept.found and kept.error == nil and kept.identity ~= nil and kept.path == asked.path, what .. ": still found, to be let go of: " .. tostring(kept.error))
		check(kept.isolated == nil and kept.blocked == nil, what .. ": nobody asked whether it may go")
		check(not asked.isolated and remove(kept).error ~= nil and shelf:IsDescendantOf(WS), what .. ": not removed: " .. tostring(asked.blocked))
		back()
	end

	-- nothing marked as the unit: a namesake is something else, but not one with half the mark or ids
	shelf:RemoveTag("GateUnit")
	local function lost()
		local x = read()
		return x.found == false and x.lostMark
	end
	check(lost() == true, "only its tag went")
	shelf:SetAttribute("GateUnit", nil)
	check(lost() == true, "the whole mark went: it still has its GateId")
	shelf:SetAttribute("GateId", nil)
	check(lost() == true, "grouped anew: its parts still have theirs")
	shelf.Name = "Bench"
	local mine = make("Folder", "Shelf", WS)
	make("Part", "Plank", mine)
	check(lost() == false, "a person's own of that name")
	make("Folder", "Rack", mine, nil, { GateId = "rack", GateUnit = "rack" })
	check(lost() == false, "with another unit in it")
	mine:SetAttribute("GateUnit", "bench")
	mine:SetAttribute("GateId", "bench")
	check(lost() == false, "another unit")
	mine:SetAttribute("GateUnit", nil)
	mine:SetAttribute("GateId", nil)
	mine:AddTag("GateUnit")
	check(lost() == true, "only the attribute went")
	mine:RemoveTag("GateUnit")
	mine:SetAttribute("GateUnit", "shelf")
	check(lost() == true, "only the attribute stayed")
	mine:SetAttribute("GateUnit", nil)
	mine:SetAttribute("GateId", "root")
	check(lost() == true, "only its GateId stayed")
	mine:Destroy()
	check(lost() == false, "nothing there")
	-- main made the unit's parent one, with all of it inside
	do
		local hall = make("Folder", "Hall", WS, nil, { GateId = "hall", GateUnit = "hall" })
		hall:AddTag("GateUnit")
		make("Folder", "Rack", hall, nil, { GateId = "rack" })
		local u = { id = "rack", path = "Workspace.Hall.Rack", retirement = true, record = "GateLanded_abc", oldRefs = {} }
		local x = runWorld("s", 1, { kind = "read", shared = true, live = {}, units = { u } })[1]
		check(x.found == false and x.lostMark == false, "it belongs to the unit around it")
		hall:Destroy()
	end
	shelf.Name = "Shelf"
	shelf:SetAttribute("GateId", "root")
	shelf:SetAttribute("GateUnit", "shelf")
	shelf:AddTag("GateUnit")

	-- a MaterialVariant is used by its name, which no reference shows
	do
		CLASS_PROPS.MaterialVariant = {}
		local oak = make("MaterialVariant", "Oak", game:GetService("MaterialService"), nil, { GateId = "oak", GateUnit = "oak" })
		oak:AddTag("GateUnit")
		local u = { id = "oak", path = "MaterialService.Oak", retirement = true, checkRemoval = true, referenceProperties = referenceProperties, record = "GateLanded_abc", oldRefs = {} }
		local x = runWorld("s", 1, { kind = "read", shared = true, live = {}, units = { u } })[1]
		check(not x.isolated and string.find(x.blocked or "", "it holds a MaterialVariant (MaterialService.Oak)", 1, true) ~= nil, "a material stays: " .. tostring(x.blocked))
		oak:RemoveTag("GateUnit")
		oak:SetAttribute("GateUnit", nil)
		oak.Parent = shelf
		check(read().isolated, "one that counts for nothing doesn't: " .. tostring(read().blocked))
		oak:Destroy()
	end

	-- the same land deleted the script first: the model still points at it, out of the place
	builder:Destroy()
	r = read({})
	check(#r.refs == 0, "a script that is gone isn't listed by itself")
	r = read()
	check(r.isolated and json(r.refs) == json(recorded) and #r.warnings == 0, "with the recorded one it reads as it landed: " .. tostring(r.blocked) .. json(r.refs) .. json(r.warnings))
	-- the same land put something else at the script's path: the model still names the script that went
	local folder = make("Folder", "Shelf", RS)
	r = read()
	check(r.isolated and json(r.refs) == json(recorded), "a folder where the script was changes nothing: " .. tostring(r.blocked) .. json(r.refs))
	folder:Destroy()
	-- main's own script stands there, so the one that went was another: a person's copy, say
	local mains = make("ModuleScript", "Shelf", RS)
	check(#read().refs == 0, "a script of its kind at the path: the model named another one")
	local double = make("ModuleScript", "Shelf", RS)
	check(#read().refs == 0, "and with two of them there")
	mains:Destroy()
	double:Destroy()
	-- emptied since: the place was opened anew, or a person keeps hand work in it. Not read as an
	-- edit, and it stays, since gate can't tell
	shelf.Generator = nil
	r = read()
	check(json(r.refs) == json(recorded) and not r.isolated, "emptied, with nothing at the path: " .. json(r.refs))
	check(string.find(r.blocked or "", "Workspace.Shelf has generated parts but no Generator", 1, true) ~= nil, "and it stays: " .. tostring(r.blocked))
	-- with something there a person cleared it, or will have to say which one is meant
	local first, second = make("ModuleScript", "Shelf", RS), make("ModuleScript", "Shelf", RS)
	check(#read().refs == 0, "cleared, with two of the name: " .. json(read().refs))
	second:Destroy()
	check(#read().refs == 0, "cleared, with the script there: " .. json(read().refs))
	first:Destroy()
	shelf.Generator = builder
	-- pointed at another script since: said as it is
	local other = make("ModuleScript", "Other", RS)
	shelf.Generator = other
	r = read()
	check(#r.refs == 1 and r.refs[1].target == "ReplicatedStorage.Other", "a person's own generator shows: " .. json(r.refs))
	local third = make("ModuleScript", "Third", RS)
	shelf.Generator = third
	third:Destroy()
	check(#read().refs == 0, "and one that went since isn't taken for the recorded one: " .. json(read().refs))
	shelf.Generator = other

	-- the collector may run between the plan's read and the removal, and between their reads
	collectInstances()
	check(read().identity == r.identity, "the same root is still the same one")
	r = read()
	collectInstances()
	local result = remove(r)
	check(result.removed and #WS:GetChildren() == others and other.Parent == RS, "removed, and nothing else: " .. tostring(result.error))
	r = read()
	check(r.found == false and r.why == nil, "gone")
	-- something else of its name isn't it: gone all the same, and the answer says what stands there
	local namesake = make("Folder", "Shelf", WS)
	r = read()
	check(r.found == false and r.retirement and string.find(r.why or "", "isn't marked as unit shelf", 1, true) ~= nil and r.error == nil, "a namesake isn't the unit: " .. tostring(r.why or r.error))
	namesake:Destroy()
	-- another one at the same path, with the same mark and ids, is another one; the first isn't kept
	local again = build()
	check(read().identity ~= result.identity and RefWalk.identities[shelf] == nil, "a second one isn't taken for the first")
	-- two that carry its mark (a person copied it): gate can't say which one is meant
	local copy = build()
	r = read(nil, true)
	check(r.found == false and string.find(r.why or "", "several instances are marked as unit shelf", 1, true) ~= nil, "two of them: " .. tostring(r.why))
	copy:Destroy()
	-- a unit's root that a model generated isn't gate's to take
	again.Name, again.Parent = "Outer", WS
	again:RemoveTag("GateUnit")
	again:SetAttribute("GateUnit", nil)
	local inner = again:FindFirstChild("Generated")
	inner:SetAttribute("GateUnit", "shelf")
	inner:SetAttribute("GateId", "inner")
	inner:AddTag("GateUnit")
	local u = { id = "shelf", path = "Workspace.Outer.Generated", retirement = true, checkRemoval = true, referenceProperties = referenceProperties, oldRefs = {} }
	r = runWorld("s", 1, { kind = "read", shared = true, live = {}, units = { u } })[1]
	check(not r.isolated and string.find(r.blocked or "", "or something generated", 1, true) ~= nil, "a generated root: " .. tostring(r.blocked))
end
if FAILS > 0 then error(FAILS .. " plugin check(s) failed") end
print("all plugin checks passed")

-- Runs after the plugin (see prelude.luau): a world job (runWorld) over a unit while someone has a
-- script of it open in an editor. A write that would close that editor leaves the whole unit alone:
-- with half of it in, the next land takes what is missing for a person's edit. What only moves the
-- script goes in, and its editor stays. A unit that points at what a waiting one brings waits too.
-- Every check prints ok/FAIL.

do
	local WS = game:GetService("Workspace")
	game:GetService("CollectionService")._extra.GetTagged = function(_, tag)
		local out = {}
		for _, d in game:GetDescendants() do
			if d:HasTag(tag) then
				table.insert(out, d)
			end
		end
		return out
	end

	-- Shop: Sign, S1, Old (a Model: Keep, Gone), Last. Main changes S1 and Sign, takes Keep out of
	-- Old, deletes Old and puts Last first.
	local function shop(parent, main)
		local u = make("Folder", "Shop", parent, nil, { GateUnit = "shop", GateId = "root" })
		u:AddTag("GateUnit")
		local at = {}
		local function sign()
			at.sign = make("Part", "Sign", u, nil, { GateId = "sign", Kind = if main then "new" else "old" })
		end
		local function last()
			at.last = make("Part", "Last", u, nil, { GateId = "last" })
		end
		if main then
			last()
			sign()
			make("Script", "S1", u, { Source = "print(2)" }, { GateId = "s1" })
			make("Script", "Keep", u, { Source = "keep" }, { GateId = "keep" })
			return u, at
		end
		sign()
		at.s1 = make("Script", "S1", u, { Source = "print(1)" }, { GateId = "s1" })
		at.old = make("Model", "Old", u, nil, { GateId = "old" })
		at.keep = make("Script", "Keep", at.old, { Source = "keep" }, { GateId = "keep" })
		at.gone = make("Script", "Gone", at.old, { Source = "gone" }, { GateId = "gone" })
		last()
		return u, at
	end
	local function str(v)
		return { t = "str", v = v }
	end
	-- as src/world/merge.rs plans them
	local ops = {
		{ op = "move", gid = "keep", parent = "root", expect = "old" },
		{ op = "replace", gid = "s1", class = "Script" },
		{ op = "attr", gid = "sign", name = "Kind", value = str("new"), expect = str("old") },
		{ op = "delete", gid = "old", class = "Model", name = "Old", parent = "root", keep = { "keep" } },
		{ op = "order", gid = "root", children = { "last", "sign", "s1", "keep" }, expect = { "sign", "last", "keep", "s1" } },
	}
	local main = shop(nil, true)
	BLOBS.shop = SERIALIZE_TEXT({ main })
	local function said(r)
		local out = { r.error }
		for _, x in r.results or {} do
			table.insert(out, if x.ok then "ok" else tostring(x.reason))
		end
		return table.concat(out, "; ")
	end

	for _, where in { "the place", "a copy" } do
		local shared = where == "the place"
		rawset(game, "PlaceId", if shared then 1 else 0)
		IS_COPY, COPY_ID, session = not shared, if shared then "" else "a", "s"
		local other = make("Folder", "Other", WS, nil, { GateUnit = "other", GateId = "other", Kind = "old" })
		other:AddTag("GateUnit")
		local unit, at

		local function text()
			return SERIALIZE_TEXT({ WS:FindFirstChild("Shop") })
		end
		-- a job over Shop (its ops, or `how`) and Other; returns Shop's result
		local function run(how)
			other:SetAttribute("Kind", "old")
			local u = { id = "shop", path = "Workspace.Shop", blob = true, refs = {}, joints = {}, merge = shared or nil, expectFp = fingerprint(buffer.fromstring(text())) }
			for k, v in how or { ops = ops } do
				u[k] = v
			end
			local r = runWorld("s", 1, {
				kind = "apply",
				shared = shared or nil,
				units = { u, { id = "other", path = "Workspace.Other", refs = {}, joints = {}, merge = shared or nil, ops = { { op = "attr", gid = "other", name = "Kind", value = str("new"), expect = str("old") } } } },
			})
			return r[1]
		end
		-- with `name` open the job leaves Shop as it is, says which script, and still writes Other;
		-- the same when someone opens it only while main's file is on its way
		local function refused(name, how, what)
			local s = at[name]
			local path, was = s:GetFullName(), text()
			for _, late in { false, true } do
				local case = if late then what .. ", opened meanwhile" else what
				OPEN_DOCS[s] = if late then nil else {}
				ON_FILE = function()
					OPEN_DOCS[s] = {}
				end
				local r = run(how)
				ON_FILE = nil
				check(r.error ~= nil and string.find(r.error, path .. " is open in an editor in Studio; close it there", 1, true) == 1, case .. ": says which script is open (" .. said(r) .. ")")
				check(r.written == nil and text() == was and WS:FindFirstChild("Shop") == unit, case .. ": nothing of the unit is written")
				check(OPEN_DOCS[s] ~= nil, case .. ": the editor stays open")
				check(other:GetAttribute("Kind") == "new", case .. ": the job's other unit goes in")
				OPEN_DOCS[s] = nil
			end
		end

		unit, at = shop(WS)
		refused("s1", nil, where .. ", main changed the open script")
		refused("gone", nil, where .. ", main deleted what holds it")
		-- moved out of what main deletes, and then reordered: nothing closes it
		OPEN_DOCS[at.keep] = {}
		local r = run()
		check(said(r) == "ok; ok; ok; ok; ok", where .. ": one that only moves holds nothing back (" .. said(r) .. ")")
		check(text() == BLOBS.shop, where .. ": and the unit is main's to the letter")
		check(OPEN_DOCS[at.keep] ~= nil and at.keep.Parent == unit, where .. ": its editor stays open")
		unit:Destroy()

		-- main's file whole over the unit (gate land --replace, a push's second pass)
		unit, at = shop(WS)
		local whole = { whole = true, ops = {} }
		refused("s1", whole, where .. ", the whole unit")
		refused("keep", whole, where .. ", the whole unit, a script main didn't touch")
		r = run(whole)
		check(r.error == nil and text() == BLOBS.shop and unit.Parent == nil, where .. ": closed, the whole unit goes in (" .. said(r) .. ")")
		WS:FindFirstChild("Shop"):Destroy()

		if not shared then
			-- gate copy refresh --paths
			unit, at = shop(WS)
			local refresh = { refresh = true }
			refused("keep", refresh, "a refresh")
			r = run(refresh)
			check(r.error == nil and text() == BLOBS.shop and unit.Parent == nil, "a refresh: closed, it goes in (" .. said(r) .. ")")
			WS:FindFirstChild("Shop"):Destroy()
		end
		other:Destroy()
	end

	-- lands of small units, each with one open script
	rawset(game, "PlaceId", 1)
	IS_COPY, COPY_ID = false, ""
	-- `fill` puts what the place or main has into the unit, and returns the script
	local function unitOf(name, fill, parent)
		local u = make("Folder", name, parent, nil, { GateUnit = name, GateId = "root" })
		u:AddTag("GateUnit")
		return u, fill(u, parent == nil)
	end
	local function job(name, fill, ops, refs, joints)
		BLOBS[name] = SERIALIZE_TEXT({ (unitOf(name, fill)) })
		local u, s = unitOf(name, fill, WS)
		local fp = fingerprint(buffer.fromstring(SERIALIZE_TEXT({ u })))
		return { id = name, path = "Workspace." .. name, blob = true, merge = true, expectFp = fp, ops = ops, refs = refs or {}, joints = joints or {} }, u, s
	end

	-- main changes the class of what holds the script, or takes it out of what goes, folder and all
	for case, x in {
		["what holds it is replaced"] = {
			fill = function(u, main)
				local m = make(if main then "WorldModel" else "Model", "M", u, nil, { GateId = "m" })
				return make("Script", "S", m, { Source = "same" }, { GateId = "s" })
			end,
			ops = { { op = "replace", gid = "m", class = "WorldModel" } },
		},
		["what holds it moves out of what goes"] = {
			fill = function(u, main)
				local old = if main then u else make("Model", "Old", u, nil, { GateId = "old" })
				return make("Script", "S", make("Folder", "Parts", old, nil, { GateId = "f" }), { Source = "same" }, { GateId = "s" })
			end,
			ops = {
				{ op = "move", gid = "f", parent = "root", expect = "old" },
				{ op = "delete", gid = "old", class = "Model", name = "Old", parent = "root", keep = { "f", "s" } },
			},
		},
	} do
		local work, u, s = job("Yard", x.fill, x.ops)
		OPEN_DOCS[s] = {}
		local r = runWorld("s", 1, { kind = "apply", shared = true, units = { work } })[1]
		check(r.error == nil and SERIALIZE_TEXT({ u }) == BLOBS.Yard, case .. ": the unit goes in (" .. said(r) .. ")")
		check(OPEN_DOCS[s] ~= nil and s:IsDescendantOf(u), case .. ": the editor stays open")
		u:Destroy()
	end

	-- a script added by hand that main has too, with other text (--take-ours): main's id, then main's text
	do
		local work, u, s = job("Yard", function(u, main)
			make("Part", "Sign", u, nil, { GateId = "sign", Kind = if main then "new" else "old" })
			return make("Script", "Mine", u, { Source = if main then "main's" else "mine" }, if main then { GateId = "mine" } else nil)
		end, {
			{ op = "pair", gid = "mine", parent = "root", name = "Mine", class = "Script" },
			{ op = "replace", gid = "mine", class = "Script" },
			{ op = "attr", gid = "sign", name = "Kind", value = str("new"), expect = str("old") },
		})
		local was = SERIALIZE_TEXT({ u })
		OPEN_DOCS[s] = {}
		local r = runWorld("s", 1, { kind = "apply", shared = true, units = { work } })[1]
		check(r.error == "Workspace.Yard.Mine is open in an editor in Studio; close it there" and SERIALIZE_TEXT({ u }) == was, "added by hand and open: nothing of the unit is written (" .. said(r) .. ")")
		OPEN_DOCS[s] = nil
		r = runWorld("s", 1, { kind = "apply", shared = true, units = { work } })[1]
		check(said(r) == "ok; ok; ok" and SERIALIZE_TEXT({ u }) == BLOBS.Yard, "added by hand and closed: main's (" .. said(r) .. ")")
		u:Destroy()
	end

	-- main adds a Post to Yard, whose script is open; Road's Link points at it; Road's new Kerb holds
	-- Lane's Plank. Barn's Key points at what Yard has already, and Mill isn't written at all.
	do
		CLASS_PROPS.Weld = { Part0 = NONE, Part1 = NONE, C0 = NONE, C1 = NONE, Enabled = true }
		CFrame = CFrame or { new = function(...)
			return { ... }
		end }
		local cf = { t = "CF", v = { "0", "0", "0", "1", "0", "0", "0", "1", "0", "0", "0", "1" } }
		local yard, yardUnit, opener = job("Yard", function(u, main)
			make("Part", "Gate", u, nil, { GateId = "gate" })
			if main then
				make("Part", "Post", u, nil, { GateId = "post" })
			end
			return make("Script", "Opener", u, { Source = if main then "new" else "old" }, { GateId = "opener" })
		end, { { op = "insert", gid = "post", parent = "root", class = "Part" }, { op = "replace", gid = "opener", class = "Script" } })
		local function link(name, target, ops)
			return job(name, function(u, main)
				if main and ops then
					make("Part", "Kerb", u, nil, { GateId = "kerb" })
				end
				return make("ObjectValue", "Link", u, nil, { GateId = "link" })
			end, ops or {}, { { instance = "link", property = "Value", target = target, check = true } })
		end
		local road, roadUnit, roadLink = link("Road", "Workspace.Yard.Post", { { op = "insert", gid = "kerb", parent = "root", class = "Part" } })
		local barn, barnUnit, barnLink = link("Barn", "Workspace.Yard.Gate")
		local mill, millUnit = link("Mill", "Workspace.Yard.Post")
		mill = { id = "Mill", path = mill.path, refsOnly = true, ops = {}, refs = mill.refs }
		local lane, laneUnit, plank = job("Lane", function(u)
			return make("Part", "Plank", u, nil, { GateId = "plank" })
		end, {}, {}, { { class = "Weld", name = "Hold", parent = "plank", part0 = "gid:plank", part1 = "Workspace.Road.Kerb", c0 = cf, c1 = cf, enabled = true } })
		local all = { lane, road, yard, barn, mill }
		OPEN_DOCS[opener] = {}
		local r = runWorld("s", 1, { kind = "apply", shared = true, units = all })
		local why = "Workspace.Yard.Opener is open in an editor in Studio; close it there"
		check(r[3].error == why, "it says which script is open (" .. said(r[3]) .. ")")
		why = "Workspace.Yard.Post comes with unit Yard, which waits: " .. why
		check(r[2].error == why and r[2].written == nil and not roadUnit:FindFirstChild("Kerb"), "what points at something it brings waits too, whole (" .. said(r[2]) .. ")")
		why = "Workspace.Road.Kerb comes with unit Road, which waits: " .. why
		check(r[1].error == why and r[1].written == nil, "and so does what is joined to something that one brings (" .. said(r[1]) .. ")")
		check(r[4].error == nil and barnLink.Value == yardUnit:FindFirstChild("Gate"), "what points at something that is there goes in (" .. said(r[4]) .. ")")
		check(r[5].error == nil, "a unit that isn't written waits for nothing (" .. said(r[5]) .. ")")
		-- (and with main's whole file over Yard)
		local over = table.clone(yard)
		over.ops, over.whole, over.merge = {}, true, nil
		r = runWorld("s", 1, { kind = "apply", shared = true, units = { road, over } })
		check(r[1].error == "Workspace.Yard.Post comes with unit Yard, which waits: " .. tostring(r[2].error), "one replaced whole holds it back the same way (" .. said(r[1]) .. ")")
		OPEN_DOCS[opener] = nil
		r = runWorld("s", 2, { kind = "apply", shared = true, units = { lane, road, yard } })
		local hold = plank:FindFirstChild("Hold")
		check(roadLink.Value ~= nil and roadLink.Value == yardUnit:FindFirstChild("Post"), "closed, all go in: the reference points at it (" .. said(r[2]) .. ")")
		check(hold ~= nil and hold.Part1 == roadUnit:FindFirstChild("Kerb"), "and the joint is made (" .. said(r[1]) .. ")")
		for _, u in { yardUnit, roadUnit, barnUnit, millUnit, laneUnit } do
			u:Destroy()
		end
	end

	-- the path a unit points at can hold something else once the waiting unit is in: main makes Post
	-- anew under its name, or moves, renames or replaces the old one to make room. Pointed now, the
	-- unit gets the old one, and the next land won't delete what something points at.
	for case, x in {
		["made anew"] = { { op = "delete", gid = "old", class = "Part", name = "Post", parent = "root" } },
		["moved away"] = { { op = "move", gid = "old", parent = "shed", expect = "root" } },
		["renamed"] = { { op = "set", gid = "old", prop = "Name", value = str("Pole"), expect = str("Post") } },
		["replaced under another name"] = { { op = "replace", gid = "old", class = "MeshPart" } },
	} do
		local yard, yardUnit, opener = job("Yard", function(u, main)
			local shed = make("Folder", "Shed", u, nil, { GateId = "shed" })
			if not main then
				make("Part", "Post", u, nil, { GateId = "old" })
			elseif case == "moved away" then
				make("Part", "Post", shed, nil, { GateId = "old" })
			elseif case ~= "made anew" then
				make(if case == "renamed" then "Part" else "MeshPart", "Pole", u, nil, { GateId = "old" })
			end
			if main then
				make("Part", "Post", u, nil, { GateId = "new" })
			end
			return make("Script", "Opener", u, { Source = if main then "new" else "old" }, { GateId = "opener" })
		end, { { op = "insert", gid = "new", parent = "root", class = "Part" }, { op = "replace", gid = "opener", class = "Script" }, x[1] })
		local road, roadUnit, link = job("Road", function(u)
			return make("ObjectValue", "Link", u, nil, { GateId = "link" })
		end, {}, { { instance = "link", property = "Value", target = "Workspace.Yard.Post", check = true } })
		OPEN_DOCS[opener] = {}
		local r = runWorld("s", 1, { kind = "apply", shared = true, units = { road, yard } })
		check(r[1].error == "Workspace.Yard.Post comes with unit Yard, which waits: " .. tostring(r[2].error), case .. ": what points at its path waits too (" .. said(r[1]) .. ")")
		check(link.Value == nil, case .. ": it isn't pointed at the old one")
		OPEN_DOCS[opener] = nil
		r = runWorld("s", 2, { kind = "apply", shared = true, units = { road, yard } })
		check(r[1].error == nil and link.Value ~= nil and gidOf(link.Value) == "new", case .. ": closed, it points at the new one (" .. said(r[1]) .. "; " .. said(r[2]) .. ")")
		yardUnit:Destroy()
		roadUnit:Destroy()
	end

	-- the same when what holds it goes: main makes Shed anew, and the delete names only the old Shed
	do
		local yard, yardUnit, opener = job("Yard", function(u, main)
			local shed = make("Folder", "Shed", u, nil, { GateId = if main then "new-shed" else "old-shed" })
			make("Part", "Post", shed, nil, { GateId = if main then "new" else "old" })
			return make("Script", "Opener", u, { Source = if main then "new" else "old" }, { GateId = "opener" })
		end, {
			{ op = "insert", gid = "new-shed", parent = "root", class = "Folder" },
			{ op = "replace", gid = "opener", class = "Script" },
			{ op = "delete", gid = "old-shed", class = "Folder", name = "Shed", parent = "root" },
		})
		local road, roadUnit, link = job("Road", function(u)
			return make("ObjectValue", "Link", u, nil, { GateId = "link" })
		end, {}, { { instance = "link", property = "Value", target = "Workspace.Yard.Shed.Post", check = true } })
		OPEN_DOCS[opener] = {}
		local r = runWorld("s", 1, { kind = "apply", shared = true, units = { road, yard } })
		check(r[1].error == "Workspace.Yard.Shed.Post comes with unit Yard, which waits: " .. tostring(r[2].error) and link.Value == nil, "its folder made anew: what points into it waits too (" .. said(r[1]) .. ")")
		OPEN_DOCS[opener] = nil
		r = runWorld("s", 2, { kind = "apply", shared = true, units = { road, yard } })
		check(r[1].error == nil and link.Value ~= nil and gidOf(link.Value) == "new", "its folder made anew: closed, it points into the new one (" .. said(r[1]) .. "; " .. said(r[2]) .. ")")
		yardUnit:Destroy()
		roadUnit:Destroy()
	end

	-- a new unit that waits brings its own root too: Road points at Barn, whose Key points at the Post
	-- that Yard is to get
	do
		local yard, yardUnit, opener = job("Yard", function(u, main)
			if main then
				make("Part", "Post", u, nil, { GateId = "post" })
			end
			return make("Script", "Opener", u, { Source = if main then "new" else "old" }, { GateId = "opener" })
		end, { { op = "insert", gid = "post", parent = "root", class = "Part" }, { op = "replace", gid = "opener", class = "Script" } })
		BLOBS.Barn = SERIALIZE_TEXT({ (unitOf("Barn", function(u)
			make("ObjectValue", "Key", u, nil, { GateId = "key" })
		end)) })
		local barn = { id = "Barn", path = "Workspace.Barn", blob = true, insertUnit = true, ops = {}, refs = { { instance = "key", property = "Value", target = "Workspace.Yard.Post" } }, joints = {} }
		local road, roadUnit, link = job("Road", function(u)
			return make("ObjectValue", "Link", u, nil, { GateId = "link" })
		end, {}, { { instance = "link", property = "Value", target = "Workspace.Barn", check = true } })
		OPEN_DOCS[opener] = {}
		local r = runWorld("s", 1, { kind = "apply", shared = true, units = { road, barn, yard } })
		check(r[2].error == "Workspace.Yard.Post comes with unit Yard, which waits: " .. tostring(r[3].error) and WS:FindFirstChild("Barn") == nil, "a new unit waits (" .. said(r[2]) .. ")")
		check(r[1].error == "Workspace.Barn comes with unit Barn, which waits: " .. tostring(r[2].error), "and what points at its root (" .. said(r[1]) .. ")")
		OPEN_DOCS[opener] = nil
		r = runWorld("s", 2, { kind = "apply", shared = true, units = { road, barn, yard } })
		local barnUnit = WS:FindFirstChild("Barn")
		check(barnUnit ~= nil and link.Value == barnUnit, "closed, it points at the new unit (" .. said(r[1]) .. "; " .. said(r[2]) .. ")")
		for _, u in { yardUnit, roadUnit, barnUnit } do
			u:Destroy()
		end
	end

	-- gate plans such a unit only for a plugin that says it looks (src/world/land.rs)
	local unit = shop(WS)
	local r = runWorld("s", 1, { kind = "read", shared = true, units = { { id = "shop", path = "Workspace.Shop" } } })
	check(table.find(r[1].features or {}, "openScripts") ~= nil, "the shared read says that it looks for open scripts")
	unit:Destroy()
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

-- Runs after the plugin (see prelude.luau): a world job (runWorld) over a unit while someone has a
-- script of it open in an editor. A write that would close that editor leaves the whole unit alone:
-- with half of it in, the next land takes what is missing for a person's edit. What only moves the
-- script goes in, and its editor stays. Every check prints ok/FAIL.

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
		local function said(r)
			local out = { r.error }
			for _, x in r.results or {} do
				table.insert(out, if x.ok then "ok" else tostring(x.reason))
			end
			return table.concat(out, "; ")
		end
		-- with `name` open the job leaves Shop as it is, says which script, and still writes Other
		local function refused(name, how, case)
			local s = at[name]
			local path, was = s:GetFullName(), text()
			OPEN_DOCS[s] = {}
			local r = run(how)
			check(r.error ~= nil and string.find(r.error, path .. " is open in an editor in Studio; close it there", 1, true) == 1, case .. ": says which script is open (" .. said(r) .. ")")
			check(r.written == nil and text() == was and WS:FindFirstChild("Shop") == unit, case .. ": nothing of the unit is written")
			check(OPEN_DOCS[s] ~= nil, case .. ": the editor stays open")
			check(other:GetAttribute("Kind") == "new", case .. ": the job's other unit goes in")
			OPEN_DOCS[s] = nil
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

	-- gate plans such a unit only for a plugin that says it looks (src/world/land.rs)
	rawset(game, "PlaceId", 1)
	IS_COPY, COPY_ID = false, ""
	local unit = shop(WS)
	local r = runWorld("s", 1, { kind = "read", shared = true, units = { { id = "shop", path = "Workspace.Shop" } } })
	check(table.find(r[1].features or {}, "openScripts") ~= nil, "the shared read says that it looks for open scripts")
	unit:Destroy()
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

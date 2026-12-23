-- Runs after the plugin (see prelude.luau): a land that points a reference elsewhere, or clears it,
-- while the same land renames, moves, replaces or deletes what it pointed at (another unit's ops,
-- or the code written before the units). The plan names that by its path, which is then gone or
-- holds something else: the land's own work, not a person's. What a person set meanwhile stays, and
-- is reported, unless main has the same. Every check prints ok/FAIL.

do
	local WS = game:GetService("Workspace")
	local RS = game:GetService("ReplicatedStorage")
	game:GetService("CollectionService")._extra.GetTagged = function(_, tag)
		local out = {}
		for _, d in game:GetDescendants() do
			if d:HasTag(tag) then
				table.insert(out, d)
			end
		end
		return out
	end
	rawset(game, "PlaceId", 1)
	IS_COPY, COPY_ID, session = false, "", "s"

	local function str(v)
		return { t = "str", v = v }
	end
	local function unit(name, parent)
		local u = make("Folder", name, parent, nil, { GateUnit = name, GateId = "root" })
		u:AddTag("GateUnit")
		return u
	end
	-- `main`: what main's Yard has at "post", as { class, name, holder }
	local function yardOf(parent, main)
		local u = unit("Yard", parent)
		local shed = make("Folder", if main and main.shed then main.shed else "Shed", u, nil, { GateId = "shed" })
		local at = { yard = u, shed = shed }
		if not main then
			at.post = make("Part", "Post", u, nil, { GateId = "post" })
			at.shelf = make("Part", "Shelf", shed, nil, { GateId = "shelf" })
		else
			if main.post then
				make(main.post[1], main.post[2], if main.post[3] then shed else u, nil, { GateId = "post" })
			end
			make("Part", "Shelf", shed, nil, { GateId = "shelf" })
		end
		at.lamp = make("Part", "Lamp", u, nil, { GateId = "lamp" })
		at.sign = make("Part", "Sign", u, nil, { GateId = "sign" })
		return at
	end
	local function spec(u, name, ops, refs)
		return {
			id = name,
			path = "Workspace." .. name,
			blob = true,
			merge = true,
			expectFp = fingerprint(buffer.fromstring(SERIALIZE_TEXT({ u }))),
			ops = ops,
			refs = refs,
			joints = {},
		}
	end

	local rename = { op = "set", gid = "post", prop = "Name", value = str("Pole"), expect = str("Post") }
	local move = { op = "move", gid = "post", parent = "shed", expect = "root" }
	local replace = { op = "replace", gid = "post", class = "MeshPart" }
	local delete = { op = "delete", gid = "post", class = "Part", name = "Post", parent = "root" }
	local renameShed = { op = "set", gid = "shed", prop = "Name", value = str("Barn"), expect = str("Shed") }
	-- `from`: what Link points at when the plan reads the place, by its path; `to`: where main has it
	-- (none: main clears it); `want`: the GateId it must point at in the end; `code`: what the land's
	-- code did before the units; `person`: what someone does after the plan's read
	local cases = {
		{ "renamed, main keeps it on it", yard = { rename }, main = { post = { "Part", "Pole" } }, to = "Workspace.Yard.Pole", want = "post" },
		{ "renamed, main has another", yard = { rename }, main = { post = { "Part", "Pole" } }, to = "Workspace.Yard.Lamp", want = "lamp" },
		{ "renamed, main has none", yard = { rename }, main = { post = { "Part", "Pole" } } },
		{ "moved, main keeps it on it", yard = { move }, main = { post = { "Part", "Post", true } }, to = "Workspace.Yard.Shed.Post", want = "post" },
		{ "moved, main has another", yard = { move }, main = { post = { "Part", "Post", true } }, to = "Workspace.Yard.Lamp", want = "lamp" },
		{ "replaced under another name, main keeps it on it", yard = { replace }, main = { post = { "MeshPart", "Pole" } }, to = "Workspace.Yard.Pole", want = "post" },
		{ "replaced under another name, main has another", yard = { replace }, main = { post = { "MeshPart", "Pole" } }, to = "Workspace.Yard.Lamp", want = "lamp" },
		{ "replaced under another name, main has none", yard = { replace }, main = { post = { "MeshPart", "Pole" } } },
		{ "deleted, main has another", yard = { delete }, main = {}, to = "Workspace.Yard.Lamp", want = "lamp" },
		{ "what holds it renamed, main keeps it on it", from = "Workspace.Yard.Shed.Shelf", yard = { renameShed }, main = { post = { "Part", "Post" }, shed = "Barn" }, to = "Workspace.Yard.Barn.Shelf", want = "shelf" },
		{ "a module the code deleted, main has the new one", from = "ReplicatedStorage.Old", code = "delete", to = "ReplicatedStorage.New", want = "new" },
		{ "a module the code deleted, main has none", from = "ReplicatedStorage.Old", code = "delete" },
		{ "a module the code made anew, main has another", from = "ReplicatedStorage.Old", code = "anew", to = "ReplicatedStorage.New", want = "new" },
		-- a person's
		{ "pointed elsewhere by a person", yard = { rename }, main = { post = { "Part", "Pole" } }, to = "Workspace.Yard.Pole", person = "sign", want = "sign", now = "Workspace.Yard.Sign" },
		{ "pointed elsewhere by a person, and main has none", yard = { move }, main = { post = { "Part", "Post", true } }, person = "sign", want = "sign", now = "Workspace.Yard.Sign" },
		{ "cleared by a person", yard = { rename }, main = { post = { "Part", "Pole" } }, to = "Workspace.Yard.Pole", person = "none", now = "(empty)" },
		{ "cleared by a person, its module deleted by the code", from = "ReplicatedStorage.Old", code = "delete", to = "ReplicatedStorage.New", person = "none", now = "(empty)" },
		{ "pointed elsewhere by a person, nothing else changed", to = "Workspace.Yard.Lamp", person = "sign", want = "sign", now = "Workspace.Yard.Sign" },
		{ "pointed by a person where main has it", to = "Workspace.Yard.Lamp", person = "lamp", want = "lamp" },
		{ "cleared by a person, and main has none", person = "none" },
	}
	for _, case in cases do
		for _, first in { "Road", "Yard" } do
			local at = yardOf(WS)
			local road = unit("Road", WS)
			local link = make("ObjectValue", "Link", road, nil, { GateId = "link" })
			BLOBS.Road = SERIALIZE_TEXT({ road })
			BLOBS.Yard = SERIALIZE_TEXT({ yardOf(nil, case.main or { post = { "Part", "Post" } }).yard })
			local old = make("ModuleScript", "Old", RS, nil, { GateId = "old" })
			make("ModuleScript", "New", RS, nil, { GateId = "new" })
			local from = case.from or "Workspace.Yard.Post"
			link.Value = (resolveUnitPath(from))
			local units = {
				Road = spec(road, "Road", {}, { { instance = "link", property = "Value", target = case.to, check = true, expect = from } }),
				Yard = spec(at.yard, "Yard", case.yard or {}, {}),
			}
			if case.code then
				old:Destroy()
			end
			if case.code == "anew" then
				make("ModuleScript", "Old", RS, nil, { GateId = "old" })
			end
			if case.person then
				link.Value = at[case.person]
			end
			local r = runWorld("s", 1, { kind = "apply", shared = true, units = if first == "Road" then { units.Road, units.Yard } else { units.Yard, units.Road } })
			local ours, other = r[if first == "Road" then 1 else 2], r[if first == "Road" then 2 else 1]
			local v = link.Value
			local got = if v == nil then "nothing" elseif v:IsDescendantOf(game) then tostring(gidOf(v)) else "one that is gone"
			local what = case[1] .. " (" .. first .. " first)"
			local failed = other.error or ours.error
			for _, x in other.results or {} do
				failed = failed or x.reason
			end
			check(failed == nil, what .. ": both units go in (" .. tostring(failed) .. ")")
			check(got == (case.want or "nothing"), what .. ": the reference points at " .. (case.want or "nothing") .. " (" .. got .. ")")
			local c = ours.refsContended and ours.refsContended[1]
			local said = if c then c.path .. ": main has " .. c.ours .. ", now " .. c.now else "nothing"
			check(said == (if case.now then "Workspace.Road.Link: main has " .. (case.to or "(empty)") .. ", now " .. case.now else "nothing"), what .. ": what it reports as a person's (" .. said .. ")")
			for _, u in { at.yard, road } do
				u:Destroy()
			end
			for _, m in RS:GetChildren() do
				m:Destroy()
			end
		end
	end
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

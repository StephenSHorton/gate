-- Runs after the plugin (see prelude.luau): gate copy refresh --paths (feature refreshPaths) in
-- an agent's copy. A refresh apply replaces the marked unit whole, or (byPath) the instance at
-- the path marked or not, or inserts it at the path; a subtree that isn't a unit (noStamp) is
-- never stamped; a copy edit since gate's read (expectFp) refuses with nothing changed.

do
	local WS = game:GetService("Workspace")
	rawset(game, "PlaceId", 0)
	IS_COPY, COPY_ID, session = true, "a", "s"
	game:GetService("CollectionService")._extra.GetTagged = function(_, tag)
		local out = {}
		for _, d in game:GetDescendants() do
			if d:HasTag(tag) then
				table.insert(out, d)
			end
		end
		return out
	end

	local unit = make("Folder", "Shelf", WS, nil, { GateUnit = "shelf", GateId = "root" })
	unit:AddTag("GateUnit")
	make("Part", "Sign", unit, nil, { GateId = "sign" })
	local loose = make("Folder", "Loose", WS)
	make("Part", "Brick", loose)
	local other = make("Part", "Other", WS)

	-- what the shared place holds: the shelf with a lamp, a loose folder with a stone, a dock
	local function blob(class, name, attrs, kids)
		local root = make(class, name, nil, nil, attrs)
		for _, k in kids do
			make("Part", k, root)
		end
		local text = SERIALIZE_TEXT({ root })
		root:Destroy()
		return text
	end
	BLOBS.shelf = blob("Folder", "Shelf", { GateUnit = "shelf", GateId = "root" }, { "Sign", "Lamp" })
	BLOBS["path~2"] = blob("Folder", "Loose", {}, { "Stone" })
	BLOBS["path~3"] = blob("Folder", "Dock", {}, { "Crate" })

	local function apply(units)
		UPLOADS = {}
		return runWorld("s", 1, { kind = "apply", units = units })
	end
	local function spec(id, path, extra)
		local u = { id = id, path = path, refresh = true, blob = true, refs = {}, joints = {} }
		for k, v in extra or {} do
			u[k] = v
		end
		return u
	end

	-- gate's read of the copy: a unit it never marked reads by its path, and says so
	local bare = make("Folder", "Bare", WS)
	local got = runWorld("s", 1, { kind = "read", units = { { id = "bare", path = "Workspace.Bare", byPath = true }, { id = "shelf", path = "Workspace.Shelf", byPath = true }, { id = "gone", path = "Workspace.Gone", byPath = true } } })
	check(got[1].found == true and got[1].unmarked == true and got[1].fp ~= nil and bare:GetAttribute("GateUnit") == nil, "refresh: an unmarked unit is read, never marked")
	check(got[2].found == true and got[2].unmarked == nil and got[3].found == false, "refresh: a marked unit and a missing one read as before")
	-- what the bytes don't hold: references and joints to outside the unit, and (apart) a recorded
	-- reference whose target isn't in this copy
	local link = make("ObjectValue", "Link", unit, { Value = other }, { GateId = "link" })
	make("ObjectValue", "Lost", unit, nil, { GateId = "lost" })
	local old = { { instance = "lost", property = "Value", target = "Workspace.Gone" }, { instance = "link", property = "Value", target = "Workspace.Loose" } }
	got = runWorld("s", 1, { kind = "read", units = { { id = "shelf", path = "Workspace.Shelf", byPath = true, oldRefs = old } } })
	check(#got[1].refs == 1 and got[1].refs[1].target == "Workspace.Other" and type(got[1].joints) == "table", "refresh: the copy's read lists its outside references " .. encodeJson(got[1]))
	check(#got[1].keptRefs == 1 and got[1].keptRefs[1].instance == "lost", "refresh: and the recorded one it can't hold")
	link:Destroy()
	unit:FindFirstChild("Lost"):Destroy()
	-- content made in the copy and never uploaded: the swap would lose it, so the read names it
	local made = make("MeshPart", "Made", unit, { MeshContent = { SourceType = { Name = "Object" } } })
	got = runWorld("s", 1, { kind = "read", units = { { id = "shelf", path = "Workspace.Shelf", byPath = true } } })
	check(type(got[1].unuploaded) == "table" and got[1].unuploaded[1].path == "Shelf.Made", "refresh: the copy's read names content that isn't uploaded")
	made:Destroy()
	-- another unit at the path, and a unit marked twice: not read by path, the reason said
	bare:SetAttribute("GateUnit", "other")
	local twice = make("Folder", "Shelf2", WS, nil, { GateUnit = "shelf" })
	twice:AddTag("GateUnit")
	got = runWorld("s", 1, { kind = "read", units = { { id = "bare", path = "Workspace.Bare", byPath = true }, { id = "shelf", path = "Workspace.Shelf", byPath = true } } })
	check(got[1].found == false and got[1].unmarked == nil and string.find(got[1].why or "", "marked as unit other", 1, true) ~= nil, "refresh: another unit at the path isn't read " .. tostring(got[1].why))
	check(got[2].found == false and got[2].unmarked == nil and string.find(got[2].why or "", "several instances are marked", 1, true) ~= nil, "refresh: a unit marked twice isn't read " .. tostring(got[2].why))
	twice:Destroy()
	bare:Destroy()

	-- a copy edit since gate's read: refused, nothing changed
	local rs = apply({ spec("shelf", "Workspace.Shelf", { expectFp = "not-it" }) })
	check(rs[1].error ~= nil and unit.Parent == WS and WS:FindFirstChild("Shelf") == unit, "refresh: expectFp refuses and leaves the unit " .. tostring(rs[1].error))

	rs = apply({
		spec("shelf", "Workspace.Shelf"),
		spec("path~2", "Workspace.Loose", { byPath = true, noStamp = true }),
		spec("path~3", "Workspace.Yard.Dock", { byPath = true, noStamp = true }),
	})
	for k = 1, 3 do
		check(rs[k].error == nil and rs[k].found == true and rs[k].blob == true, "refresh: unit " .. k .. " swapped and serialized " .. tostring(rs[k].error))
	end
	local shelf = WS:FindFirstChild("Shelf")
	check(shelf ~= unit and unit.Parent == nil and shelf and shelf:FindFirstChild("Lamp") ~= nil, "refresh: the marked unit replaced whole")
	local stamped = stamps()
	check(stamped.shelf == rs[1].fp, "refresh: the unit is stamped")
	check(stamped["path~2"] == nil and stamped["path~3"] == nil, "refresh: subtrees that aren't units aren't stamped")
	local newLoose = WS:FindFirstChild("Loose")
	check(loose.Parent == nil and newLoose and newLoose:FindFirstChild("Stone") ~= nil and newLoose:GetAttribute("GateUnit") == nil, "refresh: byPath replaced the unmarked subtree, unmarked")
	local yard = WS:FindFirstChild("Yard")
	local dock = yard and yard:FindFirstChild("Dock")
	check(dock ~= nil and dock:FindFirstChild("Crate") ~= nil and yard:GetAttribute("GateFolder") == true, "refresh: inserted at the path, its folder made")
	check(other.Parent == WS, "refresh: the rest of the copy untouched")

	-- never in the real place
	IS_COPY, COPY_ID = false, ""
	rawset(game, "PlaceId", 1)
	rs = apply({ spec("shelf", "Workspace.Shelf") })
	check(rs[1].error ~= nil and WS:FindFirstChild("Shelf") == shelf, "refresh: refused outside a copy")
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

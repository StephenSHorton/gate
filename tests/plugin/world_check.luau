-- Runs after the plugin (see prelude.luau): reclaim's world check in an agent's copy (features
-- worldCheck, stampAfter). The baseline is taken once; a check read serializes each unit once,
-- uploads, writes and marks nothing, and sees outside references the bytes can't; a pull with
-- stampAfter leaves the stamp to the CLI, whose stamp-only apply stamps only what still holds the
-- pulled fingerprint.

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
	local bare = make("Folder", "Bare", WS)
	make("Part", "Brick", bare)
	local other = make("Part", "Other", WS)
	local units = { { id = "shelf", path = "Workspace.Shelf" }, { id = "bare", path = "Workspace.Bare" }, { id = "gone", path = "Workspace.Gone" } }

	-- serve's begin answers, from the test
	local http = game:GetService("HttpService")
	local inner = http._extra.RequestAsync
	local BEGIN = nil
	http._extra.RequestAsync = function(self, req)
		if string.find(req.Url, "/gate/begin", 1, true) then
			return { Success = true, StatusCode = 200, Body = BEGIN }
		end
		return inner(self, req)
	end
	local worldBase = { units = units, terrain = { boxes = {} } }

	-- the launch's first begin carried no worldBase (serve found no world then): no baseline, and
	-- none later either, since edits made meanwhile would read as the copy's file
	check(WorldMirror.check.base == nil and not WorldMirror.check.begun, "check: no baseline before begin")
	BEGIN = encodeJson({ session = "s1" })
	check(begin() == true and WorldMirror.check.begun == true and WorldMirror.check.base == nil, "check: a begin without worldBase takes none")
	BEGIN = encodeJson({ session = "s2", worldBase = worldBase })
	check(begin() == true and WorldMirror.check.base == nil, "check: a later begin never takes the baseline")

	-- a new launch: its first begin takes it, of units marked or at their path
	WorldMirror.check.begun = false
	BEGIN = encodeJson({ session = "s", worldBase = worldBase })
	check(begin() == true, "check: begun")
	local base = WorldMirror.check.base
	check(base and base.units.shelf and base.units.bare and base.units.gone == nil, "check: the baseline holds what is there")
	check(bare:GetAttribute("GateUnit") == nil, "check: the baseline marks nothing")

	-- a check read: nothing changed reads as the baseline, nothing uploaded, marked or stamped
	UPLOADS = {}
	local got = runWorld("s", 1, { kind = "read", check = true, units = units })
	check(got[1].found == true and got[1].fp == base.units.shelf.fp and got[1].base == got[1].fp and got[1].side == got[1].baseSide, "check: untouched reads as its baseline " .. encodeJson(got[1]))
	check(got[2].found == true and got[2].unmarked == true and got[2].stamp == nil and got[2].base == got[2].fp, "check: an unmarked root reads by its path")
	check(got[3].found == false and got[3].why == nil, "check: nothing at a path is nothing to lose")
	check(next(UPLOADS) == nil and bare:GetAttribute("GateUnit") == nil and stamps().shelf == nil, "check: nothing uploaded, marked or stamped")

	-- an edit, and an outside reference the bytes can't show
	local added = make("Part", "Lamp", unit, nil, { GateId = "lamp" })
	got = runWorld("s", 1, { kind = "read", check = true, units = { units[1] } })
	check(got[1].fp ~= got[1].base, "check: an edit since the baseline reads as one")
	added:Destroy()
	local link = make("ObjectValue", "Link", unit, { Value = other }, { GateId = "link" })
	got = runWorld("s", 1, { kind = "read", check = true, units = { units[1] } })
	check(got[1].side ~= got[1].baseSide and #got[1].refs == 1 and got[1].refs[1].target == "Workspace.Other", "check: an outside reference changes its side " .. encodeJson(got[1].refs))
	link:Destroy()

	-- a session lost and begun again in the same Studio: the baseline stays the launch's
	local edit = make("Part", "Edit", unit, nil, { GateId = "edit" })
	check(begin() == true and WorldMirror.check.base == base and base.units.shelf.fp == got[1].base, "check: a second begin keeps the launch's baseline")
	edit:Destroy()

	-- terrain: each box's and the slot table's baseline comes back with the read
	local box = { id = "0_0_0", corner = { 0, 0, 0 } }
	TERRAIN_VOXELS = {}
	TERRAIN_SET(1, 1, 1, 2, 1, 0)
	WorldMirror.check.base = nil
	WorldMirror.check.takeBase({ units = {}, terrain = { boxes = { box } } }, "s")
	local tb = WorldMirror.check.base
	check(type(tb.boxes["0_0_0"]) == "string" and type(tb.slots) == "table", "check: the baseline holds the box and the slots")
	UPLOADS = {}
	local rs = runWorld("s", 9, { kind = "read", units = {}, terrain = { boxes = { { id = box.id, corner = box.corner, have = true } }, slots = true } })
	local boxR, slotsR = nil, nil
	for _, x in rs do
		if x.unit == "0_0_0" then
			boxR = x
		elseif x.unit == TerrainBoxes.SLOTS then
			slotsR = x
		end
	end
	check(boxR and boxR.fp == tb.boxes["0_0_0"] and boxR.base == boxR.fp and boxR.blob == nil and next(UPLOADS) == nil, "check: a box reads as its baseline, nothing uploaded " .. encodeJson(boxR))
	check(slotsR and slotsR.base == tb.slots, "check: the slot table comes with its baseline")
	TERRAIN_SET(2, 1, 1, 2, 1, 0)
	rs = runWorld("s", 10, { kind = "read", units = {}, terrain = { boxes = { { id = box.id, corner = box.corner, have = true } } } })
	check(rs[1].fp ~= rs[1].base, "check: a box painted since reads as changed")
	WorldMirror.check.base = base

	-- a pull with stampAfter: serialized and uploaded, but the stamp waits for the CLI
	local r = { unit = "shelf" }
	finishUnit("s", 2, "pull", { id = "shelf", path = "Workspace.Shelf", stampAfter = true }, false, { root = unit, refs = {} }, r)
	check(r.stampAfter == true and r.fp ~= nil and stamps().shelf == nil, "check: a stampAfter pull doesn't stamp " .. encodeJson(r))
	local pulled = r.fp
	-- the CLI wrote the files: its stamp-only apply stamps what still holds the pulled fingerprint
	local rs = runWorld("s", 3, { kind = "apply", units = { { id = "shelf", path = "Workspace.Shelf", stamp = pulled } } })
	check(rs[1].stamped == true and stamps().shelf == pulled, "check: stamped after the write " .. encodeJson(rs[1]))
	-- edited between the pull and the stamp: the old stamp stays
	make("Part", "Late", unit, nil, { GateId = "late" })
	rs = runWorld("s", 4, { kind = "apply", units = { { id = "shelf", path = "Workspace.Shelf", stamp = "not-it" } } })
	check(rs[1].stamped == false and stamps().shelf == pulled, "check: a unit changed since the pull isn't stamped")
	-- a pull without stampAfter (an older CLI) stamps as before
	r = { unit = "shelf" }
	finishUnit("s", 5, "pull", { id = "shelf", path = "Workspace.Shelf" }, false, { root = unit, refs = {} }, r)
	check(r.stampAfter == nil and stamps().shelf == r.fp, "check: an older CLI's pull stamps at once")
	-- ...but that stamp came before any file was written: check reads say it isn't trusted
	local shelfOnly = { { id = "shelf", path = "Workspace.Shelf" } }
	rs = runWorld("s", 6, { kind = "read", check = true, units = shelfOnly })
	check(rs[1].stamp == r.fp and rs[1].stampTrusted == false, "check: an older CLI's pull stamp reads untrusted " .. encodeJson(rs[1]))
	-- a stamp after the write (the stamp-only apply) is trusted again
	rs = runWorld("s", 7, { kind = "apply", units = { { id = "shelf", path = "Workspace.Shelf", stamp = r.fp } } })
	check(rs[1].stamped == true, "check: stamped after the write " .. encodeJson(rs[1]))
	rs = runWorld("s", 8, { kind = "read", check = true, units = shelfOnly })
	check(rs[1].stamp == r.fp and rs[1].stampTrusted == nil, "check: a stamp after the write reads trusted " .. encodeJson(rs[1]))
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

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

	-- the baseline: units marked or at their path, once
	check(WorldMirror.check.base == nil, "check: no baseline before begin")
	WorldMirror.check.takeBase({ units = units }, "s")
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
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

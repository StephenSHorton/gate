-- Runs after the plugin (see prelude.luau): the world mirror's dirty tracking (src/world/mirror.rs,
-- feature worldMirror). Off (serve hands no units), nothing is connected or tracked. On, an edit
-- to a landed unit only sets a flag (nothing serialized), the next scripts post carries it, and
-- a mirror read under a land lease serializes nothing. Never in a copy.

do
	local WS = game:GetService("Workspace")
	local SS = game:GetService("ServerStorage")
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
	local unit = make("Model", "Shelf", WS, nil, { GateUnit = "shelf", GateId = "root" })
	unit:AddTag("GateUnit")
	local sign = make("Part", "Sign", unit, nil, { GateId = "sign" })
	local other = make("Part", "Elsewhere", WS)
	local base = LIVE_CONNECTIONS
	local function postNow(): boolean
		return post("s", {}, {}, {}, false, {}, {}, {})
	end
	local on = encodeJson({ ok = true, worldMirror = { units = { { id = "shelf", path = "Workspace.Shelf" } }, budget = { instances = 100 } } })

	-- off: serve's answer names no units, so nothing is connected and an edit is never seen
	SCRIPTS_ANSWER = '{"ok":true}'
	check(postNow(), "off: the post goes")
	sign.Transparency = 0.5
	check(LIVE_CONNECTIONS == base and next(WorldMirror.units) == nil and next(WorldMirror.dirty) == nil, "off: nothing connected, nothing tracked")
	check(POSTS[#POSTS].worldDirty == nil, "off: the post lists no dirty units")

	-- on: the unit's instances get signals; an edit only marks it (nothing serialized)
	SCRIPTS_ANSWER = on
	postNow()
	check(LIVE_CONNECTIONS > base and WorldMirror.units.shelf ~= nil and WorldMirror.units.shelf.root == unit, "on: the landed unit is watched")
	local serialized = SERIALIZED
	other.Transparency = 0.3
	check(next(WorldMirror.dirty) == nil, "an edit outside every unit marks nothing")
	sign.Transparency = 0.7
	check(WorldMirror.dirty.shelf == true and SERIALIZED == serialized and UPLOADS.shelf == nil, "an edit marks the unit and serializes nothing")
	-- the next post carries it, and it is clear again
	postNow()
	local sent = POSTS[#POSTS].worldDirty
	check(type(sent) == "table" and sent[1] == "shelf" and #sent == 1 and next(WorldMirror.dirty) == nil, "the post carries the dirty unit")
	-- attributes, added and removed instances, and changes to an added one
	sign:SetAttribute("Note", "x")
	check(WorldMirror.dirty.shelf == true, "an attribute marks it")
	WorldMirror.take()
	local lamp = make("Part", "Lamp", unit)
	check(WorldMirror.dirty.shelf == true, "an added instance marks it")
	WorldMirror.take()
	lamp.Transparency = 1
	check(WorldMirror.dirty.shelf == true, "an edit to an added instance marks it")
	WorldMirror.take()
	local conns = LIVE_CONNECTIONS
	lamp:Destroy()
	check(WorldMirror.dirty.shelf == true and LIVE_CONNECTIONS < conns, "a removed instance marks it and its signals go")
	-- a post serve refuses puts the dirty units back for the next one
	SCRIPTS_FAIL = true
	local okSend = postNow()
	SCRIPTS_FAIL = false
	check(not okSend and POSTS[#POSTS].worldDirty[1] == "shelf" and WorldMirror.dirty.shelf == true, "a post that didn't go keeps the unit dirty")
	WorldMirror.take()
	check(SERIALIZED == serialized, "dirty tracking never serialized")

	-- over the instance budget: no signal per instance (the mirror never reads it)
	SCRIPTS_ANSWER = '{"ok":true}'
	postNow()
	check(LIVE_CONNECTIONS == base, "off again: every signal let go")
	SCRIPTS_ANSWER = encodeJson({ ok = true, worldMirror = { units = { { id = "shelf", path = "Workspace.Shelf" } }, budget = { instances = 1 } } })
	postNow()
	sign.Transparency = 0.2
	check(next(WorldMirror.dirty) == nil, "over the budget: an instance's own edit isn't watched")
	make("Part", "Crate", unit)
	check(WorldMirror.dirty.shelf == true, "over the budget: an added instance still marks it")
	WorldMirror.take()
	-- ... and shrunk back under it: watched whole again, and dirty (its edits went unseen)
	SCRIPTS_ANSWER = encodeJson({ ok = true, worldMirror = { units = { { id = "shelf", path = "Workspace.Shelf" } }, budget = { instances = 2 } } })
	postNow()
	WorldMirror.take()
	check(WorldMirror.units.shelf.over == true, "three instances are over a budget of two")
	for _, c in unit:GetChildren() do
		if c.Name == "Crate" then
			c:Destroy()
		end
	end
	WorldMirror.take()
	postNow()
	check(WorldMirror.units.shelf.over == false and WorldMirror.dirty.shelf == true, "back under the budget: looked at again and dirty")
	WorldMirror.take()
	sign.Transparency = 0.25
	check(WorldMirror.dirty.shelf == true, "back under the budget: an instance's own edit marks it")
	WorldMirror.take()

	-- the root leaves the place, is edited meanwhile and comes back (an undo): dirty when found
	SCRIPTS_ANSWER = on
	postNow()
	unit.Parent = nil
	postNow()
	check(WorldMirror.units.shelf.root == nil, "a root out of the place is let go")
	WorldMirror.take()
	sign.Transparency = 0.6
	unit.Parent = WS
	postNow()
	check(WorldMirror.units.shelf.root == unit and WorldMirror.dirty.shelf == true, "a root found again is dirty")
	WorldMirror.take()
	postNow()
	check(next(WorldMirror.dirty) == nil, "found once, not marked again")
	-- another instance carries the mark now: that one is watched, and dirty
	local twin = make("Model", "Shelf", WS, nil, { GateUnit = "shelf", GateId = "root" })
	twin:AddTag("GateUnit")
	postNow()
	check(next(WorldMirror.dirty) == nil, "two marked instances: neither is read")
	unit:RemoveTag("GateUnit")
	unit:SetAttribute("GateUnit", nil)
	WorldMirror.take()
	postNow()
	check(WorldMirror.units.shelf.root == twin and WorldMirror.dirty.shelf == true, "the mark moved: its new holder is watched and dirty")
	WorldMirror.take()
	twin:Destroy()
	unit:SetAttribute("GateUnit", "shelf")
	unit:AddTag("GateUnit")
	postNow()
	WorldMirror.take()

	-- a mirror read (serve's own) serializes nothing while a land lease is held
	SCRIPTS_ANSWER = on
	postNow()
	local function mirrorRead()
		UPLOADS = {}
		return runWorld("s", 1, { kind = "read", shared = true, live = { budget = { instances = 100, bytes = 1e9 }, mirror = true }, units = { { id = "shelf", path = "Workspace.Shelf" } } })
	end
	SS:SetAttribute("GateLandLease_abc", encodeJson({ holder = "PC-B", landId = "l1", ["until"] = 1e12 }))
	serialized = SERIALIZED
	local rs = mirrorRead()
	check(rs[1].leased == true and rs[1].found == false and UPLOADS.shelf == nil and SERIALIZED == serialized, "a mirror read under a land lease serializes nothing")
	SS:SetAttribute("GateLandLease_abc", nil)
	rs = mirrorRead()
	check(rs[1].found == true and rs[1].leased == nil and UPLOADS.shelf ~= nil, "without the lease the mirror read serializes " .. tostring(rs[1].error))
	check(sign:GetAttribute("GateId") == "sign" and #CollectionService:GetTagged("GateUnit") == 1, "a mirror read writes nothing")

	-- never in a copy, whatever serve says
	IS_COPY = true
	WorldMirror.set({ units = { { id = "shelf", path = "Workspace.Shelf" } } })
	check(next(WorldMirror.units) == nil and LIVE_CONNECTIONS == base, "a copy watches nothing")
	IS_COPY = false
	SCRIPTS_ANSWER = nil
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

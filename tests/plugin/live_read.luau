-- Runs after the plugin (see prelude.luau): the live read (src/world/live.rs, feature liveRead)
-- and gate world pull --from shared (feature pullShared) in the real place. A live read writes
-- nothing (no ids, no marks), honours the budget and byPath; a shared pull never marks an
-- unmarked unit, sets ids only under the land lease it names, and none for a refused unit.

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

	local unit = make("Folder", "Shelf", WS, nil, { GateUnit = "shelf", GateId = "root" })
	unit:AddTag("GateUnit")
	make("Part", "Sign", unit, nil, { GateId = "sign" })
	local lamp = make("Part", "Lamp", unit)
	local loose = make("Folder", "Loose", WS)
	make("Part", "Brick", loose)

	local function read(units, live)
		UPLOADS = {}
		return runWorld("s", 1, { kind = "read", shared = true, live = live, units = units })
	end
	local shelf = { id = "shelf", path = "Workspace.Shelf" }

	-- a live read: bytes and both sidecars, nothing written
	local rs = read({ shelf }, { budget = { instances = 100, bytes = 1e9 } })
	local r = rs[1]
	check(r.found == true and r.error == nil and UPLOADS.shelf ~= nil, "live read: serialized and uploaded " .. tostring(r.error))
	check(type(r.joints) == "table" and type(r.refs) == "table" and r.path == "Workspace.Shelf", "live read: refs and joints sidecars")
	check(lamp:GetAttribute("GateId") == nil, "live read: no ids given")

	-- over the budget's instances: not serialized at all
	rs = read({ shelf }, { budget = { instances = 2, bytes = 1e9 } })
	r = rs[1]
	check(r.found == true and type(r.overBudget) == "table" and r.overBudget.instances == 3 and r.overBudget.limit == 2 and UPLOADS.shelf == nil, "live read: over the instance budget, not serialized")
	-- over its bytes: serialized, not uploaded
	rs = read({ shelf }, { budget = { instances = 100, bytes = 1 } })
	r = rs[1]
	check(type(r.overBudget) == "table" and r.overBudget.bytes ~= nil and UPLOADS.shelf == nil, "live read: over the byte budget, not uploaded")

	-- byPath: any subtree, never marked; without `live` it is a land's read and wants the mark
	rs = read({ { id = "loose", path = "Workspace.Loose", byPath = true } }, {})
	check(rs[1].found == true and UPLOADS.loose ~= nil and loose:GetAttribute("GateUnit") == nil and not loose:HasTag("GateUnit"), "live read: byPath reads an unmarked subtree and leaves it unmarked")
	rs = read({ { id = "loose", path = "Workspace.Loose", byPath = true } }, nil)
	check(rs[1].found == false and loose:GetAttribute("GateUnit") == nil, "a land's read doesn't take byPath")

	-- a shared pull: serve gives the lamp an id
	local lease = { name = "GateLandLease_abc", landId = "pull-1" }
	local refuse = false
	WORLD_IDS = function(req)
		local set, refused = {}, {}
		for k, n in req.nodes do
			if n.name == "Lamp" then
				table.insert(set, { k - 1, "lamp1" })
			end
		end
		if refuse then
			table.insert(refused, { 1, "holds GateId sign like 1 other instance(s)" })
		end
		return { set = set, refused = refused }
	end
	local function pull(units, l)
		UPLOADS = {}
		return runWorld("s", 1, { kind = "pull", shared = true, lease = l, units = units })
	end

	-- without the lease in the place: no id set
	rs = pull({ shelf }, lease)
	check(string.find(rs[1].error or "", "land lease", 1, true) ~= nil and lamp:GetAttribute("GateId") == nil, "shared pull: no ids without the lease " .. tostring(rs[1].error))
	-- the lease is another land's: still none
	SS:SetAttribute(lease.name, encodeJson({ holder = "PC-B", landId = "other", ["until"] = 1e12 }))
	rs = pull({ shelf }, lease)
	check(rs[1].error ~= nil and lamp:GetAttribute("GateId") == nil, "shared pull: no ids under another land's lease")
	-- refused (a duplicate): nothing set even under the lease
	SS:SetAttribute(lease.name, encodeJson({ holder = "PC-A", landId = "pull-1", ["until"] = 1e12 }))
	refuse = true
	rs = pull({ shelf }, lease)
	check(#(rs[1].refused or {}) == 1 and lamp:GetAttribute("GateId") == nil, "shared pull: a refused unit gets no ids")
	refuse = false
	-- under the lease: the id goes in, then the unit is serialized
	rs = pull({ shelf }, lease)
	r = rs[1]
	check(r.error == nil and r.idsSet == 1 and lamp:GetAttribute("GateId") == "lamp1" and r.found == true and UPLOADS.shelf ~= nil, "shared pull: ids under the lease, then serialized " .. tostring(r.error))
	check(type(r.joints) == "table" and type(r.refs) == "table", "shared pull: sidecars")

	-- content made in the shared Studio and never uploaded (it serializes as None): a live read
	-- lists it; a pull gives no id and serializes nothing, an adopt doesn't mark the unit either
	local made = make("MeshPart", "Made", unit, { MeshContent = { SourceType = { Name = "Object" } } })
	lamp:SetAttribute("GateId", nil)
	local function lists(x, path)
		return type(x.unuploaded) == "table" and #x.unuploaded == 1 and x.unuploaded[1].path == path and x.unuploaded[1].property == "MeshContent" and x.unuploaded[1].kind == "Object"
	end
	r = read({ shelf }, {})[1]
	check(r.found == true and lists(r, "Shelf.Made") and UPLOADS.shelf ~= nil, "live read: lists content that isn't uploaded " .. encodeJson(r))
	r = read({ { id = "x", path = "Workspace.Shelf", byPath = true } }, {})[1]
	check(lists(r, "Shelf.Made"), "live read: byPath lists it too " .. encodeJson(r))
	r = pull({ shelf }, lease)[1]
	check(lists(r, "Shelf.Made") and string.find(r.error or "", "Object MeshContent at Shelf.Made", 1, true) ~= nil and UPLOADS.shelf == nil, "shared pull: refused " .. encodeJson(r))
	check(lamp:GetAttribute("GateId") == nil and made:GetAttribute("GateId") == nil, "shared pull: no id set in a unit it refuses for content")
	-- content that appears while serve gives the ids counts too
	made.MeshContent = { SourceType = { Name = "None" } }
	local ids = WORLD_IDS
	WORLD_IDS = function(req)
		made.MeshContent = { SourceType = { Name = "Object" } }
		return ids(req)
	end
	r = pull({ shelf }, lease)[1]
	check(lists(r, "Shelf.Made") and lamp:GetAttribute("GateId") == nil, "shared pull: checked right before the ids " .. encodeJson(r))
	WORLD_IDS = ids
	local hand = make("Folder", "Hand", WS)
	local brick = make("Part", "Brick", hand)
	local roof = make("MeshPart", "Roof", hand, { MeshContent = { SourceType = { Name = "Object" } } })
	WORLD_IDS = function(req)
		local set = {}
		for k in req.nodes do
			table.insert(set, { k - 1, "h" .. k })
		end
		return { set = set, refused = {} }
	end
	local function adopt()
		UPLOADS = {}
		return runWorld("s", 1, { kind = "adopt", shared = true, units = { { id = "hand", path = "Workspace.Hand", adopt = true } } })[1]
	end
	r = adopt()
	check(lists(r, "Hand.Roof") and UPLOADS.hand == nil, "adopt: refused " .. encodeJson(r))
	check(hand:GetAttribute("GateUnit") == nil and not hand:HasTag("GateUnit") and hand:GetAttribute("GateId") == nil and brick:GetAttribute("GateId") == nil, "adopt: no mark and no id in a unit it refuses")
	roof.MeshContent = { SourceType = { Name = "Uri" } }
	r = adopt()
	check(r.error == nil and r.unuploaded == nil and r.idsSet == 3 and hand:GetAttribute("GateUnit") == "hand" and hand:HasTag("GateUnit") and UPLOADS.hand ~= nil, "adopt: uploaded content adopts " .. encodeJson(r))
	check(table.find(r.features, "unuploaded") ~= nil, "adopt: says it checks")
	hand:Destroy()
	-- another instance took the path while serve gave the ids: refused, and neither is marked
	local stall, thief = make("Folder", "Stall", WS), nil
	local hands = WORLD_IDS
	WORLD_IDS = function(req)
		stall.Name = "Old"
		thief = make("Folder", "Stall", WS)
		return hands(req)
	end
	r = runWorld("s", 1, { kind = "adopt", shared = true, units = { { id = "stall", path = "Workspace.Stall", adopt = true } } })[1]
	check(string.find(r.error or "", "moved while gate read it", 1, true) ~= nil, "adopt: refused when the unit moved " .. encodeJson(r))
	check(thief:GetAttribute("GateUnit") == nil and not thief:HasTag("GateUnit") and stall:GetAttribute("GateUnit") == nil and stall:GetAttribute("GateId") == nil, "adopt: no mark on what took its path")
	stall:Destroy()
	thief:Destroy()
	made:Destroy()
	WORLD_IDS = ids
	pull({ shelf }, lease)
	-- a recorded reference whose target the shared place lacks is kept; a live read says what it
	-- can't record (two instances at the target's path)
	local link = make("ObjectValue", "Link", unit, nil, { GateId = "link" })
	local withRefs = { id = "shelf", path = "Workspace.Shelf", oldRefs = { { instance = "link", property = "Value", target = "ReplicatedStorage.Gone" } } }
	rs = pull({ withRefs }, lease)
	r = rs[1]
	check(#r.refs == 1 and r.refs[1].target == "ReplicatedStorage.Gone" and string.find(table.concat(r.warnings, " "), "isn't in the shared place", 1, true) ~= nil, "shared pull: a reference to a target the place lacks is kept " .. tostring(r.error))
	make("Folder", "Twin", WS)
	link.Value = make("Folder", "Twin", WS)
	rs = read({ shelf }, {})
	check(#rs[1].refs == 0 and string.find(table.concat(rs[1].warnings or {}, " "), "isn't recorded: 2 instances are at Workspace.Twin", 1, true) ~= nil, "live read: a reference no path names is a warning")
	-- a recorded joint whose outside part the place lacks (no land could make it) is kept; one
	-- whose parts are all there and that is gone was deleted; one with a part of the unit gone too
	make("Part", "Wall", WS)
	local function joint(name, part0, part1)
		return { class = "Weld", name = name, parent = "sign", part0 = part0, part1 = part1, c0 = { t = "CF", v = { "0" } }, c1 = { t = "CF", v = { "1" } }, enabled = true }
	end
	local withJoints = { id = "shelf", path = "Workspace.Shelf", oldJoints = { joint("ToHook", "gid:sign", "Workspace.Crane.Hook"), joint("ToWall", "gid:sign", "Workspace.Wall"), joint("Half", "gid:nope", "Workspace.Crane.Hook") } }
	r = pull({ withJoints }, lease)[1]
	check(#r.joints == 1 and r.joints[1].name == "ToHook" and r.joints[1].c1.v[1] == "1" and string.find(table.concat(r.warnings, " "), "ToHook: kept the recorded joint", 1, true) ~= nil, "shared pull: a joint to a part the place lacks is kept " .. encodeJson(r.joints))
	make("Weld", "ToHook", unit:FindFirstChild("Sign"))
	r = pull({ withJoints }, lease)[1]
	check(#r.joints == 0, "shared pull: not when the unit holds a joint of that name " .. encodeJson(r.joints))
	unit:FindFirstChild("Sign"):FindFirstChild("ToHook"):Destroy()
	-- an unmarked instance at the path is adopt's, never marked by a pull
	rs = pull({ { id = "loose", path = "Workspace.Loose" } }, lease)
	check(rs[1].found == false and string.find(rs[1].why or "", "gate world adopt loose --shared", 1, true) ~= nil and loose:GetAttribute("GateUnit") == nil, "shared pull: an unmarked instance stays unmarked " .. tostring(rs[1].why))
	WORLD_IDS = nil
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

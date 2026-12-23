do
	CLASS_PROPS.SoundGroup = {}
	CLASS_PROPS.Sound = { SoundGroup = NONE }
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
	local function makeRoot()
		local root = make("SoundGroup", "Shelf", WS, nil, { GateUnit = "shelf", GateId = "root" })
		root:AddTag("GateUnit")
		return root
	end
	local unit = makeRoot()
	local lease = { name = "GateLandLease_abc", landId = "retire", record = encodeJson({world={units={shelf={path="Workspace.Shelf"}}}}) }
	SS:SetAttribute("GateLanded_abc", lease.record)
	local function read()
		local u = { id="shelf", path="Workspace.Shelf", retirement=true, checkRemoval=true, referenceProperties=referenceProperties }
		return runWorld("s", 1, {kind="read", shared=true, live={}, units={u}})[1]
	end
	local function remove(r)
		local u = { id="shelf", path="Workspace.Shelf", retire=true, identity=r.identity, expectFp=r.fp }
		return runWorld("s", 2, {kind="apply", shared=true, lease=lease, units={u}})[1]
	end
	SS:SetAttribute(lease.name, encodeJson({landId="retire", ["until"]=1e12}))
	local r = read()
	check(r.isolated, "unreferenced group " .. tostring(r.blocked))
	local sound = make("Sound", "Music", WS)
	sound.SoundGroup = unit
	local blocked = read()
	local words = "Workspace.Music.SoundGroup points into the unit, at Workspace.Shelf"
	check(not blocked.isolated and string.find(blocked.blocked or "", words, 1, true), "sound reference " .. tostring(blocked.blocked))
	check(string.find(tostring(remove(r).error), words, 1, true) and unit.Parent == WS and sound.SoundGroup == unit, "late sound link protected")
	sound:Destroy()
	r = read()
	check(r.isolated, "link gone")
	-- Simulate a property Studio refuses to read.
	CLASS_PROPS.Sound.SoundGroup = nil
	local unreadable = make("Sound", "Unreadable", WS)
	local failed = read()
	words = "Workspace.Unreadable.SoundGroup can't be read, so gate can't tell whether it uses the unit: "
	check(not failed.isolated and string.find(failed.blocked or "", words, 1, true), "failed reference read refused: " .. tostring(failed.blocked))
	check(string.find(tostring(remove(r).error), words, 1, true) and unit.Parent == WS, "failed reference read before removal")
end
if FAILS > 0 then error(FAILS .. " plugin check(s) failed") end
print("all plugin checks passed")

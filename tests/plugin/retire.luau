do
	local WS = game:GetService("Workspace")
	local SS = game:GetService("ServerStorage")
	-- Every place has a StarterGui, and Studio lets no plugin read what it points at a StyleSheet with.
	local SG = game:GetService("StarterGui")
	local readRef = RefWalk.read
	RefWalk.read = function(d, prop)
		if d == SG and string.find(prop, "StyleSheet$") then
			error("The current thread cannot read '" .. prop .. "' (lacking capability RobloxScript)")
		end
		return readRef(d, prop)
	end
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
		local root = make("Folder", "Shelf", WS, nil, { GateUnit = "shelf", GateId = "root" })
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
	-- refused, for that reason and no other
	local function kept(r, words, what)
		local e = tostring(remove(r).error)
		check(string.find(e, words, 1, true) ~= nil and unit.Parent == WS, what .. ": " .. e)
	end
	local r = read()
	check(r.isolated and r.identity and unit.Parent == WS, "safe read " .. tostring(r.error or r.blocked))
	kept(r, "the land lease isn't this land's any more", "no lease")
	SS:SetAttribute(lease.name, encodeJson({landId="retire", ["until"]=1e12}))
	r = read()
	unit.Parent = nil
	unit = makeRoot()
	kept(r, "another instance stands there than the one gate read", "same marks, new instance")
	r = read()
	local child = make("Part","Extra",unit,nil,{ GateId="extra" })
	kept(r, "it was changed right after gate read it", "edit after read")
	child:Destroy()
	r = read()
	local link = make("ObjectValue","Link",WS)
	link.Value = unit
	kept(r, "Workspace.Link.Value points into the unit, at Workspace.Shelf", "new inbound reference")
	link:Destroy()
	local result = remove(read())
	check(result.removed and not read().found, "verified removal " .. tostring(result.error))
end
if FAILS > 0 then error(FAILS .. " plugin check(s) failed") end
print("all plugin checks passed")

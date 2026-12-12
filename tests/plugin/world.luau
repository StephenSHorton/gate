-- Runs after the plugin (see prelude.luau): a land's world job with many replaced instances
-- (runWorld, RefWalk). Every check prints ok/FAIL.

do
	local WS = game:GetService("Workspace")
	local RS = game:GetService("ReplicatedStorage")
	rawset(game, "PlaceId", 1)
	game:GetService("CollectionService")._extra.GetTagged = function(_, tag)
		local out = {}
		for _, d in game:GetDescendants() do
			if d:HasTag(tag) then
				table.insert(out, d)
			end
		end
		return out
	end

	-- Workspace.Yard (a model around the unit) holds the unit Dock: 200 unions, 200 parts
	local yard = make("WorldModel", "Yard", WS)
	local unit = make("Folder", "Dock", yard, nil, { GateUnit = "dock", GateId = "root" })
	unit:AddTag("GateUnit")
	local inner = make("WorldModel", "Inner", unit, nil, { GateId = "inner" })
	local old, kid = {}, nil
	for n = 1, 200 do
		old[n] = make("UnionOperation", "U" .. n, inner, nil, { GateId = "u" .. n })
		make("Part", "P" .. n, unit, nil, { GateId = "p" .. n })
	end
	kid = make("Part", "Kid", old[1], nil, { GateId = "kid" })
	-- main's file: the same unit with every union anchored
	BLOBS.dock = SERIALIZE_TEXT({ unit })
	BLOBS.dock = string.gsub(BLOBS.dock, 'P\t"Anchored"\tfalse', 'P\t"Anchored"\ttrue')

	-- what points into it: outside, and the unit's own inner model
	local pointer = make("ObjectValue", "Pointer", RS, { Value = old[1] })
	local weld = make("WeldConstraint", "Weld", WS, { Part0 = old[2], Part1 = old[3] })
	local moved = make("ObjectValue", "Moved", RS, { Value = old[4] })
	local late = make("ObjectValue", "Late", RS)
	local dying = make("ObjectValue", "Dying", RS, { Value = old[5] })
	local toKid = make("ObjectValue", "ToKid", RS, { Value = kid })
	local shadow = make("Folder", "Shadow", RS)
	make("Part", "Value", shadow) -- a child named like a property
	yard.PrimaryPart = old[6]
	inner.PrimaryPart = old[7]
	for n = 1, 1500 do
		make(if n % 3 == 0 then "StringValue" else "Part", "Filler" .. n, RS)
	end

	local ops = {}
	for n = 1, 193 do
		table.insert(ops, { op = "replace", gid = "u" .. n })
	end
	local function job(kind, u)
		u.id, u.path = "dock", "Workspace.Yard.Dock"
		return runWorld("s", 1, { kind = kind, shared = true, units = { u } })
	end

	-- Studio clears a model's PrimaryPart when the part leaves it
	ON_PARENT = function(i, to)
		if to == nil then
			for _, m in { yard, inner } do
				if m.PrimaryPart == i then
					m.PrimaryPart = nil
				end
			end
		end
	end
	local walks = 0
	local descendants = methods.GetDescendants
	local counting = true
	methods.GetDescendants = function(self)
		if self == WS and counting then -- (a look goes service by service)
			walks += 1
		end
		return descendants(self)
	end
	local tagged = game:GetService("CollectionService")._extra
	local getTagged = tagged.GetTagged
	tagged.GetTagged = function(...)
		counting = false -- the stand-in's own look
		local r = getTagged(...)
		counting = true
		return r
	end
	local added, connected = nil, false
	game._extra.DescendantAdded = {
		Connect = function(_, fn)
			added, connected = fn, true
			return {
				Disconnect = function()
					connected = false
				end,
			}
		end,
	}
	-- other people's edits while the job yields: in the walk, and in the settle wait after it
	RefWalk.SLICE = 0
	-- ... and a slow look keeps gate serve's session alive
	session, RefWalk.BEAT = "s", 0
	local posts = #POSTS
	local realWait = task.wait
	local elsewhere = make("Part", "Elsewhere", WS)
	local sliced, settles, born = 0, 0, nil
	task.wait = function(s)
		if s == nil then
			sliced += 1
			if sliced == 1 then
				dying:Destroy()
			elseif sliced == 1000 then
				moved.Value = elsewhere
			end
		else
			settles += 1
			if settles == 1 then
				late.Value = old[8]
				born = make("ObjectValue", "Born", RS, { Value = old[9] })
				added(born)
			end
		end
		return realWait(s)
	end
	local rs = job("apply", { merge = true, blob = true, ops = ops, expectFp = fingerprint(buffer.fromstring(SERIALIZE_TEXT({ unit }))) })
	task.wait = realWait
	local r = rs[1]
	check(r.error == nil, "replaces: no error " .. tostring(r.error))
	local ok = 0
	for _, x in r.results or {} do
		if x.ok then
			ok += 1
		end
	end
	check(ok == 193, "replaces: 193 applied (" .. ok .. ")")
	check(walks == 1, "replaces: one look through the place (" .. walks .. ")")
	check(sliced > 1000 and settles > 0, "replaces: the look yields (" .. sliced .. ")")
	check(connected == false, "replaces: it stops listening")
	check(#POSTS > posts and session == "s", "replaces: a slow look is heard by gate serve (" .. #POSTS - posts .. ")")
	RefWalk.BEAT = 10
	local now = {}
	for _, c in inner:GetChildren() do
		now[c.Name] = c
	end
	check(now.U1 ~= old[1] and now.U1.Anchored == true and now.U193 ~= old[193] and now.U194 == old[194], "replaces: main's instances are in")
	check(pointer.Value == now.U1, "replaces: an ObjectValue outside is re-pointed")
	check(weld.Part0 == now.U2 and weld.Part1 == now.U3, "replaces: both ends of a weld are")
	check(yard.PrimaryPart == now.U6, "replaces: the outer model's PrimaryPart is, before the old part leaves")
	check(inner.PrimaryPart == now.U7, "replaces: the unit's own model's PrimaryPart is too")
	check(moved.Value == elsewhere, "replaces: one pointed elsewhere meanwhile is left")
	check(late.Value == now.U8, "replaces: one pointed at it after the look is re-pointed")
	check(born.Value == now.U9, "replaces: one made after the look is")
	check(toKid.Value == kid and kid.Parent == now.U1, "replaces: a child moves across and stays pointed at")

	-- the read's inbound scan: the same look
	walks = 0
	rs = job("read", { inbound = { "u1", "u6", "u7" } })
	local words = {}
	for _, x in rs[1].inbound or {} do
		table.insert(words, x.holder .. "." .. x.property .. ">" .. x.target)
	end
	table.sort(words)
	check(
		table.concat(words, " ") == "ReplicatedStorage.Pointer.Value>u1 ReplicatedStorage.ToKid.Value>u1 Workspace.Yard.PrimaryPart>u6",
		"read: the references from outside " .. table.concat(words, " ")
	)
	check(walks == 1 and connected == false, "read: one look (" .. walks .. ")")

	-- nothing replaced: no look at all
	walks = 0
	rs = job("apply", { merge = true, ops = { { op = "attr", gid = "u1", name = "X", value = { t = "str", v = "y" } } } })
	check(walks == 0, "no replace: no look through the place (" .. walks .. ")")

	-- a unit part welded, inside the unit, to a replaced one that main moved: the weld isn't
	-- pointed at the replacement before the part's own CFrame is checked and set
	CFrame = {
		new = function(...)
			return table.concat({ ... }, ", ")
		end,
	}
	local function at(x)
		return { t = "CF", v = { x, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1 } }
	end
	local function text(x)
		return table.concat(at(x).v, ", ")
	end
	local hub = make("MeshPart", "Hub", unit, { CFrame = text(0) }, { GateId = "hub" })
	local arm = make("Part", "Arm", unit, { CFrame = text(5) }, { GateId = "arm" })
	local joint = make("Weld", "Joint", unit, { Part0 = hub, Part1 = arm }, { GateId = "joint" })
	hub.CFrame = text(100)
	BLOBS.dock = SERIALIZE_TEXT({ unit })
	hub.CFrame = text(0)
	-- Studio snaps Part1 to Part0 when an enabled weld gets one
	ON_SET = function(i, k, v)
		if i == joint and k == "Part0" and v and joint.Enabled then
			arm._props.CFrame = if v.CFrame == text(0) then text(5) else text(105)
		end
	end
	rs = job("apply", { merge = true, blob = true, ops = { { op = "replace", gid = "hub" }, { op = "set", gid = "arm", prop = "CFrame", value = at(105), expect = at(5) } } })
	ON_SET = nil
	r = rs[1]
	check(r.error == nil and r.results[1].ok and r.results[2].ok, "welded inside: both written " .. tostring(r.error or r.results[2].reason))
	check(arm.CFrame == text(105) and joint.Part0 ~= hub and joint.Part0 == unit:FindFirstChild("Hub") and joint.Part0.CFrame == text(100), "welded inside: the weld ends on the replacement")

	-- Gate turned off during the look: nothing is written
	local kept = unit:FindFirstChild("Hub")
	task.wait = function(s)
		session = nil
		return realWait(s)
	end
	rs = job("apply", { merge = true, blob = true, ops = { { op = "replace", gid = "hub" } } })
	task.wait = realWait
	check(string.find(rs[1].error or "", "Gate was turned off", 1, true) ~= nil and rs[1].written == nil and kept.Parent == unit and connected == false, "turned off: nothing written " .. tostring(rs[1].error))
	-- ... also when it happens before a unit of a job that needs no look
	rs = job("apply", { merge = true, ops = { { op = "attr", gid = "hub", name = "Y", value = { t = "str", v = "y" } } } })
	check(string.find(rs[1].error or "", "Gate was turned off", 1, true) ~= nil and kept:GetAttribute("Y") == nil, "turned off: no look either")
	session = "s"

	-- a look that takes too long writes nothing
	RefWalk.LIMIT = -1
	local before = now.U1
	rs = job("apply", { merge = true, blob = true, ops = { { op = "replace", gid = "u1" } } })
	check(string.find(rs[1].error or "", "nothing was written", 1, true) ~= nil and rs[1].written == nil and before.Parent == inner and connected == false, "too slow: refused, nothing written " .. tostring(rs[1].error))
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

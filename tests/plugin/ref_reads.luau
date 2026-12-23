-- Runs after the plugin (see prelude.luau): a look at a unit, the end of an apply and a reorder
-- ask an instance only for the reference properties its class has (RefWalk.propsOf). Asking for
-- one it lacks errors, and a failed read is slow (0.6 ms on a Mac): asked of each of a gym's
-- 100,000 instances they froze a copy's Studio for minutes. Every check prints ok/FAIL.

do
	local WS = game:GetService("Workspace")
	rawset(game, "PlaceId", 1)
	session = "s"
	game:GetService("CollectionService")._extra.GetTagged = function(_, tag)
		local out = {}
		for _, d in WS:GetDescendants() do
			if d:HasTag(tag) then
				table.insert(out, d)
			end
		end
		return out
	end

	-- the unit: 300 instances with no reference property, and a few that point somewhere
	local post = make("Part", "Post", WS)
	local unit = make("Folder", "Dock", WS, nil, { GateUnit = "dock", GateId = "root" })
	unit:AddTag("GateUnit")
	local hub = make("UnionOperation", "Hub", unit, nil, { GateId = "hub" })
	-- a child named like a property reads like one (see mostFailed): it says nothing about the class
	make("Part", "Value", make("Part", "Odd", unit, nil, { GateId = "odd" }), nil, { GateId = "kid" })
	for n = 1, 300 do
		make(if n % 3 == 0 then "StringValue" else "Part", "P" .. n, unit, nil, { GateId = "p" .. n })
	end
	make("ObjectValue", "Far", unit, { Value = post }, { GateId = "far" })
	make("ObjectValue", "Near", unit, { Value = hub }, { GateId = "near" })
	make("WeldConstraint", "Tie", unit, { Part0 = hub, Part1 = post }, { GateId = "tie" })

	-- the most often a property was asked of one class that lacks it, in `run`
	local function mostFailed(run: () -> ()): (number, string)
		table.clear(RefWalk.props)
		local index, count = Inst.__index, {}
		Inst.__index = function(i, k)
			local ok, v = pcall(index, i, k)
			-- as Studio reads a member that is no property: the child of that name, else an error
			local child = if ok then nil else methods.FindFirstChild(i, k)
			if child then
				return child
			elseif not ok then
				if table.find(REF_PROPS, k) then
					local what = rawget(i, "ClassName") .. "." .. k
					count[what] = (count[what] or 0) + 1
				end
				error(v, 0)
			end
			return v
		end
		local ok, err = pcall(run)
		Inst.__index = index
		check(ok, "ran " .. tostring(err))
		local most, what = 0, "nothing"
		for k, n in count do
			if n > most then
				most, what = n, k
			end
		end
		return most, what
	end
	local function refsOf(list: any): string
		local words = {}
		for _, x in list or {} do
			table.insert(words, x.instance .. "." .. x.property .. ">" .. x.target)
		end
		table.sort(words)
		return table.concat(words, " ")
	end
	local function job(kind, u)
		u.id, u.path = "dock", "Workspace.Dock"
		return runWorld("s", 1, { kind = kind, shared = true, units = { u } })[1]
	end
	local FROM_UNIT = "far.Value>Workspace.Post tie.Part1>Workspace.Post"
	-- once for a class, and once more for Part: the first one asked is Odd, which doesn't settle it
	local LIMIT = 2

	-- a read (a pull, a land's look, a removal)
	local r
	local most, what = mostFailed(function()
		r = job("read", {})
	end)
	check(r.error == nil and refsOf(r.refs) == FROM_UNIT, "read: the references out of the unit: " .. refsOf(r.refs) .. " " .. tostring(r.error))
	check(most > 0 and most <= LIMIT, "read: asked once for a class, not for each instance (" .. what .. " " .. most .. ")")

	-- a copy's first look at every unit, when its Studio starts
	local look
	most, what = mostFailed(function()
		look = WorldMirror.check.look(unit)
	end)
	check(refsOf(look.refs) == FROM_UNIT, "first look: the same references: " .. refsOf(look.refs))
	check(most > 0 and most <= LIMIT, "first look: asked once for a class (" .. what .. " " .. most .. ")")

	-- an apply: the instance main added comes in pointing at the file's Hub, and ends on the place's
	local added = make("ObjectValue", "Added", unit, nil, { GateId = "added" })
	BLOBS.dock = SERIALIZE_TEXT({ unit })
	added:Destroy()
	local ser = game:GetService("SerializationService")._extra
	local decode, filesHub = ser.DeserializeInstancesAsync, nil
	ser.DeserializeInstancesAsync = function(...)
		local roots = decode(...)
		filesHub = roots[1]:FindFirstChild("Hub")
		roots[1]:FindFirstChild("Added")._props.Value = filesHub
		return roots
	end
	most, what = mostFailed(function()
		r = job("apply", { merge = true, blob = true, ops = { { op = "insert", gid = "added", parent = "root" } } })
	end)
	ser.DeserializeInstancesAsync = decode
	local now = unit:FindFirstChild("Added")
	check(r.error == nil and r.results[1].ok == true and now ~= nil, "apply: main's instance is in " .. tostring(r.error or r.results[1].reason))
	check(filesHub ~= nil and filesHub ~= hub and now.Value == hub, "apply: it points at the place's Hub, not at the file's")
	check(unit:FindFirstChild("Near").Value == hub and unit:FindFirstChild("Far").Value == post, "apply: the other references stay")
	check(most > 0 and most <= LIMIT, "apply: asked once for a class (" .. what .. " " .. most .. ")")

	-- a reorder looks at every joint of what it moves (weldedLoose), and a joint has two of the four
	local rack = make("WorldModel", "Rack", WS, nil, { GateId = "rack" })
	local parts = {}
	for _, n in { "B", "C", "A" } do
		parts[n] = make("Part", n, rack, { Anchored = true }, { GateId = string.lower(n) })
	end
	for n = 1, 60 do
		make("WeldConstraint", "W" .. n, parts.B, { Part0 = parts.B, Part1 = parts.C })
	end
	most, what = mostFailed(function()
		r = applyWorldOps(rack, { { op = "order", gid = "rack", children = { "a", "b", "c" }, expect = { "b", "c", "a" } } }, nil, true, nil)
	end)
	local order = {}
	for _, c in rack:GetChildren() do
		table.insert(order, c.Name)
	end
	check(r[1].ok == true and r[1].skipped == nil and table.concat(order, ",") == "A,B,C", "order: anchored welded parts in main's order (" .. table.concat(order, ",") .. ")")
	check(most > 0 and most <= LIMIT, "order: asked once for a class, not for each joint (" .. what .. " " .. most .. ")")
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

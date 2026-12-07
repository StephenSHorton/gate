-- Runs after the plugin (see prelude.luau): a land that moves a ProceduralModel (the `pivot` op)
-- and a Model (a set of WorldPivot). Every check prints ok/FAIL.

do
	local WS = game:GetService("Workspace")
	rawset(game, "PlaceId", 1)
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

	-- CFrames: position, then the rotation's rows
	local meta = {}
	local function cf(...)
		return setmetatable({ ... }, meta)
	end
	meta.__index = {
		Inverse = function(a)
			local r = { a[4], a[7], a[10], a[5], a[8], a[11], a[6], a[9], a[12] }
			local function row(n)
				return -(r[n] * a[1] + r[n + 1] * a[2] + r[n + 2] * a[3])
			end
			return cf(row(1), row(4), row(7), table.unpack(r))
		end,
	}
	meta.__mul = function(a, b)
		local out = {}
		for row = 0, 2 do
			local x, y, z = a[4 + row * 3], a[5 + row * 3], a[6 + row * 3]
			out[1 + row] = x * b[1] + y * b[2] + z * b[3] + a[1 + row]
			for col = 0, 2 do
				out[4 + row * 3 + col] = x * b[4 + col] + y * b[7 + col] + z * b[10 + col]
			end
		end
		return cf(table.unpack(out))
	end
	meta.__eq = function(a, b)
		for i = 1, 12 do
			if a[i] ~= b[i] then
				return false
			end
		end
		return true
	end
	local function near(a, x, y, z)
		return math.abs(a[1] - x) + math.abs(a[2] - y) + math.abs(a[3] - z) < 1e-6
	end
	CFrame = { new = cf }
	local function at(x, y, z)
		return cf(x, y, z, 1, 0, 0, 0, 1, 0, 0, 0, 1)
	end
	-- turned a quarter about Y: a point (x, y, z) before it lands at (z, y, -x)
	local function turned(x, y, z)
		return cf(x, y, z, 0, 0, 1, 0, 1, 0, -1, 0, 0)
	end
	local function tagged(c)
		local v = {}
		for i = 1, 12 do
			v[i] = c[i]
		end
		return { t = "CF", v = v }
	end
	CLASS_PROPS.ProceduralModel.WorldPivot = NONE
	CLASS_PROPS.Model.WorldPivot = NONE

	local shelf = make("ProceduralModel", "Shelf", WS, { WorldPivot = at(10, 0, 0) }, { GateUnit = "shelf", GateId = "root" })
	shelf:AddTag("GateUnit")
	local gen = make("GeneratedFolder", "Generated", shelf)
	local a = make("Part", "A", gen, { CFrame = at(12, 1, 0) })
	local b = make("Part", "B", gen, { CFrame = at(10, 2, 3) })
	local inner = make("Model", "Inner", gen, { WorldPivot = at(11, 0, 0) })
	local c = make("Part", "C", inner, { CFrame = at(11, 5, 0) })
	local weld = make("WeldConstraint", "Weld", gen, { Part0 = a, Part1 = b })
	local sign = make("Part", "Sign", shelf, { CFrame = at(10, 8, 0) }, { GateId = "sign" })
	local plain = make("Part", "Plain", shelf, { CFrame = at(1, 1, 1) }, { GateId = "plain" })
	local own = make("Model", "Own", shelf, { WorldPivot = at(0, 0, 0) }, { GateId = "own" })
	-- another ProceduralModel's content in it, which this pivot doesn't move
	local other = make("ProceduralModel", "Other", shelf, { WorldPivot = at(0, 0, 0) }, { GateId = "other" })
	local d = make("Part", "D", make("GeneratedFolder", "Generated", other), { CFrame = at(0, 3, 0) })

	-- Studio drags what is welded to a part whose CFrame is set
	local was = { [a] = a.CFrame, [b] = b.CFrame }
	local dragged = 0
	ON_SET = function(i, k, v)
		if k ~= "CFrame" or not was[i] then
			return
		end
		local delta = v * was[i]:Inverse()
		was[i] = v
		if weld.Enabled then
			local o = if i == a then b else a
			dragged += 1
			o._props.CFrame = delta * o.CFrame
			was[o] = o.CFrame
		end
	end
	local function land(ops)
		return runWorld("s", 1, { kind = "apply", shared = true, units = { { id = "shelf", path = "Workspace.Shelf", pivotMerge = true, ops = ops } } })[1]
	end

	local r = runWorld("s", 1, { kind = "read", shared = true, units = { { id = "shelf", path = "Workspace.Shelf" } } })[1]
	check(type(r.features) == "table" and table.find(r.features, "pivot") ~= nil, "read: says it takes pivots")

	local ops = {
		{ op = "set", gid = "sign", prop = "CFrame", value = tagged(turned(100, 8, 0)), expect = tagged(at(10, 8, 0)) },
		{ op = "pivot", gid = "root", prop = "WorldPivot", value = tagged(turned(100, 0, 0)), expect = tagged(at(99, 0, 0)) },
		{ op = "set", gid = "own", prop = "WorldPivot", value = tagged(at(7, 7, 7)), expect = { t = "any" } },
	}
	-- the pivot isn't what the plan read: nothing moves
	r = land(ops)
	check(r.error == nil and r.results[1].ok == false and r.results[2].ok == false and r.results[3].ok == false, "moved meanwhile: none of the move is written " .. tostring(r.error))
	check(shelf.WorldPivot == at(10, 0, 0) and sign.CFrame == at(10, 8, 0) and a.CFrame == at(12, 1, 0) and own.WorldPivot == at(0, 0, 0), "moved meanwhile: all as it was")

	ops[2].expect = tagged(at(10, 0, 0))
	r = land(ops)
	check(r.error == nil and r.results[1].ok and r.results[2].ok and r.results[3].ok, "pivot: applied " .. tostring(r.error or r.results[2].reason))
	check(shelf.WorldPivot == turned(100, 0, 0), "pivot: the model's")
	-- (2, 1, 0), (0, 2, 3), (1, 5, 0) from the pivot, turned
	check(near(a.CFrame, 100, 1, -2) and near(b.CFrame, 103, 2, 0) and near(c.CFrame, 100, 5, -1), "pivot: what it generated moves along, turned, the welded ones too")
	check(near(inner.WorldPivot, 100, 0, -1), "pivot: a generated model's pivot too")
	check(dragged == 0 and weld.Enabled == true, "pivot: the joints are off meanwhile, and on again")
	check(sign.CFrame == turned(100, 8, 0) and plain.CFrame == at(1, 1, 1), "pivot: the model's own parts move only by their own ops")
	check(own.WorldPivot == at(7, 7, 7), "a set of WorldPivot: the model's, whatever it read")
	check(d.CFrame == at(0, 3, 0) and other.WorldPivot == at(0, 0, 0), "pivot: another model's content stays")
	ON_SET = nil
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

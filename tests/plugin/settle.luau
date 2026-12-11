-- Runs after the plugin (see prelude.luau): an assembly CFrame Studio settled a hair away from
-- what the land's plan read (a WeldConstraint's re-solve) still passes the op's expect; a real
-- move doesn't. Every check prints ok/FAIL.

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
	-- CFrames with components here (the prelude's are strings): equal when every component is
	local meta = {}
	meta.__index = meta
	meta.__eq = function(a, b)
		for i = 1, 12 do
			if a.c[i] ~= b.c[i] then
				return false
			end
		end
		return true
	end
	meta.__tostring = function(a)
		return table.concat(a.c, ", ")
	end
	function meta:GetComponents()
		return table.unpack(self.c)
	end
	CFrame = {
		new = function(...)
			return setmetatable({ c = { ... } }, meta)
		end,
	}
	local function at(x, r)
		return { t = "CF", v = { x, 0, 0, 1, r or 0, 0, 0, 1, 0, 0, 0, 1 } }
	end
	local function cf(x, r)
		return CFrame.new(table.unpack(at(x, r).v))
	end

	local board = make("Model", "Board", WS, nil, { GateUnit = "board", GateId = "root" })
	board:AddTag("GateUnit")
	local part = make("Part", "Part", board, { CFrame = cf(0) }, { GateId = "part" })
	local function land(ops)
		return runWorld("s", 1, { kind = "apply", shared = true, units = { { id = "board", path = "Workspace.Board", pivotMerge = true, ops = ops } } })[1]
	end
	local function reason(r, n)
		return tostring(r.error or (r.results[n] and r.results[n].reason))
	end

	-- (a) Studio settled the part 2.5e-4 studs (and a rotation ulp) from the plan's read: written
	part.CFrame = cf(2.5e-4, 1e-6)
	local r = land({ { op = "set", gid = "part", prop = "CFrame", value = at(5), expect = at(0) } })
	check(r.error == nil and r.results[1].ok, "settled 2.5e-4 off: applied " .. reason(r, 1))
	check(part.CFrame == cf(5), "settled 2.5e-4 off: main's CFrame (" .. tostring(part.CFrame) .. ")")

	-- (b) a person moved it 0.01 studs: refused, their value stays
	part.CFrame = cf(0.01)
	r = land({ { op = "set", gid = "part", prop = "CFrame", value = at(5), expect = at(0) } })
	check(r.error == nil and r.results[1].ok == false and reason(r, 1) == "assembly group not written: CFrame changed in the place meanwhile", "moved 0.01: refused (" .. reason(r, 1) .. ")")
	check(part.CFrame == cf(0.01), "moved 0.01: the person's CFrame stays (" .. tostring(part.CFrame) .. ")")

	-- (c) a real turn (1e-3 in a rotation entry) is refused too
	part.CFrame = cf(0, 1e-3)
	r = land({ { op = "set", gid = "part", prop = "CFrame", value = at(5), expect = at(0) } })
	check(r.error == nil and r.results[1].ok == false, "turned: refused (" .. reason(r, 1) .. ")")

	-- (d) a CFrame attribute stays exact
	part.CFrame = cf(0)
	part:SetAttribute("Spot", cf(2.5e-4))
	r = land({ { op = "attr", gid = "part", name = "Spot", value = at(5), expect = at(0) } })
	check(r.error == nil and r.results[1].ok == false, "a CFrame attribute: exact, refused (" .. reason(r, 1) .. ")")
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

-- Runs after the plugin (see prelude.luau), with CASE set by tests/plugin_luau.rs: a land whose
-- ops could drag a part through a joint (a replace carrying a RigidConstraint's attachment, an
-- outside weld re-pointed at a replacement, an inserted weld). The joints the ops can drag are off
-- from before the first op until the end, and only those. Every check prints ok/FAIL.

do
	local WS = game:GetService("Workspace")
	rawset(game, "PlaceId", 1)
	session = "s"
	-- CFrames are strings here (see prelude.luau)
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
	local function bool(b)
		return { t = "bool", v = b }
	end
	CLASS_PROPS.RigidConstraint = { Attachment0 = NONE, Attachment1 = NONE, Enabled = true }
	CLASS_PROPS.Attachment = { CFrame = text(0) }

	local rig = make("Model", "Rig", WS, nil, { GateUnit = "rig", GateId = "root" })
	local a = make("Part", "A", rig, { CFrame = text(0) }, { GateId = "a" })
	local b = make("Part", "B", rig, { CFrame = text(0) }, { GateId = "b" })
	local c = make("Part", "C", rig, { CFrame = text(0) }, { GateId = "c" })
	-- every instance that holds a reference, as RefWalk.open would find them
	local function walkOf()
		local holders = {}
		for _, d in game:GetDescendants() do
			if #RefWalk.propsOf(d) > 0 then
				table.insert(holders, d)
			end
		end
		return { holders = holders }
	end
	local function reason(results, n)
		return tostring(results[n] and results[n].reason)
	end
	-- an enabled joint pulls B with it (Studio moves the unanchored partner)
	local DRAGGED = text(99)

	if CASE == "rigid" then
		-- a RigidConstraint between attachments of A and B: replacing A carries A's attachment to
		-- the new A, and an enabled constraint pulls B there
		local attA = make("Attachment", "AttA", a, nil, { GateId = "atta" })
		local attB = make("Attachment", "AttB", b, nil, { GateId = "attb" })
		local rigid = make("RigidConstraint", "Rigid", rig, { Attachment0 = attA, Attachment1 = attB }, { GateId = "rigid" })
		local ours = rig:Clone()
		ours:FindFirstChild("A").Size = "8, 1, 2" -- what makes it a replace
		ON_PARENT = function(i, to)
			if i == attA and to ~= nil and rigid.Enabled then
				b._props.CFrame = DRAGGED
			end
		end
		local r = applyWorldOps(rig, {
			{ op = "replace", gid = "a" },
			{ op = "set", gid = "b", prop = "CFrame", value = at(5), expect = at(0) },
		}, ours, true, walkOf())
		ON_PARENT = nil
		local newA = attA.Parent
		check(r[1].ok and r[2].ok, "rigid: replace and B's CFrame ok " .. reason(r, 2))
		check(b.CFrame == text(5), "rigid: B at the file's CFrame (" .. tostring(b.CFrame) .. ")")
		check(newA ~= a and newA.Size == "8, 1, 2" and newA.Parent == rig, "rigid: A replaced, the attachment on the new A")
		check(rigid.Enabled == true and rigid.Attachment0 == attA and rigid.Attachment1 == attB, "rigid: the constraint is on again, on the same attachments")
	elseif CASE == "outside" then
		-- a Weld outside the unit joins A and B; the replace points it at the new A, and an
		-- enabled weld then pulls B to it
		local weld = make("Weld", "Outside", WS, { Part0 = a, Part1 = b })
		local ours = rig:Clone()
		ours:FindFirstChild("A").Size = "8, 1, 2"
		ON_SET = function(i, k)
			if i == weld and k == "Part0" and weld.Enabled then
				b._props.CFrame = DRAGGED
			end
		end
		local r = applyWorldOps(rig, {
			{ op = "replace", gid = "a" },
			{ op = "set", gid = "a", prop = "CFrame", value = at(5), expect = at(0) },
			{ op = "set", gid = "b", prop = "CFrame", value = at(5), expect = at(0) },
		}, ours, true, walkOf())
		ON_SET = nil
		local newA = rig:FindFirstChild("A")
		check(r[1].ok and r[2].ok and r[3].ok, "outside weld: replace and the assembly group ok " .. reason(r, 3))
		check(newA ~= a and newA.CFrame == text(5) and b.CFrame == text(5), "outside weld: A and B at the file's CFrames (" .. tostring(b.CFrame) .. ")")
		check(weld.Part0 == newA and weld.Part1 == b, "outside weld: pointed at the new A")
		check(weld.Enabled == true, "outside weld: on again")
	elseif CASE == "enabled" then
		-- a set of Enabled on a joint the pre-pass turned off: checked against what it was
		local w = make("WeldConstraint", "W", rig, { Part0 = a, Part1 = b }, { GateId = "w" })
		local v = make("WeldConstraint", "V", rig, { Part0 = a, Part1 = c }, { GateId = "v" })
		local u = make("WeldConstraint", "U", rig, { Part0 = a, Part1 = c }, { GateId = "u" })
		-- a weld that is off, which main turns on: on only after A is written, or it drags D
		local d = make("Part", "D", rig, { CFrame = text(0) }, { GateId = "d" })
		local x = make("WeldConstraint", "X", rig, { Part0 = a, Part1 = d, Enabled = false }, { GateId = "x" })
		ON_SET = function(i, k)
			if i == a and k == "CFrame" and x.Enabled then
				d._props.CFrame = DRAGGED
			end
		end
		local r = applyWorldOps(rig, {
			{ op = "set", gid = "a", prop = "CFrame", value = at(5), expect = at(0) },
			-- main turns W off
			{ op = "set", gid = "w", prop = "Enabled", value = bool(false), expect = bool(true) },
			-- the plan read V off, a person turned it on: refused, and it stays on
			{ op = "set", gid = "v", prop = "Enabled", value = bool(false), expect = bool(false) },
			-- the plan read U off, a person already turned it on as main has it: ok
			{ op = "set", gid = "u", prop = "Enabled", value = bool(true), expect = bool(false) },
			{ op = "set", gid = "x", prop = "Enabled", value = bool(true), expect = bool(false) },
		}, nil, true, nil)
		ON_SET = nil
		check(r[1].ok and a.CFrame == text(5), "set Enabled: A's CFrame written " .. reason(r, 1))
		check(r[2].ok and w.Enabled == false, "set Enabled: main's false checked against true, and W stays off " .. reason(r, 2))
		check(r[3].ok == false and reason(r, 3) == "Enabled changed in the place meanwhile" and v.Enabled == true, "set Enabled: a person's edit refused and kept (" .. reason(r, 3) .. ")")
		check(r[4].ok and u.Enabled == true, "set Enabled: already main's value " .. reason(r, 4))
		check(r[5].ok and x.Enabled == true and d.CFrame == text(0), "set Enabled: a weld main turns on is on at the end, D not dragged (" .. tostring(d.CFrame) .. ")")
	elseif CASE == "inserted" then
		-- main adds a WeldConstraint joining A and B, and moves B: the new weld is off until the end
		local ours = rig:Clone()
		local oA, oB = ours:FindFirstChild("A"), ours:FindFirstChild("B")
		make("WeldConstraint", "NewWeld", ours, { Part0 = oA, Part1 = oB }, { GateId = "nw" })
		ON_PARENT = function(i, to)
			if i.ClassName == "WeldConstraint" and to ~= nil and to:IsDescendantOf(game) and i.Enabled then
				b._props.CFrame = DRAGGED
			end
		end
		local r = applyWorldOps(rig, {
			{ op = "insert", gid = "nw", parent = "root" },
			{ op = "set", gid = "b", prop = "CFrame", value = at(5), expect = at(0) },
		}, ours, true, nil)
		ON_PARENT = nil
		local nw = rig:FindFirstChild("NewWeld")
		check(r[1].ok and r[2].ok, "inserted weld: insert and B's CFrame ok " .. reason(r, 2))
		check(b.CFrame == text(5), "inserted weld: B not dragged (" .. tostring(b.CFrame) .. ")")
		check(nw ~= nil and nw.Part0 == a and nw.Part1 == b, "inserted weld: pointed at the place's parts")
		check(nw ~= nil and nw.Enabled == true, "inserted weld: on at the end")
	elseif CASE == "repointed" then
		-- main replaces A and has the weld join C in its place: until the end the weld still names the
		-- A that went, which is what the plan read
		local w = make("WeldConstraint", "W", rig, { Part0 = a, Part1 = b }, { GateId = "w" })
		local ours = rig:Clone()
		ours:FindFirstChild("A").Size = "8, 1, 2"
		local function to(gid, from)
			return { op = "set", gid = "w", prop = "Part0", value = { t = "ref", v = gid }, expect = { t = "ref", v = from } }
		end
		local replace = { op = "replace", gid = "a" }
		local r = applyWorldOps(rig, { replace, to("c", "a") }, ours, true, walkOf())
		check(r[1].ok and r[2].ok, "re-pointed weld: the replace and the weld's part ok " .. reason(r, 2))
		check(w.Part0 == c and w.Part1 == b and w.Enabled == true, "re-pointed weld: joins C and B, and is on (" .. tostring(w.Part0) .. ")")
		-- a person had it join another part meanwhile
		local d = make("Part", "D", rig, { CFrame = text(0) }, { GateId = "d" })
		w.Part0 = d
		r = applyWorldOps(rig, { replace, to("c", "a") }, ours, true, walkOf())
		check(r[1].ok and not r[2].ok and reason(r, 2) == "Part0 changed in the place meanwhile" and w.Part0 == d, "re-pointed weld: a person's stays (" .. reason(r, 2) .. ")")
		-- a person deleted the part it joined: that reads as none, and main's part goes in
		d:Destroy()
		r = applyWorldOps(rig, { to("c", nil) }, nil, true, nil)
		check(r[1].ok and w.Part0 == c, "re-pointed weld: a part that is gone is none (" .. reason(r, 1) .. ")")
		-- they cut it and pasted it back: the paste has its id, but the weld doesn't join it, and the
		-- plan read none
		w.Part0 = make("Part", "D", rig, { CFrame = text(0) }, { GateId = "d" })
		w.Part0:Destroy()
		make("Part", "D", rig, { CFrame = text(0) }, { GateId = "d" })
		r = applyWorldOps(rig, { to("c", nil) }, nil, true, nil)
		check(r[1].ok and w.Part0 == c, "re-pointed weld: a part that was cut and pasted is none (" .. reason(r, 1) .. ")")
	elseif CASE == "untouched" then
		-- nothing these ops can drag: no joint is turned off and on
		local w = make("WeldConstraint", "W", rig, { Part0 = a, Part1 = b }, { GateId = "w" })
		local weld = make("Weld", "Outside", WS, { Part0 = a, Part1 = b })
		local toggles = 0
		ON_SET = function(_, k)
			if k == "Enabled" then
				toggles += 1
			end
		end
		local r = applyWorldOps(rig, {
			{ op = "set", gid = "a", prop = "Transparency", value = { t = "num", v = 0.5 }, expect = { t = "num", v = 0 } },
			{ op = "attr", gid = "b", name = "Kind", value = { t = "str", v = "crate" } },
		}, nil, true, walkOf())
		check(r[1].ok and r[2].ok and toggles == 0, "plain sets: no joint toggled (" .. toggles .. ")")
		-- a move of C, which no joint holds, toggles none either
		r = applyWorldOps(rig, {
			{ op = "set", gid = "c", prop = "CFrame", value = at(5), expect = at(0) },
		}, nil, true, walkOf())
		ON_SET = nil
		check(r[1].ok and c.CFrame == text(5) and toggles == 0, "C's CFrame: no joint toggled (" .. toggles .. ")")
		check(w.Enabled == true and weld.Enabled == true, "joints still on")
	else
		check(false, "unknown CASE " .. tostring(CASE))
	end
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

-- Runs after the plugin (see prelude.luau): what a unit's ops must not lose or leave behind
-- (applyWorldOps): a model's PrimaryPart, a pivot Studio writes, and what someone has open in an
-- editor. Every check prints ok/FAIL.

do
	local WS = game:GetService("Workspace")
	CLASS_PROPS.Model = { PrimaryPart = NONE, WorldPivot = NONE }
	CLASS_PROPS.WorldModel = CLASS_PROPS.Model
	CLASS_PROPS.ProceduralModel = { Generator = false, PrimaryPart = NONE, WorldPivot = NONE }
	-- As measured in Studio (12-23): a clone's PrimaryPart is its own child, and a model's
	-- PrimaryPart is cleared as soon as the part leaves it, in the place or outside. Studio then
	-- writes the pivot it had into the model, over any there; not when it was cleared before.
	local plainClone, plainDestroy = methods.Clone, methods.Destroy
	methods.Clone = function(self)
		local c = plainClone(self)
		local from, to = self:GetDescendants(), c:GetDescendants()
		for _, m in c:GetDescendants() do
			local at = m._props.PrimaryPart and table.find(from, m._props.PrimaryPart)
			m._props.PrimaryPart = if at then to[at] else m._props.PrimaryPart
		end
		local at = c._props.PrimaryPart and table.find(from, c._props.PrimaryPart)
		c._props.PrimaryPart = if at then to[at] else c._props.PrimaryPart
		return c
	end
	local function clear(i, to)
		local m = i.Parent
		while m and m ~= game do
			local pp = m._props.PrimaryPart
			if pp and (pp == i or pp:IsDescendantOf(i)) and not (to and (to == m or to:IsDescendantOf(m))) then
				m._props.PrimaryPart = nil
				m._props.WorldPivot = "Studio's"
			end
			m = m.Parent
		end
	end
	ON_PARENT = clear
	methods.Destroy = function(self)
		clear(self, nil)
		return plainDestroy(self)
	end
	-- (and only a part can be one)
	local plainSet = Inst.__newindex
	Inst.__newindex = function(i, k, v)
		assert(k ~= "PrimaryPart" or v == nil or v:IsA("BasePart"), "BasePart expected")
		return plainSet(i, k, v)
	end

	-- House > Door (a Model: P1 P2 P3, PrimaryPart P2); House's own PrimaryPart is Door's P2 too
	local function house(parent, class)
		local h = make("Model", "House", parent, nil, { GateId = "house" })
		local door = make(class or "Model", "Door", h, nil, { GateId = "door" })
		for n = 1, 3 do
			make("Part", "P" .. n, door, { Anchored = true }, { GateId = "p" .. n })
		end
		door.PrimaryPart = door:FindFirstChild("P2")
		h.PrimaryPart = door:FindFirstChild("P2")
		return h, door
	end
	local function walkNow()
		local w = { holders = {} }
		for _, d in game:GetDescendants() do
			if #RefWalk.propsOf(d) > 0 then
				table.insert(w.holders, d)
			end
		end
		return w
	end
	-- no pivot in any of them that main hasn't
	local function noPivot(...)
		for _, m in { ... } do
			if m.WorldPivot ~= nil then
				return false
			end
		end
		return true
	end
	local function live(h, name)
		for _, d in h:GetDescendants() do
			if d.Name == name then
				return d
			end
		end
		return nil
	end
	local function said(r)
		local out = {}
		for _, x in r do
			table.insert(out, if x.ok then "ok" else tostring(x.reason))
		end
		return table.concat(out, "; ")
	end
	local replaceDoor = { op = "replace", gid = "door", class = "WorldModel" }
	local function replacePart(n)
		return { op = "replace", gid = "p" .. n, class = "Part" }
	end

	for _, where in { "the place", "a copy" } do
		-- (a copy's apply has no walk)
		local shared = where == "the place"
		local function apply(h, ops, ours)
			return applyWorldOps(h, ops, ours, shared, if shared then walkNow() else nil)
		end

		-- main made the Door a WorldModel
		local h, old = house(WS)
		local p2 = old:FindFirstChild("P2")
		local ours = house(nil, "WorldModel")
		local r = apply(h, { replaceDoor }, ours)
		local door = h:FindFirstChild("Door")
		check(said(r) == "ok" and door ~= old and door.ClassName == "WorldModel" and #door:GetChildren() == 3, where .. ": the model is replaced (" .. said(r) .. ")")
		check(door.PrimaryPart == p2 and p2.Parent == door, where .. ": its PrimaryPart is main's, the place's own part (" .. tostring(door.PrimaryPart) .. ")")
		check(h.PrimaryPart == p2, where .. ": the model over it keeps its own")
		check(noPivot(h, door), where .. ": a replaced model gets no pivot main hasn't")
		h:Destroy()

		-- the PrimaryPart itself is replaced
		h, old = house(WS)
		ours = house(nil)
		ours:FindFirstChild("Door"):FindFirstChild("P2"):SetAttribute("Kind", "new")
		r = apply(h, { replacePart(2) }, ours)
		p2 = old:FindFirstChild("P2")
		check(said(r) == "ok" and p2:GetAttribute("Kind") == "new", where .. ": the part is replaced (" .. said(r) .. ")")
		check(old.PrimaryPart == p2 and h.PrimaryPart == p2, where .. ": every model it was the PrimaryPart of has the new one")
		check(noPivot(h, old), where .. ": and none of them gets a pivot")
		h:Destroy()

		-- both, in either order, and main's Door has another PrimaryPart
		for _, ops in { { replaceDoor, replacePart(3) }, { replacePart(3), replaceDoor } } do
			h = house(WS)
			ours = house(nil, "WorldModel")
			local file = ours:FindFirstChild("Door")
			file.PrimaryPart = file:FindFirstChild("P3")
			r = apply(h, ops, ours)
			door = h:FindFirstChild("Door")
			check(said(r) == "ok; ok" and door.PrimaryPart ~= nil and door.PrimaryPart == door:FindFirstChild("P3"), where .. ": " .. ops[1].gid .. ", then " .. ops[2].gid .. ": main's PrimaryPart, the new part (" .. said(r) .. ")")
			check(noPivot(h, door), where .. ": " .. ops[1].gid .. ", then " .. ops[2].gid .. ": no pivot")
			h:Destroy()
		end

		-- main made the PrimaryPart itself a model, and named another part, or none
		for _, new in { "p1", false } do
			h, old = house(WS)
			ours = house(nil)
			local file = ours:FindFirstChild("Door")
			file:FindFirstChild("P2"):Destroy()
			make("Model", "P2", file, nil, { GateId = "p2" })
			local ops = { { op = "replace", gid = "p2", class = "Model" } }
			for _, gid in { "door", "house" } do
				table.insert(ops, { op = "set", gid = gid, prop = "PrimaryPart", value = { t = "ref", v = if gid == "door" and new then new else nil }, expect = { t = "ref", v = "p2" } })
			end
			r = apply(h, ops, ours)
			local want = if new then old:FindFirstChild("P1") else nil
			local case = where .. ": main made the PrimaryPart a model, " .. (if new then "another one" else "none") .. " in its place"
			check(said(r) == "ok; ok; ok" and old:FindFirstChild("P2").ClassName == "Model", case .. " (" .. said(r) .. ")")
			check(old.PrimaryPart == want and h.PrimaryPart == nil, case .. ": main's in both models (" .. tostring(old.PrimaryPart) .. ", " .. tostring(h.PrimaryPart) .. ")")
			check(noPivot(h, old), case .. ": no pivot")
			h:Destroy()
		end

		-- main's PrimaryPart isn't there any more (a person deleted it): none, and no failure
		h, old = house(WS)
		old:FindFirstChild("P2"):Destroy()
		r = apply(h, { replaceDoor }, house(nil, "WorldModel"))
		door = h:FindFirstChild("Door")
		check(said(r) == "ok" and door.PrimaryPart == nil and #door:GetChildren() == 2, where .. ": a PrimaryPart that is gone stays gone (" .. said(r) .. ")")
		h:Destroy()

		-- main has none
		h = house(WS)
		ours = house(nil, "WorldModel")
		ours:FindFirstChild("Door").PrimaryPart = nil
		r = apply(h, { replaceDoor }, ours)
		check(said(r) == "ok" and h:FindFirstChild("Door").PrimaryPart == nil, where .. ": none where main has none (" .. said(r) .. ")")
		h:Destroy()

		-- main's is a part its generator made, which carries the GateId of what it was cloned from:
		-- the generator sets that one again, and what it cloned is no PrimaryPart
		h = house(WS)
		ours = house(nil, "ProceduralModel")
		local made = ours:FindFirstChild("Door")
		made.PrimaryPart = make("Part", "P2", make("GeneratedFolder", "Generated", made), nil, { GateId = "p2" })
		r = apply(h, { { op = "replace", gid = "door", class = "ProceduralModel" } }, ours)
		door = h:FindFirstChild("Door")
		check(said(r) == "ok" and door.ClassName == "ProceduralModel" and door.PrimaryPart == nil, where .. ": a generated PrimaryPart isn't set to its template (" .. said(r) .. ", " .. tostring(door.PrimaryPart) .. ")")
		h:Destroy()

		-- main deletes the part a person made the PrimaryPart
		h, old = house(WS)
		old.PrimaryPart = old:FindFirstChild("P1")
		h.PrimaryPart = old.PrimaryPart
		h.WorldPivot = "a person's"
		r = apply(h, { { op = "delete", gid = "p1", class = "Part", name = "P1", parent = "door" } }, nil)
		check(said(r) == "ok" and #old:GetChildren() == 2 and old.PrimaryPart == nil and h.PrimaryPart == nil, where .. ": a deleted part is no PrimaryPart any more (" .. said(r) .. ")")
		check(old.WorldPivot == nil and h.WorldPivot == "a person's", where .. ": and leaves every pivot as it was")
		h:Destroy()

		-- a reorder takes the PrimaryPart out and back
		h, old = house(WS)
		p2 = old:FindFirstChild("P2")
		h.WorldPivot = "a person's"
		r = apply(h, { { op = "order", gid = "door", children = { "p3", "p1", "p2" }, expect = { "p1", "p2", "p3" } } }, nil)
		check(said(r) == "ok" and old:GetChildren()[3] == p2, where .. ": the reorder goes in (" .. said(r) .. ")")
		check(old.PrimaryPart == p2 and h.PrimaryPart == p2, where .. ": a reorder keeps every PrimaryPart")
		check(old.WorldPivot == nil and h.WorldPivot == "a person's", where .. ": and every pivot as it was")
		h:Destroy()

		-- a reorder takes a whole model out and back, with the upper one's PrimaryPart in it
		h, old = house(WS)
		p2 = old:FindFirstChild("P2")
		make("Part", "Porch", h, nil, { GateId = "porch" })
		r = apply(h, { { op = "order", gid = "house", children = { "porch", "door" }, expect = { "door", "porch" } } }, nil)
		check(said(r) == "ok" and h:GetChildren()[2] == old, where .. ": the reorder over it goes in (" .. said(r) .. ")")
		check(old.PrimaryPart == p2 and h.PrimaryPart == p2 and noPivot(h, old), where .. ": the PrimaryPart in what moved stays, and no pivot")
		h:Destroy()

		-- main moved the PrimaryPart into another model and named a new one, or none
		local toFrame = { op = "move", gid = "p2", parent = "frame", expect = "door" }
		for n, new in { "p3", "p3", false, false } do
			h, old = house(WS)
			local frame = make("Model", "Frame", h, nil, { GateId = "frame" })
			local ops = { toFrame, { op = "set", gid = "door", prop = "PrimaryPart", value = { t = "ref", v = new or nil }, expect = { t = "ref", v = "p2" } } }
			local case = where .. ": main moved the PrimaryPart away, " .. (if new then "another one" else "none") .. " in its place"
			if n % 2 == 0 then
				table.insert(ops, 2, replacePart(2))
				case ..= ", and changed it"
			end
			r = apply(h, ops, house(nil))
			p2 = live(h, "P2")
			local want = if new then old:FindFirstChild("P3") else nil
			check(string.find(said(r), "^ok[; ok]*$") ~= nil and p2.Parent == frame and old.PrimaryPart == want, case .. " (" .. said(r) .. ")")
			check(h.PrimaryPart == p2, case .. ": the model over both keeps its own")
			check(noPivot(h, old, frame), case .. ": no pivot")
			h:Destroy()
		end

		-- a move that fails, or a later one that brings it back in, leaves the PrimaryPart as it is
		for _, case in { "a failed move", "back in", "back in and replaced", "back in, none in main" } do
			h, old = house(WS)
			p2 = old:FindFirstChild("P2")
			local frame = make("Model", "Frame", h, nil, { GateId = "frame" })
			local moves = { toFrame }
			if case == "a failed move" then
				ON_PARENT = function(i, to)
					if i == p2 then
						error("P2 is stuck", 0)
					end
					clear(i, to)
				end
			else
				table.insert(moves, { op = "move", gid = "frame", parent = "door", expect = "house" })
				if case == "back in and replaced" then
					table.insert(moves, replacePart(2))
				elseif case ~= "back in" then
					table.insert(moves, { op = "set", gid = "door", prop = "PrimaryPart", value = { t = "ref" }, expect = { t = "ref", v = "p2" } })
				end
			end
			r = apply(h, moves, house(nil))
			ON_PARENT = clear
			p2 = live(h, "P2")
			local want = if case == "back in, none in main" then nil else p2
			check(old.PrimaryPart == want and p2:IsDescendantOf(old), where .. ": " .. case .. ": main's PrimaryPart (" .. said(r) .. ")")
			check(h.PrimaryPart == p2 and noPivot(h, old, frame), where .. ": " .. case .. ": no pivot, and the model over it keeps its own")
			h:Destroy()
		end

		-- a reorder whose PrimaryPart can't come back names it, and points at nothing outside
		h, old = house(WS)
		p2 = old:FindFirstChild("P2")
		ON_PARENT = function(i, to)
			if i == p2 and to == old then
				error("P2 can't go there", 0)
			end
			clear(i, to)
		end
		r = apply(h, { { op = "order", gid = "door", children = { "p3", "p1", "p2" }, expect = { "p1", "p2", "p3" } } }, nil)
		ON_PARENT = clear
		check(string.find(said(r), "P2 can't go there", 1, true) ~= nil and old.PrimaryPart == nil and h.PrimaryPart == nil, where .. ": a PrimaryPart left outside isn't pointed at (" .. said(r) .. ")")
		h:Destroy()
		game:GetService("ServerStorage"):FindFirstChild("GateOrder"):Destroy()

		-- a script open in an editor isn't replaced or deleted: its document goes with it, and
		-- can hold text the read didn't see. The other ops go in; closed, the next run does it.
		h, old = house(WS)
		local s = make("Script", "Opener", old, { Source = "print(1)" }, { GateId = "s" })
		ours = house(nil)
		make("Script", "Opener", ours:FindFirstChild("Door"), { Source = "print(2)" }, { GateId = "s" })
		ours:FindFirstChild("Door"):FindFirstChild("P1"):SetAttribute("Kind", "new")
		OPEN_DOCS[s] = {}
		local ops = { { op = "replace", gid = "s", class = "Script" }, replacePart(1) }
		r = apply(h, ops, ours)
		check(said(r) == "Workspace.House.Door.Opener is open in an editor in Studio; close it there; ok", where .. ": an open script isn't replaced (" .. said(r) .. ")")
		check(s.Parent == old and s.Source == "print(1)" and #old:GetChildren() == 4, where .. ": and nothing of it changed")
		local delete = { op = "delete", gid = "door", class = "Model", name = "Door", parent = "house" }
		r = apply(h, { delete }, nil)
		check(said(r) == "Workspace.House.Door.Opener is open in an editor in Studio; close it there" and old.Parent == h, where .. ": what holds an open script isn't deleted (" .. said(r) .. ")")
		-- what holds it can be replaced: the script goes straight over, and its editor stays
		r = apply(h, { replaceDoor }, house(nil, "WorldModel"))
		door = h:FindFirstChild("Door")
		check(said(r) == "ok" and door.ClassName == "WorldModel" and s.Parent == door, where .. ": the model around an open script is replaced (" .. said(r) .. ")")
		OPEN_DOCS[s] = nil
		r = apply(h, { ops[1] }, ours)
		check(said(r) == "ok" and door:FindFirstChild("Opener").Source == "print(2)", where .. ": closed, it is replaced (" .. said(r) .. ")")
		delete.class = "WorldModel"
		r = apply(h, { delete }, nil)
		check(said(r) == "ok" and h:FindFirstChild("Door") == nil, where .. ": and deleted (" .. said(r) .. ")")
		h:Destroy()
	end
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

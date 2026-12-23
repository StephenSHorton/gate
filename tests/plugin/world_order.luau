-- Runs after the plugin (see prelude.luau): a land's `order` op, which puts main's child order back
-- after a replace or insert put an instance last (src/world/merge.rs plan_order). Every check
-- prints ok/FAIL.

do
	local WS = game:GetService("Workspace")
	local function names(p)
		local out = {}
		for _, c in p:GetChildren() do
			table.insert(out, c.Name)
		end
		return table.concat(out, ",")
	end
	local function order(gid, children, expect)
		return { op = "order", gid = gid, children = children, expect = expect }
	end

	-- Workspace.Yard: B, C, A (gate's), P (a person's, without an id); PrimaryPart B
	local yard = make("WorldModel", "Yard", WS, nil, { GateId = "yard" })
	local b = make("Part", "B", yard, nil, { GateId = "b" })
	local c = make("Part", "C", yard, nil, { GateId = "c" })
	make("Part", "A", yard, nil, { GateId = "a" })
	make("Part", "P", yard)
	yard.PrimaryPart = b
	-- Studio clears a model's PrimaryPart when the part leaves it
	local moves = 0
	ON_PARENT = function(i, to)
		moves += 1
		if to ~= yard and yard.PrimaryPart == i then
			yard.PrimaryPart = nil
		end
	end
	local function apply(ops, ours)
		return applyWorldOps(yard, ops, ours, true, nil)
	end

	-- what is there isn't what the plan read: nothing moves
	moves = 0
	local r = apply({ order("yard", { "a", "b", "c" }, { "a", "b", "c" }) })
	check(r[1].ok == false and names(yard) == "B,C,A,P" and moves == 0, "order: another order now fails without writing (" .. tostring(r[1].reason) .. ")")
	r = apply({ order("yard", { "a", "b", "x" }, { "b", "x", "a" }) })
	check(r[1].ok == false and names(yard) == "B,C,A,P" and moves == 0, "order: a listed child that isn't there fails without writing")
	r = apply({ order("yard", { "a", "b", "z" }, { "b", "c", "a" }) })
	check(r[1].ok == false and names(yard) == "B,C,A,P" and moves == 0, "order: lists of other ids fail without writing")

	-- [B, C, A] in main's order [A, B, C]
	r = apply({ order("yard", { "a", "b", "c" }, { "b", "c", "a" }) })
	check(r[1].ok == true, "order: applied (" .. tostring(r[1].reason) .. ")")
	check(names(yard) == "A,B,C,P", "order: main's order, the person's part still after them (" .. names(yard) .. ")")
	check(yard.PrimaryPart == b, "order: the model's PrimaryPart is kept")

	-- a person's part between them keeps its slot
	for _, x in { b, c } do
		x.Parent = nil
		x.Parent = yard
	end
	yard.PrimaryPart = b
	check(names(yard) == "A,P,B,C", "set-up: P second")
	r = apply({ order("yard", { "c", "a", "b" }, { "a", "b", "c" }) })
	check(r[1].ok == true and names(yard) == "C,P,A,B", "order: the person's part stays in its slot (" .. names(yard) .. ")")

	-- already in that order: nothing moves
	moves = 0
	r = apply({ order("yard", { "c", "a", "b" }, { "c", "a", "b" }) })
	check(r[1].ok == true and moves == 0 and names(yard) == "C,P,A,B", "order: nothing to do moves nothing")

	-- in a land: after the replace that put its instance last, whatever the ops' order
	local ours = yard:Clone()
	ours:FindFirstChild("A"):SetAttribute("Kind", "new")
	r = apply({ order("yard", { "c", "a", "b" }, { "c", "b", "a" }), { op = "replace", gid = "a", class = "Part" } }, ours)
	check(r[1].ok == true and r[2].ok == true, "land: replace and order applied (" .. tostring(r[1].reason) .. ")")
	check(names(yard) == "C,P,A,B" and yard:FindFirstChild("A"):GetAttribute("Kind") == "new", "land: the replaced one back in its slot (" .. names(yard) .. ")")
	check(yard.PrimaryPart == b, "land: the PrimaryPart is kept")
	ON_PARENT = nil

	-- Under a parent with more than 20 children Studio puts the last child in the slot of one that
	-- leaves. The plan counts as if the order stayed; the result has to be main's order all the same.
	local function big(name, extra)
		local m = make("Model", name, WS, nil, { GateId = name })
		for n = 1, 24 do
			make("Part", "K" .. n, m, { Anchored = true }, { GateId = "k" .. n })
		end
		if extra then
			make("Part", extra, m, { Anchored = true })
		end
		return m
	end
	-- the ids k1..k24 without those in `out`, then `last`
	local function ids(out, last)
		local list = {}
		for n = 1, 24 do
			if not table.find(out, "k" .. n) then
				table.insert(list, "k" .. n)
			end
		end
		return table.move(last, 1, #last, #list + 1, list)
	end
	local function upper(list)
		return string.upper(table.concat(list, ","))
	end
	local rack = big("rack")
	rack:FindFirstChild("K3").Parent = nil
	check(rack:GetChildren()[3].Name == "K24", "set-up: the last child takes a freed slot, as in Studio")

	-- the first goes last: K24 may not end up in front
	local queue = big("queue")
	r = applyWorldOps(queue, { order("queue", ids({ "k1" }, { "k1" }), ids({}, {})) }, nil, true, nil)
	check(r[1].ok == true and names(queue) == upper(ids({ "k1" }, { "k1" })), "many children: the first one last (" .. names(queue) .. ")")

	-- a land that replaces K5, adds X after K2 and deletes K9: main's order, P (a person's) last
	local wall = big("wall", "P")
	local main = wall:Clone()
	main:FindFirstChild("K9"):Destroy()
	main:FindFirstChild("K5"):SetAttribute("Kind", "new")
	make("Part", "X", main, { Anchored = true }, { GateId = "x" })
	local wanted = ids({ "k9" }, {})
	table.insert(wanted, 3, "x")
	local ops = {
		{ op = "insert", gid = "x", parent = "wall", class = "Part", name = "X" },
		{ op = "replace", gid = "k5", class = "Part" },
		{ op = "delete", gid = "k9", class = "Part", name = "K9", parent = "wall" },
		order("wall", wanted, ids({ "k5", "k9" }, { "x", "k5" })),
	}
	r = applyWorldOps(wall, ops, main, true, nil)
	for i = 1, 4 do
		check(r[i].ok == true, "many children: " .. ops[i].op .. " applied (" .. tostring(r[i].reason) .. ")")
	end
	-- (P was the 23rd of those that stayed, and keeps that slot)
	local shown = table.clone(wanted)
	table.insert(shown, 23, "p")
	check(names(wall) == upper(shown), "many children: main's order after a replace, an insert and a delete (" .. names(wall) .. ")")
	check(wall:FindFirstChild("K5"):GetAttribute("Kind") == "new", "many children: the replaced one is main's")

	-- 22 children, fewer than 20 once three are deleted: some moved, some not
	local few = big("few")
	few:FindFirstChild("K23"):Destroy()
	few:FindFirstChild("K24"):Destroy()
	local rest = ids({ "k1", "k2", "k3", "k22", "k23", "k24" }, {})
	local fewWanted = table.move(rest, 1, #rest, 2, { "k22" })
	local fewOps = { order("few", fewWanted, ids({ "k1", "k2", "k3", "k22", "k23", "k24" }, { "k22" })) }
	for n = 1, 3 do
		table.insert(fewOps, n, { op = "delete", gid = "k" .. n, class = "Part", name = "K" .. n, parent = "few" })
	end
	r = applyWorldOps(few, fewOps, nil, true, nil)
	check(r[4].ok == true and names(few) == upper(fewWanted), "many children: main's order when the deletes leave fewer than 20 (" .. names(few) .. ", " .. tostring(r[4].reason) .. ")")

	-- one that can't be taken out: said, and none of the others is lost
	local stuck = big("stuck")
	ON_PARENT = function(i, to)
		if to ~= stuck and i.Name == "K9" then
			error("K9 is locked", 0)
		end
	end
	r = applyWorldOps(stuck, { order("stuck", ids({ "k1" }, { "k1" }), ids({}, {})) }, nil, true, nil)
	ON_PARENT = nil
	check(r[1].ok == false and string.find(tostring(r[1].reason), "K9 is locked", 1, true) ~= nil, "many children: a child that can't leave is said (" .. tostring(r[1].reason) .. ")")
	check(#stuck:GetChildren() == 24, "many children: and every child is still there (" .. #stuck:GetChildren() .. ")")

	-- someone reordered them since the plan's read: still told from what Studio itself moved
	local moved = big("moved")
	moved:FindFirstChild("K24").Parent = nil
	moved:FindFirstChild("K2").Parent = nil
	make("Part", "K24", moved, { Anchored = true }, { GateId = "k24" })
	make("Part", "K2", moved, { Anchored = true }, { GateId = "k2" })
	local left = names(moved)
	r = applyWorldOps(moved, { order("moved", ids({ "k1" }, { "k1" }), ids({}, {})) }, nil, true, nil)
	check(r[1].ok == false and names(moved) == left, "many children: another order before the first op fails without writing (" .. tostring(r[1].reason) .. ")")

	-- a lone replace: Studio put the new one in the old one's slot, so main's order stands already.
	-- Nothing else moves, whatever a person's part behind it holds.
	local went = {}
	local function look(i)
		if i.Parent and i.Parent:GetAttribute("GateId") then -- it leaves its parent in the unit
			table.insert(went, i.Name)
		end
	end
	local calm = big("calm", "P")
	local calmMain = calm:Clone()
	calmMain:FindFirstChild("K5"):SetAttribute("Kind", "new")
	local person = calm:FindFirstChild("P")
	make("WeldConstraint", "Weld", person, { Part0 = person, Part1 = make("Part", "Loose", person) })
	ON_PARENT = look
	r = applyWorldOps(calm, { { op = "replace", gid = "k5", class = "Part" }, order("calm", ids({}, {}), ids({ "k5" }, { "k5" })) }, calmMain, true, nil)
	check(r[2].ok == true and r[2].skipped == nil, "many children: main's order after a lone replace stands already (" .. tostring(r[2].reason or r[2].skipped) .. ")")
	check(names(calm) == upper(ids({}, { "p" })) and table.concat(went, ",") == "K5", "many children: and only the replaced one went (" .. table.concat(went, ",") .. ")")

	-- the last one first: it stays (nothing can take its slot), so its loose weld stops nothing
	local tail = big("tail")
	local k24 = tail:FindFirstChild("K24")
	make("WeldConstraint", "Weld", k24, { Part0 = k24, Part1 = make("Part", "Loose", k24) })
	went = {}
	r = applyWorldOps(tail, { order("tail", table.move(ids({ "k24" }, {}), 1, 23, 2, { "k24" }), ids({}, {})) }, nil, true, nil)
	check(r[1].ok == true and r[1].skipped == nil and names(tail) == "K24," .. upper(ids({ "k24" }, {})), "many children: the last one first (" .. tostring(r[1].skipped) .. ", " .. names(tail) .. ")")
	check(#went == 23 and not table.find(went, "K24"), "many children: the last one never left (" .. #went .. " did)")
	ON_PARENT = nil

	-- what moves never leaves the place: Studio would close the editor of a script in it
	local desk = big("desk")
	local door = make("Script", "Door", desk:FindFirstChild("K7"))
	OPEN_DOCS[door] = {}
	r = applyWorldOps(desk, { order("desk", ids({ "k1" }, { "k1" }), ids({}, {})) }, nil, true, nil)
	check(r[1].ok == true and names(desk) == upper(ids({ "k1" }, { "k1" })), "order: an open script doesn't hold it back (" .. tostring(r[1].reason) .. ")")
	check(OPEN_DOCS[door] ~= nil, "order: and its editor stays open")
	OPEN_DOCS[door] = nil
	local SS = game:GetService("ServerStorage")
	check(SS:FindFirstChild("GateOrder") == nil, "order: and the folder they waited in is gone")

	-- one that can't leave and another that can't come back: the reason names the one left outside,
	-- and where it is
	local two = big("two")
	ON_PARENT = function(i, to)
		if to ~= two and i.Name == "K5" then
			error("K5 is locked", 0)
		elseif to == two and i.Name == "K3" then
			error("K3 can't go there", 0)
		end
	end
	r = applyWorldOps(two, { order("two", ids({ "k1" }, { "k1" }), ids({}, {})) }, nil, true, nil)
	ON_PARENT = nil
	check(r[1].ok == false and r[1].reason == "error: K3 can't go there (ServerStorage.GateOrder holds what couldn't go back)" and #two:GetChildren() == 23, "order: a child left outside is the one named (" .. tostring(r[1].reason) .. ")")
	local held = SS:FindFirstChild("GateOrder")
	check(held ~= nil and names(held) == "K3", "order: and it is still in the place")
	if held then
		held:Destroy()
	end

	-- what a ProceduralModel generated is never moved
	local shelf = make("ProceduralModel", "Shelf", WS, nil, { GateId = "shelf" })
	local gen = make("GeneratedFolder", "Generated", shelf)
	make("Part", "X", shelf, nil, { GateId = "x" })
	make("Part", "Y", shelf, nil, { GateId = "y" })
	local genMoved = false
	ON_PARENT = function(i)
		genMoved = genMoved or i == gen
	end
	r = applyWorldOps(shelf, { order("shelf", { "y", "x" }, { "x", "y" }) }, nil, true, nil)
	check(r[1].ok == true and names(shelf) == "Generated,Y,X" and not genMoved, "order: the GeneratedFolder stays (" .. names(shelf) .. ")")
	ON_PARENT = nil

	-- Taking a part out of the Workspace and back re-activates its joints, and Studio may settle an
	-- unanchored welded part a little away: such an order is left as it is (done, reported skipped)
	local function rig(name, anchored)
		local m = make("WorldModel", name, WS, nil, { GateId = name })
		local parts = {}
		for _, n in { "B", "C", "A" } do
			parts[n] = make("Part", n, m, { Anchored = anchored }, { GateId = string.lower(n) })
		end
		return m, parts
	end
	local function applyTo(m, ops)
		return applyWorldOps(m, ops, nil, true, nil)
	end
	ON_PARENT = function()
		moves += 1
	end

	-- a weld in A (which stays) joins B (which would move), unanchored
	local loose, lp = rig("loose", false)
	make("WeldConstraint", "Weld", lp.A, { Part0 = lp.A, Part1 = lp.B })
	moves = 0
	r = applyTo(loose, { order("loose", { "a", "b", "c" }, { "b", "c", "a" }) })
	check(r[1].ok == true and r[1].skipped == "welded unanchored parts; child order left as is", "order: welded unanchored parts are skipped (" .. tostring(r[1].skipped) .. ")")
	check(moves == 0 and names(loose) == "B,C,A", "order: nothing moved (" .. names(loose) .. ")")

	-- a moved child holds an enabled weld to an unanchored part that stays
	local holds, hp = rig("holds", true)
	hp.A.Anchored = false
	make("WeldConstraint", "Weld", hp.C, { Part0 = hp.C, Part1 = hp.A })
	moves = 0
	r = applyTo(holds, { order("holds", { "a", "b", "c" }, { "b", "c", "a" }) })
	check(r[1].ok == true and r[1].skipped ~= nil and moves == 0 and names(holds) == "B,C,A", "order: a moved child holding a weld to an unanchored part is skipped (" .. names(holds) .. ")")

	-- a moved anchored part joined to an unanchored part that stays (the weld in the one that stays)
	local joined, jp = rig("joined", true)
	jp.A.Anchored = false
	make("WeldConstraint", "Weld", jp.A, { Part0 = jp.A, Part1 = jp.B })
	moves = 0
	r = applyTo(joined, { order("joined", { "a", "b", "c" }, { "b", "c", "a" }) })
	check(r[1].ok == true and r[1].skipped ~= nil and moves == 0 and names(joined) == "B,C,A", "order: a moved anchored part welded to an unanchored one is skipped (" .. names(joined) .. ")")

	-- anchored welded parts: reordered, and only the children that must move
	local fixed, fp = rig("fixed", true)
	make("WeldConstraint", "Weld", fp.A, { Part0 = fp.A, Part1 = fp.B })
	went = {}
	ON_PARENT = look
	r = applyTo(fixed, { order("fixed", { "a", "b", "c" }, { "b", "c", "a" }) })
	check(r[1].ok == true and r[1].skipped == nil, "order: anchored welded parts are reordered (" .. tostring(r[1].skipped) .. ")")
	check(names(fixed) == "A,B,C" and table.concat(went, ",") == "B,C", "order: only B and C moved, A stayed (" .. names(fixed) .. ", " .. table.concat(went, ",") .. " moved)")

	-- a disabled weld doesn't stop it
	local off, op = rig("off", false)
	local w = make("WeldConstraint", "Weld", op.A, { Part0 = op.A, Part1 = op.B })
	w.Enabled = false
	r = applyTo(off, { order("off", { "a", "b", "c" }, { "b", "c", "a" }) })
	check(r[1].ok == true and r[1].skipped == nil and names(off) == "A,B,C", "order: a disabled weld doesn't stop it (" .. names(off) .. ")")
	ON_PARENT = nil
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

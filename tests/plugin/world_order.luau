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
		if to == nil and yard.PrimaryPart == i then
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
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

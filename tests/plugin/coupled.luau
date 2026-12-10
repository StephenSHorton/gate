-- Runs after the plugin (see prelude.luau): a land whose own write makes Studio change another
-- property it also sets (TextScaled = true sets TextWrapped). The plugin checks every expect
-- before it writes any, so that isn't taken for a person's edit; a real edit still is. Every
-- check prints ok/FAIL.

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
	CLASS_PROPS.ProceduralModel.WorldPivot = NONE

	local board = make("Model", "Board", WS, nil, { GateUnit = "board", GateId = "root" })
	board:AddTag("GateUnit")
	local label = make("TextLabel", "Label", board, nil, { GateId = "label" })
	local part = make("Part", "Part", board, { CFrame = text(0) }, { GateId = "part" })
	local shelf = make("ProceduralModel", "Shelf", board, { WorldPivot = text(9) }, { GateId = "shelf" })
	local made = make("Part", "Made", make("GeneratedFolder", "Generated", shelf), { CFrame = text(9) })
	local function land(ops)
		return runWorld("s", 1, { kind = "apply", shared = true, units = { { id = "board", path = "Workspace.Board", pivotMerge = true, ops = ops } } })[1]
	end
	local function reset()
		ON_SET = nil
		label.TextScaled = false
		label.TextWrapped = false
	end
	local sets = 0
	-- Studio: TextScaled = true turns TextWrapped on
	local function coupled(i, k, v)
		sets += 1
		if i == label and k == "TextScaled" and v then
			i._props.TextWrapped = true
		end
	end
	local function reason(r, n)
		return tostring(r.error or (r.results[n] and r.results[n].reason))
	end

	-- (a) main turns both on: the TextScaled write turns TextWrapped on first
	reset()
	ON_SET = coupled
	local r = land({
		{ op = "set", gid = "label", prop = "TextScaled", value = bool(true), expect = bool(false) },
		{ op = "set", gid = "label", prop = "TextWrapped", value = bool(true), expect = bool(false) },
	})
	check(r.error == nil and r.results[1].ok and r.results[2].ok, "both on: both written " .. reason(r, 2))
	check(label.TextScaled == true and label.TextWrapped == true, "both on: both true")

	-- (b) main wants TextScaled on and TextWrapped off: main's value is written after TextScaled's
	reset()
	ON_SET = coupled
	r = land({
		{ op = "set", gid = "label", prop = "TextScaled", value = bool(true), expect = bool(false) },
		{ op = "set", gid = "label", prop = "TextWrapped", value = bool(false), expect = bool(false) },
	})
	check(r.error == nil and r.results[1].ok and r.results[2].ok, "scaled, not wrapped: both written " .. reason(r, 2))
	check(label.TextScaled == true and label.TextWrapped == false, "scaled, not wrapped: main's values")

	-- (c) a person turned TextWrapped on before the land: still refused, and their value stays
	reset()
	label.TextWrapped = true
	r = land({
		{ op = "set", gid = "label", prop = "TextWrapped", value = bool(false), expect = bool(false) },
	})
	check(r.error == nil and r.results[1].ok == false and reason(r, 1) == "TextWrapped changed in the place meanwhile", "a person's edit: refused (" .. reason(r, 1) .. ")")
	check(label.TextWrapped == true, "a person's edit: kept")

	-- (d) a plain set whose write moves the part, then the part's own CFrame (an assembly set)
	reset()
	ON_SET = function(i, k)
		if i == part and k == "Transparency" then
			i._props.CFrame = text(1)
		end
	end
	r = land({
		{ op = "set", gid = "part", prop = "Transparency", value = { t = "num", v = 0.5 }, expect = { t = "num", v = 0 } },
		{ op = "set", gid = "part", prop = "CFrame", value = at(5), expect = at(0) },
	})
	check(r.error == nil and r.results[1].ok and r.results[2].ok, "a side effect on an assembly prop: both written " .. reason(r, 2))
	check(part.CFrame == text(5) and part.Transparency == 0.5, "a side effect on an assembly prop: main's values")

	-- (e) a person already set main's value: ok, not written again
	reset()
	label.TextWrapped = true
	sets = 0
	ON_SET = coupled
	r = land({
		{ op = "set", gid = "label", prop = "TextWrapped", value = bool(true), expect = bool(false) },
		{ op = "attr", gid = "label", name = "Kind", value = { t = "str", v = "sign" } },
	})
	check(r.error == nil and r.results[1].ok and r.results[2].ok, "already main's: ok " .. reason(r, 1))
	check(sets == 0 and label.TextWrapped == true, "already main's: no write (" .. sets .. ")")
	-- an attribute a person already set to main's value, and one they set otherwise
	label:SetAttribute("Kind", "sign")
	label:SetAttribute("Other", "theirs")
	r = land({
		{ op = "attr", gid = "label", name = "Kind", value = { t = "str", v = "sign" } },
		{ op = "attr", gid = "label", name = "Other", value = { t = "str", v = "main" } },
	})
	check(r.error == nil and r.results[1].ok and r.results[2].ok == false, "attributes: the same one ok, the other refused " .. reason(r, 2))
	check(label:GetAttribute("Other") == "theirs", "attributes: the person's value stays")

	-- (f) a pivot and an assembly set already at their targets are still refused: what a pivot
	-- generated isn't checked by its WorldPivot
	reset()
	part.CFrame = text(7)
	r = land({
		{ op = "set", gid = "part", prop = "CFrame", value = at(7), expect = at(5) },
		{ op = "pivot", gid = "shelf", prop = "WorldPivot", value = at(9), expect = at(0) },
	})
	check(r.error == nil and r.results[1].ok == false and r.results[2].ok == false, "assembly at its target: refused " .. reason(r, 2))
	check(string.find(reason(r, 2), "assembly group not written", 1, true) ~= nil, "assembly at its target: the group's reason")
	check(shelf.WorldPivot == text(9) and made.CFrame == text(9) and part.CFrame == text(7), "assembly at its target: nothing moved")
	ON_SET = nil
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

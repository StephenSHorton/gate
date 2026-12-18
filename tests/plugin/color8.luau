-- Runs after the plugin (see prelude.luau): a Color3 property Studio stores 8-bit
-- (Terrain.WaterColor) reads back as n/255, so "already holds the project's value" compares
-- Color3 per 0-255 byte as well as exactly. Every check prints ok/FAIL; tests/plugin_luau.rs
-- wants no FAIL.

local HS = game:GetService("HttpService")
local function op(t)
	-- ops arrive as JSON from gate serve
	return HS:JSONDecode(json(t))
end
local function has(s, sub)
	return type(s) == "string" and string.find(s, sub, 1, true) ~= nil
end

-- Color3 as Studio gives it: its own typeof, compared by value (the prelude's is a plain table)
local c3 = {}
c3.__index = c3
c3.__eq = function(a, b)
	return a.R == b.R and a.G == b.G and a.B == b.B
end
Color3 = {
	new = function(r, g, b)
		return setmetatable({ R = r, G = g, B = b }, c3)
	end,
}
local plainTypeof = typeof
typeof = function(v)
	if type(v) == "table" and getmetatable(v) == c3 then
		return "Color3"
	end
	return plainTypeof(v)
end
local function C3(r, g, b)
	return { t = "C3", v = { r, g, b } }
end
local function same(cur, tv)
	return sameAs(cur, tv, decodeValue(tv, {}))
end

-- 1. sameAs: exact floats, the same bytes, and a byte off
check(same(Color3.new(0.25, 0.5, 1), C3(0.25, 0.5, 1)), "exact: the same floats are the same")
check(same(Color3.new(12 / 255, 84 / 255, 92 / 255), C3(0.047, 0.329, 0.361)), "8-bit: 12/255 holds 0.047 (each channel rounds to the same byte)")
check(not same(Color3.new(13 / 255, 84 / 255, 92 / 255), C3(0.047, 0.329, 0.361)), "8-bit: a byte off in one channel isn't the same")
check(not same(0.047, C3(0.047, 0.329, 0.361)), "not a Color3: not the same")

-- 2. A props op on Workspace.Terrain: a key gate has no base for (`new`) whose live value is the
-- project's in 8 bits passes the check and is written; one that differs is still refused.
local T = TERRAIN
-- a Terrain property, and Terrain as Studio has it: Instance.new can't make another, so a key
-- gate has no base for can't be checked against a fresh one's default
CLASS_PROPS.Terrain.WaterColor = Color3.new(0.05, 0.33, 0.36)
NOT_CREATABLE.Terrain = true
T.WaterColor = Color3.new(12 / 255, 84 / 255, 92 / 255)
local stamp = json({ WaterColor = C3(0.047, 0.329, 0.361) })
local why = applyOp(op({
	op = "props",
	path = { "Workspace", "Terrain" },
	class = "Terrain",
	set = { { key = "WaterColor", value = C3(0.047, 0.329, 0.361), expect = { t = "new" } } },
	unset = {},
	stamp = stamp,
	adopt = false,
}))
check(why == nil, "terrain: live in 8 bits = the project's, applies (" .. tostring(why) .. ")")
check(T.WaterColor == Color3.new(0.047, 0.329, 0.361) and T:GetAttribute("GateProps") == stamp, "terrain: the project's floats written and stamped")

-- 3. Studio quantizes what was written: not reported as edited
T.WaterColor = Color3.new(12 / 255, 84 / 255, 92 / 255)
check(#editedKeys(T, propsOf(T) or {}) == 0, "edited: Studio's 8-bit read of gate's value isn't an edit")
T.WaterColor = Color3.new(40 / 255, 84 / 255, 92 / 255)
local edited = editedKeys(T, propsOf(T) or {})
check(#edited == 1 and edited[1] == "WaterColor", "edited: a real change is")

-- 4. A different live colour with no base still refuses
T:SetAttribute("GateProps", nil)
why = applyOp(op({
	op = "props",
	path = { "Workspace", "Terrain" },
	class = "Terrain",
	set = { { key = "WaterColor", value = C3(0.047, 0.329, 0.361), expect = { t = "new" } } },
	unset = {},
	stamp = stamp,
	adopt = false,
}))
check(has(why, "WaterColor is already set in Studio"), "terrain: another colour refuses (" .. tostring(why) .. ")")

-- 5. As a land plans it: the dir op finds the Terrain (never makes one), the props op takes the
-- keys over (`any`) and stamps it, and the sweep reports it as a folder with that stamp, so the
-- next land has a base per key.
start()
session = "s"
why = applyOp(op({ op = "dir", path = { "Workspace", "Terrain" }, class = "Terrain" }))
check(why == nil and T.Parent == game:GetService("Workspace"), "dir: the Terrain is found (" .. tostring(why) .. ")")
local terrains = 0
for _, c in game:GetService("Workspace"):GetChildren() do
	if c.ClassName == "Terrain" then
		terrains += 1
	end
end
check(terrains == 1, "dir: no second Terrain")
why = applyOp(op({
	op = "props",
	path = { "Workspace", "Terrain" },
	class = "Terrain",
	set = { { key = "WaterColor", value = C3(0.047, 0.329, 0.361), expect = { t = "any" } } },
	unset = {},
	stamp = stamp,
	adopt = false,
}))
check(why == nil and T:GetAttribute("GateProps") == stamp, "taken: written and stamped (" .. tostring(why) .. ")")
T.WaterColor = Color3.new(12 / 255, 84 / 255, 92 / 255) -- Studio's 8-bit read of it
local from = #POSTS
sweep(generation, true)
local reported = nil
for n = from + 1, #POSTS do
	for _, f in POSTS[n].folders or {} do
		if f.chain[#f.chain].name == "Terrain" then
			reported = f
		end
	end
end
check(reported ~= nil and reported.chain[#reported.chain].class == "Terrain", "report: Workspace.Terrain is a reported folder")
check(reported and reported.props and reported.props.stamp == stamp and #reported.props.edited == 0, "report: with its stamp, nothing edited")
stop()

typeof = plainTypeof
CLASS_PROPS.Terrain.WaterColor = nil
NOT_CREATABLE.Terrain = nil
if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

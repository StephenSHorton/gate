-- Runs after the plugin (see prelude.luau): owned service values (feature "serviceProps", W6
-- path A). A props op on a service sets only the keys it names, stamps GateProps on the service,
-- never makes it a folder, and the sweep reports it in the post's own `services` list. Every
-- check prints ok/FAIL; tests/plugin_luau.rs wants no FAIL.

local HS = game:GetService("HttpService")
local Lighting = game:GetService("Lighting")
local function op(t)
	-- ops arrive as JSON from gate serve
	return HS:JSONDecode(json(t))
end
local function has(s, sub)
	return type(s) == "string" and string.find(s, sub, 1, true) ~= nil
end
-- The `services` entries the scripts posts since `from` sent, and their folder entries.
local function posted(from)
	local services, folderNames = {}, {}
	for n = from + 1, #POSTS do
		for _, e in POSTS[n].services or {} do
			table.insert(services, e)
		end
		for _, f in POSTS[n].folders or {} do
			table.insert(folderNames, f.chain[#f.chain].name)
		end
	end
	return services, folderNames
end
local num = function(v)
	return { t = "num", v = v }
end

start()
session = "s"
check(Lighting.ClockTime == 14.5 and Lighting.Brightness == 3, "setup: the template's Lighting")
local from = #POSTS
sweep(generation, true)
local svcs = posted(from)
check(#svcs == 0, "scan: a service without GateProps isn't reported")

-- 1. First delivery: the property key has no base, so serve takes it over (expect any); the
-- attribute keeps `new` (no attribute there). Only the named keys change.
local stamp1 = json({ ClockTime = num(12), ["@Mood"] = { t = "str", v = "dusk" } })
local why = applyOp(op({
	op = "props",
	path = { "Lighting" },
	class = "Lighting",
	set = {
		{ key = "ClockTime", value = num(12), expect = { t = "any" } },
		{ key = "@Mood", value = { t = "str", v = "dusk" }, expect = { t = "new" } },
	},
	unset = {},
	stamp = stamp1,
	adopt = false,
}))
check(why == nil, "first: the props op applies (" .. tostring(why) .. ")")
check(Lighting.ClockTime == 12 and Lighting:GetAttribute("Mood") == "dusk", "first: ClockTime and the attribute are set")
check(Lighting.Brightness == 3, "first: Brightness, which the project doesn't name, is untouched")
check(Lighting:GetAttribute("GateProps") == stamp1, "first: GateProps stamped on the service")
check(folders[Lighting] == nil, "first: the service isn't a folder")

-- 2. The sweep reports it in `services` (never in folders), once; a child of game a plugin
-- can't read (a RobloxLocked service) is passed over, not the whole sweep.
local locked = setmetatable({}, {
	__index = function(_, k)
		error("The current security context cannot access '" .. tostring(k) .. "'")
	end,
})
table.insert(game._children, locked)
from = #POSTS
local swept = sweep(generation, false)
local list, folderNames = posted(from)
check(swept ~= false and #POSTS > from, "locked: the sweep posts past a child it can't read")
check(#list == 1 and list[1].name == "Lighting" and list[1].class == "Lighting", "report: one services entry for Lighting")
check(list[1] and list[1].props and list[1].props.stamp == stamp1 and #list[1].props.edited == 0, "report: its stamp, nothing edited")
check(table.find(folderNames, "Lighting") == nil, "report: not in folders")
from = #POSTS
sweep(generation, false)
check(#posted(from) == 0, "report: nothing changed, nothing sent again")

-- 3. A person changes ClockTime in Studio: the next sweep says so, with the live value.
Lighting.ClockTime = 9
from = #POSTS
sweep(generation, false)
list = posted(from)
check(#list == 1 and list[1].props.edited[1] == "ClockTime" and list[1].props.values.ClockTime == 9, "edited: ClockTime reported edited, live 9")

-- 4. A push planned before that edit (expects gate's 12) refuses and writes nothing.
why = applyOp(op({
	op = "props",
	path = { "Lighting" },
	class = "Lighting",
	set = { { key = "ClockTime", value = num(18), expect = num(12) } },
	unset = {},
	stamp = json({ ClockTime = num(18), ["@Mood"] = { t = "str", v = "dusk" } }),
	adopt = false,
}))
check(has(why, "ClockTime changed in Studio since gate looked"), "clash: refused (" .. tostring(why) .. ")")
check(Lighting.ClockTime == 9 and Lighting:GetAttribute("GateProps") == stamp1, "clash: the person's 9 and the old stamp stay")

-- 5. An attribute a person set is theirs: `new` refuses it.
Lighting:SetAttribute("Fog", "thick")
why = applyOp(op({
	op = "props",
	path = { "Lighting" },
	class = "Lighting",
	set = { { key = "@Fog", value = { t = "str", v = "thin" }, expect = { t = "new" } } },
	unset = {},
	stamp = stamp1,
	adopt = false,
}))
check(has(why, "@Fog is already set in Studio"), "attribute: a person's refuses (" .. tostring(why) .. ")")
check(Lighting:GetAttribute("Fog") == "thick", "attribute: and stays")

-- 6. The wrong class refuses (Workspace is not Lighting).
why = applyOp(op({ op = "props", path = { "Lighting" }, class = "Workspace", set = {}, unset = {}, stamp = "{}" }))
check(has(why, "is a Lighting in Studio, not a Workspace"), "class: refused (" .. tostring(why) .. ")")

table.remove(game._children, table.find(game._children, locked))

-- 7. The stamp goes (the project dropped every key): reported once with no props.
why = applyOp(op({
	op = "props",
	path = { "Lighting" },
	class = "Lighting",
	set = {},
	unset = { { key = "@Mood", expect = { t = "str", v = "dusk" } } },
	stamp = "{}",
	adopt = false,
}))
check(why == nil and Lighting:GetAttribute("GateProps") == nil and Lighting:GetAttribute("Mood") == nil, "dropped: stamp and gate's attribute gone (" .. tostring(why) .. ")")
check(Lighting.ClockTime == 9, "dropped: the property keeps its value")
from = #POSTS
sweep(generation, false)
list = posted(from)
check(#list == 1 and list[1].name == "Lighting" and list[1].props == nil, "dropped: reported once without props")
from = #POSTS
sweep(generation, false)
check(#posted(from) == 0, "dropped: and not again")

-- 8. A Lighting child the place template made (Atmosphere, stock values that are neither the
-- class default nor the project's): `new` keys refuse, naming every one; taken over (`any`,
-- gate land --take-values) they are written and stamped, and Atmosphere is reported as a folder
-- from then on. An attribute a person set there still refuses as `new`.
local atmo = Instance.new("Atmosphere")
atmo.Density = 0.3
atmo.Haze = 2
atmo.Parent = Lighting
local stampA = json({ Density = num(0.25), Haze = num(1) })
local function atmoOp(expect)
	return op({
		op = "props",
		path = { "Lighting", "Atmosphere" },
		class = "Atmosphere",
		set = { { key = "Density", value = num(0.25), expect = expect }, { key = "Haze", value = num(1), expect = expect } },
		unset = {},
		stamp = stampA,
		adopt = false,
	})
end
why = applyOp(atmoOp({ t = "new" }))
check(has(why, "Density, Haze are already set in Studio and gate didn't set them"), "template child: every stock key named (" .. tostring(why) .. ")")
check(atmo.Density == 0.3 and atmo.Haze == 2 and atmo:GetAttribute("GateProps") == nil, "template child: nothing written")
why = applyOp(atmoOp({ t = "any" }))
check(why == nil and atmo.Density == 0.25 and atmo.Haze == 1 and atmo:GetAttribute("GateProps") == stampA, "template child: taken over and stamped (" .. tostring(why) .. ")")
check(folders[atmo] == true, "template child: a folder from then on (its stamp is reported)")
atmo:SetAttribute("Look", "mine")
why = applyOp(op({
	op = "props",
	path = { "Lighting", "Atmosphere" },
	class = "Atmosphere",
	set = { { key = "@Look", value = { t = "str", v = "gate" }, expect = { t = "new" } } },
	unset = {},
	stamp = stampA,
	adopt = false,
}))
check(has(why, "@Look is already set in Studio and gate didn't set it"), "template child: a person's attribute still refuses (" .. tostring(why) .. ")")

stop()

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

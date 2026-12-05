-- Runs after the plugin (see prelude.luau): the creation mark GateMade and the dropGroup op
-- (design docs/design/made-mark.md). Every check prints ok/FAIL; tests/plugin_luau.rs wants no FAIL.

local RS = game:GetService("ReplicatedStorage")
local HS = game:GetService("HttpService")
local LAND = "abc123:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
local function op(t)
	-- ops arrive as JSON from gate serve
	return HS:JSONDecode(json(t))
end

-- 1. Creates mark only when told; an adopt never does.
do
	local why = applyOp(op({ op = "dir", path = { "ReplicatedStorage", "A" }, class = "Folder", made = true, land = LAND }))
	local a = RS:FindFirstChild("A")
	check(why == nil and a:GetAttribute("GateMade") == true and a:GetAttribute("GateFolder") == true and a:GetAttribute("GateLand") == LAND, "dir: made sets GateMade and land GateLand")
	applyOp(op({ op = "dir", path = { "ReplicatedStorage", "B" }, class = "Folder" }))
	local b = RS:FindFirstChild("B")
	check(b:GetAttribute("GateMade") == nil and b:GetAttribute("GateLand") == nil and b:GetAttribute("GateFolder") == true, "dir: without made, no mark")
	applyOp(op({ op = "put", path = { "ReplicatedStorage", "A", "S" }, class = "ModuleScript", source = "return 1\n", stamp = "h", made = true }))
	applyOp(op({ op = "put", path = { "ReplicatedStorage", "A", "T" }, class = "ModuleScript", source = "return 2\n", stamp = "h2" }))
	check(a:FindFirstChild("S"):GetAttribute("GateMade") == true, "put: a create with made is marked")
	check(a:FindFirstChild("T"):GetAttribute("GateMade") == nil, "put: one without isn't")
	-- a big script goes through UpdateSourceAsync and is marked too
	local big = string.rep("-", SOURCE_LIMIT + 1)
	applyOp(op({ op = "put", path = { "ReplicatedStorage", "A", "Big" }, class = "ModuleScript", source = big, stamp = "hb", made = true }))
	check(a:FindFirstChild("Big") ~= nil and a:FindFirstChild("Big"):GetAttribute("GateMade") == true, "put: a big create is marked")
	-- an adopt: dir finds a plain Folder and marks it GateFolder, never GateMade
	local plain = make("Folder", "Plain", RS)
	why = applyOp(op({ op = "dir", path = { "ReplicatedStorage", "Plain" }, class = "Folder", made = true }))
	check(why == nil and plain:GetAttribute("GateFolder") == true and plain:GetAttribute("GateMade") == nil, "dir: an adopted Folder never gets GateMade")
	-- a stray GateMade (copied with someone's duplicate) without GateFolder: not adoptable
	local stray = make("Folder", "Stray", RS, nil, { GateMade = true })
	applyOp(op({ op = "dir", path = { "ReplicatedStorage", "Stray" }, class = "Folder", made = true }))
	check(stray:GetAttribute("GateFolder") == nil, "dir: a stray GateMade keeps a Folder from being adopted")
	check(hasExtras(stray) and foreignOf(stray), "a stray GateMade counts as someone's attribute")
	-- --adopt over an unstamped script clears a stray GateMade
	local dup = make("ModuleScript", "Dup", a, { Source = "return 3\n" }, { GateMade = true })
	why = applyOp(op({ op = "put", path = { "ReplicatedStorage", "A", "Dup" }, class = "ModuleScript", source = "return 4\n", stamp = "h4", expect = "return 3\n" }))
	check(why == nil and dup:GetAttribute("GateHash") == "h4" and dup:GetAttribute("GateMade") == nil, "put --adopt clears a stray GateMade (" .. tostring(why) .. ")")
	for _, x in { a, b, plain, stray } do
		x:Destroy()
	end
end

-- 2. Swaps inherit the old instance's mark, never take one from the op.
do
	local ts = make("Folder", "TS", RS, nil, { GateFolder = true })
	local lib = make("Folder", "Lib", ts, nil, { GateFolder = true, GateMade = true })
	local kid = make("ModuleScript", "Kid", lib, { Source = "return 0\n" }, { GateHash = "k" })
	local why = applyOp(op({ op = "swap", path = { "ReplicatedStorage", "TS", "Lib" }, from = "Folder", class = "ModuleScript", source = "return 1\n", stamp = "h" }))
	local new = ts:FindFirstChild("Lib")
	check(why == nil and new.ClassName == "ModuleScript" and new:GetAttribute("GateMade") == true and kid.Parent == new, "swap: a marked Folder gives a marked script (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "swap", path = { "ReplicatedStorage", "TS", "Lib" }, from = "ModuleScript", class = "Folder", expect = "return 1\n", land = LAND }))
	new = ts:FindFirstChild("Lib")
	check(why == nil and new.ClassName == "Folder" and new:GetAttribute("GateMade") == true and new:GetAttribute("GateLand") == LAND, "swap: script -> Folder keeps the mark, takes the land (" .. tostring(why) .. ")")
	local plainLib = make("Folder", "Plain", ts, nil, { GateFolder = true })
	why = applyOp(op({ op = "swap", path = { "ReplicatedStorage", "TS", "Plain" }, from = "Folder", class = "ModuleScript", source = "return 2\n", stamp = "h2", made = true }))
	new = ts:FindFirstChild("Plain")
	check(why == nil and new:GetAttribute("GateMade") == nil, "swap: an unmarked Folder gives an unmarked script, whatever the op says")
	-- a marked folder's own GateMade isn't an extra: it still swaps and isn't foreign
	local f = make("Folder", "F", ts, nil, { GateFolder = true, GateMade = true })
	check(not hasExtras(f) and not foreignOf(f), "GateMade = true on a gate folder is gate's own")
	f:SetAttribute("GateMade", "x")
	check(hasExtras(f), "GateMade = \"x\" counts as someone's")
	ts:Destroy()
end

-- 3. The sweep key changes with the mark, and the scan reports it.
do
	local ts = make("Folder", "TS", RS, nil, { GateFolder = true, GateMade = true, GateLand = LAND })
	local s = make("ModuleScript", "S", ts, { Source = "return 1\n" }, { GateHash = "h" })
	local _, k1 = chainOf(s)
	s:SetAttribute("GateMade", true)
	local _, k2 = chainOf(s)
	check(k1 ~= k2, "sweep: a mark change re-sends the script")
	-- a fake serve that hands out a session and keeps every body
	local bodies = {}
	local http = rawget(HS, "_extra")
	http.RequestAsync = function(_, req)
		local path = string.match(req.Url, "/gate/(.*)$")
		bodies[path] = if req.Body then HS:JSONDecode(req.Body) else true
		return { Success = true, StatusCode = 200, Body = if path == "begin" then '{"session": "s1"}' else "{}" }
	end
	start()
	check(begin(), "begin: the fake serve answers")
	check(table.find(bodies.begin.features, "madeMark") ~= nil, "begin: features list madeMark")
	check(sweep(generation, true), "sweep: posts")
	local post = bodies.scripts
	local sentS, sentF = nil, nil
	for _, e in post.scripts do
		if e.chain[#e.chain].name == "S" then
			sentS = e
		end
	end
	for _, e in post.folders do
		if e.chain[#e.chain].name == "TS" then
			sentF = e
		end
	end
	check(sentS ~= nil and sentS.made == true, "scan: a marked script reports made")
	check(sentF ~= nil and sentF.made == true and sentF.land == LAND and sentF.foreign == false and sentF.extras == false, "scan: a marked folder reports made and land, and isn't foreign")
	stop()
	http.RequestAsync = function()
		error("no network in plugin tests")
	end
	ts:Destroy()
end

-- 4. dropGroup: whole or nothing.
local function group()
	local old = make("Folder", "Old", RS, nil, { GateFolder = true, GateMade = true, GateLand = LAND })
	local net = make("Folder", "Net", old, nil, { GateFolder = true, GateMade = true, GateLand = LAND })
	local client = make("ModuleScript", "Client", net, { Source = "return {}\n" }, { GateHash = "h", GateMade = true, GateLand = LAND })
	local note = make("StringValue", "Note", old, { Value = "hi" }, {
		GateFolder = true,
		GateMade = true,
		GateLand = LAND,
		GateProps = json({ Value = { t = "str", v = "hi" } }),
	})
	return old, net, client, note
end
local function dropOp()
	return op({
		op = "dropGroup",
		path = { "ReplicatedStorage", "Old" },
		members = {
			{ kind = "folder", path = { "ReplicatedStorage", "Old" }, class = "Folder", land = LAND },
			{ kind = "folder", path = { "ReplicatedStorage", "Old", "Net" }, class = "Folder", land = LAND },
			{ kind = "folder", path = { "ReplicatedStorage", "Old", "Note" }, class = "StringValue", land = LAND },
			{ kind = "script", path = { "ReplicatedStorage", "Old", "Net", "Client" }, class = "ModuleScript", expect = "return {}\n", land = LAND },
		},
	})
end
do
	local old = group()
	local why, existed, kept = applyOp(dropOp())
	check(why == nil and not kept and old.Parent == nil and RS:FindFirstChild("Old") == nil, "dropGroup: a clean group goes whole (" .. tostring(why) .. ")")
	why = applyOp(dropOp())
	check(why == nil, "dropGroup: a group already gone is fine")
end

-- Each case leaves every instance in place and answers kept, naming what keeps it.
local cases = {
	{ "an unmarked member", "Client: isn't something gate made", function(_, _, client)
		client:SetAttribute("GateMade", nil)
	end },
	{ "a Part under a script", "Client.Pad is in it and gate didn't plan it", function(_, _, client)
		make("Part", "Pad", client)
	end },
	{ "an edited Source", "Client: changed in Studio since gate looked", function(_, _, client)
		client.Source = "return 1\n"
	end },
	{ "a tag on a script", "Client: has attributes or tags gate didn't set", function(_, _, client)
		client:AddTag("Mine")
	end },
	{ "an open document", "Client: open in an editor", function(_, _, client)
		OPEN_DOCS[client] = true
	end },
	{ "a missing member", "Net.Client went since gate looked", function(_, _, client)
		client:Destroy()
	end },
	{ "a same-named sibling of the root", "two instances at ReplicatedStorage.Old", function()
		make("Folder", "Old", RS)
	end },
	{ "a same-named pair inside", "two instances at ReplicatedStorage.Old.Net", function(old)
		make("Folder", "Net", old, nil, { GateFolder = true, GateMade = true, GateLand = LAND })
	end },
	{ "a world unit's instance", "Net: belongs to a world unit", function(_, net)
		net:SetAttribute("GateId", "x1")
	end },
	{ "landed again", "Net: was landed again since gate looked", function(_, net)
		net:SetAttribute("GateLand", "zzz999:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
	end },
	{ "an edited value", "Note: Value edited in Studio", function(_, _, _, note)
		note.Value = "changed"
	end },
	{ "a value without Value stamped", "Note: is a StringValue, which may hold Studio edits", function(_, _, _, note)
		note:SetAttribute("GateProps", nil)
	end },
}
for _, c in cases do
	local name, want, setup = c[1], c[2], c[3]
	local old, net, client, note = group()
	setup(old, net, client, note)
	local why, _, kept = applyOp(dropOp())
	local stays = old.Parent == RS and net.Parent == old and note.Parent == old
	check(why ~= nil and kept == true and string.find(why, want, 1, true) ~= nil and string.find(why, "nothing in ReplicatedStorage.Old was deleted", 1, true) ~= nil and stays, "dropGroup keeps everything with " .. name .. " (" .. tostring(why) .. ")")
	OPEN_DOCS = {}
	for _, x in RS:GetChildren() do
		if x.Name == "Old" then
			x:Destroy()
		end
	end
end

-- A long string (stamped by hash) goes only while it is exactly the text serve saw.
do
	local long = string.rep("x", 2000)
	local old = make("Folder", "Old", RS, nil, { GateFolder = true, GateMade = true, GateLand = LAND })
	local note = make("StringValue", "Note", old, { Value = long }, { GateFolder = true, GateMade = true, GateLand = LAND, GateProps = json({ Value = { t = "hash", v = "h" } }) })
	local function longOp(text)
		return op({
			op = "dropGroup",
			path = { "ReplicatedStorage", "Old" },
			members = {
				{ kind = "folder", path = { "ReplicatedStorage", "Old" }, class = "Folder", land = LAND },
				{ kind = "folder", path = { "ReplicatedStorage", "Old", "Note" }, class = "StringValue", land = LAND, texts = { Value = text } },
			},
		})
	end
	local why, _, kept = applyOp(longOp(long .. "y"))
	check(kept == true and note.Parent == old and string.find(why, "Value edited", 1, true) ~= nil, "dropGroup: a long text edited since serve looked keeps it (" .. tostring(why) .. ")")
	why = applyOp(longOp(long))
	check(why == nil and old.Parent == nil, "dropGroup: the text serve saw goes (" .. tostring(why) .. ")")
end

-- 5. What a 0.6.0 plugin does with dropGroup: unknown op, nothing deleted.
do
	local why = applyOp(op({ op = "frobnicate", path = { "ReplicatedStorage", "X" } }))
	check(why == "unknown op frobnicate", "an unknown op fails closed (" .. tostring(why) .. ")")
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

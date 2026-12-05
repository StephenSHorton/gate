-- Runs after the plugin (see prelude.luau): start()'s first scan and push ops on stand-in
-- instances. Every check prints ok/FAIL; tests/plugin_luau.rs wants no FAIL.

local RS = game:GetService("ReplicatedStorage")
local function stampOf(t)
	return json(t)
end
local function op(t)
	-- ops arrive as JSON from gate serve
	return game:GetService("HttpService"):JSONDecode(json(t))
end

-- 1. The first scan reports a person's instance gate delivered values to (GateProps, no
-- GateFolder), not only gate's folders, so serve keeps its three-way after a restart.
do
	local shared = make("Folder", "Shared", RS, nil, { GateFolder = true })
	local config = make("StringValue", "Config", shared, { Value = "tuned" }, { GateProps = stampOf({ Value = { t = "str", v = "x" } }) })
	local plain = make("Folder", "Plain", shared)
	start()
	check(folders[shared] == true, "scan: gate's Folder is reported")
	check(folders[config] == true, "scan: a person's StringValue carrying GateProps is reported")
	check(folders[plain] == nil, "scan: a plain Folder isn't")
	local report = propsReport(config)
	check(report ~= nil and report.edited[1] == "Value", "scan: its edit is reported")
	stop()
	shared:Destroy()
end

-- A gate script with a delivered value (`stamp`) that Studio holds as `live`.
local function gateScript(class, name, parent, source, stamp, attrs)
	local all = { GateHash = "h-" .. name, GateProps = stampOf(stamp) }
	for k, v in attrs or {} do
		all[k] = v
	end
	return make(class, name, parent, { Source = source }, all)
end

-- 2. A forced swap drops the edits serve saw (dropEdited), and only those.
do
	local ts = make("Folder", "TS", RS, nil, { GateFolder = true })
	local foo = gateScript("Script", "Foo", ts, "print(1)\n", { Disabled = { t = "bool", v = true } })
	foo.Disabled = false -- a person re-enabled it
	local swap = { op = "swap", path = { "ReplicatedStorage", "TS", "Foo" }, from = "Script", class = "LocalScript", source = "print(2)\n", stamp = "h2", expect = "print(1)\n" }
	local why = applyOp(op(swap))
	check(why ~= nil and string.find(why, "Disabled edited", 1, true) ~= nil, "swap: an edit refuses without --force (" .. tostring(why) .. ")")
	check(foo.Parent == ts, "swap: refused one stays")
	swap.dropEdited = { "Disabled" }
	why = applyOp(op(swap))
	check(why == nil, "swap: --force (dropEdited) swaps (" .. tostring(why) .. ")")
	local new = ts:FindFirstChild("Foo")
	check(new ~= nil and new.ClassName == "LocalScript" and new.Source == "print(2)\n", "swap: the LocalScript took its place")
	-- an edit serve didn't see still refuses
	local bar = gateScript("Script", "Bar", ts, "print(1)\n", { Disabled = { t = "bool", v = true }, ["@Kind"] = { t = "str", v = "a" } }, { Kind = "a", Disabled = nil })
	bar.Disabled = false
	bar:SetAttribute("Kind", "b")
	why = applyOp(op({ op = "swap", path = { "ReplicatedStorage", "TS", "Bar" }, from = "Script", class = "LocalScript", source = "x", stamp = "h3", expect = "print(1)\n", dropEdited = { "Disabled" } }))
	check(why ~= nil and string.find(why, "@Kind edited", 1, true) ~= nil, "swap: an edit made since serve looked refuses (" .. tostring(why) .. ")")
	check(bar.Parent == ts, "swap: and it stays")
	ts:Destroy()
end

-- 3. del: an edited delivered value keeps the script unless serve dropped it.
do
	local ts = make("Folder", "TS", RS, nil, { GateFolder = true })
	local gone = gateScript("ModuleScript", "Gone", ts, "return 1\n", { ["@Speed"] = { t = "num", v = 1 } }, { Speed = 1 })
	gone:SetAttribute("Speed", 5)
	local del = { op = "del", path = { "ReplicatedStorage", "TS", "Gone" }, expect = "return 1\n" }
	local why = applyOp(op(del))
	check(why ~= nil and string.find(why, "@Speed edited", 1, true) ~= nil, "del: an edited value refuses (" .. tostring(why) .. ")")
	check(gone.Parent == ts, "del: refused one stays")
	del.dropEdited = { "@Speed" }
	why = applyOp(op(del))
	check(why == nil and gone.Parent == nil, "del: --force (dropEdited) deletes (" .. tostring(why) .. ")")

	-- 4. del: a gate Folder still under the script (kept by serve, or its rmdir failed) keeps it
	local pkg = gateScript("ModuleScript", "Pkg", ts, "return {}\n", {})
	local assets = make("Folder", "Assets", pkg, nil, { GateFolder = true, GateProps = stampOf({ ["@Kind"] = { t = "str", v = "x" } }), Kind = "y" })
	why = applyOp(op({ op = "del", path = { "ReplicatedStorage", "TS", "Pkg" }, expect = "return {}\n" }))
	check(why ~= nil and string.find(why, "Assets under it stays", 1, true) ~= nil, "del: a marked Folder under it refuses (" .. tostring(why) .. ")")
	check(pkg.Parent == ts and assets.Parent == pkg and assets:GetAttribute("Kind") == "y", "del: script, Folder and the edit stay")
	-- a Folder with someone's attribute keeps it too; a plain empty one goes with it
	assets:Destroy()
	local theirs = make("Folder", "Theirs", pkg, nil, { Note = "mine" })
	why = applyOp(op({ op = "del", path = { "ReplicatedStorage", "TS", "Pkg" }, expect = "return {}\n" }))
	check(why ~= nil and pkg.Parent == ts, "del: a Folder carrying someone's attribute keeps it (" .. tostring(why) .. ")")
	theirs:Destroy()
	make("Folder", "Empty", pkg)
	why = applyOp(op({ op = "del", path = { "ReplicatedStorage", "TS", "Pkg" }, expect = "return {}\n" }))
	check(why == nil and pkg.Parent == nil, "del: a plain empty Folder goes with it (" .. tostring(why) .. ")")
	ts:Destroy()
end

-- 5. A forced Folder -> script swap drops the folder's edits serve saw.
do
	local ts = make("Folder", "TS", RS, nil, { GateFolder = true })
	local lib = make("Folder", "Lib", ts, nil, { GateFolder = true, GateProps = stampOf({ ["@Kind"] = { t = "str", v = "x" } }), Kind = "y" })
	local kid = make("ModuleScript", "Kid", lib, { Source = "return 2\n" }, { GateHash = "k" })
	local swap = { op = "swap", path = { "ReplicatedStorage", "TS", "Lib" }, from = "Folder", class = "ModuleScript", source = "return 1\n", stamp = "h" }
	local why = applyOp(op(swap))
	check(why ~= nil and lib.Parent == ts, "folder swap: an edit refuses without --force (" .. tostring(why) .. ")")
	swap.dropEdited = { "@Kind" }
	why = applyOp(op(swap))
	local new = ts:FindFirstChild("Lib")
	check(why == nil and new ~= nil and new.ClassName == "ModuleScript" and kid.Parent == new, "folder swap: --force swaps, children move (" .. tostring(why) .. ")")
	ts:Destroy()
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

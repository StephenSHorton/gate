-- Runs after the plugin (see prelude.luau): delivered models and localization tables (protocol
-- 11, design models.md 4.12 "Plugin tests"). Every check prints ok/FAIL; tests/plugin_luau.rs
-- wants no FAIL.

local RS = game:GetService("ReplicatedStorage")
local HS = game:GetService("HttpService")
local function op(t)
	-- ops arrive as JSON from gate serve
	return HS:JSONDecode(json(t))
end
local function has(s, sub)
	return type(s) == "string" and string.find(s, sub, 1, true) ~= nil
end
local function stampText(blob, fp)
	return json({ blob = blob, fp = fp })
end
local function fpOf(i)
	return fingerprint(SerializationService:SerializeInstancesAsync({ i }))
end
-- Everything the scripts posts since `from` said: scripts, folders and removed ids.
local function posted(from)
	local out = { scripts = {}, folders = {}, removed = {} }
	for n = from + 1, #POSTS do
		for k, list in out do
			for _, e in POSTS[n][k] or {} do
				table.insert(list, e)
			end
		end
	end
	return out
end
local function entryNamed(list, name)
	for _, e in list do
		if type(e.chain) == "table" and e.chain[#e.chain].name == name then
			return e
		end
	end
	return nil
end
local function holds(list, x)
	return table.find(list, x) ~= nil
end
local function modelPath(...)
	return { "ReplicatedStorage", "Dest", ... }
end

-- 1. The first scan reports a model root (not the scripts in it) as a folder entry carrying
-- `model`; a ModuleScript root is a model, not a script; its parent gate Folder isn't foreign;
-- GateModel/GateTable aren't extras.
do
	local shared = make("Folder", "Shared", RS, nil, { GateFolder = true })
	local shelf = make("Model", "Shelf", shared, nil, { GateModel = stampText("b1", "f1") })
	local inner = make("Script", "Inner", shelf, { Source = "print(1)\n" }, { GateHash = "h-inner" })
	local pkg = make("ModuleScript", "Pkg", shared, { Source = "return 1\n" }, { GateModel = stampText("b2", "f2") })
	local kid = make("ModuleScript", "Kid", pkg, { Source = "return 2\n" })
	local plain = make("Script", "Plain", shared, { Source = "print(3)\n" }, { GateHash = "h-plain" })
	local loc = make("LocalizationTable", "Loc", shared, nil, { GateFolder = true, GateTable = stampText("c", Models.canonicalFp({})) })
	start()
	session = "s"
	check(folders[shelf] == true and not tracked[inner], "scan: a model root is reported, the script in it isn't tracked")
	check(folders[pkg] == true and not tracked[pkg] and not tracked[kid], "scan: a ModuleScript root is a model, not a script")
	check(tracked[plain] == true, "scan: a script beside it still is")
	check(folders[loc] == true, "scan: a table gate set entries on is reported")
	check(ids[inner] == nil and ids[kid] == nil, "scan: nothing inside a model gets an id")
	check(not foreignOf(shared), "scan: the parent gate Folder isn't foreign")
	check(not hasExtras(shelf) and not hasExtras(loc), "scan: GateModel and GateTable aren't extras")
	local from = #POSTS
	check(sweep(generation, true), "scan: the first sweep posts")
	local p = posted(from)
	local se, pe, fe, le = entryNamed(p.folders, "Shelf"), entryNamed(p.folders, "Pkg"), entryNamed(p.folders, "Shared"), entryNamed(p.folders, "Loc")
	check(se ~= nil and se.model == stampText("b1", "f1") and se.foreign == false and se.extras == false and se.gate == false, "report: the model root's entry carries model, not foreign, no extras")
	check(pe ~= nil and pe.model == stampText("b2", "f2") and pe.chain[#pe.chain].class == "ModuleScript", "report: the ModuleScript root's entry carries model")
	check(fe ~= nil and fe.foreign == false, "report: its parent Folder isn't foreign")
	check(le ~= nil and type(le.table) == "table" and le.table.stamp == loc:GetAttribute("GateTable") and le.table.edited == false and le.extras == false, "report: the table's entry carries its stamp, unedited")
	check(entryNamed(p.scripts, "Inner") == nil and entryNamed(p.scripts, "Kid") == nil and entryNamed(p.scripts, "Pkg") == nil, "report: no script inside or at a model is sent")
	check(entryNamed(p.scripts, "Plain") ~= nil, "report: the plain script is sent")
	shared:Destroy()
	sweep(generation, false)
end

-- 2. A script moved into a model, or under an instance that gets GateModel, is dropped at the
-- next sweep and sent in `removed`.
do
	local box = make("Folder", "Box", RS, nil, { GateFolder = true })
	local mover = make("Script", "Mover", box, { Source = "m\n" }, { GateHash = "hm" })
	local holder = make("Model", "Holder", box)
	local later = make("Script", "Later", holder, { Source = "l\n" }, { GateHash = "hl" })
	local shelf = make("Model", "Shelf", box, nil, { GateModel = stampText("b", "f") })
	scanRoot(RS)
	sweep(generation, false)
	local moverId, laterId = sentId[mover], sentId[later]
	check(tracked[mover] and tracked[later] and moverId ~= nil and laterId ~= nil, "moved in: both scripts are reported first")
	mover.Parent = shelf
	holder:SetAttribute("GateModel", stampText("b", "f"))
	local from = #POSTS
	sweep(generation, false)
	local p = posted(from)
	check(not tracked[mover] and not tracked[later], "moved in: both are dropped")
	check(holds(p.removed, moverId) and holds(p.removed, laterId), "moved in: both are sent in removed")
	box:Destroy()
	sweep(generation, false)
end

local dest = make("Folder", "Dest", RS, nil, { GateFolder = true })
Models.session, Models.job = "s", 1

-- 3. model create: named after the path, GateModel {blob, fp = ""} before it is parented, then
-- {blob, fp} from the ~written upload's answer; something already there refuses.
do
	local src = Instance.new("Model")
	src.Name = "Exported"
	local part = make("Part", "Base", src, { Anchored = true })
	make("Script", "Inside", part, { Source = "print('in')\n" })
	BLOBS.m0 = SERIALIZE_TEXT({ src })
	local atParent = "never parented"
	ON_PARENT = function(i, p)
		if p == dest and i.Name == "Shelf" then
			atParent = i:GetAttribute("GateModel")
		end
	end
	UPLOAD_ANSWER = function(unit)
		if unit == "m0~written" then
			return json({ ok = true, fp = "tree-shelf" })
		end
		return nil
	end
	-- through the push loop, so the result carries the fp
	table.insert(OUTBOX, json({ job = 5, ops = { { op = "model", path = modelPath("Shelf"), class = "Model", key = "m0", blob = "blob1", adopt = false } } }))
	local job, results = takePush("s", generation)
	ON_PARENT, UPLOAD_ANSWER = nil, nil
	local shelf = dest:FindFirstChild("Shelf")
	check(job == 5 and results[1].ok == true and results[1].fp == "tree-shelf" and results[1].warning == nil, "create: the push result carries the fp (" .. tostring(results and results[1].reason) .. ")")
	check(shelf ~= nil and shelf.ClassName == "Model" and shelf:FindFirstChild("Base") ~= nil and shelf:FindFirstChild("Base"):FindFirstChild("Inside") ~= nil, "create: the file's root is at the path, under the path's name")
	local early = Models.stamp(atParent)
	check(early ~= nil and early.blob == "blob1" and early.fp == "", "create: stamped {blob, fp = \"\"} before it was parented")
	local st = Models.stamp(shelf and shelf:GetAttribute("GateModel"))
	check(st ~= nil and st.blob == "blob1" and st.fp == "tree-shelf", "create: then {blob, fp} from the answer")
	check(has(UPLOADS["m0~written"], '"Shelf"') and has(UPLOADS["m0~written"], "Inside"), "create: what it wrote was uploaded, named")
	check(folders[shelf] == true and not tracked[shelf:FindFirstChild("Base"):FindFirstChild("Inside")], "create: reported as a model, nothing inside tracked")
	-- DescendantAdded fires for everything that came in (the prelude's signals don't fire)
	for _, d in shelf:GetDescendants() do
		track(d)
	end
	check(not tracked[shelf:FindFirstChild("Base"):FindFirstChild("Inside")] and not folders[shelf:FindFirstChild("Base")], "create: DescendantAdded tracks nothing inside")
	-- something already at the path
	local why = applyOp(op({ op = "model", path = modelPath("Shelf"), class = "Model", key = "m0", blob = "blob1" }))
	check(has(why, "something is already at ReplicatedStorage.Dest.Shelf in Studio (gate didn't put it there); push again"), "create: refused where something is (" .. tostring(why) .. ")")
	check(#dest:GetChildren() == 1 and dest:FindFirstChild("Shelf") == shelf, "create: nothing added")
	-- a file with no root or two
	BLOBS.none = ""
	why = applyOp(op({ op = "model", path = modelPath("None"), class = "Model", key = "none", blob = "b" }))
	check(has(why, "the file holds 0 root instances, not one"), "create: a file with no root refuses (" .. tostring(why) .. ")")
	BLOBS.two = SERIALIZE_TEXT({ Instance.new("Model"), Instance.new("Folder") })
	why = applyOp(op({ op = "model", path = modelPath("Two"), class = "Model", key = "two", blob = "b" }))
	check(has(why, "the file holds 2 root instances, not one") and #dest:GetChildren() == 1, "create: a file with two roots refuses (" .. tostring(why) .. ")")
end

-- 4. model replace: a wrong expect.fp changes nothing; the right one replaces whole; adopt takes
-- an unstamped one.
do
	local shelf = dest:FindFirstChild("Shelf")
	local src = Instance.new("Model")
	make("Part", "Lid", src)
	BLOBS.m1 = SERIALIZE_TEXT({ src })
	local why = applyOp(op({ op = "model", path = modelPath("Shelf"), class = "Model", key = "m1", blob = "blob2", expect = { fp = "00000000-1" } }))
	check(has(why, "changed in Studio since gate read it; push again"), "replace: a wrong expect.fp refuses (" .. tostring(why) .. ")")
	check(dest:FindFirstChild("Shelf") == shelf and #dest:GetChildren() == 1 and shelf:FindFirstChild("Lid") == nil, "replace: nothing changed")
	local why2, _, extra = applyOp(op({ op = "model", path = modelPath("Shelf"), class = "Model", key = "m1", blob = "blob2", expect = { fp = fpOf(shelf) } }))
	local new = dest:FindFirstChild("Shelf")
	check(why2 == nil and extra ~= nil and type(extra.fp) == "string", "replace: the right expect.fp replaces (" .. tostring(why2) .. ")")
	check(shelf.Parent == nil and new ~= shelf and new:FindFirstChild("Lid") ~= nil and #dest:GetChildren() == 1, "replace: the old root destroyed, the new one in its place")
	check(Models.stamp(new:GetAttribute("GateModel")).blob == "blob2", "replace: the stamp moved on")
	-- someone's model gate didn't put there
	local theirs = make("Model", "Theirs", dest)
	make("Part", "Old", theirs)
	why = applyOp(op({ op = "model", path = modelPath("Theirs"), class = "Model", key = "m1", blob = "blob3", expect = { fp = fpOf(theirs) } }))
	check(has(why, "changed in Studio since gate read it") and theirs.Parent == dest, "replace: an unstamped one isn't taken without adopt (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "model", path = modelPath("Theirs"), class = "Model", key = "m1", blob = "blob3", expect = { fp = fpOf(theirs) }, adopt = true }))
	local took = dest:FindFirstChild("Theirs")
	check(why == nil and theirs.Parent == nil and took ~= nil and took:FindFirstChild("Lid") ~= nil and Models.stamp(took:GetAttribute("GateModel")).blob == "blob3", "replace: adopt takes it (" .. tostring(why) .. ")")
	took:Destroy()
end

-- 5. A failed ~written upload: written, ok, with a warning, and the stamp keeps fp "".
do
	BLOBS.m2 = SERIALIZE_TEXT({ Instance.new("Model") })
	UPLOAD_FAIL["m2~written"] = true
	local why, _, extra = applyOp(op({ op = "model", path = modelPath("Fresh"), class = "Model", key = "m2", blob = "b4" }))
	UPLOAD_FAIL["m2~written"] = nil
	local fresh = dest:FindFirstChild("Fresh")
	check(why == nil and fresh ~= nil, "unstamped: still written (" .. tostring(why) .. ")")
	check(extra ~= nil and extra.fp == nil and has(extra.warning, "written, but not fingerprinted (") and has(extra.warning, "the next change to it is refused until --force"), "unstamped: a warning (" .. tostring(extra and extra.warning) .. ")")
	check(Models.stamp(fresh:GetAttribute("GateModel")).fp == "", "unstamped: fp stays \"\"")
	-- serve couldn't fingerprint it
	UPLOAD_ANSWER = function()
		return json({ ok = true, fpError = "not a model" })
	end
	why, _, extra = applyOp(op({ op = "model", path = modelPath("Fresh"), class = "Model", key = "m2", blob = "b5", expect = { fp = fpOf(fresh) } }))
	UPLOAD_ANSWER = nil
	check(why == nil and extra ~= nil and has(extra.warning, "(not a model)"), "unstamped: serve's fpError is the warning's why (" .. tostring(extra and extra.warning) .. ")")
	dest:FindFirstChild("Fresh"):Destroy()
end

-- 6. modelDel: blob or fp mismatch refuses; a match destroys; gone is ok.
do
	local shelf = dest:FindFirstChild("Shelf")
	local fp = fpOf(shelf)
	local why = applyOp(op({ op = "modelDel", path = modelPath("Shelf"), blob = "other", expect = { fp = fp } }))
	check(has(why, "changed in Studio since gate looked") and shelf.Parent == dest, "modelDel: another blob refuses (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "modelDel", path = modelPath("Shelf"), blob = "blob2", expect = { fp = "00000000-1" } }))
	check(has(why, "edited in Studio since gate read it; left in place") and shelf.Parent == dest, "modelDel: another fp refuses (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "modelDel", path = modelPath("Shelf"), blob = "blob2", expect = { fp = fp } }))
	check(why == nil and shelf.Parent == nil, "modelDel: a match destroys (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "modelDel", path = modelPath("Shelf"), blob = "blob2", expect = { fp = fp } }))
	check(why == nil, "modelDel: gone is ok (" .. tostring(why) .. ")")
end

-- 7. A models read job runs in a copy and in a real place: found false, unstamped, stamped (the
-- GateModel sibling first); any other kind is refused.
do
	local unstamped = make("Model", "Plain", dest)
	make("Part", "P", unstamped)
	make("Model", "Dup", dest) -- same name, no stamp: the stamped sibling wins
	local stamped = make("Model", "Dup", dest, nil, { GateModel = stampText("bd", "fd") })
	make("Part", "Q", stamped)
	local units = {
		{ id = "m0", modelPath = modelPath("Nope") },
		{ id = "m1", modelPath = modelPath("Plain") },
		{ id = "m2", modelPath = modelPath("Dup") },
	}
	local function readIn(where)
		table.clear(UPLOADS)
		local r = runWorld("s", 9, op({ kind = "read", models = true, units = units }))
		check(#r == 3 and r[1].unit == "m0" and r[1].found == false and r[1].error == nil, where .. ": nothing there is found = false (" .. tostring(r[1].error) .. ")")
		check(r[2].found == true and r[2].stamp == nil and r[2].class == "Model" and r[2].path == "ReplicatedStorage.Dest.Plain" and r[2].blob == true, where .. ": an unstamped one is found with no stamp (" .. tostring(r[2].error) .. ")")
		check(UPLOADS.m1 ~= nil and r[2].fp == fingerprint(buffer.fromstring(UPLOADS.m1)) and r[2].fp == fpOf(unstamped), where .. ": its serialization is uploaded and fingerprinted")
		check(r[3].found == true and r[3].stamp == stampText("bd", "fd") and UPLOADS.m2 ~= nil and r[3].fp == fpOf(stamped), where .. ": a stamped one sends its stamp, the GateModel sibling first")
	end
	local wasCopy, wasId = IS_COPY, COPY_ID
	IS_COPY, COPY_ID = true, "agent-1"
	readIn("read in a copy")
	IS_COPY, COPY_ID = false, nil
	rawset(game, "PlaceId", 4242)
	readIn("read in a real place")
	-- the found models settle together: one shared wait, not one per model
	local waits, oldWait = 0, task.wait
	task.wait = function(...)
		waits += 1
		return oldWait(...)
	end
	local serialized = SERIALIZED
	readIn("read with waits counted")
	task.wait = oldWait
	-- 2 each by the read, 1 each by readIn's own fpOf checks
	check(waits == 1 and SERIALIZED - serialized == 6, "read: two found models settle in one shared wait (" .. waits .. " waits, " .. (SERIALIZED - serialized) .. " serializations)")
	local r = runWorld("s", 10, op({ kind = "apply", models = true, units = units }))
	check(#r == 3 and has(r[1].error, "only reads") and has(r[3].error, "only reads"), "read: another kind with models is refused (" .. tostring(r[1].error) .. ")")
	rawset(game, "PlaceId", 0)
	IS_COPY, COPY_ID = wasCopy, wasId
	for _, c in dest:GetChildren() do
		c:Destroy()
	end
end

local ENTRIES = {
	{ Key = "hi", Source = "Hi", Context = "", Example = "", Values = { es = "Hola", fr = "Salut" } },
	{ Key = "bye", Source = "Bye", Context = "", Example = "", Values = { es = "Adios" } },
}

-- 8. table: new on an empty table sets the entries and GateTable; new on a table holding other
-- entries refuses, unless adopt; an expect.fp mismatch refuses; a failing SetEntries puts the old
-- entries back.
do
	local loc = make("LocalizationTable", "Loc", dest, nil, { GateFolder = true })
	local why = applyOp(op({ op = "table", path = modelPath("Loc"), entries = ENTRIES, blob = "c1", expect = { t = "new" }, adopt = false }))
	local st = Models.stamp(loc:GetAttribute("GateTable"))
	check(why == nil and #loc:GetEntries() == 2, "table: new on an empty table sets the entries (" .. tostring(why) .. ")")
	check(st ~= nil and st.blob == "c1" and st.fp == Models.canonicalFp(ENTRIES) and st.fp == Models.liveFp(loc), "table: GateTable = {blob, canonical fp}")
	check(folders[loc] == true and not Models.tableEdited(loc), "table: reported, unedited")
	local other = make("LocalizationTable", "Other", dest)
	other:SetEntries({ { Key = "x", Source = "X", Values = { de = "Iks" } } })
	why = applyOp(op({ op = "table", path = modelPath("Other"), entries = ENTRIES, blob = "c1", expect = { t = "new" } }))
	check(has(why, "already has entries gate didn't set (gate push --adopt replaces them)") and other:GetEntries()[1].Key == "x" and other:GetAttribute("GateTable") == nil, "table: new on someone's entries refuses (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "table", path = modelPath("Other"), entries = ENTRIES, blob = "c1", expect = { t = "new" }, adopt = true }))
	check(why == nil and #other:GetEntries() == 2 and Models.stamp(other:GetAttribute("GateTable")) ~= nil, "table: adopt sets them (" .. tostring(why) .. ")")
	-- holding the project's entries already (another order, nil vs ""): taken without adopt
	local same = make("LocalizationTable", "Same", dest)
	same:SetEntries({ { Key = "bye", Source = "Bye", Values = { es = "Adios" } }, { Key = "hi", Source = "Hi", Values = { fr = "Salut", es = "Hola", de = "" } } })
	why = applyOp(op({ op = "table", path = modelPath("Same"), entries = ENTRIES, blob = "c1", expect = { t = "new" } }))
	check(why == nil, "table: new where Studio holds the same entries is taken (" .. tostring(why) .. ")")
	-- a changed csv against the stamp
	local changed = table.clone(ENTRIES)
	changed[3] = { Key = "yes", Source = "Yes", Context = "", Example = "", Values = { es = "Si" } }
	why = applyOp(op({ op = "table", path = modelPath("Loc"), entries = changed, blob = "c2", expect = { fp = "00000000-1" } }))
	check(has(why, "entries edited in Studio since gate looked") and #loc:GetEntries() == 2, "table: an expect.fp mismatch refuses (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "table", path = modelPath("Loc"), entries = changed, blob = "c2", expect = { fp = st.fp } }))
	check(why == nil and #loc:GetEntries() == 3 and Models.stamp(loc:GetAttribute("GateTable")).blob == "c2", "table: the stamp's fp writes (" .. tostring(why) .. ")")
	-- SetEntries fails halfway: the old entries go back
	SET_ENTRIES_FAIL = "partial"
	why = applyOp(op({ op = "table", path = modelPath("Loc"), entries = ENTRIES, blob = "c3", expect = { t = "any" } }))
	check(has(why, "Studio refused the entries: ") and #loc:GetEntries() == 3 and Models.stamp(loc:GetAttribute("GateTable")).blob == "c2", "table: a failing SetEntries puts the old entries back (" .. tostring(why) .. ")")
	-- Studio refuses two entries with one Key
	why = applyOp(op({ op = "table", path = modelPath("Loc"), entries = { ENTRIES[1], ENTRIES[1] }, blob = "c3", expect = { t = "any" } }))
	check(has(why, "Studio refused the entries: ") and #loc:GetEntries() == 3, "table: entries Studio refuses change nothing (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "table", path = modelPath("Plain"), entries = ENTRIES, blob = "c3", expect = { t = "any" } }))
	check(has(why, "missing ReplicatedStorage.Dest.Plain"), "table: a missing table refuses (" .. tostring(why) .. ")")
	local folder = make("Folder", "NotTable", dest)
	why = applyOp(op({ op = "table", path = modelPath("NotTable"), entries = ENTRIES, blob = "c3", expect = { t = "any" } }))
	check(has(why, "is a Folder in Studio, not a LocalizationTable"), "table: another class refuses (" .. tostring(why) .. ")")
	folder:Destroy()
	other:Destroy()
	same:Destroy()
end

-- 9. The report's table.edited follows GetEntries, whatever the order of entries and locales; an
-- unreadable GateTable is edited.
do
	local loc = dest:FindFirstChild("Loc")
	local raw = loc:GetAttribute("GateTable")
	local now = loc:GetEntries()
	local reversed = {}
	for n = #now, 1, -1 do
		local e = now[n]
		local values = {}
		local locales = {}
		for k in e.Values do
			table.insert(locales, k)
		end
		table.sort(locales, function(a, b)
			return a > b
		end)
		for _, k in locales do
			values[k] = e.Values[k]
		end
		table.insert(reversed, { Key = e.Key, Source = e.Source, Context = e.Context, Example = e.Example, Values = values })
	end
	loc:SetEntries(reversed)
	local rep, key = Models.tableReport(loc)
	check(rep ~= nil and rep.edited == false and rep.stamp == raw, "edited: another order of entries and locales isn't an edit")
	reversed[1].Values.es = "Si!"
	loc:SetEntries(reversed)
	local rep2, key2 = Models.tableReport(loc)
	check(rep2.edited == true and key2 ~= key, "edited: a changed text is, and the key changes")
	local from = #POSTS
	sweep(generation, false)
	local le = entryNamed(posted(from).folders, "Loc")
	check(le ~= nil and le.table.edited == true and le.table.stamp == raw, "edited: the next sweep sends it")
	local garbled = make("LocalizationTable", "Garbled", dest, nil, { GateTable = "{not json" })
	check(Models.tableReport(garbled).edited == true, "edited: an unreadable stamp is edited")
	garbled:SetAttribute("GateTable", json({ blob = "b" }))
	check(Models.tableEdited(garbled), "edited: a stamp without fp is edited")
	garbled:SetAttribute("GateTable", stampText("b", Models.canonicalFp({})))
	check(not Models.tableEdited(garbled), "edited: an empty table matching its stamp isn't")
	GET_ENTRIES_FAIL = true
	check(Models.tableEdited(garbled), "edited: GetEntries failing counts as edited")
	GET_ENTRIES_FAIL = false
	garbled:Destroy()
end

-- 10. rmdir refuses a table with edited entries, and deletes an unedited one.
do
	local loc = dest:FindFirstChild("Loc")
	local why = applyOp(op({ op = "rmdir", path = modelPath("Loc"), class = "LocalizationTable" }))
	check(has(why, "entries edited in Studio since gate looked") and loc.Parent == dest, "rmdir: an edited table stays (" .. tostring(why) .. ")")
	loc:SetAttribute("GateTable", stampText("c2", Models.liveFp(loc)))
	why = applyOp(op({ op = "rmdir", path = modelPath("Loc"), class = "LocalizationTable" }))
	check(why == nil and loc.Parent == nil, "rmdir: an unedited one goes (" .. tostring(why) .. ")")
end

-- 10b. A table gate made (dir) whose table op never stamped it: reported with
-- unstamped_entries once a person fills it in, and rmdir leaves it; an empty one goes.
do
	local loc = make("LocalizationTable", "Loose", dest, nil, { GateFolder = true })
	folders[loc] = true -- as the dir op that made it does
	check(not Models.unstampedEntries(loc), "unstamped: an empty one holds nothing of a person's")
	loc:SetEntries({ { Key = "hi", Source = "Hi", Values = { es = "Hola" } } })
	check(Models.unstampedEntries(loc), "unstamped: entries gate didn't set")
	local from = #POSTS
	sweep(generation, false)
	local le = entryNamed(posted(from).folders, "Loose")
	check(le ~= nil and le.unstamped_entries == true and le.table == nil, "unstamped: the sweep reports it")
	local why = applyOp(op({ op = "rmdir", path = modelPath("Loose"), class = "LocalizationTable" }))
	check(has(why, "holds entries gate didn't set") and loc.Parent == dest, "unstamped: rmdir leaves a person's entries (" .. tostring(why) .. ")")
	GET_ENTRIES_FAIL = true
	check(Models.unstampedEntries(loc), "unstamped: unreadable entries count as a person's")
	GET_ENTRIES_FAIL = false
	loc:SetEntries({})
	why = applyOp(op({ op = "rmdir", path = modelPath("Loose"), class = "LocalizationTable" }))
	check(why == nil and loc.Parent == nil, "unstamped: an empty one goes (" .. tostring(why) .. ")")
end

-- 11. put and dir never step into a model root.
do
	local shelf = make("Model", "Shelf", dest, nil, { GateModel = stampText("b", "f") })
	local why = applyOp(op({ op = "put", path = modelPath("Shelf", "Inner"), class = "Script", source = "print(1)\n", stamp = "h" }))
	check(has(why, "is inside the model gate delivered from a file at ReplicatedStorage.Dest.Shelf") and #shelf:GetChildren() == 0, "inside: put refuses (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "dir", path = modelPath("Shelf", "Sub"), class = "Folder" }))
	check(has(why, "is inside the model gate delivered from a file at ReplicatedStorage.Dest.Shelf") and #shelf:GetChildren() == 0, "inside: dir refuses (" .. tostring(why) .. ")")
	make("Folder", "Sub", shelf)
	why = applyOp(op({ op = "dir", path = modelPath("Shelf", "Sub", "Deeper"), class = "Folder" }))
	check(has(why, "is inside the model gate delivered from a file at ReplicatedStorage.Dest.Shelf") and #shelf:FindFirstChild("Sub"):GetChildren() == 0, "inside: deeper refuses at the root (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "props", path = modelPath("Shelf", "Sub"), class = "Folder", set = {}, unset = {}, stamp = "{}" }))
	check(has(why, "is inside the model"), "inside: props refuses (" .. tostring(why) .. ")")
	make("ModuleScript", "Kid", shelf:FindFirstChild("Sub"), { Source = "return 1\n" }, { GateHash = "h" })
	why = applyOp(op({ op = "del", path = modelPath("Shelf", "Sub", "Kid"), expect = "return 1\n" }))
	check(has(why, "is inside the model gate delivered from a file at ReplicatedStorage.Dest.Shelf") and shelf:FindFirstChild("Sub"):FindFirstChild("Kid") ~= nil, "inside: del refuses, not 'already gone' (" .. tostring(why) .. ")")
	shelf:FindFirstChild("Sub"):SetAttribute("GateFolder", true)
	why = applyOp(op({ op = "rmdir", path = modelPath("Shelf", "Sub"), class = "Folder" }))
	check(has(why, "is inside the model gate delivered from a file at ReplicatedStorage.Dest.Shelf") and shelf:FindFirstChild("Sub") ~= nil, "inside: rmdir refuses, not 'already gone' (" .. tostring(why) .. ")")
	check(not adoptable(dest), "inside: a folder holding a model isn't adoptable")
end

stop()
dest:Destroy()

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

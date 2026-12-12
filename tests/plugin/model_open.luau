-- Runs after the plugin (see prelude.luau): a `model` replace or `modelDel` refuses while a script
-- in the model (or the model's root itself) is open in an editor, like put/del/swap (design
-- models.md 4.6, D29; plugin feature `modelOpen`). Every check prints ok/FAIL; tests/plugin_luau.rs
-- wants no FAIL.

local RS = game:GetService("ReplicatedStorage")
local HS = game:GetService("HttpService")
local function op(t)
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
local function modelPath(...)
	return { "ReplicatedStorage", "Dest", ... }
end

start()
session = "s"
local dest = make("Folder", "Dest", RS, nil, { GateFolder = true })
Models.session, Models.job = "s", 1
local function file(key)
	local src = Instance.new("Model")
	make("Part", "Lid", src)
	BLOBS[key] = SERIALIZE_TEXT({ src })
end
file("m1")

-- 1. replace: a script deep inside the old model is open -> refused, nothing changes; closed ->
-- the same op replaces.
do
	local shelf = make("Model", "Shelf", dest, nil, { GateModel = stampText("b1", "f1") })
	local part = make("Part", "Base", shelf)
	local inner = make("Script", "Inner", part, { Source = "print(1)\n" })
	OPEN_DOCS[inner] = true
	local o = op({ op = "model", path = modelPath("Shelf"), class = "Model", key = "m1", blob = "b2", expect = { fp = fpOf(shelf) } })
	local why = applyOp(o)
	check(has(why, "ReplicatedStorage.Dest.Shelf.Base.Inner is open in an editor in Studio; close it there, then push again"), "replace: an open script inside refuses (" .. tostring(why) .. ")")
	check(shelf.Parent == dest and #dest:GetChildren() == 1 and shelf:FindFirstChild("Lid") == nil and inner.Parent == part, "replace: nothing changed, no new root added")
	check(Models.stamp(shelf:GetAttribute("GateModel")).blob == "b1", "replace: the stamp stays")
	OPEN_DOCS[inner] = nil
	why = applyOp(o)
	local new = dest:FindFirstChild("Shelf")
	check(why == nil and shelf.Parent == nil and new ~= nil and new:FindFirstChild("Lid") ~= nil and #dest:GetChildren() == 1, "replace: closed, the same op replaces (" .. tostring(why) .. ")")
	new:Destroy()
end

-- 2. replace: the model's root is itself an open ModuleScript -> refused.
do
	local pkg = make("ModuleScript", "Pkg", dest, { Source = "return 1\n" }, { GateModel = stampText("b1", "f1") })
	OPEN_DOCS[pkg] = true
	local why = applyOp(op({ op = "model", path = modelPath("Pkg"), class = "ModuleScript", key = "m1", blob = "b2", expect = { fp = fpOf(pkg) } }))
	check(has(why, "ReplicatedStorage.Dest.Pkg is open in an editor") and pkg.Parent == dest and #dest:GetChildren() == 1, "root: an open ModuleScript root refuses (" .. tostring(why) .. ")")
	OPEN_DOCS[pkg] = nil
	pkg:Destroy()
end

-- 3. adopt: taking over someone's model with an open script in it is refused too.
do
	local theirs = make("Model", "Theirs", dest)
	local s = make("LocalScript", "Client", theirs, { Source = "x\n" })
	OPEN_DOCS[s] = true
	local why = applyOp(op({ op = "model", path = modelPath("Theirs"), class = "Model", key = "m1", blob = "b3", expect = { fp = fpOf(theirs) }, adopt = true }))
	check(has(why, "ReplicatedStorage.Dest.Theirs.Client is open in an editor") and theirs.Parent == dest and #dest:GetChildren() == 1 and theirs:GetAttribute("GateModel") == nil, "adopt: an open script inside refuses (" .. tostring(why) .. ")")
	OPEN_DOCS[s] = nil
	theirs:Destroy()
end

-- 4. An edit still wins over open: a wrong fp with an open script gives the "changed" text.
do
	local shelf = make("Model", "Shelf", dest, nil, { GateModel = stampText("b1", "f1") })
	local inner = make("Script", "Inner", shelf, { Source = "print(1)\n" })
	OPEN_DOCS[inner] = true
	local why = applyOp(op({ op = "model", path = modelPath("Shelf"), class = "Model", key = "m1", blob = "b2", expect = { fp = "00000000-1" } }))
	check(has(why, "changed in Studio since gate read it; push again") and not has(why, "open in an editor"), "order: an edit is named before open (" .. tostring(why) .. ")")
	local del = applyOp(op({ op = "modelDel", path = modelPath("Shelf"), blob = "b1", expect = { fp = "00000000-1" } }))
	check(has(del, "edited in Studio since gate read it; left in place"), "order: modelDel names the edit first (" .. tostring(del) .. ")")
	OPEN_DOCS[inner] = nil
	shelf:Destroy()
end

-- 5. modelDel: an open script inside -> left in place; closed -> deleted.
do
	local shelf = make("Model", "Shelf", dest, nil, { GateModel = stampText("b1", "f1") })
	local inner = make("ModuleScript", "Inner", make("Folder", "Lib", shelf), { Source = "return 1\n" })
	local fp = fpOf(shelf)
	OPEN_DOCS[inner] = true
	local why = applyOp(op({ op = "modelDel", path = modelPath("Shelf"), blob = "b1", expect = { fp = fp } }))
	check(has(why, "ReplicatedStorage.Dest.Shelf.Lib.Inner is open in an editor in Studio; close it there, then push again") and shelf.Parent == dest, "modelDel: an open script inside refuses, left in place (" .. tostring(why) .. ")")
	OPEN_DOCS[inner] = nil
	why = applyOp(op({ op = "modelDel", path = modelPath("Shelf"), blob = "b1", expect = { fp = fp } }))
	check(why == nil and shelf.Parent == nil, "modelDel: closed, it goes (" .. tostring(why) .. ")")
end

-- 6. create: an open script elsewhere doesn't matter; neither does an open one outside the model.
do
	local other = make("Script", "Other", dest, { Source = "o\n" })
	OPEN_DOCS[other] = true
	local why = applyOp(op({ op = "model", path = modelPath("Fresh"), class = "Model", key = "m1", blob = "b4" }))
	local fresh = dest:FindFirstChild("Fresh")
	check(why == nil and fresh ~= nil, "create: an unrelated open script changes nothing (" .. tostring(why) .. ")")
	why = applyOp(op({ op = "model", path = modelPath("Fresh"), class = "Model", key = "m1", blob = "b5", expect = { fp = fpOf(fresh) } }))
	check(why == nil and fresh.Parent == nil and dest:FindFirstChild("Fresh") ~= nil, "replace: an open script outside the model changes nothing (" .. tostring(why) .. ")")
	OPEN_DOCS[other] = nil
end

-- 7. FindScriptDocument throwing isn't a refusal (as for scripts).
do
	local fresh = dest:FindFirstChild("Fresh")
	make("Script", "Inner", fresh, { Source = "i\n" })
	local editor = game:GetService("ScriptEditorService")
	local was = editor._extra.FindScriptDocument
	editor._extra.FindScriptDocument = function()
		error("no editor (test)")
	end
	local why = applyOp(op({ op = "modelDel", path = modelPath("Fresh"), blob = "b5", expect = { fp = fpOf(fresh) } }))
	editor._extra.FindScriptDocument = was
	check(why == nil and fresh.Parent == nil, "throwing: FindScriptDocument failing doesn't refuse (" .. tostring(why) .. ")")
end

stop()
dest:Destroy()

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

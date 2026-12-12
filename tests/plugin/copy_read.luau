-- Runs after the plugin (see prelude.luau): gate view --copy (feature "copyRead", Models.copyRead).
-- A world job {kind = read, copyRead = true} serializes a subtree of an agent's copy and uploads
-- it; it writes nothing to the place (no ids, marks, stamps, attributes or recording) and runs
-- in an agent's own copy only.

do
	IS_COPY, COPY_ID = true, "a"
	local WS = game:GetService("Workspace")
	local SS = game:GetService("ServerStorage")
	local foo = make("Model", "Foo", WS)
	local bar = make("Model", "Bar", foo, nil, { Kind = "crate" })
	make("Part", "Lid", bar, { Anchored = true })
	make("Part", "Side", bar)
	make("Folder", "Twin", WS)
	make("Folder", "Twin", WS)
	local recordings = 0
	local history = game:GetService("ChangeHistoryService")
	local wasBegin = history._extra.TryBeginRecording
	history._extra.TryBeginRecording = function(...)
		recordings += 1
		return wasBegin(...)
	end
	local function place()
		return SERIALIZE_TEXT({ WS, SS })
	end
	local function result(rs, id)
		for _, r in rs do
			if r.unit == id then
				return r
			end
		end
		return {}
	end
	local before = place()
	local expected = SERIALIZE_TEXT({ bar })

	UPLOADS = {}
	local rs = runWorld("s", 1, { kind = "read", copyRead = true, units = { { id = "view", path = "Workspace.Foo.Bar" } } })
	local r = result(rs, "view")
	check(r.error == nil and r.found == true and r.blob == true, "the subtree is read: " .. tostring(r.error))
	check(UPLOADS["view"] == expected, "the upload is the subtree's own serialization")
	check(r.path == "Workspace.Foo.Bar" and r.class == "Model" and r.instances == 3 and r.bytes == #expected, "the result names the path, class, instance count and size")
	check(place() == before, "nothing in the place changed (no GateId, mark, attribute)")
	check(SS:FindFirstChild(WORLD_FOLDER) == nil and next(stamps()) == nil, "no world folder and no stamps")
	check(recordings == 0, "no ChangeHistory recording")
	check(bar:GetAttribute("GateId") == nil and bar:GetAttribute(GATE_UNIT) == nil and bar:GetAttribute("Kind") == "crate", "the root keeps exactly its own attributes")

	check(r.unuploaded == nil, "nothing made in the copy to name")
	-- a mesh made in the copy serializes as None: read all the same, and named
	local made = make("MeshPart", "Roof", bar, { MeshContent = { SourceType = { Name = "Object" } } })
	r = result(runWorld("s", 1, { kind = "read", copyRead = true, units = { { id = "view", path = "Workspace.Foo.Bar" } } }), "view")
	check(r.error == nil and r.blob == true and type(r.unuploaded) == "table" and #r.unuploaded == 1 and r.unuploaded[1].path == "Bar.Roof" and r.unuploaded[1].property == "MeshContent", "content that isn't uploaded is named")
	made:Destroy()

	-- nothing there, or two instances with one name: no upload
	UPLOADS = {}
	rs = runWorld("s", 2, { kind = "read", copyRead = true, units = { { id = "view", path = "Workspace.Nope" } } })
	check(result(rs, "view").found == false and UPLOADS["view"] == nil, "a path with nothing at it is found = false")
	rs = runWorld("s", 3, { kind = "read", copyRead = true, units = { { id = "view", path = "Workspace.Twin" } } })
	check(string.find(result(rs, "view").error or "", "rename all but one", 1, true) ~= nil and UPLOADS["view"] == nil, "two instances at the path: an error")
	rs = runWorld("s", 4, { kind = "apply", copyRead = true, units = { { id = "view", path = "Workspace.Foo" } } })
	check(string.find(result(rs, "view").error or "", "only reads", 1, true) ~= nil and UPLOADS["view"] == nil, "a copyRead job only reads")

	-- never in a test place, a real place or the shared place
	rs = runWorld("s", 5, { kind = "read", copyRead = true, shared = true, units = { { id = "view", path = "Workspace.Foo" } } })
	check(string.find(result(rs, "view").error or "", "only an agent's own copy", 1, true) ~= nil and UPLOADS["view"] == nil, "a shared copyRead is refused")
	COPY_ID = "test-1"
	rs = runWorld("s", 6, { kind = "read", copyRead = true, units = { { id = "view", path = "Workspace.Foo" } } })
	check(string.find(result(rs, "view").error or "", "only an agent's own copy", 1, true) ~= nil and UPLOADS["view"] == nil, "a test place is refused")
	COPY_ID = "a"
	rawset(game, "PlaceId", 42)
	rs = runWorld("s", 7, { kind = "read", copyRead = true, units = { { id = "view", path = "Workspace.Foo" } } })
	check(string.find(result(rs, "view").error or "", "only an agent's own copy", 1, true) ~= nil and UPLOADS["view"] == nil, "a published place (PlaceId set) is refused")
	rawset(game, "PlaceId", 0)
	IS_COPY = false
	rs = runWorld("s", 8, { kind = "read", copyRead = true, units = { { id = "view", path = "Workspace.Foo" } } })
	check(string.find(result(rs, "view").error or "", "only an agent's own copy", 1, true) ~= nil and UPLOADS["view"] == nil, "the real place is refused")
	check(place() == before and recordings == 0, "still nothing changed")
	history._extra.TryBeginRecording = wasBegin
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

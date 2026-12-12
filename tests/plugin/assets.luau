-- Runs after the plugin (see prelude.luau): gate world assets in a copy (W9-assets route A).
-- A stand-in AssetService records CreateAssetAsync calls; Content values are tables with a
-- SourceType. Checks: what Assets.find detects, the upload's creator and timeout, the MeshPart
-- swap through ApplyMesh (the same instance keeps its GateId), an image swap by property, a
-- failed upload, the per-job cap, a user creator that isn't the Studio's user, and a pull that
-- lists what it can't keep and leaves the copy's stamp. Every check prints ok/FAIL.

do
	IS_COPY, COPY_ID = true, "card"
	local WS = game:GetService("Workspace")
	game:GetService("CollectionService")._extra.GetTagged = function(_, tag)
		local out = {}
		for _, d in game:GetDescendants() do
			if d:HasTag(tag) then
				table.insert(out, d)
			end
		end
		return out
	end
	-- uploads run at once here (the plugin spawns them and waits with a deadline)
	task.spawn = function(f, ...)
		f(...)
	end
	Enum.AssetType = { Mesh = "Mesh", Image = "Image" }
	Enum.AssetCreatorType = { Group = "CreatorGroup", User = "CreatorUser" }
	Enum.CreateAssetResult = { Success = "Success", Failure = "Failure" }
	Vector2 = Vector2 or { zero = "zero" }
	local function content(kind, extra)
		local c = { SourceType = { Name = kind } }
		for k, v in extra or {} do
			c[k] = v
		end
		return c
	end
	Content = {
		fromAssetId = function(id)
			return content("Uri", { Uri = "rbxassetid://" .. tostring(id) })
		end,
	}
	local function editableMesh(n)
		return {
			GetVertices = function()
				local out = {}
				for k = 1, n do
					table.insert(out, "v" .. k)
				end
				return out
			end,
			GetPosition = function(_, v)
				local k = tonumber(string.sub(v, 2))
				return { X = k, Y = 0, Z = 0 }
			end,
			GetFaces = function()
				return { "f1" }
			end,
			GetFaceVertices = function()
				return { "v1", "v2", "v3" }
			end,
		}
	end
	local image = {
		Size = "2, 2",
		ReadPixelsBuffer = function()
			return buffer.fromstring("pixels")
		end,
	}
	local calls, nextId, failNext = {}, 1000, nil
	Assets.service = {
		CreateAssetAsync = function(_, obj, t, params)
			table.insert(calls, { obj = obj, t = t, params = params })
			if failNext then
				local e = failNext
				failNext = nil
				error(e)
			end
			nextId += 1
			return Enum.CreateAssetResult.Success, nextId
		end,
		CreateMeshPartAsync = function(_, c, options)
			local made = Instance.new("MeshPart")
			made.MeshContent = c
			-- Studio's defaults for what the options leave out
			made.CollisionFidelity = options and options.CollisionFidelity or "Default"
			made.RenderFidelity = options and options.RenderFidelity or "Automatic"
			made.FluidFidelity = "Automatic"
			made.TextureContent = content("None")
			return made
		end,
		CreateEditableMeshAsync = function()
			return editableMesh(4)
		end,
		CreateEditableImageAsync = function()
			return image
		end,
	}
	Assets.studio = {
		GetUserId = function()
			return 77
		end,
	}

	-- the unit: a hut with a copy-made roof (EditableMesh), an opaque door and a decal image,
	-- a Creator Store window (an asset id: left alone) and a plain part
	local hut = make("Model", "Hut", WS, nil, { GateUnit = "hut", GateId = "hut" })
	hut:AddTag("GateUnit")
	local roofMesh = editableMesh(3)
	local roofTexture = content("Uri", { Uri = "rbxassetid://77" })
	local roof = make("MeshPart", "Roof", hut, { MeshContent = content("Object", { Object = roofMesh }), TextureContent = roofTexture, CollisionFidelity = "Box", RenderFidelity = "Precise", FluidFidelity = "UseCollisionGeometry" }, { GateId = "roof" })
	local applied = {}
	roof._extra.ApplyMesh = function(self, other)
		table.insert(applied, other)
		for _, prop in { "MeshContent", "TextureContent", "CollisionFidelity", "RenderFidelity", "FluidFidelity" } do
			self[prop] = other[prop]
		end
	end
	local door = make("MeshPart", "Door", hut, { MeshContent = content("Opaque") })
	local sign = make("Decal", "Sign", door, { ColorMapContent = content("Object", { Object = image }) })
	make("MeshPart", "Window", hut, { MeshContent = content("Uri", { Uri = "rbxassetid://5" }) })
	make("Part", "Floor", hut)

	local found = Assets.find(hut)
	check(#found == 3, "three copy-made contents found (" .. #found .. ")")
	check(found[1].path == "Hut.Roof" and found[1].kind == "Object" and found[1].type == "Mesh" and found[1].gid == "roof", "the roof: Object mesh with its GateId")
	check(found[2].path == "Hut.Door" and found[2].kind == "Opaque", "the door: Opaque")
	check(found[3].path == "Hut.Door.Sign" and found[3].property == "ColorMapContent" and found[3].type == "Image", "the sign: an image")

	-- what never travels isn't uploaded: generated content and instances that aren't Archivable
	local gen = make("ProceduralModel", "Fence", hut)
	local folder = make("GeneratedFolder", "Generated", gen)
	make("MeshPart", "Post", folder, { MeshContent = content("Object", { Object = roofMesh }) })
	local draft = make("Folder", "Draft", hut)
	draft.Archivable = false
	make("MeshPart", "Sketch", draft, { MeshContent = content("Object", { Object = roofMesh }) })
	check(#Assets.find(hut) == 3, "generated and non-Archivable content is left out")
	gen:Destroy()
	draft:Destroy()
	-- same-named siblings each have a path of their own
	local twins = make("Model", "Twins", WS)
	for _ = 1, 3 do
		make("MeshPart", "Rock", twins, { MeshContent = content("Object", { Object = roofMesh }) })
	end
	local paths = {}
	for _, f in Assets.find(twins) do
		table.insert(paths, f.path)
	end
	check(table.concat(paths, " ") == "Twins.Rock Twins.Rock[2] Twins.Rock[3]", "same-named siblings: " .. table.concat(paths, " "))
	twins:Destroy()

	-- a user creator that isn't this Studio's user is refused before any upload
	local r = runWorld("s", 1, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "User", id = 5 } } } })
	check(r[1].refused and string.find(r[1].refused, "signed in as user 77, not user 5", 1, true) ~= nil and #calls == 0, "a second account can't upload as the first: " .. tostring(r[1].refused))

	-- a unit marked twice (a renamed duplicate), or another unit at the path: nothing is uploaded,
	-- as the pull afterwards would fail; a unit not marked yet goes by its path
	local twin = make("Model", "Hut2", WS, nil, { GateUnit = "hut", GateId = "hut" })
	twin:AddTag("GateUnit")
	local group = { type = "Group", id = 9 }
	r = runWorld("s", 11, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = group } } })
	check(r[1].found == false and string.find(r[1].why or "", "several instances are marked as unit hut", 1, true) ~= nil and #calls == 0, "a unit marked twice uploads nothing: " .. json(r[1]))
	twin:Destroy()
	r = runWorld("s", 12, { kind = "assets", units = { { id = "barn", path = "Workspace.Hut", creator = group } } })
	check(r[1].found == false and string.find(r[1].why or "", "is marked as unit hut, not barn", 1, true) ~= nil and #calls == 0, "another unit at the path uploads nothing: " .. json(r[1]))
	make("Model", "Shed", WS)
	r = runWorld("s", 13, { kind = "assets", units = { { id = "shed", path = "Workspace.Shed", creator = group } } })
	check(r[1].found == true and #r[1].uploads == 0, "a unit not marked yet is found by its path: " .. json(r[1]))
	local listed = Assets.listed(found)
	check(listed[1].gid == "roof" and listed[2].gid == nil, "the list names each GateId there is: " .. json(listed))

	-- the group, two uploads per job: roof and door now, the sign left for the next job
	r = runWorld("s", 2, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "Group", id = 9 }, max = 2 } } })
	local u = r[1]
	check(u.found == true and #u.uploads == 2 and u.left == 1, "two uploads, one left: " .. json(u))
	check(#calls == 2 and calls[1].obj == roofMesh and calls[1].t == "Mesh" and calls[1].params.CreatorId == 9 and calls[1].params.CreatorType == "CreatorGroup", "the roof's EditableMesh uploaded as the group")
	check(string.find(calls[1].params.Description, "unit hut, Hut.Roof.MeshContent", 1, true) ~= nil, "the upload says where it came from")
	check(u.uploads[1].assetId == 1001 and u.uploads[1].swapped == true and u.uploads[1].how == "ApplyMesh", "the roof swapped through ApplyMesh: " .. json(u.uploads[1]))
	check(#applied == 1 and roof.Parent == hut and roof:GetAttribute("GateId") == "roof", "the same roof instance keeps its GateId")
	check(roof.MeshContent.Uri == "rbxassetid://1001", "the roof now loads asset 1001")
	check(roof.CollisionFidelity == "Box" and roof.RenderFidelity == "Precise" and roof.FluidFidelity == "UseCollisionGeometry" and roof.TextureContent == roofTexture, "the swap keeps the roof's texture and fidelities")
	check(u.uploads[1].source == Assets.source(roofMesh, "Mesh") and u.uploads[1].source ~= "unread", "the source fingerprint is the mesh's")
	check(u.uploads[2].assetId == 1002 and u.uploads[2].how == "set" and door.MeshContent.Uri == "rbxassetid://1002", "the opaque door read back, uploaded and set: " .. json(u.uploads[2]))

	-- the next job: the sign, whose upload fails for the group role; nothing swapped
	failNext = "User is not authorized to create assets for this group"
	r = runWorld("s", 3, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "Group", id = 9 }, max = 2 } } })
	u = r[1]
	check(#u.uploads == 1 and u.left == 0 and u.uploads[1].assetId == nil and string.find(u.uploads[1].error, "not authorized", 1, true) ~= nil, "a refused upload is reported: " .. json(u))
	check(Assets.kind(sign.ColorMapContent) == "Object", "the sign keeps its image")
	r = runWorld("s", 4, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "Group", id = 9 } } } })
	check(r[1].uploads[1].assetId == 1003 and r[1].uploads[1].how == "set" and sign.ColorMapContent.Uri == "rbxassetid://1003", "then the sign uploads and is set")
	check(#Assets.find(hut) == 0, "nothing copy-made is left")

	-- a swap that fails after the upload: recorded by gate, skipped for the rest of the run, and
	-- the next run swaps the recorded id in again (same source) instead of uploading twice
	local bad = make("MeshPart", "Bad", hut, { MeshContent = content("Object", { Object = editableMesh(5) }) }, { GateId = "bad" })
	local realSwap = Assets.swap
	Assets.swap = function()
		error("ApplyMesh refused", 0)
	end
	local before = #calls
	r = runWorld("s", 41, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "Group", id = 9 } } } })
	local first = r[1].uploads[1]
	check(#calls == before + 1 and first.assetId == 1004 and string.find(first.error or "", "swap failed: ApplyMesh refused", 1, true) ~= nil and Assets.kind(bad.MeshContent) == "Object", "a failed swap keeps the asset id and the content: " .. json(r[1]))
	r = runWorld("s", 42, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "Group", id = 9 }, skip = { { path = "Hut.Bad", property = "MeshContent" } } } } })
	check(#calls == before + 1 and #r[1].uploads == 0 and r[1].left == 0, "what failed earlier in the run isn't tried again: " .. json(r[1]))
	r = runWorld("s", 43, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "Group", id = 9 }, known = { { gid = "bad", path = "Hut.Bad", property = "MeshContent", source = first.source, assetId = 1004 } } } } })
	check(#calls == before + 1 and r[1].uploads[1].reused == true and r[1].uploads[1].assetId == 1004 and string.find(r[1].uploads[1].error or "", "asset 1004 (uploaded before)", 1, true) ~= nil, "a recorded upload isn't uploaded again: " .. json(r[1]))
	Assets.swap = realSwap
	-- another source under the same path is a new mesh: uploaded
	r = runWorld("s", 44, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "Group", id = 9 }, known = { { gid = "bad", path = "Hut.Bad", property = "MeshContent", source = "other", assetId = 1004 } } } } })
	check(#calls == before + 2 and r[1].uploads[1].reused == nil and r[1].uploads[1].assetId == 1005, "an edited mesh uploads anew: " .. json(r[1]))
	-- the recorded id with the same source: swapped in, no upload
	bad.MeshContent = content("Object", { Object = editableMesh(5) })
	r = runWorld("s", 45, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "Group", id = 9 }, known = { { gid = "bad", path = "Hut.Bad", property = "MeshContent", source = first.source, assetId = 1004 } } } } })
	check(#calls == before + 2 and r[1].uploads[1].reused == true and r[1].uploads[1].swapped == true and bad.MeshContent.Uri == "rbxassetid://1004", "the recorded id swapped in: " .. json(r[1]))

	-- an upload that never answers times out and the job goes on
	Assets.TIMEOUT = 0
	local slow = make("MeshPart", "Slow", hut, { MeshContent = content("Object", { Object = editableMesh(3) }) })
	task.spawn = function() end
	r = runWorld("s", 5, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "Group", id = 9 } } } })
	check(string.find(r[1].uploads[1].error or "", "timed out", 1, true) ~= nil, "a stuck upload times out: " .. json(r[1]))
	check(Assets.kind(slow.MeshContent) == "Object", "and swaps nothing")

	-- past the job's time budget nothing more starts: counted in `left` for the next job
	Assets.BUDGET = -1
	r = runWorld("s", 51, { kind = "assets", units = { { id = "hut", path = "Workspace.Hut", creator = { type = "Group", id = 9 } } } })
	check(#r[1].uploads == 0 and r[1].left == 1, "over the budget the rest waits for the next job: " .. json(r[1]))
	Assets.BUDGET = 50

	-- a pull lists what it can't keep, and the copy's stamp stays as it was
	setStamp("hut", "before")
	upload = function() end
	serializeSettled = function()
		return buffer.fromstring("hut")
	end
	local before = stamps()["hut"]
	local res = { unit = "hut" }
	local ok = pcall(finishUnit, "s", 6, "pull", { id = "hut", path = "Workspace.Hut" }, false, { root = hut, refs = {} }, res)
	check(res.unuploaded and #res.unuploaded == 1 and res.unuploaded[1].path == "Hut.Slow" and res.unuploaded[1].kind == "Object", "a pull lists the copy-made mesh: " .. json(res.unuploaded or {}) .. tostring(ok))
	check(ok and before == "before" and stamps()["hut"] == before, "and leaves the copy's stamp")

	-- the shared place never runs it
	IS_COPY = false
	rawset(game, "PlaceId", 1)
	r = runWorld("s", 7, { kind = "assets", shared = true, units = { { id = "hut", path = "Workspace.Hut" } } })
	check(r[1].error ~= nil, "the shared place refuses an assets job")
	rawset(game, "PlaceId", 0)
	IS_COPY = true
end
if FAILS == 0 then
	print("all plugin checks passed")
end

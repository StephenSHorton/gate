-- Runs after the plugin (see prelude.luau): terrain boxes in a copy (W7, TerrainBoxes). The
-- sample box is the one `world::terrain::tests::sample` builds, so its packed bytes and
-- fingerprint are the ones the Rust test pins: the plugin's pack order is Rust's.

do
	IS_COPY, COPY_ID = true, "a"
	local V = 32 * 32 * 32
	local function idx(x, y, z)
		return x + 32 * y + 1024 * z
	end
	-- box 1_0_-1: its first voxel is (32, 0, -32)
	local box = { id = "1_0_-1", corner = { 32, 0, -32 } }
	local function put(x, y, z, m, so, lo)
		TERRAIN_SET(32 + x, y, -32 + z, m, so, lo)
	end
	local function sample()
		TERRAIN_VOXELS = {}
		for z = 0, 31 do
			for x = 0, 31 do
				for y = 0, 1 do
					put(x, y, z, 2, 1, 0)
				end
			end
		end
		for y = 2, 9 do
			put(3, y, 5, 7, 1, 0)
		end
		put(31, 2, 0, 9, 0.5, 0)
		for x = 0, 3 do
			put(x, 2, 30, 0, 0, 1)
		end
	end

	check(fingerprint(buffer.fromstring("")) == "811c9dc5-0" and fingerprint(buffer.fromstring("abc")) == "1a47e90b-3", "fingerprint is Rust's terrain::fp")

	sample()
	local b = TerrainBoxes.read(TERRAIN, box)
	check(buffer.len(b) == 9 * V, "a .vox is 294912 bytes")
	check(buffer.readu8(b, idx(3, 5, 5)) == 7 and buffer.readu8(b, idx(3, 5, 5) + 1) == 0, "material plane: x fastest")
	check(buffer.readu8(b, idx(0, 1, 0)) == 2 and buffer.readu8(b, idx(0, 2, 0)) == 0, "material plane: then y")
	check(buffer.readf32(b, V + 4 * idx(31, 2, 0)) == 0.5, "solid occupancy plane after the material plane")
	check(buffer.readf32(b, 5 * V + 4 * idx(1, 2, 30)) == 1 and buffer.readf32(b, 5 * V + 4 * idx(1, 2, 29)) == 0, "liquid occupancy plane last, z slowest")
	check(fingerprint(b) == SAMPLE_FP, "the sample packs to the bytes Rust pins: " .. fingerprint(b))

	-- pull: both blobs uploaded and the slots answered; nothing stamped
	TERRAIN_SLOTS = { [2] = { material = "Grass", variant = "", color = { 0.2, 0.5, 0.1 } }, [7] = { material = "Rock", variant = "", color = { 0.4, 0.4, 0.4 } } }
	local rs = runWorld("s", 1, { kind = "pull", units = {}, terrain = { boxes = { box }, slots = true } })
	local function result(id)
		for _, r in rs do
			if r.unit == id then
				return r
			end
		end
		return {}
	end
	check(result("1_0_-1").fp == SAMPLE_FP and result("1_0_-1").error == nil, "pull reports the fingerprint " .. tostring(result("1_0_-1").error))
	check(UPLOADS["1_0_-1.vox"] == buffer.tostring(b), "pull uploads the .vox")
	check(string.find(UPLOADS["1_0_-1.rbxm"] or "", "TerrainRegion", 1, true) ~= nil, "pull uploads the region's serialization")
	check(stamps()["terrain:1_0_-1"] == nil and stamps()["terrain:slots"] == nil, "pull stamps nothing (the files aren't written yet)")
	local sl = result("~slots").slots or {}
	check(#sl == 2 and sl[1].slot == 2 and sl[1].material == "Grass" and sl[2].slot == 7, "pull answers the slot table")
	-- the files written: the CLI's stamp job
	rs = runWorld("s", 1, { kind = "apply", units = {}, terrain = { boxes = {}, stamp = { { id = box.id, corner = box.corner, fp = SAMPLE_FP } }, slotsStamp = sl } })
	check(result("1_0_-1").stamped == true and stamps()["terrain:1_0_-1"] == SAMPLE_FP, "a box that still holds the pulled voxels is stamped")
	check(result("~slots").stamped == true and string.find(stamps()["terrain:slots"], "Rock", 1, true) ~= nil, "the slot table is stamped")
	rs = runWorld("s", 1, { kind = "apply", units = {}, terrain = { boxes = {}, stamp = { { id = box.id, corner = box.corner, fp = "other" } }, slotsStamp = { sl[1] } } })
	check(result("1_0_-1").stamped == false and result("~slots").stamped == false and stamps()["terrain:1_0_-1"] == SAMPLE_FP, "a box or table changed since keeps its old stamp")

	local pulledRegion = UPLOADS["1_0_-1.rbxm"]

	-- a pull of a box the file holds already uploads only the region
	UPLOADS = {}
	rs = runWorld("s", 2, { kind = "pull", units = {}, terrain = { boxes = { { id = box.id, corner = box.corner, have = SAMPLE_FP } } } })
	check(result("1_0_-1").blob == nil and UPLOADS["1_0_-1.vox"] == nil and UPLOADS["1_0_-1.rbxm"] ~= nil, "a pull of a clean box uploads no .vox")

	-- read: no upload when the copy holds the file's fingerprint
	UPLOADS = {}
	rs = runWorld("s", 2, { kind = "read", units = {}, terrain = { boxes = { { id = box.id, corner = box.corner, have = SAMPLE_FP } }, slots = true } })
	check(result("1_0_-1").blob == nil and UPLOADS["1_0_-1.vox"] == nil and result("1_0_-1").stamp == SAMPLE_FP, "read of a clean box uploads nothing")
	rs = runWorld("s", 3, { kind = "read", units = {}, terrain = { boxes = { { id = box.id, corner = box.corner, have = "x" } } } })
	check(result("1_0_-1").blob == true and UPLOADS["1_0_-1.vox"] == buffer.tostring(b), "read of a box that differs uploads it")

	-- apply into a copy whose box is carved and whose slot 9 is empty: the slot first, then the
	-- paste, and the read-back is the sample
	BLOBS["1_0_-1.rbxm"] = pulledRegion
	TERRAIN_VOXELS = {}
	put(10, 10, 10, 3, 1, 0)
	-- a voxel just outside the box (the next box in x)
	TERRAIN_SET(64, 0, -32, 3, 1, 0)
	local live = fingerprint(TerrainBoxes.read(TERRAIN, box))
	TERRAIN_LOG = {}
	UPLOADS = {}
	local slotOp = { slot = 9, set = { material = "Sand", variant = "", color = { 0.9, 0.8, 0.5 } }, expect = nil }
	rs = runWorld("s", 4, { kind = "apply", units = {}, terrain = { boxes = { { id = box.id, corner = box.corner, expectFp = live, uses = { 2, 7, 9 } } }, slots = { slotOp }, stampSlots = { sl[1] } } })
	check(result("~slots").results and result("~slots").results[1].ok == true, "the slot is set")
	check(TERRAIN_LOG[1] == "slot 9" and TERRAIN_LOG[2] == "paste 32,0,-32", "slots before boxes: " .. table.concat(TERRAIN_LOG, "; "))
	check(result("1_0_-1").written == true and result("1_0_-1").fp == SAMPLE_FP and UPLOADS["1_0_-1.vox"] == buffer.tostring(b), "the paste reads back as the sample " .. tostring(result("1_0_-1").error))
	check(TERRAIN_VOXELS["42,10,-22"] == nil, "pasteEmptyCells carves what the copy had")
	check(TERRAIN_VOXELS["64,0,-32"] ~= nil, "a voxel outside the box stays")
	check(stamps()["terrain:1_0_-1"] == SAMPLE_FP and string.find(stamps()["terrain:slots"], "Sand", 1, true) ~= nil, "apply stamps the box and the slots")
	check(string.find(stamps()["terrain:slots"], "Grass", 1, true) ~= nil and string.find(stamps()["terrain:slots"], "Rock", 1, true) == nil, "a slot not in stampSlots isn't stamped")

	-- a region bigger than one box would write over the next box too: refused, nothing written
	local before = fingerprint(TerrainBoxes.read(TERRAIN, box))
	BLOBS["1_0_-1.rbxm"] = buffer.tostring(game:GetService("SerializationService"):SerializeInstancesAsync({ TERRAIN:CopyRegion(Region3int16.new(Vector3int16.new(32, 0, -32), Vector3int16.new(63, 31, 0))) }))
	TERRAIN_LOG = {}
	rs = runWorld("s", 14, { kind = "apply", units = {}, terrain = { boxes = { { id = box.id, corner = box.corner, expectFp = before } } } })
	check(string.find(result("1_0_-1").error or "", "32x32x33 cells, not one box", 1, true) ~= nil and #TERRAIN_LOG == 0, "an oversized region isn't pasted into the copy: " .. tostring(result("1_0_-1").error))
	check(fingerprint(TerrainBoxes.read(TERRAIN, box)) == before and TERRAIN_VOXELS["64,0,-32"] ~= nil, "nothing changed")
	BLOBS["1_0_-1.rbxm"] = pulledRegion

	-- the box changed since the read: nothing written
	put(0, 20, 0, 3, 1, 0)
	TERRAIN_LOG = {}
	rs = runWorld("s", 5, { kind = "apply", units = {}, terrain = { boxes = { { id = box.id, corner = box.corner, expectFp = SAMPLE_FP } } } })
	check(string.find(result("1_0_-1").error or "", "changed since gate read it", 1, true) ~= nil and #TERRAIN_LOG == 0, "a box changed since the read isn't pasted")

	-- a slot that can't be set (its variant is missing) keeps the boxes that use it out
	local now = fingerprint(TerrainBoxes.read(TERRAIN, box))
	rs = runWorld("s", 6, {
		kind = "apply",
		units = {},
		terrain = {
			boxes = { { id = box.id, corner = box.corner, expectFp = now, uses = { 2, 12 } } },
			slots = {
				{ slot = 12, set = { material = "Asphalt", variant = "Road", color = { 0.1, 0.1, 0.1 } } },
				{ slot = 7, set = { material = "Slate", variant = "", color = { 0.5, 0.5, 0.5 } }, expect = TERRAIN_SLOTS[7] },
			},
			stampSlots = { sl[1], sl[2] },
		},
	})
	local stamped = stamps()["terrain:slots"]
	check(result("~slots").results[2].ok == true and string.find(stamped, "Slate", 1, true) ~= nil and string.find(stamped, "Rock", 1, true) == nil, "the slot that was set is stamped though another failed")
	check(string.find(stamped, "Asphalt", 1, true) == nil and string.find(stamped, "Grass", 1, true) ~= nil, "the failed slot's stamp stays")
	TERRAIN_LOG = {}
	check(result("~slots").results[1].ok == false and string.find(result("~slots").results[1].reason, "Road", 1, true) ~= nil, "a missing variant fails the slot")
	check(string.find(result("1_0_-1").error or "", "uses slot 12", 1, true) ~= nil and fingerprint(TerrainBoxes.read(TERRAIN, box)) == now, "a box using a failed slot isn't pasted")
	-- a slot changed since the read isn't set
	TERRAIN_SLOTS[9] = { material = "Mud", variant = "", color = { 0.3, 0.2, 0.1 } }
	TERRAIN_LOG = {}
	rs = runWorld("s", 7, { kind = "apply", units = {}, terrain = { boxes = {}, slots = { slotOp } } })
	check(result("~slots").results[1].ok == false and #TERRAIN_LOG == 0, "a slot op whose expect fails changes nothing")

	-- a land's job never runs in a copy, nor a copy's in the real place
	rs = runWorld("s", 8, { kind = "read", shared = true, units = {}, terrain = { boxes = { box } } })
	check(string.find(result("1_0_-1").error or "", "only in the real place", 1, true) ~= nil, "a shared terrain job is refused in a copy")
	IS_COPY = false
	rs = runWorld("s", 9, { kind = "read", units = {}, terrain = { boxes = { box } } })
	check(string.find(result("1_0_-1").error or "", "agent's copy", 1, true) ~= nil, "a terrain job outside a copy is refused")
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

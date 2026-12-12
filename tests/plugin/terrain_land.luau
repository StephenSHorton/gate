-- Terrain in the real place (W7-land): gate land's apply is one step per box from the checks to
-- the read-back, stamps nothing, and writes only under the lease it names. Run after the prelude
-- and the plugin (tests/plugin_luau.rs). EVENTS lists what could let someone else in (a wait, a
-- request) among the terrain calls, in order.
do
	session = "s"
	local lease = { name = "GateLandLease_abc", landId = "land-1" }
	local function hold(landId, till)
		game:GetService("ServerStorage"):SetAttribute(lease.name, encodeJson({ holder = "PC-A", landId = landId, ["until"] = till }))
	end
	local rs
	local function result(id)
		for _, r in rs do
			if r.unit == id then
				return r
			end
		end
		return {}
	end
	local function has(r, words)
		return string.find(r.error or "", words, 1, true) ~= nil
	end
	local A = { id = "0_0_0", corner = { 0, 0, 0 } }
	local B = { id = "1_0_0", corner = { 32, 0, 0 } }
	local function fpOf(box)
		return fingerprint(TerrainBoxes.read(TERRAIN, box))
	end
	local function region(box)
		return buffer.tostring(game:GetService("SerializationService"):SerializeInstancesAsync({ TERRAIN:CopyRegion(TerrainBoxes.cells(box)) }))
	end

	-- main's boxes: built here, kept as files, then the place is emptied
	IS_COPY = false
	game.PlaceId = 1
	TERRAIN_SLOTS = { [2] = { material = "Grass", variant = "", color = { 0, 1, 0 } } }
	TERRAIN_VOXELS = {}
	TERRAIN_SET(1, 2, 3, 2, 1, 0)
	TERRAIN_SET(33, 2, 3, 2, 0.5, 0)
	local oursA, oursB = fpOf(A), fpOf(B)
	BLOBS["0_0_0.rbxm"], BLOBS["1_0_0.rbxm"] = region(A), region(B)
	TERRAIN_VOXELS = {}
	TERRAIN_SET(4, 4, 4, 2, 1, 0)
	local baseA, baseB = fpOf(A), fpOf(B)
	local grass = { slot = 2, material = "Grass", variant = "", color = { 0, 1, 0 } }
	local function job(boxes, l)
		return { kind = "apply", shared = true, units = {}, terrain = { boxes = boxes, expectSlots = { grass }, settle = 2, lease = l or lease } }
	end
	local function a(expect)
		return { id = A.id, corner = A.corner, expectFp = expect or baseA, oursFp = oursA, uses = { 2 } }
	end
	local function b()
		return { id = B.id, corner = B.corner, expectFp = baseB, oursFp = oursB, uses = { 2 } }
	end

	-- the event log
	local EVENTS = {}
	local function wrap(t, name, word)
		local f = t[name]
		t[name] = function(...)
			table.insert(EVENTS, word)
			return f(...)
		end
	end
	wrap(TERRAIN._extra, "ReadVoxelChannels", "read")
	wrap(TERRAIN._extra, "PasteRegion", "paste")
	wrap(TERRAIN._extra, "CopyRegion", "copy")
	wrap(task, "wait", "wait")
	wrap(game:GetService("HttpService")._extra, "RequestAsync", "request")

	-- no lease, another land's, an expired one: nothing is written
	for _, case in { { nil, "lease isn't this land's" }, { "land-2", "lease isn't this land's" }, { "land-1", "lease isn't this land's", -1 } } do
		if case[1] then
			hold(case[1], case[3] or 9e9)
		end
		local ok, err = pcall(function()
			rs = runWorld("s", 1, job({ a() }))
		end)
		check(ok and has(result(A.id), case[2]), "a land without its lease is refused: " .. tostring(err or result(A.id).error))
	end
	rs = runWorld("s", 1, job({ a() }, { name = "GateLanded_abc", landId = "land-1" }))
	check(has(result(A.id), "names the land lease"), "only a land lease counts: " .. tostring(result(A.id).error))
	check(#TERRAIN_LOG == 0, "nothing was written without a lease")
	hold("land-1", 9e9)

	-- a read takes a list of fingerprints gate has, and needs no lease
	EVENTS = {}
	rs = runWorld("s", 2, { kind = "read", shared = true, units = {}, terrain = { boxes = { { id = A.id, corner = A.corner, have = { "x", baseA } }, { id = B.id, corner = B.corner, have = { "x" } } }, slots = true } })
	check(result(A.id).fp == baseA and result(A.id).blob == nil, "a box gate has isn't uploaded")
	check(result(B.id).blob == true and result("~slots").slots[1].material == "Grass", "one it lacks is, with the slots")

	UPLOADS = {}
	rs = runWorld("s", 2, { kind = "read", shared = true, units = {}, terrain = { boxes = { { id = A.id, corner = A.corner, have = true } } } })
	check(result(A.id).fp == baseA and next(UPLOADS) == nil, "have = true asks for the fingerprint alone")

	-- two boxes: fetch, then check-read, copy, paste, read without anything that yields; the
	-- settle once after both, then both read again
	EVENTS = {}
	TERRAIN_LOG = {}
	rs = runWorld("s", 3, job({ a(), b() }))
	local line = table.concat(EVENTS, " ")
	check(result(A.id).fp == oursA and result(A.id).written == true and result(A.id).blob == nil, "box A landed: " .. tostring(result(A.id).error))
	check(result(B.id).fp == oursB, "box B landed: " .. tostring(result(B.id).error))
	check(line == "request read copy paste read wait request read copy paste read wait read wait read", "nothing yields between the check and the read-back: " .. line)
	check(game:GetService("ServerStorage"):FindFirstChild("GateWorld") == nil, "a land makes no GateWorld in the real place")

	-- painted since the plan; a slot changed since the plan
	local held = fpOf(A)
	TERRAIN_LOG = {}
	rs = runWorld("s", 4, job({ a(baseA) }))
	check(has(result(A.id), "changed since gate read it") and result(A.id).written == nil and #TERRAIN_LOG == 0, "a box painted meanwhile isn't pasted")
	TERRAIN_SLOTS[2] = { material = "Mud", variant = "", color = { 0, 1, 0 } }
	rs = runWorld("s", 5, job({ a(held) }))
	check(has(result(A.id), "material slot 2") and #TERRAIN_LOG == 0, "a box whose slot changed isn't pasted")
	-- an empty slot the box uses, even one the plan says is empty: Studio can't write its voxels
	TERRAIN_SLOTS[2] = nil
	local empty = job({ a(held) })
	empty.terrain.expectSlots = {}
	rs = runWorld("s", 5, empty)
	check(has(result(A.id), "is empty in this place") and #TERRAIN_LOG == 0, "a box using an empty slot isn't pasted: " .. tostring(result(A.id).error))
	TERRAIN_SLOTS[2] = { material = "Grass", variant = "", color = { 0, 1, 0 } }

	-- a region that isn't its .vox is taken out again
	local odd = a(held)
	odd.oursFp = "x"
	rs = runWorld("s", 6, job({ odd }))
	check(has(result(A.id), "doesn't paste as its .vox") and result(A.id).written == nil and fpOf(A) == held, "the box is put back: " .. tostring(result(A.id).error))

	-- a region bigger than one box would write over the next box too: refused, nothing written
	local mainA = BLOBS["0_0_0.rbxm"]
	local nextB = fpOf(B)
	BLOBS["0_0_0.rbxm"] = buffer.tostring(game:GetService("SerializationService"):SerializeInstancesAsync({ TERRAIN:CopyRegion(Region3int16.new(Vector3int16.new(0, 0, 0), Vector3int16.new(63, 31, 31))) }))
	TERRAIN_LOG = {}
	rs = runWorld("s", 20, job({ a(held) }))
	check(has(result(A.id), "64x32x32 cells, not one box") and result(A.id).written == nil and #TERRAIN_LOG == 0, "an oversized region isn't pasted: " .. tostring(result(A.id).error))
	check(fpOf(A) == held and fpOf(B) == nextB, "neither box changed")
	BLOBS["0_0_0.rbxm"] = mainA

	-- painted during the settle: the read-back differs and is uploaded
	local waited = task.wait
	task.wait = function(...)
		TERRAIN_SET(9, 9, 9, 2, 1, 0)
		return waited(...)
	end
	UPLOADS = {}
	rs = runWorld("s", 7, job({ a(held) }))
	task.wait = waited
	check(result(A.id).written == true and result(A.id).fp ~= oursA and result(A.id).blob == true and UPLOADS["0_0_0.vox"] ~= nil, "a paint during the settle is reported")

	-- merged voxels (W8, feature "terrainMerge"): only the runs are written, in one step that
	-- never yields, and the box is put back whole when a write throws or the read-back differs
	local function runsOf(list)
		local parts = {}
		for _, r in list do
			table.insert(parts, string.char(r[1], r[2], r[3], #r[4]))
			for _, v in r[4] do
				local b = buffer.create(9)
				buffer.writeu8(b, 0, v[1])
				buffer.writef32(b, 1, v[2])
				buffer.writef32(b, 5, v[3])
				table.insert(parts, buffer.tostring(b))
			end
		end
		return table.concat(parts)
	end
	local merging = {}
	for k, v in TERRAIN_VOXELS do
		merging[k] = table.clone(v)
	end
	-- live: what is there, plus a person's voxel; main's runs: two voxels along z and one more,
	-- one of them solid 1.0 with water (written without it)
	TERRAIN_SET(20, 20, 20, 2, 1, 0)
	local liveA = fpOf(A)
	BLOBS["0_0_0.runs"] = runsOf({ { 5, 6, 7, { { 2, 1, 0 }, { 2, 0.5, 0 } } }, { 10, 11, 12, { { 2, 1, 1 } } } })
	TERRAIN_SET(5, 6, 7, 2, 1, 0)
	TERRAIN_SET(5, 6, 8, 2, 0.5, 0)
	TERRAIN_SET(10, 11, 12, 2, 1, 0)
	local mergedA = fpOf(A)
	TERRAIN_SET(5, 6, 7, 0, 0, 0)
	TERRAIN_SET(5, 6, 8, 0, 0, 0)
	TERRAIN_SET(10, 11, 12, 0, 0, 0)
	local function m(expect, merged)
		return { id = A.id, corner = A.corner, merge = true, expectFp = expect or liveA, mergedFp = merged or mergedA, oursFp = oursA, uses = { 2 } }
	end
	wrap(TERRAIN._extra, "WriteVoxelChannels", "write")
	-- the person painted after the plan: nothing written
	TERRAIN_LOG = {}
	rs = runWorld("s", 30, job({ m("x") }))
	check(has(result(A.id), "changed since gate read it") and result(A.id).written == nil and #TERRAIN_LOG == 0, "a box painted meanwhile isn't merged: " .. tostring(result(A.id).error))
	-- a slot the runs use that is empty: refused before anything is copied or written
	local runsA = BLOBS["0_0_0.runs"]
	BLOBS["0_0_0.runs"] = runsOf({ { 1, 1, 1, { { 7, 1, 0 } } } })
	EVENTS, TERRAIN_LOG = {}, {}
	rs = runWorld("s", 31, job({ m() }))
	check(has(result(A.id), "material slot 7") and has(result(A.id), "is empty") and #TERRAIN_LOG == 0, "an empty slot in the runs refuses the box: " .. tostring(result(A.id).error))
	check(not string.find(table.concat(EVENTS, " "), "copy", 1, true), "nothing was copied: " .. table.concat(EVENTS, " "))
	BLOBS["0_0_0.runs"] = runsA
	-- a write that throws partway: put back whole
	WRITE_THROW_AFTER = 1
	rs = runWorld("s", 32, job({ m() }))
	check(has(result(A.id), "put back as it was") and result(A.id).written == nil and fpOf(A) == liveA, "a write that threw is put back: " .. tostring(result(A.id).error))
	check(WRITE_THROW_AFTER == nil, "the first run was written before the throw")
	-- a read-back that isn't the merge: put back whole
	rs = runWorld("s", 33, job({ m(nil, "x") }))
	check(has(result(A.id), "didn't read back as written") and has(result(A.id), "put back as it was") and fpOf(A) == liveA, "a read-back that differs is put back: " .. tostring(result(A.id).error))
	-- merged: fetch, check-read, copy, the two writes, read, without a yield; then the settle
	EVENTS, TERRAIN_LOG = {}, {}
	rs = runWorld("s", 34, job({ m() }))
	local mline = table.concat(EVENTS, " ")
	check(result(A.id).fp == mergedA and result(A.id).written == true and result(A.id).blob == nil, "the box merged: " .. tostring(result(A.id).error))
	check(mline == "request read copy write write read wait read", "nothing yields between the check and the read-back: " .. mline)
	check(table.concat(TERRAIN_LOG, " ") == "write 5,6,7 write 10,11,12", "only the runs were written: " .. table.concat(TERRAIN_LOG, " "))
	check(TERRAIN_VOXELS["20,20,20"] ~= nil and TERRAIN_VOXELS["10,11,12"][3] == 0, "the person's voxel stays, main's goes in without the water")
	-- the shared read says the plugin merges
	rs = runWorld("s", 35, { kind = "read", shared = true, units = {}, terrain = { boxes = {}, slots = true } })
	check(table.find(result("~slots").features or {}, "terrainMerge") ~= nil, "the read lists terrainMerge")
	TERRAIN_VOXELS = merging

	-- slots: a job of their own, each op a compare-and-swap under the lease, one settle, the table
	local sand = { material = "Sand", variant = "", color = { 1, 1, 0 } }
	local function slotJob(l)
		return { kind = "apply", shared = true, units = {}, terrain = { boxes = {}, settle = 2, lease = l or lease, slots = { { slot = 9, set = sand }, { slot = 2, set = sand } } } }
	end
	EVENTS, TERRAIN_LOG = {}, {}
	rs = runWorld("s", 11, slotJob({ name = lease.name, landId = "land-2" }))
	check(has(result("~slots"), "lease isn't this land's") and #TERRAIN_LOG == 0, "no slot without the lease")
	rs = runWorld("s", 12, slotJob())
	local sr = result("~slots")
	check(sr.results and sr.results[1].ok == true and sr.results[2].ok == false, "the empty slot is set, the one that isn't empty isn't")
	check(table.concat(TERRAIN_LOG, " ") == "slot 9" and table.concat(EVENTS, " ") == "wait", "one settle: " .. table.concat(EVENTS, " "))
	check(sr.slots and sr.slots[2].slot == 9 and sr.slots[2].material == "Sand", "the table comes back")
	-- a set that took and reads back as something else is put back in the same step
	local set = TERRAIN._extra.SetMaterialSlot
	local brick = { material = "Brick", variant = "Gone", color = { 1, 0, 0 } }
	TERRAIN._extra.SetMaterialSlot = function(self, n, m, variant, c)
		return set(self, n, m, if variant == "Gone" then "" else variant, c)
	end
	for n, old in { [9] = "Sand", [10] = "empty" } do
		local now = TERRAIN_SLOTS[n]
		EVENTS = {}
		rs = runWorld("s", 13, { kind = "apply", shared = true, units = {}, terrain = { boxes = {}, settle = 2, lease = lease, slots = { { slot = n, set = brick, expect = if now then sand else nil } } } })
		local why = result("~slots").results[1].reason or ""
		check(string.find(why, "put back as it was", 1, true) ~= nil, "it says the slot was put back: " .. why)
		check((if TERRAIN_SLOTS[n] then TERRAIN_SLOTS[n].material else "empty") == old, "slot " .. n .. " holds " .. old .. " again")
		check(table.concat(EVENTS, " ") == "wait", "before anything yields: " .. table.concat(EVENTS, " "))
	end
	TERRAIN._extra.SetMaterialSlot = set
	TERRAIN_SLOTS[9] = nil

	-- adopt reads both files and stamps nothing; a job with stamps, and a pull, are refused
	UPLOADS = {}
	rs = runWorld("s", 8, { kind = "adopt", shared = true, units = {}, terrain = { boxes = { A }, slots = true, lease = lease } })
	check(UPLOADS["0_0_0.vox"] ~= nil and UPLOADS["0_0_0.rbxm"] ~= nil and result("~slots").slots ~= nil, "adopt uploads the box: " .. tostring(result(A.id).error))
	rs = runWorld("s", 9, { kind = "apply", shared = true, units = {}, terrain = { boxes = { A }, slotsStamp = {}, lease = lease } })
	check(has(result(A.id), "live in the landed record"), "no stamps in the real place")
	rs = runWorld("s", 10, { kind = "pull", shared = true, units = {}, terrain = { boxes = { A } } })
	check(has(result(A.id), "only reads, adopts and lands"), "no pull from the real place")
	check(game:GetService("ServerStorage"):FindFirstChild("GateWorld") == nil, "still no GateWorld")
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

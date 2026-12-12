-- Runs after the plugin (see prelude.luau): world units whose root sits right under a service
-- (W6 lighting units: Lighting.Atmosphere, Lighting.Sky). The service is the unit's parent: the
-- path resolves through FindService, and an insert puts no folder in between. Every check
-- prints ok/FAIL.

do
	local L = game:GetService("Lighting")
	rawset(game, "PlaceId", 1)
	session = "s"
	game:GetService("CollectionService")._extra.GetTagged = function(_, tag)
		local out = {}
		for _, d in game:GetDescendants() do
			if d:HasTag(tag) then
				table.insert(out, d)
			end
		end
		return out
	end
	local function has(s, word)
		return type(s) == "string" and string.find(s, word, 1, true) ~= nil
	end
	local function land(kind, u)
		return runWorld("s", 1, { kind = kind, shared = true, units = { u } })[1]
	end
	local function folders()
		local n = 0
		for _, d in game:GetDescendants() do
			if d.ClassName == "Folder" or d:GetAttribute("GateFolder") ~= nil then
				n += 1
			end
		end
		return n
	end

	-- a two-part path names the service, then its child
	check(resolveUnitPath("Lighting") == L, "resolve: Lighting is the service")
	check(resolveUnitPath("Lighting.Atmosphere") == nil, "resolve: an empty Lighting holds no Atmosphere")

	-- main's file: the Atmosphere marked as the unit
	local file = make("Atmosphere", "Atmosphere", nil, { Density = 0.3 }, { GateUnit = "atmosphere", GateId = "root" })
	BLOBS.atmosphere = SERIALIZE_TEXT({ file })
	local folderCount = folders()

	-- a land into an empty Lighting inserts the unit right under the service
	local r = land("apply", { id = "atmosphere", path = "Lighting.Atmosphere", insertUnit = true })
	check(r.error == nil, "insert: no error " .. tostring(r.error))
	local kids = L:GetChildren()
	local atmo = kids[1]
	check(#kids == 1 and atmo.ClassName == "Atmosphere" and atmo.Name == "Atmosphere" and atmo.Parent == L, "insert: the Atmosphere is Lighting's only child (" .. #kids .. ")")
	check(atmo.Density == 0.3 and atmo:GetAttribute("GateUnit") == "atmosphere", "insert: main's file went in")
	check(folders() == folderCount, "insert: no folder went in between")
	check(UPLOADS["atmosphere~written"] ~= nil, "insert: what was written is uploaded for the stamp")
	check(resolveUnitPath("Lighting.Atmosphere") == atmo, "resolve: the inserted unit is at Lighting.Atmosphere")
	-- the real file carries its tags (the stand-in's text format drops them)
	atmo:AddTag("GateUnit")

	-- a second insert refuses: the unit is in already
	r = land("apply", { id = "atmosphere", path = "Lighting.Atmosphere", insertUnit = true })
	check(has(r.error, "already in the place at Lighting.Atmosphere") and #L:GetChildren() == 1, "insert again: refused, one Atmosphere (" .. tostring(r.error) .. ")")

	-- a merge sets a property on the unit's root itself
	r = land("apply", {
		id = "atmosphere",
		path = "Lighting.Atmosphere",
		merge = true,
		ops = { { op = "set", gid = "root", prop = "Density", value = { t = "num", v = 0.45 }, expect = { t = "num", v = 0.3 } } },
	})
	check(r.error == nil and r.results and r.results[1] and r.results[1].ok, "merge: the root's Density is set " .. tostring(r.error or (r.results and r.results[1] and r.results[1].reason)))
	check(atmo.Density == 0.45 and atmo.Parent == L and #L:GetChildren() == 1, "merge: in place, right under Lighting")

	-- a person's own Sky at the path: an insert refuses and leaves it alone
	local theirs = make("Sky", "Sky", L, { StarCount = 500 })
	BLOBS.sky = SERIALIZE_TEXT({ make("Sky", "Sky", nil, { StarCount = 3000 }, { GateUnit = "sky", GateId = "sky" }) })
	r = land("apply", { id = "sky", path = "Lighting.Sky", insertUnit = true })
	check(has(r.error, "isn't marked as unit sky") and r.written == nil, "unmanaged Sky: the insert refuses (" .. tostring(r.error) .. ")")
	local skies = 0
	for _, c in L:GetChildren() do
		if c.ClassName == "Sky" then
			skies += 1
		end
	end
	check(skies == 1 and theirs.Parent == L and theirs.StarCount == 500, "unmanaged Sky: one Sky, the person's, untouched")
	check(theirs:GetAttribute("GateUnit") == nil and theirs:GetAttribute("GateId") == nil and not theirs:HasTag("GateUnit"), "unmanaged Sky: not marked")

	-- a copy's pull (adopt) finds the instance right under the service and marks it
	local bloom = make("BloomEffect", "Bloom", L)
	local found, why = findUnit({ id = "bloom", path = "Lighting.Bloom" }, true)
	check(found == bloom and why == nil and bloom:GetAttribute("GateUnit") == "bloom" and bloom:HasTag("GateUnit"), "adopt: Lighting.Bloom is found and marked " .. tostring(why))
	rawset(game, "PlaceId", 0)
	session = nil
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

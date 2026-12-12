-- Runs after the plugin (see prelude.luau): whose references the look through the place counts
-- (RefWalk.open, W-S9). Studio's own UI holds an Adornee into the part a person hovers or selects
-- (CoreGui.DraggerUI.Outline): never an inbound reference. Every check prints ok/FAIL.

do
	local WS = game:GetService("Workspace")
	local SG = game:GetService("StarterGui")
	rawset(game, "PlaceId", 1)
	CLASS_PROPS.Highlight = { Adornee = NONE }
	game:GetService("CollectionService")._extra.GetTagged = function(_, tag)
		local out = {}
		for _, d in WS:GetDescendants() do
			if d:HasTag(tag) then
				table.insert(out, d)
			end
		end
		return out
	end

	local unit = make("Folder", "Dock", WS, nil, { GateUnit = "dock", GateId = "root" })
	unit:AddTag("GateUnit")
	local crate = make("Part", "Crate", unit, nil, { GateId = "crate" })

	-- Studio's: the dragger's outline, and a plugin's widget showing the part
	local dragger = make("Folder", "DraggerUI", game:GetService("CoreGui"))
	local outline = make("Highlight", "Outline", dragger, { Adornee = crate })
	make("ObjectValue", "Shown", make("Folder", "Widget", game:GetService("PluginGuiService")), { Value = crate })
	-- the place's: one in a service without other holders, one in Workspace, and Workspace itself
	local real = make("Highlight", "Glow", SG, { Adornee = crate })
	make("ObjectValue", "Pointer", WS, { Value = crate })
	WS._props.PrimaryPart = crate

	local added = nil
	game._extra.DescendantAdded = {
		Connect = function(_, fn)
			added = fn
			return { Disconnect = function() end }
		end,
	}
	local function read()
		local rs = runWorld("s", 1, { kind = "read", shared = true, units = { { id = "dock", path = "Workspace.Dock", inbound = { "crate" } } } })
		local words = {}
		for _, x in rs[1].inbound or {} do
			table.insert(words, x.holder .. "." .. x.property)
		end
		table.sort(words)
		return table.concat(words, " "), rs[1].error
	end
	session = "s"

	local words, err = read()
	check(err == nil and words == "StarterGui.Glow.Adornee Workspace.Pointer.Value Workspace.PrimaryPart", "the place's references count, Studio's own don't: " .. words .. " " .. tostring(err))

	-- a person hovers the part, and someone adds a real reference, while the look yields
	outline:Destroy()
	RefWalk.SLICE = 0
	local realWait = task.wait
	local waited = false
	task.wait = function(s)
		if not waited then
			waited = true
			added(make("Highlight", "Outline", dragger, { Adornee = crate }))
			added(make("ObjectValue", "Late", WS, { Value = crate }))
		end
		return realWait(s)
	end
	words, err = read()
	task.wait = realWait
	check(waited and err == nil and words == "StarterGui.Glow.Adornee Workspace.Late.Value Workspace.Pointer.Value Workspace.PrimaryPart", "... also for ones made during the look: " .. words .. " " .. tostring(err))

	-- a service a plugin can't even ask for its class is Studio's: passed over
	local children, descendants = methods.GetChildren, methods.GetDescendants
	local locked = setmetatable({}, {
		__index = function(_, k)
			error("The current thread cannot read '" .. tostring(k) .. "' (lacking capability RobloxScript)")
		end,
	})
	methods.GetChildren = function(self)
		local list = children(self)
		if self == game then
			table.insert(list, 1, locked)
		end
		return list
	end
	words, err = read()
	check(err == nil and string.find(words, "StarterGui.Glow.Adornee", 1, true) ~= nil, "a locked service is passed over: " .. words .. " " .. tostring(err))
	methods.GetChildren = children

	-- one of the place's own that can't be read is never passed over: it may hold a reference
	methods.GetDescendants = function(self)
		if self == SG then
			error("no reading this")
		end
		return descendants(self)
	end
	words, err = read()
	methods.GetDescendants = descendants
	check(string.find(tostring(err), "couldn't look through StarterGui for references", 1, true) ~= nil and words == "", "a place service that can't be read fails the look: " .. words .. " " .. tostring(err))
	check(real.Adornee == crate, "nothing was written")
end

if FAILS > 0 then
	error(FAILS .. " plugin check(s) failed")
end
print("all plugin checks passed")

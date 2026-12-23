-- A stand-in for the bits of Roblox Studio plugin/Gate.server.luau touches when it loads, scans
-- and applies push ops, so tests/plugin_luau.rs can run the real plugin under luau.exe. The
-- test chunk is this file, then the plugin, then a test body (which sees the plugin's locals).
-- Not Studio: instances are tables, properties a per-class list, signals never fire.

local Signal = {}
Signal.__index = Signal
function Signal.new()
	return setmetatable({}, Signal)
end
function Signal:Connect()
	return { Disconnect = function() end, Connected = true }
end
function Signal:Wait() end

-- A signal that fires: an ordinary (non-service) instance's Changed, AttributeChanged,
-- DescendantAdded and DescendantRemoving (the world mirror's dirty tracking). `connected` counts
-- live connections, so a test can see what the plugin hangs on a unit and lets go.
LiveSignal = {}
LiveSignal.__index = LiveSignal
LIVE_CONNECTIONS = 0
function LiveSignal.new()
	return setmetatable({ fns = {} }, LiveSignal)
end
function LiveSignal:Connect(fn)
	local key = {}
	self.fns[key] = fn
	LIVE_CONNECTIONS += 1
	local c = { Connected = true }
	c.Disconnect = function()
		if c.Connected then
			c.Connected = false
			self.fns[key] = nil
			LIVE_CONNECTIONS -= 1
		end
	end
	return c
end
function LiveSignal:Wait() end
function LiveSignal:Fire(...)
	for _, fn in table.clone(self.fns) do
		fn(...)
	end
end
LIVE_SIGNALS = { Changed = true, AttributeChanged = true, DescendantAdded = true, DescendantRemoving = true }
-- Fires `name` on `i` if anything ever read that signal there. (Globals, not locals: the test
-- chunk is near Luau's 200 locals.)
function fireLive(i, name, ...)
	local sig = rawget(i, "_extra") and rawget(i, "_extra")[name]
	if type(sig) == "table" and getmetatable(sig) == LiveSignal then
		sig:Fire(...)
	end
end

-- A property whose default is nil (a nil can't be listed).
NONE = {}

-- Properties each class has, with defaults; reading any other member errors, as in Studio.
local CLASS_PROPS = {
	Folder = {},
	Model = {},
	Configuration = {},
	StringValue = { Value = "" },
	BoolValue = { Value = false },
	-- Studio sets TextWrapped when TextScaled is set; a test plays that with ON_SET
	TextLabel = { TextScaled = false, TextWrapped = false },
	-- CFrame and Size are strings here: equal values print the same, as in Studio
	Part = { Anchored = false, Transparency = 0, CFrame = "0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1", Size = "4, 1, 2" },
	-- Generator's default is nil in Studio; false stands in (a nil default can't be listed)
	ProceduralModel = { Generator = false },
	GeneratedFolder = {},
	-- MeshContent/TextureContent: Content values (gate world assets); nil = none set
	MeshPart = { Anchored = false, Transparency = 0, CFrame = "0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1", Size = "4, 1, 2", MeshContent = NONE, TextureContent = NONE, CollisionFidelity = "Default", RenderFidelity = "Automatic", FluidFidelity = "Automatic" },
	Decal = { ColorMapContent = NONE },
	Script = { Source = "", Enabled = true, Disabled = false },
	LocalScript = { Source = "", Enabled = true, Disabled = false },
	ModuleScript = { Source = "" },
	LocalizationTable = { SourceLocaleId = "en-us" },
	UnionOperation = { Anchored = false },
	ObjectValue = { Value = NONE },
	WeldConstraint = { Part0 = NONE, Part1 = NONE, Enabled = true },
	WorldModel = { PrimaryPart = NONE },
	Weld = { Part0 = NONE, Part1 = NONE, Enabled = true },
	-- Lighting's children (world units right under a service)
	Atmosphere = { Density = 0.395, Haze = 0 },
	Sky = { StarCount = 3000 },
	BloomEffect = { Intensity = 1 },
	-- services with properties (owned service values, feature serviceProps); the place
	-- template's values, not a fresh instance's: services can't be made (NOT_CREATABLE)
	Lighting = { ClockTime = 14.5, Brightness = 3 },
	-- terrain boxes (W7): the grid and slots live in TERRAIN_VOXELS/TERRAIN_SLOTS below; a
	-- region is a number into REGIONS, so it serializes like any property
	Terrain = {},
	TerrainRegion = { RegionId = 0 },
}
-- Classes Instance.new refuses, as Studio does for services.
local NOT_CREATABLE = { Lighting = true, Workspace = true }
local IS_A = {
	Script = { BaseScript = true, LuaSourceContainer = true },
	LocalScript = { BaseScript = true, LuaSourceContainer = true },
	ModuleScript = { LuaSourceContainer = true },
	Part = { BasePart = true },
	ProceduralModel = { Model = true },
	MeshPart = { BasePart = true },
	UnionOperation = { BasePart = true },
	WorldModel = { Model = true },
	WeldConstraint = { WeldConstraint = true },
	Weld = { JointInstance = true },
}

local Inst = {}
local instances = setmetatable({}, { __mode = "k" })

local methods = {}
function methods:GetAttribute(name)
	return self._attrs[name]
end
function methods:SetAttribute(name, v)
	self._attrs[name] = v
	fireLive(self, "AttributeChanged", name)
	-- Studio puts back, at its default, an attribute a ProceduralModel's generator declares
	-- (GENERATOR_DECLARES: module -> {name = default}; nil in most tests)
	if v == nil and GENERATOR_DECLARES and rawget(self, "ClassName") == "ProceduralModel" then
		local g = self._props.Generator
		local declared = g and GENERATOR_DECLARES[g]
		if declared and declared[name] ~= nil then
			self._attrs[name] = declared[name]
		end
	end
end
function methods:GetAttributes()
	return table.clone(self._attrs)
end
function methods:GetTags()
	local t = {}
	for k in self._tags do
		table.insert(t, k)
	end
	return t
end
function methods:HasTag(t)
	return self._tags[t] == true
end
-- also CollectionService:AddTag(instance, tag) / RemoveTag(instance, tag), as Studio has them
function methods:AddTag(t, tag)
	if rawget(self, "ClassName") == "CollectionService" and tag ~= nil then
		t._tags[tag] = true
		return
	end
	self._tags[t] = true
end
function methods:RemoveTag(t, tag)
	if rawget(self, "ClassName") == "CollectionService" and tag ~= nil then
		t._tags[tag] = nil
		return
	end
	self._tags[t] = nil
end
function methods:GetChildren()
	return table.clone(self._children)
end
function methods:GetDescendants()
	local out = {}
	local function walk(i)
		for _, c in i._children do
			table.insert(out, c)
			walk(c)
		end
	end
	walk(self)
	return out
end
-- (BasePart:GetJoints) the joints and constraints in the whole tree that hold this part or an
-- attachment of it, on or off
function methods:GetJoints()
	local top = self
	while rawget(top, "_parent") do
		top = rawget(top, "_parent")
	end
	local out = {}
	for _, d in top:GetDescendants() do
		if d:IsA("JointInstance") or d:IsA("WeldConstraint") or d:IsA("RigidConstraint") then
			for _, k in { "Part0", "Part1", "Attachment0", "Attachment1" } do
				local v = d._props[k]
				if v ~= nil and (v == self or (type(v) == "table" and rawget(v, "_parent") == self)) then
					table.insert(out, d)
					break
				end
			end
		end
	end
	return out
end
function methods:FindFirstChild(name)
	for _, c in self._children do
		if c.Name == name then
			return c
		end
	end
	return nil
end
function methods:FindFirstChildOfClass(class)
	for _, c in self._children do
		if c.ClassName == class then
			return c
		end
	end
	return nil
end
function methods:IsA(class)
	local cn = rawget(self, "ClassName")
	return cn == class or class == "Instance" or (IS_A[cn] ~= nil and IS_A[cn][class] == true)
end
function methods:GetFullName()
	local parts = {}
	local i = self
	while i and rawget(i, "ClassName") ~= "DataModel" do
		table.insert(parts, 1, rawget(i, "Name"))
		i = rawget(i, "_parent")
	end
	return table.concat(parts, ".")
end
function methods:IsDescendantOf(a)
	local p = rawget(self, "_parent")
	while p do
		if p == a then
			return true
		end
		p = rawget(p, "_parent")
	end
	return false
end
function methods:Destroy()
	if rawget(self, "_destroyed") then
		return
	end
	self.Parent = nil
	for _, c in table.clone(self._children) do
		c:Destroy()
	end
	rawset(self, "_destroyed", true)
end

-- Scripts listed here count as open in an editor.
OPEN_DOCS = {}

local function setParent(i, p)
	local old = rawget(i, "_parent")
	-- `i` and everything under it, `i` first (for the Descendant signals)
	local moving = {}
	local function walk(x)
		table.insert(moving, x)
		for _, c in x._children do
			walk(c)
		end
	end
	walk(i)
	local a = old
	while a do
		for _, d in moving do
			fireLive(a, "DescendantRemoving", d)
		end
		a = rawget(a, "_parent")
	end
	if old then
		local idx = table.find(old._children, i)
		if idx and #old._children > 20 then
			-- as Studio does: of more than 20 children, the last takes the freed slot
			old._children[idx] = old._children[#old._children]
			table.remove(old._children)
		elseif idx then
			table.remove(old._children, idx)
		end
	end
	rawset(i, "_parent", p)
	if p then
		table.insert(p._children, i)
	end
	-- as Studio does: a script that leaves the place, even for a moment, has its editor closed
	if not (p and (p == game or p:IsDescendantOf(game))) then
		for _, d in moving do
			OPEN_DOCS[d] = nil
		end
	end
	fireLive(i, "Changed", "Parent")
	a = p
	while a do
		for _, d in moving do
			fireLive(a, "DescendantAdded", d)
		end
		a = rawget(a, "_parent")
	end
end

Inst.__index = function(i, k)
	if k == "Parent" then
		return rawget(i, "_parent")
	end
	if k == "SizeInCells" and rawget(i, "ClassName") == "TerrainRegion" then
		-- read-only in Studio, and not a property the text serialization keeps: the region's own
		local r = REGIONS[rawget(i, "_props").RegionId]
		return if r then Vector3.new(r.size[1], r.size[2], r.size[3]) else Vector3.new(0, 0, 0)
	end
	local m = methods[k]
	if m then
		return m
	end
	local extra = rawget(i, "_extra")
	if extra and extra[k] ~= nil then
		return extra[k]
	end
	local props = rawget(i, "_props")
	if props[k] ~= nil then
		return props[k]
	end
	local cp = CLASS_PROPS[rawget(i, "ClassName")]
	if cp and cp[k] ~= nil then
		return nil -- set to nil
	end
	if rawget(i, "_service") then
		local s = Signal.new()
		rawset(extra, k, s)
		return s
	end
	if LIVE_SIGNALS[k] then
		local s = LiveSignal.new()
		rawset(extra, k, s)
		return s
	end
	error(tostring(k) .. " is not a valid member of " .. tostring(rawget(i, "ClassName")), 2)
end
Inst.__newindex = function(i, k, v)
	if k == "Parent" then
		if rawget(i, "_destroyed") then
			error("The Parent property of " .. i.Name .. " is locked", 2)
		end
		if ON_PARENT then
			ON_PARENT(i, v) -- a test's look at an instance as it is parented
		end
		setParent(i, v)
		return
	elseif k == "Archivable" then
		rawset(i, k, v) -- read before `methods.Archivable` (true)
		return
	end
	local cp = CLASS_PROPS[rawget(i, "ClassName")]
	if cp and cp[k] ~= nil then
		i._props[k] = v
		if ON_SET then
			ON_SET(i, k, v) -- a test's stand-in for what Studio does on a write
		end
		fireLive(i, "Changed", k)
		return
	end
	error(tostring(k) .. " is not a valid member of " .. tostring(rawget(i, "ClassName")), 2)
end
Inst.__tostring = function(i)
	return rawget(i, "Name")
end

local function newInst(class: string, service: boolean?)
	local i = setmetatable({ ClassName = class, Name = class, _attrs = {}, _tags = {}, _children = {}, _props = {}, _extra = {}, _service = service }, Inst)
	local cp = CLASS_PROPS[class]
	if cp then
		for k, v in cp do
			if v ~= NONE then
				i._props[k] = v
			end
		end
	elseif not service and class ~= "DataModel" then
		error("Unable to create an Instance of type \"" .. class .. "\"")
	end
	instances[i] = true
	return i
end

methods.Archivable = true
-- References keep pointing where the original's do (Studio re-points the ones inside the copy).
function methods:Clone()
	local c = newInst(rawget(self, "ClassName"))
	rawset(c, "Name", rawget(self, "Name"))
	rawset(c, "_props", table.clone(self._props))
	rawset(c, "_attrs", table.clone(self._attrs))
	rawset(c, "_tags", table.clone(self._tags))
	for _, k in self._children do
		setParent(k:Clone(), c)
	end
	return c
end

Instance = {
	new = function(class: string)
		if NOT_CREATABLE[class] then
			error("Unable to create an Instance of type \"" .. class .. "\"")
		end
		return newInst(class)
	end,
}

local realTypeof = typeof
typeof = function(v)
	if type(v) == "table" and instances[v] then
		return "Instance"
	end
	return realTypeof(v)
end

-- JSON: enough for stamps and op bodies.
local function decodeJson(s: string): any
	local pos = 1
	local function ws()
		pos = string.find(s, "[^ \t\r\n]", pos) or #s + 1
	end
	local value
	local function str()
		pos += 1
		local out = {}
		while true do
			local c = string.sub(s, pos, pos)
			if c == '"' then
				pos += 1
				return table.concat(out)
			elseif c == "\\" then
				local e = string.sub(s, pos + 1, pos + 1)
				local map = { n = "\n", t = "\t", r = "\r", b = "\b", f = "\f" }
				if e == "u" then
					table.insert(out, utf8.char(tonumber(string.sub(s, pos + 2, pos + 5), 16) :: number))
					pos += 6
				else
					table.insert(out, map[e] or e)
					pos += 2
				end
			else
				table.insert(out, c)
				pos += 1
			end
		end
	end
	function value()
		ws()
		local c = string.sub(s, pos, pos)
		if c == "{" then
			pos += 1
			local t = {}
			ws()
			if string.sub(s, pos, pos) == "}" then
				pos += 1
				return t
			end
			while true do
				ws()
				local k = str()
				ws()
				pos += 1 -- :
				t[k] = value()
				ws()
				local d = string.sub(s, pos, pos)
				pos += 1
				if d == "}" then
					return t
				end
			end
		elseif c == "[" then
			pos += 1
			local t = {}
			ws()
			if string.sub(s, pos, pos) == "]" then
				pos += 1
				return t
			end
			while true do
				table.insert(t, value())
				ws()
				local d = string.sub(s, pos, pos)
				pos += 1
				if d == "]" then
					return t
				end
			end
		elseif c == '"' then
			return str()
		elseif string.sub(s, pos, pos + 3) == "true" then
			pos += 4
			return true
		elseif string.sub(s, pos, pos + 4) == "false" then
			pos += 5
			return false
		elseif string.sub(s, pos, pos + 3) == "null" then
			pos += 4
			return nil
		end
		local n = string.match(s, "^-?[%d%.eE+-]+", pos)
		assert(n, "bad JSON at " .. pos .. ": " .. s)
		pos += #n
		return tonumber(n)
	end
	return value()
end

local function encodeJson(v: any): string
	local t = type(v)
	if t == "table" then
		if #v > 0 or next(v) == nil then
			local parts = {}
			for _, x in v do
				table.insert(parts, encodeJson(x))
			end
			return "[" .. table.concat(parts, ",") .. "]"
		end
		local keys = {}
		for k in v do
			table.insert(keys, k)
		end
		table.sort(keys)
		local parts = {}
		for _, k in keys do
			table.insert(parts, encodeJson(k) .. ":" .. encodeJson(v[k]))
		end
		return "{" .. table.concat(parts, ",") .. "}"
	elseif t == "string" then
		return '"' .. string.gsub(v, '[%c"\\]', function(c)
			return string.format("\\u%04x", string.byte(c))
		end) .. '"'
	elseif v == nil then
		return "null"
	end
	return tostring(v)
end

game = newInst("DataModel")
rawset(game, "PlaceId", 0)
game._extra.DescendantAdded = Signal.new()
local function service(name: string)
	local s = game:FindFirstChild(name)
	if not s then
		s = newInst(name, true)
		s.Parent = game
	end
	return s
end
methods.GetService = function(self, name)
	assert(self == game, "GetService on " .. tostring(self))
	return service(name)
end
methods.FindService = methods.GetService

local http = service("HttpService")
http._extra.JSONDecode = function(_, s)
	return decodeJson(s)
end
http._extra.JSONEncode = function(_, v)
	return encodeJson(v)
end
http._extra.GenerateGUID = function()
	return "test-client"
end
http._extra.RequestAsync = function()
	error("no network in plugin tests")
end
local run = service("RunService")
run._extra.IsRunning = function()
	return PLAYING == true
end
run._extra.IsEdit = function()
	return true
end
run._extra.IsServer = function()
	return false
end
local editor = service("ScriptEditorService")
editor._extra.FindScriptDocument = function(_, s)
	return OPEN_DOCS[s]
end
editor._extra.UpdateSourceAsync = function(_, s, f)
	local new = f(s.Source)
	if new ~= nil then
		s.Source = new
	end
end
local history = service("ChangeHistoryService")
history._extra.TryBeginRecording = function()
	return "rec"
end
history._extra.FinishRecording = function() end
Enum = { FinishRecordingOperation = { Commit = "Commit", Cancel = "Cancel" } }
for _, name in { "ReplicatedStorage", "ServerScriptService", "ServerStorage", "Workspace", "StudioService", "StudioTestService" } do
	service(name)
end

local settings = {}
plugin = setmetatable({
	GetSetting = function(_, k)
		-- Gate stays off unless a test turns it on (start() is the test's to call).
		local v = settings[k]
		if v == nil then
			return false
		end
		return v
	end,
	SetSetting = function(_, k, v)
		settings[k] = v
	end,
	CreateToolbar = function()
		return {
			CreateButton = function()
				return setmetatable({ Click = Signal.new(), SetActive = function() end }, {
					__newindex = function(t, k, v)
						rawset(t, k, v)
					end,
				})
			end,
		}
	end,
	CreateDockWidgetPluginGui = function()
		error("no widgets in plugin tests")
	end,
	Unloading = Signal.new(),
}, {
	__index = function(_, k)
		error("plugin." .. tostring(k) .. " isn't faked in plugin tests", 2)
	end,
})

task = {
	spawn = function() end,
	defer = function() end,
	delay = function() end,
	wait = function()
		return 0
	end,
}
WARNINGS = {}
warn = function(...)
	table.insert(WARNINGS, table.concat({ ... }, " "))
end

-- Models and tables (protocol 11): SerializationService, LocalizationTable entries and the
-- world/blob routes of gate serve (and an outbox: OUTBOX holds the JSON texts it answers).
do
	-- A deterministic text dump of each subtree (class, name, properties and attributes, sorted),
	-- one line per item; Deserialize is its inverse. A test writes such text (or Serialize's)
	-- into BLOBS to hand the plugin a file, with any number of roots.
	local function dump(out, i, depth)
		table.insert(out, "I\t" .. depth .. "\t" .. encodeJson(rawget(i, "ClassName")) .. "\t" .. encodeJson(rawget(i, "Name")))
		for _, kind in { { "P", i._props }, { "A", i._attrs } } do
			local keys = {}
			for k, v in kind[2] do
				local t = type(v)
				if t == "string" or t == "number" or t == "boolean" then
					table.insert(keys, k)
				end
			end
			table.sort(keys)
			for _, k in keys do
				table.insert(out, kind[1] .. "\t" .. encodeJson(k) .. "\t" .. encodeJson(kind[2][k]))
			end
		end
		for _, c in i._children do
			dump(out, c, depth + 1)
		end
	end
	function SERIALIZE_TEXT(list)
		local out = {}
		for _, r in list do
			dump(out, r, 0)
		end
		return table.concat(out, "\n")
	end
	local ser = service("SerializationService")
	ser._extra.SerializeInstancesAsync = function(_, list)
		if #list == 0 then
			error("No instances provided for serialization")
		end
		SERIALIZED += 1
		return buffer.fromstring(SERIALIZE_TEXT(list))
	end
	ser._extra.DeserializeInstancesAsync = function(_, b)
		local roots, stack = {}, {}
		for _, line in string.split(buffer.tostring(b), "\n") do
			local f = string.split(line, "\t")
			if f[1] == "I" then
				local depth = tonumber(f[2]) :: number
				local i = newInst(decodeJson(f[3]))
				rawset(i, "Name", decodeJson(f[4]))
				stack[depth] = i
				if depth == 0 then
					table.insert(roots, i)
				else
					setParent(i, stack[depth - 1])
				end
				stack.top = i
			elseif f[1] == "P" then
				stack.top._props[decodeJson(f[2])] = decodeJson(f[3])
			elseif f[1] == "A" then
				stack.top._attrs[decodeJson(f[2])] = decodeJson(f[3])
			elseif line ~= "" then
				error("Invalid XML")
			end
		end
		return roots
	end

	-- LocalizationTable: entries come back in SetEntries order with all four fields as strings
	-- and no empty texts; a failing SetEntries (SET_ENTRIES_FAIL, a non-string Key, a repeated
	-- Key) changes nothing; GET_ENTRIES_FAIL makes GetEntries error.
	local function entriesOf(list)
		local out = {}
		for _, e in list do
			local values = {}
			for k, v in e.Values or {} do
				if v ~= "" then
					values[k] = v
				end
			end
			table.insert(out, { Key = e.Key or "", Source = e.Source or "", Context = e.Context or "", Example = e.Example or "", Values = values })
		end
		return out
	end
	methods.GetEntries = function(self)
		assert(rawget(self, "ClassName") == "LocalizationTable", "GetEntries on a " .. rawget(self, "ClassName"))
		if GET_ENTRIES_FAIL then
			error("GetEntries failed")
		end
		return entriesOf(rawget(self, "_entries") or {})
	end
	methods.SetEntries = function(self, list)
		assert(rawget(self, "ClassName") == "LocalizationTable", "SetEntries on a " .. rawget(self, "ClassName"))
		if SET_ENTRIES_FAIL == "partial" then
			-- worse than Studio (whose failing call changes nothing): half-applies once, then errors
			SET_ENTRIES_FAIL = false
			rawset(self, "_entries", entriesOf(if type(list) == "table" then list else {}))
			error("SetEntries refused halfway (test)")
		elseif SET_ENTRIES_FAIL then
			error("SetEntries refused (test)")
		end
		if type(list) ~= "table" then
			error("Unable to cast value to Entries")
		end
		local keys = {}
		for n, e in list do
			if e.Key ~= nil and type(e.Key) ~= "string" then
				error("Entry at index " .. n .. " has a Key that isn't a string")
			end
			if e.Key and e.Key ~= "" then
				if keys[e.Key] then
					error("Entry at index " .. n .. " has the same (key) or (key,source,context) tuple as another entry")
				end
				keys[e.Key] = true
			end
		end
		rawset(self, "_entries", entriesOf(list))
	end

	-- gate serve's world/blob: GET answers BLOBS[unit] (ON_FILE(unit), from the test: what happens
	-- in the place while the file is on its way); POST collects parts into UPLOADS[unit]
	-- and answers UPLOAD_ANSWER(unit, text) (default {"ok":true}, with an fp for a ~written
	-- upload), or 500 for a unit in UPLOAD_FAIL. A scripts post is kept in POSTS (decoded).
	-- Anything else has no network, as before.
	http._extra.UrlEncode = function(_, s)
		return (string.gsub(s, "[^%w%-_%.]", function(c)
			return string.format("%%%02X", string.byte(c))
		end))
	end
	local function urlDecode(s)
		return (string.gsub(s, "%%(%x%x)", function(h)
			return string.char(tonumber(h, 16) :: number)
		end))
	end
	http._extra.RequestAsync = function(_, req)
		local path = string.match(req.Url, "/gate/(.*)$") or ""
		local route, query = string.match(path, "^([^?]*)%??(.*)$")
		local q = {}
		for k, v in string.gmatch(query or "", "([^&=]+)=([^&]*)") do
			q[k] = urlDecode(v)
		end
		if route == "world/blob" and req.Method == "GET" then
			local text = BLOBS[q.unit]
			if ON_FILE then
				ON_FILE(q.unit)
			end
			if text == nil then
				return { Success = false, StatusCode = 404, Body = "no file for unit " .. tostring(q.unit) }
			end
			return { Success = true, StatusCode = 200, Body = text }
		elseif route == "world/blob" and req.Method == "POST" then
			if UPLOAD_FAIL[q.unit] then
				return { Success = false, StatusCode = 500, Body = "upload refused (test)" }
			end
			local part = tonumber(q.part) or 0
			UPLOADS[q.unit] = (if part == 0 then "" else UPLOADS[q.unit] or "") .. (req.Body or "")
			local body = if UPLOAD_ANSWER then UPLOAD_ANSWER(q.unit, UPLOADS[q.unit]) else nil
			if body == nil then
				body = if string.find(q.unit, "~written", 1, true) then '{"ok":true,"fp":"tree-' .. #UPLOADS[q.unit] .. '"}' else '{"ok":true}'
			end
			return { Success = true, StatusCode = 200, Body = body }
		elseif route == "outbox" and req.Method == "GET" then
			return { Success = true, StatusCode = 200, Body = table.remove(OUTBOX, 1) or "{}" }
		elseif route == "world/ids" and req.Method == "POST" and WORLD_IDS then
			-- gate serve's ids answer, from the test: WORLD_IDS(request) -> {set, refused}
			return { Success = true, StatusCode = 200, Body = encodeJson(WORLD_IDS(decodeJson(req.Body))) }
		elseif route == "scripts" and req.Method == "POST" then
			table.insert(POSTS, decodeJson(req.Body))
			if SCRIPTS_FAIL then
				return { Success = false, StatusCode = 500, Body = '{"error":"refused (test)"}' }
			end
			-- SCRIPTS_ANSWER: serve's answer text, from the test (the world mirror's units)
			return { Success = true, StatusCode = 200, Body = SCRIPTS_ANSWER or '{"ok":true}' }
		end
		error("no network in plugin tests")
	end
end
BLOBS, UPLOADS, UPLOAD_FAIL, POSTS, OUTBOX = {}, {}, {}, {}, {}
SCRIPTS_ANSWER, SCRIPTS_FAIL = nil, false
ON_PARENT, ON_FILE = nil, nil
UPLOAD_ANSWER = nil
WORLD_IDS = nil
GENERATOR_DECLARES = nil
SERIALIZED = 0
SET_ENTRIES_FAIL, GET_ENTRIES_FAIL = false, false
-- the plugin's log lines (say) carry a time
DateTime = {
	now = function()
		return { UnixTimestampMillis = 0 }
	end,
}

-- Terrain (W7): Workspace.Terrain as a voxel grid, TERRAIN_VOXELS["x,y,z"] = {material index,
-- solid occupancy, liquid occupancy} (air when absent), with ReadVoxelChannels ([x][y][z]
-- arrays, 1-based, as Studio answers), CopyRegion/PasteRegion (a TerrainRegion is a RegionId
-- into REGIONS) and the slot table TERRAIN_SLOTS[n] = {material, variant, color} (empty when
-- absent; SetMaterialSlot refuses a variant not in TERRAIN_VARIANTS). TERRAIN_LOG lists slot
-- writes and pastes in order. Not Studio: the real channel and slot APIs are untested here.
do
	Vector3 = {
		new = function(x, y, z)
			return { X = x, Y = y, Z = z }
		end,
	}
	Vector3int16 = Vector3
	Region3 = {
		new = function(a, b)
			return { Min = a, Max = b }
		end,
	}
	Region3int16 = Region3
	Color3 = {
		new = function(r, g, b)
			return { R = r, G = g, B = b }
		end,
	}
	local materials = {}
	for _, name in { "Air", "Water", "Grass", "Rock", "Sand", "Ground", "Asphalt", "Brick", "Slate", "Mud" } do
		materials[name] = { Name = name }
	end
	Enum.Material = setmetatable(materials, {
		__index = function(_, k)
			error(tostring(k) .. " is not a valid member of \"Enum.Material\"")
		end,
	})
	TERRAIN_VOXELS, TERRAIN_SLOTS, TERRAIN_VARIANTS, TERRAIN_LOG, REGIONS = {}, {}, {}, {}, {}
	local function key(x, y, z)
		return x .. "," .. y .. "," .. z
	end
	function TERRAIN_SET(x, y, z, m, so, lo)
		TERRAIN_VOXELS[key(x, y, z)] = if m == 0 and so == 0 and lo == 0 then nil else { m, so, lo }
	end
	local function get(x, y, z)
		local v = TERRAIN_VOXELS[key(x, y, z)]
		if v then
			return v[1], v[2], v[3]
		end
		return 0, 0, 0
	end
	local t = newInst("Terrain")
	setParent(t, service("Workspace"))
	TERRAIN = t
	local ex = t._extra
	ex.ReadVoxelChannels = function(_, region, resolution, channels)
		assert(resolution == 4, "ReadVoxelChannels at resolution " .. tostring(resolution))
		local x0, y0, z0 = region.Min.X // 4, region.Min.Y // 4, region.Min.Z // 4
		local nx, ny, nz = (region.Max.X - region.Min.X) // 4, (region.Max.Y - region.Min.Y) // 4, (region.Max.Z - region.Min.Z) // 4
		local slot = { SolidMaterialIndex = 1, SolidOccupancy = 2, LiquidOccupancy = 3 }
		local out = { Size = Vector3.new(nx, ny, nz) }
		for _, c in channels do
			local k = slot[c] or error("no channel " .. tostring(c))
			local a = {}
			for x = 1, nx do
				a[x] = {}
				for y = 1, ny do
					a[x][y] = {}
					for z = 1, nz do
						a[x][y][z] = select(k, get(x0 + x - 1, y0 + y - 1, z0 + z - 1))
					end
				end
			end
			out[c] = a
		end
		return out
	end
	ex.CopyRegion = function(_, r)
		local size = { r.Max.X - r.Min.X + 1, r.Max.Y - r.Min.Y + 1, r.Max.Z - r.Min.Z + 1 }
		local cells = {}
		for k, v in TERRAIN_VOXELS do
			local x, y, z = string.match(k, "^(-?%d+),(-?%d+),(-?%d+)$")
			x, y, z = tonumber(x) - r.Min.X, tonumber(y) - r.Min.Y, tonumber(z) - r.Min.Z
			if x >= 0 and y >= 0 and z >= 0 and x < size[1] and y < size[2] and z < size[3] then
				cells[key(x, y, z)] = table.clone(v)
			end
		end
		table.insert(REGIONS, { size = size, cells = cells })
		local region = newInst("TerrainRegion")
		region._props.RegionId = #REGIONS
		return region
	end
	ex.PasteRegion = function(_, region, corner, pasteEmptyCells)
		local r = REGIONS[region.RegionId] or error("not a TerrainRegion this test made")
		table.insert(TERRAIN_LOG, "paste " .. key(corner.X, corner.Y, corner.Z))
		for x = 0, r.size[1] - 1 do
			for y = 0, r.size[2] - 1 do
				for z = 0, r.size[3] - 1 do
					local v = r.cells[key(x, y, z)]
					if v then
						TERRAIN_SET(corner.X + x, corner.Y + y, corner.Z + z, v[1], v[2], v[3])
					elseif pasteEmptyCells then
						TERRAIN_SET(corner.X + x, corner.Y + y, corner.Z + z, 0, 0, 0)
					end
				end
			end
		end
	end
	-- WriteVoxelChannels as the W8 spike measured it: an index whose slot is empty throws with
	-- nothing written (in this call), `Size` isn't a channel, and the write normalises (no solid:
	-- air with its water; solid 1.0 drops the liquid). WRITE_THROW_AFTER = n makes the call after
	-- n more succeed throw, as a write can fail partway through many.
	WRITE_THROW_AFTER = nil
	ex.WriteVoxelChannels = function(_, region, resolution, channels)
		assert(resolution == 4, "WriteVoxelChannels at resolution " .. tostring(resolution))
		if channels.Size ~= nil then
			error("Unknown channel id 'Size'")
		end
		if WRITE_THROW_AFTER ~= nil then
			if WRITE_THROW_AFTER == 0 then
				WRITE_THROW_AFTER = nil
				error("the write failed (a test)")
			end
			WRITE_THROW_AFTER -= 1
		end
		local x0, y0, z0 = region.Min.X // 4, region.Min.Y // 4, region.Min.Z // 4
		local mats, solid, liquid = channels.SolidMaterialIndex, channels.SolidOccupancy, channels.LiquidOccupancy
		for x = 1, #mats do
			for y = 1, #mats[x] do
				for z = 1, #mats[x][y] do
					local m = mats[x][y][z]
					if m >= 2 and not TERRAIN_SLOTS[m] then
						error("Empty slot can not be written")
					end
				end
			end
		end
		for x = 1, #mats do
			for y = 1, #mats[x] do
				for z = 1, #mats[x][y] do
					local m, so, lo = mats[x][y][z], solid[x][y][z], liquid[x][y][z]
					if m == 0 or so == 0 then
						m, so = 0, 0
					elseif so == 1 and lo > 0 then
						lo = 0
					end
					TERRAIN_SET(x0 + x - 1, y0 + y - 1, z0 + z - 1, m, so, lo)
				end
			end
		end
		table.insert(TERRAIN_LOG, "write " .. key(x0, y0, z0))
	end
	ex.GetMaterialSlot = function(_, n)
		local s = TERRAIN_SLOTS[n]
		if not s then
			return -- as Studio: an empty slot answers nothing
		end
		return Enum.Material[s.material], s.variant, Color3.new(s.color[1], s.color[2], s.color[3])
	end
	ex.SetMaterialSlot = function(_, n, m, variant, c)
		if variant ~= "" and not TERRAIN_VARIANTS[variant] then
			error("MaterialVariant " .. variant .. " was not found")
		end
		TERRAIN_SLOTS[n] = { material = m.Name, variant = variant, color = { c.R, c.G, c.B } }
		table.insert(TERRAIN_LOG, "slot " .. n)
	end
	ex.ResetMaterialSlot = function(_, n)
		TERRAIN_SLOTS[n] = nil
		table.insert(TERRAIN_LOG, "reset " .. n)
	end
end

-- Studio's collector takes an instance out of a weak table as soon as nothing else in Luau holds
-- it, though it still stands in the place (seen in a real Studio, 12-22). `collectInstances()` does
-- that to every weak table the plugin made.
WEAK_TABLES = {}
do
	local plain = setmetatable
	setmetatable = function(t, meta)
		if type(meta) == "table" and meta.__mode then
			table.insert(WEAK_TABLES, t)
		end
		return plain(t, meta)
	end
end
function collectInstances()
	for _, t in WEAK_TABLES do
		table.clear(t)
	end
end

-- Test helpers.
ON_SET = nil
function make(class: string, name: string, parent: any, props: { [string]: any }?, attrs: { [string]: any }?)
	local i = Instance.new(class)
	i.Name = name
	for k, v in props or {} do
		i[k] = v
	end
	for k, v in attrs or {} do
		i:SetAttribute(k, v)
	end
	i.Parent = parent
	return i
end
FAILS = 0
function check(ok: any, what: string)
	if ok then
		print("ok   " .. what)
	else
		FAILS += 1
		print("FAIL " .. what)
	end
end
function json(v: any): string
	return encodeJson(v)
end
-- plugin's own code starts here

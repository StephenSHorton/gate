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
	MeshPart = { Anchored = false, Transparency = 0, CFrame = "0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1", Size = "4, 1, 2" },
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

local function setParent(i, p)
	local old = rawget(i, "_parent")
	if old then
		local idx = table.find(old._children, i)
		if idx then
			table.remove(old._children, idx)
		end
	end
	rawset(i, "_parent", p)
	if p then
		table.insert(p._children, i)
	end
end

Inst.__index = function(i, k)
	if k == "Parent" then
		return rawget(i, "_parent")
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
	end
	local cp = CLASS_PROPS[rawget(i, "ClassName")]
	if cp and cp[k] ~= nil then
		i._props[k] = v
		if ON_SET then
			ON_SET(i, k, v) -- a test's stand-in for what Studio does on a write
		end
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
-- Scripts listed here count as open in an editor.
OPEN_DOCS = {}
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

	-- gate serve's world/blob: GET answers BLOBS[unit]; POST collects parts into UPLOADS[unit]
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
		elseif route == "scripts" and req.Method == "POST" then
			table.insert(POSTS, decodeJson(req.Body))
			return { Success = true, StatusCode = 200, Body = '{"ok":true}' }
		end
		error("no network in plugin tests")
	end
end
BLOBS, UPLOADS, UPLOAD_FAIL, POSTS, OUTBOX = {}, {}, {}, {}, {}
ON_PARENT = nil
UPLOAD_ANSWER = nil
GENERATOR_DECLARES = nil
SERIALIZED = 0
SET_ENTRIES_FAIL, GET_ENTRIES_FAIL = false, false
-- the plugin's log lines (say) carry a time
DateTime = {
	now = function()
		return { UnixTimestampMillis = 0 }
	end,
}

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

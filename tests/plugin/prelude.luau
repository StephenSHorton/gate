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

-- Properties each class has, with defaults; reading any other member errors, as in Studio.
local CLASS_PROPS = {
	Folder = {},
	Model = {},
	Configuration = {},
	StringValue = { Value = "" },
	BoolValue = { Value = false },
	-- CFrame and Size are strings here: equal values print the same, as in Studio
	Part = { Anchored = false, Transparency = 0, CFrame = "0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1", Size = "4, 1, 2" },
	-- Generator's default is nil in Studio; false stands in (a nil default can't be listed)
	ProceduralModel = { Generator = false },
	GeneratedFolder = {},
	MeshPart = { Anchored = false, Transparency = 0, CFrame = "0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1", Size = "4, 1, 2" },
	Script = { Source = "", Enabled = true, Disabled = false },
	LocalScript = { Source = "", Enabled = true, Disabled = false },
	ModuleScript = { Source = "" },
}
local IS_A = {
	Script = { BaseScript = true, LuaSourceContainer = true },
	LocalScript = { BaseScript = true, LuaSourceContainer = true },
	ModuleScript = { LuaSourceContainer = true },
	Part = { BasePart = true },
	ProceduralModel = { Model = true },
	MeshPart = { BasePart = true },
}

local Inst = {}
local instances = setmetatable({}, { __mode = "k" })

local methods = {}
function methods:GetAttribute(name)
	return self._attrs[name]
end
function methods:SetAttribute(name, v)
	self._attrs[name] = v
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
function methods:AddTag(t)
	self._tags[t] = true
end
function methods:RemoveTag(t)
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
			i._props[k] = v
		end
	elseif not service and class ~= "DataModel" then
		error("Unable to create an Instance of type \"" .. class .. "\"")
	end
	instances[i] = true
	return i
end

Instance = {
	new = function(class: string)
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

-- Compiled with roblox-ts v3.0.0
local TS = require(game:GetService("ReplicatedStorage"):WaitForChild("rbxts_include"):WaitForChild("RuntimeLib"))
local _jest_globals = TS.import(script, game:GetService("ReplicatedStorage"), "rbxts_include", "node_modules", "@rbxts", "jest-globals", "src")
local describe = _jest_globals.describe
local expect = _jest_globals.expect
local it = _jest_globals.it
local sum = TS.import(script, script.Parent, "sum").sum
describe("wrong", function()
	it("still passes", function()
		expect(sum(0, 0)).toBe(0)
	end)
	it("fails on purpose", function()
		expect(sum(2, 2)).toBe(5)
	end)
end)

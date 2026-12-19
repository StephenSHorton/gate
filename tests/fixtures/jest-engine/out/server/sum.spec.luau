-- Compiled with roblox-ts v3.0.0
local TS = require(game:GetService("ReplicatedStorage"):WaitForChild("rbxts_include"):WaitForChild("RuntimeLib"))
local _jest_globals = TS.import(script, game:GetService("ReplicatedStorage"), "rbxts_include", "node_modules", "@rbxts", "jest-globals", "src")
local describe = _jest_globals.describe
local expect = _jest_globals.expect
local it = _jest_globals.it
local sum = TS.import(script, script.Parent, "sum").sum
describe("sum", function()
	it("adds two numbers", function()
		expect(sum(1, 2)).toBe(3)
	end)
	it("matches a table", function()
		expect({ total = sum(2, 2) }).toEqual({
			total = 4,
		})
	end)
end)

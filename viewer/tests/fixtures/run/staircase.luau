-- A small generator that requires a sibling, reads attributes and uses Position/Orientation, PivotTo and Random.
local Steps = require(script.Parent.Steps)
return {
	Attributes = { StepHeight = 1, Rail = true, Seed = 7 },
	OnGenerate = function(parameters, target)
		local size, a = parameters.Size, parameters.Attributes
		local random = Random.new(a.Seed)
		local n = Steps.count(size.Y, a.StepHeight)
		local flight = Instance.new("Model")
		flight.Name = "Flight"
		for i = 1, n do
			parameters:Pause()
			local step = Instance.new("Part")
			step.Name = `Step{i}`
			step.Anchored = true
			step.Size = Vector3.new(size.X, size.Y / n, size.Z / n)
			step.Position = Steps.at(size, n, i)
			step.Color = Color3.fromHSV(random:NextNumber(0.05, 0.1), 0.5, 0.7)
			step.Material = Enum.Material.Wood
			step.Parent = flight
		end
		if a.Rail then
			local rail = Instance.new("Part")
			rail.Name, rail.Shape, rail.Anchored = "Rail", Enum.PartType.Cylinder, true
			rail.Size = Vector3.new(size.Magnitude, 0.2, 0.2)
			rail.CFrame = CFrame.lookAt(Vector3.zero, Vector3.new(0, size.Y, size.Z)) * CFrame.Angles(0, math.rad(90), 0) + Vector3.new(size.X / 2, 3, 0)
			rail.Parent = flight
		end
		flight.Parent = target
		flight:AddTag("Stairs")
		flight:SetAttribute("Steps", n)
		print("steps", n, typeof(size), typeof(flight), #flight:GetChildren())
	end,
}

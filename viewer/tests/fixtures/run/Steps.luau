local Steps = {}
function Steps.count(height, step) return math.max(1, math.round(height / step)) end
function Steps.at(size, n, i) return Vector3.new(0, -size.Y / 2 + (i - 0.5) * size.Y / n, -size.Z / 2 + (i - 0.5) * size.Z / n) end
return Steps

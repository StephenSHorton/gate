--!strict
-- Geometry lint for built scenes. Run in Studio (Edit mode) after every build.
-- Checks every pair of BaseParts under the roots for:
--   overlap   - parts share real volume (separating-axis test on oriented boxes)
--   zfight    - coplanar faces pointing the same way with shared area (flicker)
--   gap       - faces that almost meet (0.002..0.15 studs apart): should be flush or clearly apart
--   floating  - no face rests on anything below (and not on the ground plane)
--   neon      - Neon material on a part not tagged as a light (attribute LightSource = true)
-- Opt-outs per part: attribute IntentionalFloat = true, IntentionalOverlap = true.
-- Treats parts as boxes (Shape Block); wedges/cylinders/meshes are approximated by their bounds.

local GROUND_Y = 0 -- top of the baseplate
local EPS = 0.01 -- overlap below this is "touching", not overlapping
local COPLANAR = 0.005
local GAP_MIN, GAP_MAX = 0.002, 0.15
local MAX_EXAMPLES = 25

type Box = { part: BasePart, c: Vector3, ax: { Vector3 }, h: { number }, min: Vector3, max: Vector3 }

local function box(p: BasePart): Box
	local cf = p.CFrame
	local ax = { cf.RightVector, cf.UpVector, -cf.LookVector }
	local h = { p.Size.X / 2, p.Size.Y / 2, p.Size.Z / 2 }
	local ext = Vector3.zero
	for i = 1, 3 do
		local a = ax[i] * h[i]
		ext += Vector3.new(math.abs(a.X), math.abs(a.Y), math.abs(a.Z))
	end
	return { part = p, c = cf.Position, ax = ax, h = h, min = cf.Position - ext, max = cf.Position + ext }
end

local function radius(b: Box, l: Vector3): number
	return math.abs(b.ax[1]:Dot(l)) * b.h[1] + math.abs(b.ax[2]:Dot(l)) * b.h[2] + math.abs(b.ax[3]:Dot(l)) * b.h[3]
end

-- smallest overlap along all separating axes (<= 0 means separated or touching)
local function penetration(a: Box, b: Box): number
	local d = b.c - a.c
	local best = math.huge
	local function test(l: Vector3)
		local m = l.Magnitude
		if m < 1e-6 then
			return
		end
		l /= m
		local o = radius(a, l) + radius(b, l) - math.abs(d:Dot(l))
		if o < best then
			best = o
		end
	end
	for i = 1, 3 do
		test(a.ax[i])
		test(b.ax[i])
	end
	for i = 1, 3 do
		for j = 1, 3 do
			test(a.ax[i]:Cross(b.ax[j]))
		end
	end
	return best
end

-- overlap of two face rectangles inside their shared plane (normal n)
local function faceOverlap(a: Box, ai: number, b: Box, bi: number, n: Vector3): number
	local best = math.huge
	local ra, rb = {}, {}
	for i = 1, 3 do
		if i ~= ai then
			table.insert(ra, i)
		end
		if i ~= bi then
			table.insert(rb, i)
		end
	end
	local d = b.c - a.c
	d -= n * d:Dot(n)
	local axes = { a.ax[ra[1]], a.ax[ra[2]], b.ax[rb[1]], b.ax[rb[2]] }
	for _, l in axes do
		local pa = math.abs(a.ax[ra[1]]:Dot(l)) * a.h[ra[1]] + math.abs(a.ax[ra[2]]:Dot(l)) * a.h[ra[2]]
		local pb = math.abs(b.ax[rb[1]]:Dot(l)) * b.h[rb[1]] + math.abs(b.ax[rb[2]]:Dot(l)) * b.h[rb[2]]
		local o = pa + pb - math.abs(d:Dot(l))
		if o < best then
			best = o
		end
	end
	return best
end

local function name(p: Instance): string
	local parts = {}
	local cur: Instance? = p
	while cur and cur ~= workspace do
		table.insert(parts, 1, cur.Name)
		cur = cur.Parent
	end
	return table.concat(parts, ".")
end

local function lint(roots: { Instance }): { [string]: any }
	local boxes: { Box } = {}
	for _, root in roots do
		local list = if root:IsA("BasePart") then { root } else root:GetDescendants()
		for _, d in list do
			if d:IsA("BasePart") and d.Transparency < 1 then
				table.insert(boxes, box(d))
			end
		end
	end

	local report = { overlap = {}, zfight = {}, gap = {}, floating = {}, neon = {} }
	local counts = { overlap = 0, zfight = 0, gap = 0, floating = 0, neon = 0, parts = #boxes }
	-- contact graph: parts that touch flush (any face) or overlap are connected; a part is
	-- "floating" when no chain of contacts leads to the ground
	local links: { [BasePart]: { BasePart } } = {}
	local function link(p: BasePart, q: BasePart)
		links[p] = links[p] or {}
		links[q] = links[q] or {}
		table.insert(links[p], q)
		table.insert(links[q], p)
	end

	local function add(kind: string, msg: string)
		counts[kind] += 1
		if #report[kind] < MAX_EXAMPLES then
			table.insert(report[kind], msg)
		end
	end

	for i = 1, #boxes do
		local a = boxes[i]
		for j = i + 1, #boxes do
			local b = boxes[j]
			-- broad phase (with gap margin)
			if a.max.X + GAP_MAX < b.min.X or b.max.X + GAP_MAX < a.min.X
				or a.max.Y + GAP_MAX < b.min.Y or b.max.Y + GAP_MAX < a.min.Y
				or a.max.Z + GAP_MAX < b.min.Z or b.max.Z + GAP_MAX < a.min.Z then
				continue
			end
			local pen = penetration(a, b)
			if pen > EPS and not (a.part:GetAttribute("IntentionalOverlap") or b.part:GetAttribute("IntentionalOverlap")) then
				add("overlap", string.format("%s <> %s  (%.2f deep)", name(a.part), name(b.part), pen))
			end
			-- face pairs
			for ai = 1, 3 do
				for sa = -1, 1, 2 do
					local n = a.ax[ai] * sa
					local pa = a.c:Dot(n) + a.h[ai]
					for bi = 1, 3 do
						local dot = b.ax[bi]:Dot(n)
						if math.abs(dot) < 0.999 then
							continue
						end
						for sb = -1, 1, 2 do
							local m = b.ax[bi] * sb
							local pb = b.c:Dot(m) + b.h[bi]
							local same = m:Dot(n) > 0.999
							local opposite = m:Dot(n) < -0.999
							if same and math.abs(pa - pb) < COPLANAR then
								if faceOverlap(a, ai, b, bi, n) > EPS then
									add("zfight", string.format("%s | %s  (shared %s face)", name(a.part), name(b.part), if math.abs(n.Y) > 0.99 then (if n.Y > 0 then "top" else "bottom") else "side"))
								end
							elseif opposite then
								-- distance between the two facing planes along n (negative = overlapping)
								local gapDist = (b.c - a.c):Dot(n) - a.h[ai] - b.h[bi]
								local ov = faceOverlap(a, ai, b, bi, n)
								if ov > EPS then
									if math.abs(gapDist) <= 0.02 then
										link(a.part, b.part) -- flush contact
									elseif gapDist > GAP_MIN and gapDist < GAP_MAX then
										add("gap", string.format("%s ~ %s  (%.3f apart)", name(a.part), name(b.part), gapDist))
									end
								end
							end
						end
					end
				end
			end
			if pen > EPS then
				link(a.part, b.part) -- overlapping parts are connected (the overlap itself is reported)
			end
		end
	end

	-- grounded = reaches the ground plane through contacts
	local grounded: { [BasePart]: boolean } = {}
	local queue: { BasePart } = {}
	for _, b in boxes do
		if b.min.Y <= GROUND_Y + 0.02 then
			grounded[b.part] = true
			table.insert(queue, b.part)
		end
	end
	local qi = 1
	while qi <= #queue do
		local p = queue[qi]
		qi += 1
		for _, q in links[p] or {} do
			if not grounded[q] then
				grounded[q] = true
				table.insert(queue, q)
			end
		end
	end

	for _, b in boxes do
		local p = b.part
		if p.Material == Enum.Material.Neon and not p:GetAttribute("LightSource") then
			add("neon", name(p))
		end
		if not grounded[p] and not p:GetAttribute("IntentionalFloat") then
			add("floating", string.format("%s  (bottom at %.2f)", name(p), b.min.Y))
		end
	end

	return { counts = counts, examples = report }
end

return lint

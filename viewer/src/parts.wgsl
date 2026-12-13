// The renderer's shader (`render.rs`); `materials.wgsl` is put behind it.

struct U {
    view_proj: mat4x4<f32>,
    sun_view_proj: mat4x4<f32>,
    // w: a shadow map pixel in studs
    sun_dir: vec4<f32>,
    // w: 1 for a place, with Studio's curve
    sun: vec4<f32>,
    away: vec4<f32>,
    fill_up: vec4<f32>,
    fill_side: vec4<f32>,
    fill_down: vec4<f32>,
    sky_over: vec4<f32>,
    sky_edge: vec4<f32>,
    sky_under: vec4<f32>,
    // w: how many lamps
    eye: vec4<f32>,
    // the camera's own axes, across and up as wide as the picture is at 1 stud
    right: vec4<f32>,
    up: vec4<f32>,
    ahead: vec4<f32>,
};
struct Lamp {
    // w: Range
    at: vec4<f32>,
    // w: how far from `at` its light gets
    color: vec4<f32>,
    // w: the cone's radius at 1 stud; 0 for a PointLight
    dir: vec4<f32>,
    // from the middle of the face it shines from to two of its sides
    side_a: vec4<f32>,
    side_b: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(2) var<uniform> lamps: array<Lamp, 64>;
@group(1) @binding(0) var shadow_map: texture_depth_2d;
@group(1) @binding(1) var shadow_cmp: sampler_comparison;

struct VIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    // rows: the part's axes, and where it is
    @location(2) r0: vec4<f32>,
    @location(3) r1: vec4<f32>,
    @location(4) r2: vec4<f32>,
    // w: see `InstanceRaw`
    @location(5) scale: vec4<f32>,
    @location(9) color: vec4<f32>,
    // sRGB; multiplied in where the instance says so. On terrain a is its material
    @location(10) vertex_color: vec4<f32>,
    @location(11) uv: vec2<f32>,
};
struct VOut {
    // invariant: images are drawn over a part by a second shader, at the same depth
    @builtin(position) @invariant clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) world: vec3<f32>,
    // where it is on the part, and its normal, on the part's axes, in studs
    @location(3) part: vec3<f32>,
    @location(4) part_normal: vec3<f32>,
    @location(5) @interpolate(flat) size: vec3<f32>,
    // material, and how it lies on the part
    @location(6) @interpolate(flat) what: vec2<u32>,
    @location(7) @interpolate(flat) r0: vec3<f32>,
    @location(8) @interpolate(flat) r1: vec3<f32>,
    @location(9) @interpolate(flat) r2: vec3<f32>,
};

fn turn(v: VIn, p: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(dot(v.r0.xyz, p), dot(v.r1.xyz, p), dot(v.r2.xyz, p));
}

fn placed(v: VIn) -> vec3<f32> {
    return turn(v, v.pos * v.scale.xyz) + vec3<f32>(v.r0.w, v.r1.w, v.r2.w);
}

// On the part's axes: `Draw::normal_matrix`.
fn own_normal(v: VIn) -> vec3<f32> {
    let a = abs(v.scale.xyz);
    let s = v.scale.xyz / max(max(a.x, max(a.y, a.z)), 1e-30);
    return v.normal * vec3<f32>(s.y * s.z, s.x * s.z, s.x * s.y);
}

@vertex fn vs_shadow(v: VIn) -> @builtin(position) vec4<f32> {
    return u.sun_view_proj * vec4<f32>(placed(v), 1.0);
}

fn linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn mesh_color(v: VIn) -> vec3<f32> {
    return mix(vec3<f32>(1.0), linear(v.vertex_color.rgb), f32(u32(v.scale.w) & 1u));
}

@vertex fn vs(v: VIn) -> VOut {
    var o: VOut;
    let world = placed(v);
    let flags = u32(v.scale.w);
    let kind = (flags >> 1u) & 7u;
    o.clip = u.view_proj * vec4<f32>(world, 1.0);
    o.world = world;
    o.part_normal = own_normal(v);
    o.normal = normalize(turn(v, o.part_normal));
    o.color = vec4<f32>(v.color.rgb * mesh_color(v), v.color.a);
    o.part = v.pos * v.scale.xyz;
    o.size = abs(v.scale.xyz);
    o.what = vec2<u32>(select(flags >> 4u, u32(v.vertex_color.a * 255.0 + 0.5), kind == 5u), kind);
    o.r0 = v.r0.xyz;
    o.r1 = v.r1.xyz;
    o.r2 = v.r2.xyz;
    return o;
}

// How much of the sun reaches a point: 5x5 bilinear samples. The point is moved off its own
// face first (more where the sun grazes it), so a face doesn't shadow itself.
fn sunlight(world: vec3<f32>, n: vec3<f32>, facing: f32) -> f32 {
    let p = u.sun_view_proj * vec4<f32>(world + n * u.sun_dir.w * (1.0 + 3.0 * (1.0 - facing)), 1.0);
    let uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    let px = 1.0 / vec2<f32>(textureDimensions(shadow_map));
    var sum = 0.0;
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            sum += textureSampleCompareLevel(shadow_map, shadow_cmp, uv + vec2<f32>(f32(x), f32(y)) * px, p.z);
        }
    }
    return sum / 25.0;
}

// What the lamps give a point. No shadows: they shine through walls.
fn lamplight(world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    let count = i32(u.eye.w);
    for (var k = 0; k < count; k++) {
        let to = world - lamps[k].at.xyz;
        let reach = lamps[k].color.w;
        if (dot(to, to) < reach * reach) {
            let l = lamps[k];
            // From the nearest place on the face it shines from.
            let a = max(dot(l.side_a.xyz, l.side_a.xyz), 1e-9);
            let b = max(dot(l.side_b.xyz, l.side_b.xyz), 1e-9);
            let ray = to - l.side_a.xyz * clamp(dot(to, l.side_a.xyz) / a, -1.0, 1.0) - l.side_b.xyz * clamp(dot(to, l.side_b.xyz) / b, -1.0, 1.0);
            let far = max(length(ray), 1e-4);
            var strong = max(-dot(n, ray) / far, 0.0) * (1.0 - smoothstep(0.7, 1.0, far / l.at.w));
            if (l.dir.w > 0.0) {
                let along = dot(ray, l.dir.xyz);
                let out = length(ray - along * l.dir.xyz) / max(along * l.dir.w, 1e-5);
                strong *= (1.0 - smoothstep(0.2, 1.0, out)) * step(1e-5, along);
            }
            sum += l.color.rgb * strong;
        }
    }
    return 0.92 * sum;
}

fn sky(d: vec3<f32>) -> vec3<f32> {
    let above = mix(u.sky_edge.rgb, u.sky_over.rgb, sqrt(clamp(d.y, 0.0, 1.0)));
    return mix(above, u.sky_under.rgb, smoothstep(0.08, 0.75, -d.y));
}

// From light to what is shown.
fn curve(light: vec3<f32>) -> vec3<f32> {
    let z = 0.77 * light;
    return select(light, clamp(z * (2.51 * z + 0.03) / (z * (2.43 * z + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0)), u.sun.w > 0.0);
}

// A surface of colour `c` as it is seen. `gloss` is its highlight, `shine` how small that is,
// `mirror` how much of the sky it shows instead of its own light.
fn shown(c: vec3<f32>, n: vec3<f32>, world: vec3<f32>, gloss: f32, shine: f32, mirror: f32) -> vec3<f32> {
    let facing = dot(n, u.sun_dir.xyz);
    var k = mix(u.fill_side.rgb, select(u.fill_down.rgb, u.fill_up.rgb, n.y > 0.0), abs(n.y));
    var sun = vec3<f32>(0.0);
    if (facing > 0.0) {
        sun = u.sun.rgb * sunlight(world, n, facing);
        k += sun * facing;
    } else {
        k += u.away.rgb * -facing;
    }
    if (u.eye.w > 0.0) {
        k += lamplight(world, n);
    }
    var lit = c * k * (1.0 - mirror);
    var sky_part = vec3<f32>(0.0);
    if (gloss > 0.0 || mirror > 0.0) {
        let v = normalize(u.eye.xyz - world);
        let h = normalize(v + u.sun_dir.xyz);
        let rim = pow(1.0 - clamp(dot(n, v), 0.0, 1.0), 5.0);
        lit += sun * gloss * pow(max(dot(n, h), 0.0), shine) * mix(vec3<f32>(1.0), c, mirror);
        // Where the sky is dark a mirror still shows the light around it.
        let seen = max(sky(reflect(-v, n)), 0.3 * u.fill_side.rgb);
        // Metal in Studio shows the sky bluer than it is.
        sky_part = seen * (c * mirror * vec3<f32>(0.6, 0.95, 1.2) + gloss * rim);
    }
    return curve(lit) + sky_part;
}

// What shines by itself: the colour, pushed to its brightest as Studio does.
fn bright(c: vec3<f32>) -> vec3<f32> {
    let cube = c * c * c;
    return cube / (cube + 0.0015);
}

// A clean part, Neon or ForceField: `materials::is_simple`.
@fragment fn fs_simple(i: VOut) -> @location(0) vec4<f32> {
    let n = normalize(i.normal);
    let glow = materials[min(i.what.x, 47u)].glow;
    if (glow > 1.0) {
        // ForceField: its colour, unlit, faint but where it turns away.
        let edge = pow(1.0 - abs(dot(n, normalize(u.eye.xyz - i.world))), 2.5);
        return vec4<f32>(i.color.rgb, i.color.a * (0.15 + 0.85 * edge));
    }
    if (glow > 0.0) {
        return vec4<f32>(bright(i.color.rgb), i.color.a);
    }
    return vec4<f32>(shown(i.color.rgb, n, i.world, 0.0, 1.0, 0.0), i.color.a);
}

@fragment fn fs(i: VOut) -> @location(0) vec4<f32> {
    let px = max(length(dpdx(i.part)), length(dpdy(i.part)));
    var m = materials[min(i.what.x, 47u)];
    let ground = i.what.y == 5u;
    let own = normalize(i.part_normal);
    let at = place_on(i.what.y, i.part, own, i.size);
    // On terrain Studio darkens the colour less, and its patterns are larger (Grass, Rock, Sand,
    // Ground and Mud, spike S11).
    m.tint = select(m.tint, mix(m.tint, 1.0, 0.35), ground);
    let size = select(1.0, 0.5, ground && m.layout_kind == 0.0);
    let p = pattern(m, at.uv * size, px * size, i.color.rgb);
    // The bulges of the pattern, on the part's axes, and then turned with the part.
    var lean = at.right * p.slope.x + at.down * p.slope.y;
    lean -= own * dot(own, lean);
    let n = normalize(normalize(i.normal) - vec3<f32>(dot(i.r0, lean), dot(i.r1, lean), dot(i.r2, lean)));
    let c = shown(p.color, n, i.world, m.gloss * p.dull, m.shine, m.mirror);
    return vec4<f32>(mix(c, bright(i.color.rgb), p.glow), i.color.a);
}

struct SkyOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) dir: vec3<f32>,
};
@vertex fn vs_sky(@builtin(vertex_index) k: u32) -> SkyOut {
    let p = vec2<f32>(f32(k & 1u) * 4.0 - 1.0, f32(k >> 1u) * 4.0 - 1.0);
    // As far as depth goes: only where nothing is.
    return SkyOut(vec4<f32>(p, 0.0, 1.0), u.ahead.xyz + u.right.xyz * p.x + u.up.xyz * p.y);
}
@fragment fn fs_sky(i: SkyOut) -> @location(0) vec4<f32> {
    return vec4<f32>(sky(normalize(i.dir)), 1.0);
}

@group(2) @binding(0) var image: texture_2d<f32>;
@group(2) @binding(1) var image_sampler: sampler;
@group(2) @binding(2) var normal_map: texture_2d<f32>;
@group(2) @binding(3) var rough_map: texture_2d<f32>;
@group(2) @binding(4) var metal_map: texture_2d<f32>;

// A part with an image. The four vectors are `ImageRaw`.
struct ImageIn {
    @location(12) a: vec4<f32>,
    @location(13) b: vec4<f32>,
    @location(14) c: vec4<f32>,
    @location(15) d: vec4<f32>,
};
struct ImageOut {
    @builtin(position) @invariant clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) world: vec3<f32>,
    @location(3) mesh_pos: vec3<f32>,
    @location(4) mesh_normal: vec3<f32>,
    @location(5) mesh_color: vec3<f32>,
    @location(6) uv: vec2<f32>,
    @location(7) @interpolate(flat) a: vec4<f32>,
    @location(8) @interpolate(flat) b: vec4<f32>,
    @location(9) @interpolate(flat) c: vec4<f32>,
    @location(10) @interpolate(flat) d: vec4<f32>,
};

@vertex fn vs_image(v: VIn, i: ImageIn) -> ImageOut {
    var o: ImageOut;
    let world = placed(v);
    o.clip = u.view_proj * vec4<f32>(world, 1.0);
    o.world = world;
    o.normal = normalize(turn(v, own_normal(v)));
    o.color = v.color;
    o.mesh_pos = v.pos;
    o.mesh_normal = v.normal;
    o.mesh_color = mesh_color(v);
    o.uv = v.uv;
    o.a = i.a;
    o.b = i.b;
    o.c = i.c;
    o.d = i.d;
    return o;
}

// An image on the mesh's own uvs: the part's colour where it is clear.
@fragment fn fs_skin(i: ImageOut) -> @location(0) vec4<f32> {
    let t = textureSample(image, image_sampler, i.uv);
    let c = mix(i.color.rgb, t.rgb * i.a.rgb, t.a) * i.mesh_color;
    return vec4<f32>(shown(c, normalize(i.normal), i.world, 0.0, 1.0, 0.0), i.color.a);
}

// A SurfaceAppearance's four maps on the mesh's own uvs. `a`: its Color, and what the
// ColorMap's alpha does (`Alpha`).
@fragment fn fs_surface(i: ImageOut) -> @location(0) vec4<f32> {
    let t = textureSample(image, image_sampler, i.uv);
    let bump = textureSample(normal_map, image_sampler, i.uv).xyz * 2.0 - 1.0;
    let rough = textureSample(rough_map, image_sampler, i.uv).r;
    let metal = textureSample(metal_map, image_sampler, i.uv).r;
    let wx = dpdx(i.world);
    let wy = dpdy(i.world);
    let tx = dpdx(i.uv);
    let ty = dpdy(i.uv);
    let soft = max(fwidth(t.a), 0.02);
    var n = normalize(i.normal);
    // Across and down the image, in the world. Green points up the image.
    let way = sign(tx.x * ty.y - tx.y * ty.x);
    let across = (wx * ty.y - wy * tx.y) * way;
    let down = (wy * tx.x - wx * ty.x) * way;
    let longest = max(dot(across, across), dot(down, down));
    if (longest > 0.0) {
        n = normalize(n * max(bump.z, 0.05) + (across * bump.x - down * bump.y) * inverseSqrt(longest));
    }
    let mode = u32(i.a.w);
    let map = t.rgb * i.a.rgb;
    var c = map;
    if (mode == 0u) {
        c = mix(i.color.rgb, map, t.a);
    } else if (mode == 2u) {
        c = map * mix(vec3<f32>(1.0), i.color.rgb, t.a);
    }
    var alpha = i.color.a;
    if (mode == 1u) {
        if (alpha < 1.0) {
            alpha *= t.a;
        } else {
            // Sharp at any size, with an edge as wide as a pixel.
            alpha = clamp((t.a - 0.5) / soft + 0.5, 0.0, 1.0);
        }
        if (alpha < 0.02) {
            discard;
        }
    }
    let r = clamp(rough, 0.08, 1.0);
    let shine = min(2.0 / (r * r * r * r), 800.0);
    let gloss = mix(0.5, 0.9, metal) * (1.0 - r) * (1.0 - r);
    return vec4<f32>(shown(c * i.mesh_color, n, i.world, gloss, shine, 0.85 * metal * (1.0 - 0.5 * r)), alpha);
}

// The holes of a cut-out image let the sun through.
struct HoleOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};
@vertex fn vs_holes(v: VIn) -> HoleOut {
    return HoleOut(u.sun_view_proj * vec4<f32>(placed(v), 1.0), v.uv);
}
@fragment fn fs_holes(i: HoleOut) {
    if (textureSample(image, image_sampler, i.uv).a < 0.5) {
        discard;
    }
}

// An image on one face: `FaceMap::uv`, or the sheet's own uvs where the map has no normal, then
// tiles.
@fragment fn fs_face(i: ImageOut) -> @location(0) vec4<f32> {
    let sheet = all(i.c.xyz == vec3<f32>(0.0));
    let depth = dot(i.mesh_pos, i.c.xyz);
    let bent = max(i.d.xyz, vec3<f32>(0.0));
    let q = i.mesh_pos * (1.0 - bent) + i.mesh_pos * bent / (2.0 * max(depth, 1e-6));
    let uv = select(vec2<f32>(0.5 + dot(q, i.a.xyz), 0.5 - dot(q, i.b.xyz)), i.uv, sheet);
    let t = textureSample(image, image_sampler, uv * vec2<f32>(i.a.w, i.b.w) + vec2<f32>(i.c.w, i.d.w));
    var off = dot(normalize(i.mesh_normal), i.c.xyz) <= 0.01;
    if (any(bent > vec3<f32>(0.0))) {
        off = off || depth <= 0.0 || any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0));
    }
    if (i.d.x < 0.0) {
        off = off || abs(dot(i.mesh_pos, i.a.xyz)) * 0.962 > depth;
    }
    if (off && !sheet) {
        discard;
    }
    return vec4<f32>(shown(t.rgb * i.color.rgb, normalize(i.normal), i.world, 0.0, 1.0, 0.0), t.a * i.color.a);
}

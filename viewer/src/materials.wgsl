// Every material's pattern (`materials.rs` has the numbers).

struct Material {
    tint: f32, amp: f32, relief: f32, layout_kind: f32,
    freq: vec2<f32>, warp: f32, ridge: f32,
    grain: f32, grain_freq: f32, grain_relief: f32, warp_freq: f32,
    veins: f32, vein_width: f32, vein: f32, turn: f32,
    second: vec3<f32>, second_amount: f32,
    second_at: f32, second_soft: f32, second_grain: f32, hue: f32,
    cell: vec2<f32>, joint: f32, shade: f32,
    joint_color: vec3<f32>, joint_tint: f32,
    bevel: f32, slope: f32, stagger: f32, jitter: f32,
    gloss: f32, shine: f32, mirror: f32, glow: f32,
    gain: f32, spare_a: f32, spare_b: f32, spare_c: f32,
};
@group(0) @binding(1) var<uniform> materials: array<Material, 48>;

// Two numbers from 0 to 1 for a whole-numbered place: the same on every GPU.
fn scatter(p: vec2<f32>) -> vec2<f32> {
    var v = bitcast<vec2<u32>>(vec2<i32>(p)) * 1664525u + 1013904223u;
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    v ^= v >> vec2<u32>(16u);
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    v ^= v >> vec2<u32>(16u);
    return vec2<f32>(v >> vec2<u32>(8u)) / 16777216.0;
}

fn lean(p: vec2<f32>) -> vec2<f32> {
    return scatter(p) * 2.0 - 1.0;
}

// Soft noise of about -1 to 1, and how it changes across and down.
fn noise(p: vec2<f32>) -> vec3<f32> {
    let i = floor(p);
    let f = p - i;
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let du = 30.0 * f * f * (f * (f - 2.0) + 1.0);
    let ga = lean(i);
    let gb = lean(i + vec2<f32>(1.0, 0.0));
    let gc = lean(i + vec2<f32>(0.0, 1.0));
    let gd = lean(i + vec2<f32>(1.0, 1.0));
    let a = dot(ga, f);
    let b = dot(gb, f - vec2<f32>(1.0, 0.0));
    let c = dot(gc, f - vec2<f32>(0.0, 1.0));
    let d = dot(gd, f - vec2<f32>(1.0, 1.0));
    let k = a - b - c + d;
    let value = a + u.x * (b - a) + u.y * (c - a) + u.x * u.y * k;
    let slope = ga + u.x * (gb - ga) + u.y * (gc - ga) + u.x * u.y * (ga - gb - gc + gd) + du * (u.yx * k + vec2<f32>(b - a, c - a));
    return 1.6 * vec3<f32>(value, slope);
}

// What is left of waves of `size` studs when a pixel covers `px`.
fn keep(size: f32, px: f32) -> f32 {
    return 1.0 - smoothstep(0.25, 0.6, px / max(size, 1e-5));
}

// How much of a pixel a line covers, whose middle is `d` away and which is `half` wide each way.
fn line(d: f32, half: f32, px: f32) -> f32 {
    let w = max(px, 0.004);
    return clamp((min(d + 0.5 * w, half) - max(d - 0.5 * w, -half)) / w, 0.0, 1.0);
}

// Four sizes of noise, the fine ones gone where a pixel is too big for them.
fn layers(p: vec2<f32>, freq: vec2<f32>, ridge: f32, gain: f32, px: f32) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    var amp = 0.6;
    var f = freq;
    for (var k = 0; k < 4; k++) {
        let seen = keep(1.0 / max(f.x, f.y), px);
        if (seen > 0.0) {
            let n = noise(p * f + f32(k) * vec2<f32>(5.2, 11.7));
            let flat_n = vec3<f32>(n.x, n.yz * f);
            // Folded: ridges where it crosses 0, with about the same middle.
            let fold = vec3<f32>(0.7 - 2.2 * abs(n.x), -2.2 * sign(n.x) * flat_n.yz);
            sum += amp * seen * mix(flat_n, fold, ridge);
        }
        amp *= gain;
        f *= 2.07;
    }
    return sum;
}

struct Cell {
    // to the nearest joint, in studs, and the way from it into the cell
    d: f32,
    away: vec2<f32>,
    // 0 to 1, each cell its own
    id: vec2<f32>,
    // any steepness of its own
    slope: vec2<f32>,
};

// `p` in a box of `size`, from its top left.
fn in_box(p: vec2<f32>, size: vec2<f32>, id: vec2<f32>) -> Cell {
    let near = min(p, size - p);
    let way = select(vec2<f32>(-1.0), vec2<f32>(1.0), p < size * 0.5);
    let across = near.x < near.y;
    return Cell(min(near.x, near.y), select(vec2<f32>(0.0, way.y), vec2<f32>(way.x, 0.0), across), scatter(id), vec2<f32>(0.0));
}

fn cell_at(m: Material, uv: vec2<f32>) -> Cell {
    let size = m.cell;
    switch (i32(m.layout_kind)) {
        case 1: {
            let row = floor(uv.y / size.y);
            let shift = m.stagger * (row - 2.0 * floor(row * 0.5)) * 0.5 + m.jitter * scatter(vec2<f32>(row, 7.0)).x;
            let x = uv.x / size.x + shift;
            return in_box(vec2<f32>(fract(x) * size.x, uv.y - row * size.y), size, vec2<f32>(floor(x), row));
        }
        case 2: {
            let at = floor(uv / size.x);
            let k = i32(at.x) - i32(at.y);
            let step = ((k % 4) + 4) % 4;
            let lying = step < 2;
            let first = at - select(vec2<f32>(0.0, f32(step == 2)), vec2<f32>(f32(step), 0.0), lying);
            return in_box(uv - first * size.x, select(vec2<f32>(1.0, 2.0), vec2<f32>(2.0, 1.0), lying) * size.x, first);
        }
        case 3: {
            // The two nearest of points scattered one to a box; the joint is halfway.
            let p = uv / size;
            let i = floor(p);
            var one = vec2<f32>(0.0);
            var two = vec2<f32>(0.0);
            var near = vec2<f32>(1e9);
            var id = vec2<f32>(0.0);
            for (var y = -1; y <= 1; y++) {
                for (var x = -1; x <= 1; x++) {
                    let at = i + vec2<f32>(f32(x), f32(y));
                    let s = scatter(at);
                    let to = (at + 0.5 + m.jitter * (s - 0.5) * 0.9 - p) * size;
                    let far = dot(to, to);
                    if (far < near.x) {
                        near = vec2<f32>(far, near.x);
                        two = one;
                        one = to;
                        id = at;
                    } else if (far < near.y) {
                        near.y = far;
                        two = to;
                    }
                }
            }
            let away = normalize(one - two + vec2<f32>(1e-6, 0.0));
            return Cell(max(-dot(0.5 * (one + two), away), 0.0), away, scatter(id + 31.0), vec2<f32>(0.0));
        }
        case 4: {
            let at = floor(uv / size);
            let p = uv - (at + 0.5) * size;
            let odd = (i32(at.x) + i32(at.y)) & 1;
            let along = vec2<f32>(0.7071, select(0.7071, -0.7071, odd == 1));
            let q = vec2<f32>(dot(p, along), dot(p, vec2<f32>(-along.y, along.x)));
            let e = q / vec2<f32>(0.15, 0.04);
            let far = max(length(e), 1e-3);
            let out = normalize(e / vec2<f32>(0.15, 0.04) + vec2<f32>(1e-5, 0.0));
            let way = out.x * along + out.y * vec2<f32>(-along.y, along.x);
            return Cell(abs(far - 1.0) * 0.04, -way, vec2<f32>(0.5), vec2<f32>(0.0));
        }
        case 5: {
            let col = floor(uv.x / size.x);
            let x = (uv.x / size.x - col - 0.5) / 0.46;
            let round_x = 1.0 - min(x * x, 1.0);
            // The lower lip of a tile hangs down in the middle.
            let y = uv.y / size.y - 0.2 * round_x;
            let row = floor(y);
            let lip = (y - row) * size.y;
            let side = (1.0 - abs(x)) * size.x + 0.03;
            let steep = -x / sqrt(max(1.0 - x * x, 0.12));
            return Cell(max(min(lip * 0.5, side), 0.0), vec2<f32>(0.0), scatter(vec2<f32>(col, row)), vec2<f32>(steep * 0.8, 0.12) * f32(abs(x) < 1.0));
        }
        case 6: {
            let w = 6.2832 * uv / max(size, vec2<f32>(1e-3));
            return Cell(1e3, vec2<f32>(0.0), vec2<f32>(0.5), vec2<f32>(sin(w.x), sin(w.y)) * vec2<f32>(size > vec2<f32>(0.0)));
        }
        default: {
            return Cell(1e3, vec2<f32>(0.0), vec2<f32>(0.5), vec2<f32>(0.0));
        }
    }
}

struct Pattern {
    color: vec3<f32>,
    // how the surface leans across and down
    slope: vec2<f32>,
    glow: f32,
    // of the gloss
    dull: f32,
};

// A material at `uv` studs from a face's top left, on a part of colour `base`. `px`: studs a
// pixel covers.
fn pattern(m: Material, uv: vec2<f32>, px: f32, base: vec3<f32>) -> Pattern {
    let c = cos(m.turn);
    let s = sin(m.turn);
    var q = vec2<f32>(c * uv.x + s * uv.y, c * uv.y - s * uv.x);
    var pushed = vec2<f32>(0.0);
    if (m.warp > 0.0) {
        pushed = m.warp * vec2<f32>(noise(q * m.warp_freq + 3.1).x, noise(q * m.warp_freq + vec2<f32>(17.0, 9.0)).x);
        q += pushed;
    }
    var n = vec3<f32>(0.0);
    if (m.amp != 0.0 || m.relief != 0.0 || m.veins != 0.0 || (m.second_amount > 0.0 && m.second_at > -1.0)) {
        n = layers(q, m.freq, m.ridge, m.gain, px);
    }
    var tone = 1.0 + m.amp * n.x;
    var slope = m.relief * vec2<f32>(c * n.y - s * n.z, s * n.y + c * n.z);
    var g = vec3<f32>(0.0);
    if (m.grain != 0.0 || m.grain_relief != 0.0) {
        let seen = keep(1.0 / m.grain_freq, px);
        if (seen > 0.0) {
            g = noise(uv * m.grain_freq + 41.0) * seen;
        }
    }
    tone += m.grain * g.x;
    slope += m.grain_relief * m.grain_freq * g.yz;
    var color = base * m.tint * max(tone, 0.12);
    if (m.veins > 0.0) {
        let at = n.x * m.veins;
        let d = abs(at - round(at)) / max(length(n.yz) * m.veins, 1e-3);
        let l = line(d, m.vein_width, px);
        color = select(color * (1.0 + m.vein * l), mix(color, vec3<f32>(0.6) + 0.3 * base, m.vein * l), m.vein > 0.0);
    }
    if (m.second_amount > 0.0) {
        let from_n = mix(n.x, g.x, m.second_grain);
        // Where the grain is too fine to see, its average.
        let average = m.second_grain * (1.0 - keep(1.0 / m.grain_freq, px)) * 0.5 * f32(m.second_at < 0.5);
        let most = smoothstep(m.second_at - m.second_soft, m.second_at + m.second_soft, from_n);
        color = mix(color, m.second * max(0.5 + 0.5 * tone, 0.2), m.second_amount * max(most * step(average, 0.0), average));
    }
    var glow = m.glow;
    var dull = 1.0;
    if (m.layout_kind > 0.0) {
        // Stones have crooked joints, here wide and there narrow.
        let stones = m.layout_kind == 3.0;
        let cell = cell_at(m, uv + select(vec2<f32>(0.0), pushed, stones));
        let joint = m.joint * select(1.0, max(1.0 + 1.5 * n.x, 0.3), stones);
        let least = min(m.cell.x, select(m.cell.x, m.cell.y, m.cell.y > 0.0));
        let seen = keep(least * 1.4, px);
        let own = (cell.id.x - 0.5) * 2.0 * seen;
        let warm = (cell.id.y - 0.5) * 2.0 * seen * m.hue;
        color *= (1.0 + m.shade * own) * vec3<f32>(1.0 + warm, 1.0, 1.0 - warm);
        let bars = m.layout_kind == 4.0;
        let edge = (1.0 - smoothstep(0.0, m.bevel, cell.d - joint)) * select(keep(m.bevel * 4.0, px), keep(0.8 * least, px), bars);
        // Bars catch the light.
        color *= 1.0 + 0.7 * edge * f32(bars);
        slope += m.slope * (cell.away * edge * select(1.0, keep(0.5 * least, px), bars) + cell.slope * seen);
        if (m.layout_kind == 5.0) {
            let dark = (1.0 - smoothstep(0.0, 0.1, cell.d)) * seen + 0.25 * (1.0 - seen);
            color = mix(color, m.joint_color * mix(vec3<f32>(1.0), base, m.joint_tint), dark);
        } else if (m.joint > 0.0) {
            let average = min(2.0 * m.joint * (1.0 / m.cell.x + 1.0 / max(m.cell.y, 0.01)), 1.0);
            let j = mix(average, line(cell.d, joint, px), seen);
            color = mix(color, m.joint_color * mix(vec3<f32>(1.0), base, m.joint_tint), j);
            glow *= j;
            dull = 1.0 - j;
        }
    }
    return Pattern(color, slope, glow, dull);
}

// Where a point of a part is on the face it belongs to: studs from the face's top left, and
// which way across and down go on the part's axes. `p` in studs from the part's middle, `n` the
// normal on its axes. `kind`: 0 flat faces, 1 a ball, 2 and 3 a cylinder along X and Y, 4 with
// slopes, 5 the world.
struct Place {
    uv: vec2<f32>,
    right: vec3<f32>,
    down: vec3<f32>,
};

fn place_on(kind: u32, p: vec3<f32>, n: vec3<f32>, size: vec3<f32>) -> Place {
    // At 45 degrees one face wins, not pixel by pixel.
    let a = abs(n) * vec3<f32>(1.0, 1.002, 1.001);
    let half = 0.5 * size;
    if (kind == 4u && n.y > 0.01 && max(a.x, a.z) > 0.01) {
        // A slope, from its top, along it.
        let side = a.x > a.z;
        let flat_n = select(vec3<f32>(0.0, 0.0, sign(n.z)), vec3<f32>(sign(n.x), 0.0, 0.0), side);
        let right = vec3<f32>(flat_n.z, 0.0, -flat_n.x);
        let run = max(dot(n, flat_n), 0.01);
        let down = normalize(vec3<f32>(0.0, -1.0, 0.0) + n * n.y);
        return Place(vec2<f32>(dot(p, right) + dot(half, abs(right)), (half.y - p.y) / run), right, down);
    }
    var normal = vec3<f32>(0.0, sign(n.y), 0.0);
    var right = vec3<f32>(-sign(n.y), 0.0, 0.0);
    var down = vec3<f32>(0.0, 0.0, -1.0);
    if (a.x > a.y && a.x > a.z) {
        normal = vec3<f32>(sign(n.x), 0.0, 0.0);
        right = vec3<f32>(0.0, 0.0, -normal.x);
        down = vec3<f32>(0.0, -1.0, 0.0);
    } else if (a.z > a.y) {
        normal = vec3<f32>(0.0, 0.0, sign(n.z));
        right = vec3<f32>(normal.z, 0.0, 0.0);
        down = vec3<f32>(0.0, -1.0, 0.0);
    }
    if (kind == 5u) {
        return Place(vec2<f32>(dot(p, right), dot(p, down)), right, down);
    }
    var q = p;
    if (kind >= 1u && kind <= 3u) {
        // The cube around a ball, the four sides of a cylinder.
        let bent = select(select(vec3<f32>(1.0, 0.0, 1.0), vec3<f32>(0.0, 1.0, 1.0), kind == 2u), vec3<f32>(1.0), kind == 1u);
        if (dot(bent, abs(normal)) > 0.0) {
            q = mix(p, p * dot(half, abs(normal)) / max(dot(p, normal), 1e-4), bent);
        }
    }
    return Place(vec2<f32>(dot(q, right) + dot(half, abs(right)), dot(q, down) + dot(half, abs(down))), right, down);
}

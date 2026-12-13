//! The light in a scene (design section 4.3). A model has a fixed one, so pictures of models
//! compare. A place or a world folder has its own: `Lighting`'s sun or moon, fill, and a plain
//! sky. Lamps (`PointLight`, `SpotLight`, `SurfaceLight`) are added to either.
//!
//! The numbers are from pictures of Studio 0.750 (spike S11): the sun's direction, how strong it
//! is, the fill, and the curve from light to what is shown.

use glam::{Mat4, Vec3};
use serde::Serialize;

use crate::camera::Camera;
use crate::render::{linear_to_srgb, srgb_to_linear};

/// The light on a scene, as the shader takes it (linear).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Light {
    /// Towards the sun or moon.
    pub dir: Vec3,
    pub sun: Vec3,
    /// What faces away from the sun gets this much more (`ColorShift_Bottom`).
    pub away: Vec3,
    /// Fill on what faces up, sideways and down.
    pub up: Vec3,
    pub side: Vec3,
    pub down: Vec3,
    /// Overhead, at the horizon and under it, as shown. A model has no sky, but metal mirrors
    /// this one.
    pub sky: [Vec3; 3],
    /// Draws the sky, and Studio's curve from light to picture. Not for models.
    pub place: bool,
    pub shadows: bool,
}

/// Where the fixed light comes from: the front left, across from `iso`'s front right, so iso
/// sees lit tops, half-lit fronts, shaded right sides and the shadows they throw.
pub const MODEL_SUN: [f32; 3] = [-0.75, 1.0, -0.5];
const MODEL_UP: Vec3 = Vec3::new(0.34, 0.37, 0.42);
const MODEL_DOWN: Vec3 = Vec3::new(0.17, 0.16, 0.15);

impl Light {
    /// The fixed light of model files.
    pub fn model() -> Light {
        Light {
            dir: Vec3::from(MODEL_SUN).normalize(),
            sun: Vec3::new(0.88, 0.83, 0.74),
            away: Vec3::ZERO,
            up: MODEL_UP,
            side: (MODEL_UP + MODEL_DOWN) * 0.5,
            down: MODEL_DOWN,
            sky: DAY,
            place: false,
            shadows: true,
        }
    }

    /// The sRGB colour an unshadowed face with normal `n` shows: what the shader does, for tests.
    pub fn on(&self, color: [u8; 3], n: Vec3) -> [u8; 3] {
        let n = n.normalize();
        let facing = n.dot(self.dir);
        let fill = self.side.lerp(if n.y > 0.0 { self.up } else { self.down }, n.y.abs());
        let light = fill + if facing > 0.0 { self.sun * facing } else { self.away * -facing };
        let mut k = 0;
        color.map(|c| {
            k += 1;
            let z = srgb_to_linear(c) * light[k - 1];
            linear_to_srgb(if self.place { curve(EXPOSURE * z) } else { z })
        })
    }
}

impl Default for Light {
    fn default() -> Light {
        Light::model()
    }
}

/// Light times colour times this goes into [`curve`].
pub(crate) const EXPOSURE: f32 = 0.77;

/// From light to what Studio shows, both linear.
pub(crate) fn curve(z: f32) -> f32 {
    (z * (2.51 * z + 0.03) / (z * (2.43 * z + 0.59) + 0.14)).clamp(0.0, 1.0)
}

/// The part of `Lighting` gate draws, in its own units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Hours, 0 to 24.
    pub clock: f32,
    /// Degrees.
    pub latitude: f32,
    pub brightness: f32,
    pub ambient: [f32; 3],
    pub outdoor: [f32; 3],
    pub shift_top: [f32; 3],
    pub shift_bottom: [f32; 3],
    /// `EnvironmentDiffuseScale`: how much of the sky lights the fill.
    pub environment: f32,
    pub shadows: bool,
}

impl Default for Settings {
    /// What Studio's Baseplate has, for what a file doesn't say.
    fn default() -> Settings {
        Settings {
            clock: 14.5,
            latitude: 0.0,
            brightness: 3.0,
            ambient: [70.0 / 255.0; 3],
            outdoor: [70.0 / 255.0; 3],
            shift_top: [0.0; 3],
            shift_bottom: [0.0; 3],
            environment: 1.0,
            shadows: true,
        }
    }
}

/// The JSON's `lighting`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LightingReport {
    /// `fixed` for a model, `place` from the file's `Lighting`.
    pub from: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_time: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f32>,
    /// `sun` or `moon`, and the way to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lit_by: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<[f32; 3]>,
    /// The place is so dark that gate adds light, so the picture can be read.
    pub raised: bool,
}

impl LightingReport {
    pub fn fixed() -> LightingReport {
        LightingReport { from: "fixed", clock_time: None, latitude: None, lit_by: None, direction: None, raised: false }
    }
}

/// Hours in `"14:30:00"`.
pub fn hours(time: &str) -> Option<f32> {
    let mut sum = 0.0;
    // At most four pieces: a damaged file's string can be as long as the file.
    let parts: Vec<&str> = time.trim().splitn(4, ':').collect();
    if parts.len() > 3 {
        return None;
    }
    for (p, unit) in parts.iter().zip([1.0, 60.0, 3600.0]) {
        sum += p.trim().parse::<f32>().ok()? / unit;
    }
    sum.is_finite().then(|| sum.rem_euclid(24.0))
}

/// Overhead, horizon and below as S11 saw them in the day (overhead from what metal mirrors).
const DAY: [Vec3; 3] = [Vec3::new(0.058, 0.168, 0.40), Vec3::new(0.63, 0.66, 0.67), Vec3::new(0.136, 0.141, 0.138)];
/// At 6 and at 18 o'clock.
const DAWN: [Vec3; 3] = [Vec3::new(0.030, 0.016, 0.034), Vec3::new(0.030, 0.0137, 0.028), Vec3::new(0.004, 0.002, 0.004)];
const DUSK: [Vec3; 3] = [Vec3::new(0.050, 0.032, 0.022), Vec3::new(0.085, 0.040, 0.0103), Vec3::new(0.008, 0.004, 0.002)];
/// Lighter than Studio's, which is all but black: things in front of it have to show.
const NIGHT: [Vec3; 3] = [Vec3::new(0.0045, 0.006, 0.012), Vec3::new(0.013, 0.017, 0.029), Vec3::new(0.006, 0.007, 0.009)];

/// The day sky's part of the fill at `EnvironmentDiffuseScale` 1: up, sideways, down. Down
/// wasn't measured.
const SKY_FILL: [Vec3; 3] = [Vec3::new(0.073, 0.227, 0.669), Vec3::new(0.251, 0.353, 0.527), Vec3::new(0.15, 0.17, 0.2)];
/// How much of it is left at dawn and dusk, and at night.
const SKY_LEFT: [f32; 2] = [0.02, 0.013];

/// The sun at `Brightness` 1, high up; the share of it at the horizon; and the moon's.
const SUN: f32 = 0.47;
const LOW_SUN: f32 = 0.19;
const MOON: f32 = 0.2;

/// The least light on what faces up, a little under a Baseplate's night: what a place lacks of it
/// is added to the fill, and half as much again, as sides get little moonlight.
const READABLE: f32 = 0.19;

/// The light of a place.
pub fn of_place(s: &Settings) -> (Light, LightingReport) {
    let d = Settings::default();
    let ok = |x: f32, lo: f32, hi: f32, or: f32| if x.is_finite() { x.clamp(lo, hi) } else { or };
    let clock = if s.clock.is_finite() { s.clock.rem_euclid(24.0) } else { d.clock };
    let latitude = ok(s.latitude, -360.0, 360.0, d.latitude);
    let brightness = ok(s.brightness, 0.0, 100.0, d.brightness);
    let environment = ok(s.environment, 0.0, 1.0, d.environment);
    let color = |c: [f32; 3]| Vec3::from(c.map(|c| if c.is_finite() { linear(c.clamp(0.0, 4.0)) } else { 0.0 }));

    // Across the sky from +X at 6 to -X at 18, leaning to +Z by the latitude past the tropic.
    let (hour, lean) = (((clock - 6.0) / 12.0 * std::f32::consts::PI), (latitude - 23.5).to_radians());
    let to_sun = Vec3::new(hour.cos() * lean.cos(), hour.sin() * lean.cos(), lean.sin()).normalize();
    let height = to_sun.y;
    let (day, night) = (smooth(0.0, 0.3, height), smooth(0.0, 0.2, -height));
    let by_sun = height > -1e-4;
    let dir = if by_sun { to_sun } else { Vec3::new(-to_sun.x, -to_sun.y, to_sun.z) };
    let strength = if by_sun { LOW_SUN + (1.0 - LOW_SUN) * day } else { LOW_SUN + (MOON - LOW_SUN) * night };
    let sun = Vec3::splat(SUN * brightness * strength);

    let edge = if clock < 12.0 { DAWN } else { DUSK };
    let sky: [Vec3; 3] = std::array::from_fn(|k| if by_sun { edge[k].lerp(DAY[k], day) } else { edge[k].lerp(NIGHT[k], night) });
    let left = if by_sun { SKY_LEFT[0] + (1.0 - SKY_LEFT[0]) * day } else { SKY_LEFT[0] + (SKY_LEFT[1] - SKY_LEFT[0]) * night };
    let ambient = color(s.ambient).max(color(s.outdoor));
    let mut fill = SKY_FILL.map(|f| ambient + f * left * environment);

    let bright = |v: Vec3| v.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let lacking = READABLE - bright(fill[0]) - 0.5 * bright(sun);
    let raised = lacking > 0.005;
    if raised {
        fill = fill.map(|f| f + 1.5 * lacking);
    }
    let light = Light {
        dir,
        // How strong a ColorShift is wasn't measured: here as strong as the sun itself.
        sun: sun + color(s.shift_top) * sun.x,
        away: color(s.shift_bottom) * sun.x,
        up: fill[0],
        side: fill[1],
        down: fill[2],
        sky,
        place: true,
        shadows: s.shadows,
    };
    let report = LightingReport {
        from: "place",
        clock_time: Some(clock),
        latitude: Some(latitude),
        lit_by: Some(if by_sun { "sun" } else { "moon" }),
        direction: Some(dir.to_array()),
        raised,
    };
    (light, report)
}

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// An sRGB number, 0 to 1 and over, to linear.
pub(crate) fn linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c.max(0.0) / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// How many lamps light one picture.
pub const LAMPS_MOST: usize = 64;

/// A lamp in world studs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lamp {
    pub at: Vec3,
    pub range: f32,
    /// Linear, times `Brightness`.
    pub color: Vec3,
    /// None for a `PointLight`.
    pub cone: Option<Cone>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cone {
    pub dir: Vec3,
    /// The whole cone, in degrees.
    pub angle: f32,
    /// The face a `SurfaceLight` shines from: from its middle to two of its sides.
    pub face: [Vec3; 2],
}

/// The shader's `Lamp`.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct LampRaw([[f32; 4]; 5]);

impl Lamp {
    /// None for one that gives no light. Damaged numbers are held to what Studio allows.
    pub fn new(at: Vec3, range: f32, brightness: f32, color: [f32; 3], cone: Option<Cone>) -> Option<Lamp> {
        let number = |x: f32, most: f32| if x.is_finite() { x.clamp(0.0, most) } else { 0.0 };
        let color = Vec3::from(color.map(|c| linear(number(c, 4.0)))) * number(brightness, 100.0);
        let range = number(range, 120.0);
        let fine = |c: &Cone| c.dir.is_finite() && c.angle.is_finite() && c.face.iter().all(|f| f.is_finite());
        let lit = at.is_finite() && range > 0.0 && color != Vec3::ZERO && cone.as_ref().is_none_or(fine);
        lit.then_some(Lamp { at, range, color, cone })
    }

    fn reach(&self) -> f32 {
        self.range + self.cone.map_or(0.0, |c| c.face[0].length() + c.face[1].length())
    }

    pub(crate) fn raw(&self) -> LampRaw {
        let c = self.cone.unwrap_or(Cone { dir: Vec3::ZERO, angle: 0.0, face: [Vec3::ZERO; 2] });
        let half = (c.angle.clamp(1.0, 179.0) * 0.5).to_radians().tan();
        LampRaw([
            self.at.extend(self.range).to_array(),
            self.color.extend(self.reach()).to_array(),
            c.dir.extend(if self.cone.is_some() { half } else { 0.0 }).to_array(),
            c.face[0].extend(0.0).to_array(),
            c.face[1].extend(0.0).to_array(),
        ])
    }
}

/// The lamps that light a picture: those whose light can be in it, and of those the ones that
/// matter most from here (near, strong or wide), at most [`LAMPS_MOST`].
pub fn chosen(lamps: &[Lamp], camera: &Camera, view_proj: &Mat4) -> Vec<Lamp> {
    let m = view_proj.transpose();
    // The four sides of the picture, facing in, and the camera's own plane.
    let sides = [m.w_axis + m.x_axis, m.w_axis - m.x_axis, m.w_axis + m.y_axis, m.w_axis - m.y_axis, m.w_axis];
    let seen = |l: &&Lamp| sides.iter().all(|p| p.truncate().dot(l.at) + p.w > -l.reach() * p.truncate().length());
    let matters = |l: &Lamp| {
        let r = l.reach();
        l.color.max_element().min(4.0) * r * r / (l.at.distance_squared(camera.pos) + r * r)
    };
    let mut list: Vec<(f32, &Lamp)> = lamps.iter().filter(seen).map(|l| (matters(l), l)).collect();
    if list.len() > LAMPS_MOST {
        // Picked for every frame of the window: no sort of them all.
        list.select_nth_unstable_by(LAMPS_MOST - 1, |a, b| b.0.total_cmp(&a.0));
        list.truncate(LAMPS_MOST);
    }
    list.into_iter().map(|(_, l)| *l).collect()
}

/// The JSON's `lights`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LampReport {
    /// Lamps that shine in the scene.
    pub count: usize,
    /// How many light one picture at most: the nearest and strongest whose light is in it.
    pub at_once: usize,
    /// How many more there are than that.
    pub over: usize,
    /// They shine through walls.
    pub shadows: bool,
}

impl LampReport {
    pub fn of(count: usize) -> LampReport {
        LampReport { count, at_once: LAMPS_MOST, over: count.saturating_sub(LAMPS_MOST), shadows: false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GREY: [u8; 3] = [163, 162, 165];

    /// S11's place: Brightness 3, both ambients 70, the sky's fill whole.
    fn at(clock: f32, latitude: f32) -> Settings {
        Settings { clock, latitude, ..Default::default() }
    }

    fn near(got: [u8; 3], want: [u8; 3], by: u8, what: &str) {
        assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= by), "{what}: {got:?}, in Studio {want:?}");
    }

    /// Against the colours S11 read off Studio's pictures (data/sun_samples.json).
    #[test]
    fn lighting_is_as_bright_as_studios() {
        let (up, front, right) = (Vec3::Y, Vec3::NEG_Z, Vec3::X);
        // Tops are a little brighter in Studio: plastic's own shine, which gate leaves out.
        for (clock, latitude, n, want, by) in [
            (14.0, 0.0, up, [188, 195, 213], 4),
            (14.0, 0.0, front, [165, 172, 188], 6),
            (14.0, 0.0, right, [91, 109, 137], 4),
            (12.0, 0.0, up, [197, 203, 219], 7),
            (9.0, 0.0, right, [184, 189, 200], 5),
            (14.0, 41.0, up, [192, 199, 215], 6),
            (14.0, 41.0, front, [93, 112, 142], 6),
            // Low sun and moon are rougher.
            (6.0, 0.0, right, [92, 90, 95], 12),
            (0.0, 0.0, up, [96, 95, 101], 6),
            (0.0, 0.0, front, [62, 62, 64], 6),
        ] {
            let (light, report) = of_place(&at(clock, latitude));
            assert!(!report.raised);
            near(light.on(GREY, n), want, by, &format!("{clock}h at {latitude} towards {n}"));
        }
        // The larger of the two ambients, channel by channel, through the curve.
        let s = Settings { brightness: 0.0, environment: 0.0, ambient: [0.5, 0.5, 0.0], outdoor: [0.5, 70.0 / 255.0, 0.5], ..at(14.0, 0.0) };
        near(of_place(&s).0.on([255; 3], up), [131; 3], 4, "both ambients");
        near(of_place(&s).0.on([128; 3], right), [47; 3], 3, "grey");
    }

    #[test]
    fn lighting_night_can_be_read_and_says_so() {
        let black = Settings { ambient: [0.0; 3], outdoor: [0.0; 3], brightness: 0.0, environment: 0.0, ..at(0.0, 0.0) };
        let (light, report) = of_place(&black);
        assert!(report.raised && report.lit_by == Some("moon"));
        for n in [Vec3::Y, Vec3::X, Vec3::NEG_Y] {
            let [r, ..] = light.on(GREY, n);
            assert!((50..90).contains(&r), "{n}: {r}");
        }
        assert!(!of_place(&at(14.0, 0.0)).1.raised);
        // Broad daylight without a sun or a sky is as dark.
        assert!(of_place(&Settings { clock: 14.0, ..black }).1.raised);
    }

    #[test]
    fn lighting_takes_damaged_numbers() {
        for x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1e30, 1e30] {
            let s = Settings { clock: x, latitude: x, brightness: x, ambient: [x; 3], outdoor: [x; 3], shift_top: [x; 3], shift_bottom: [x; 3], environment: x, shadows: true };
            let (l, _) = of_place(&s);
            for v in [l.dir, l.sun, l.away, l.up, l.side, l.down, l.sky[0], l.sky[1], l.sky[2]] {
                assert!(v.is_finite(), "{x}: {l:?}");
            }
            assert!((l.dir.length() - 1.0).abs() < 1e-3 && l.dir.y > -0.01);
            let cone = Some(Cone { dir: Vec3::Y, angle: x, face: [Vec3::ZERO; 2] });
            if let Some(lamp) = Lamp::new(Vec3::ZERO, x, x, [x; 3], cone) {
                assert!(lamp.raw().0.iter().flatten().all(|n| n.is_finite()), "{x}");
            }
        }
        assert_eq!(hours("14:30:00"), Some(14.5));
        assert_eq!(hours("-1:00:00").map(|h| h.round()), Some(23.0));
        assert_eq!(hours("25"), Some(1.0));
        for bad in ["", "noon", "1:2:3:4", "nan", "inf:0"] {
            assert_eq!(hours(bad), None, "{bad}");
        }
        // A string as long as a damaged file: refused without a piece for every colon.
        assert_eq!(hours(&":".repeat(1 << 20)), None);
    }

    #[test]
    fn lighting_lamps_in_sight_and_the_ones_that_matter() {
        let lamp = |x: f32, z: f32, range: f32| Lamp::new(Vec3::new(x, 0., z), range, 1.0, [1.0; 3], None).unwrap();
        let cam = Camera::looking(Vec3::ZERO, Vec3::Z, 60.0);
        let vp = cam.view_proj(1.0, None);
        let pick = |l: &[Lamp]| chosen(l, &cam, &vp).iter().map(|l| l.at.z).collect::<Vec<_>>();
        assert_eq!(pick(&[lamp(0., -30., 10.), lamp(0., -8., 10.), lamp(100., 20., 10.), lamp(0., 20., 10.)]), [-8., 20.], "behind, beside");
        let row: Vec<Lamp> = (1..=100).map(|k| lamp(0., k as f32 * 10., if k == 100 { 110. } else { 8. })).collect();
        let got = pick(&row);
        assert_eq!(got.len(), LAMPS_MOST);
        assert!(got.contains(&10.) && got.contains(&1000.) && !got.contains(&900.), "near ones and a wide far one");
        assert!(Lamp::new(Vec3::ZERO, 8.0, 0.0, [1.0; 3], None).is_none() && Lamp::new(Vec3::NAN, 8.0, 1.0, [1.0; 3], None).is_none());
        assert_eq!(LampReport::of(70), LampReport { count: 70, at_once: 64, over: 6, shadows: false });
    }
}

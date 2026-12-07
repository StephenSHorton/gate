//! Cameras (design section 1, `--camera`): named views framed to bounds, explicit
//! `pos=..;look=..;fov=..`, and the window's orbit math. Pure functions, no GPU.
//!
//! Roblox axes: Y up, an instance's front face is -Z (its `LookVector`). `front` puts the
//! camera on the -Z side looking toward +Z, so world +X is on the left of the picture (the
//! model's right side, seen from its front). `left` looks at the model's left side (-X), from
//! -X. `iso` is yaw 45 degrees from `front` toward +X and pitch -30 degrees: the camera sits
//! front-right-above (+X, +Y, -Z) and sees the front, top and right faces. `top` and `bottom`
//! keep +Z (the back) at the top of the picture.

use glam::{Mat4, Vec3};
use serde::Serialize;

use crate::scene::Bounds;

/// Vertical field of view in degrees when none is given (Studio's default).
pub const DEFAULT_FOV: f32 = 70.0;
/// Room left around the framed bounds: 1.0 = touching the edges.
pub const MARGIN: f32 = 1.1;

/// A camera in world studs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub pos: Vec3,
    pub look: Vec3,
    pub up: Vec3,
    /// Vertical field of view, degrees.
    pub fov: f32,
}

/// What the JSON gives back, so an agent can nudge it and pass it as `--camera`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct CameraJson {
    pub pos: [f32; 3],
    pub look: [f32; 3],
    pub fov: f32,
}

impl Camera {
    /// A camera from `pos` toward `look`, Y up (Z when looking straight up or down).
    pub fn looking(pos: Vec3, look: Vec3, fov: f32) -> Camera {
        let f = (look - pos).normalize_or_zero();
        let up = if f.cross(Vec3::Y).length_squared() < 1e-6 { Vec3::Z } else { Vec3::Y };
        Camera { pos, look, up, fov }
    }

    pub fn json(&self) -> CameraJson {
        CameraJson { pos: self.pos.to_array(), look: self.look.to_array(), fov: self.fov }
    }

    /// `pos=x,y,z;look=x,y,z;fov=f` as `--camera` takes it.
    pub fn to_arg(&self) -> String {
        let v = |p: Vec3| format!("{},{},{}", p.x, p.y, p.z);
        format!("pos={};look={};fov={}", v(self.pos), v(self.look), self.fov)
    }

    pub fn forward(&self) -> Vec3 {
        (self.look - self.pos).normalize_or(Vec3::Z)
    }

    pub fn view(&self) -> Mat4 {
        glam::camera::rh::view::look_at_mat4(self.pos, self.look, self.up)
    }

    /// Perspective with reversed depth, 1 at `near` to 0 at `far`: a float depth buffer then
    /// stays exact far away even with `near` very close (flying inside a big model).
    pub fn projection(&self, aspect: f32, near: f32, far: f32) -> Mat4 {
        glam::camera::rh::proj::directx::perspective(self.fov.to_radians(), aspect, far, near)
    }

    /// Near and far planes that hold `bounds` (or a default range without bounds).
    pub fn clip_planes(&self, bounds: Option<&Bounds>) -> (f32, f32) {
        let f = self.forward();
        let Some(b) = bounds else { return (0.1, 10_000.0) };
        let depths: Vec<f32> = b.corners().iter().map(|c| (*c - self.pos).dot(f)).collect();
        let far = depths.iter().cloned().fold(f32::MIN, f32::max).max(1.0) * 1.05 + 1.0;
        let nearest = depths.iter().cloned().fold(f32::MAX, f32::min);
        let near = (nearest * 0.9).max(far * 1e-5).max(0.01);
        (near, far)
    }

    /// Projection * view for an image of this aspect, clipped to `bounds`.
    pub fn view_proj(&self, aspect: f32, bounds: Option<&Bounds>) -> Mat4 {
        let (n, f) = self.clip_planes(bounds);
        self.projection(aspect, n, f) * self.view()
    }
}

/// The named views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum View {
    Iso,
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
}

impl View {
    pub const ALL: [View; 7] = [View::Iso, View::Front, View::Back, View::Left, View::Right, View::Top, View::Bottom];

    pub fn name(self) -> &'static str {
        match self {
            View::Iso => "iso",
            View::Front => "front",
            View::Back => "back",
            View::Left => "left",
            View::Right => "right",
            View::Top => "top",
            View::Bottom => "bottom",
        }
    }

    /// `fit` is `iso`.
    pub fn parse(s: &str) -> Option<View> {
        let s = s.trim().to_ascii_lowercase();
        if s == "fit" {
            return Some(View::Iso);
        }
        View::ALL.into_iter().find(|v| v.name() == s)
    }

    /// Unit vector from the target toward the camera.
    pub fn direction(self) -> Vec3 {
        match self {
            View::Iso => orbit_direction(45f32.to_radians(), -30f32.to_radians()),
            View::Front => -Vec3::Z,
            View::Back => Vec3::Z,
            View::Left => -Vec3::X,
            View::Right => Vec3::X,
            View::Top => Vec3::Y,
            View::Bottom => -Vec3::Y,
        }
    }

    pub fn up(self) -> Vec3 {
        match self {
            View::Top | View::Bottom => Vec3::Z,
            _ => Vec3::Y,
        }
    }
}

/// `--camera`: a named view (framed later) or an explicit camera.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CameraSpec {
    View(View),
    Explicit(Camera),
}

/// Parses `--camera`: `fit`, a view name, or `pos=x,y,z;look=x,y,z[;fov=70]`.
pub fn parse_camera(s: &str) -> Result<CameraSpec, String> {
    if let Some(v) = View::parse(s) {
        return Ok(CameraSpec::View(v));
    }
    let usage = "use fit, iso, front, back, left, right, top, bottom, or pos=x,y,z;look=x,y,z[;fov=70] (studs, world space)";
    if !s.contains('=') {
        return Err(format!("unknown camera {s:?}: {usage}"));
    }
    let (mut pos, mut look, mut fov) = (None, None, DEFAULT_FOV);
    for part in s.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').ok_or_else(|| format!("camera part {part:?} has no '=': {usage}"))?;
        let vec = |v: &str| -> Result<Vec3, String> {
            let n: Vec<f32> = v.split(',').map(|x| x.trim().parse::<f32>()).collect::<Result<_, _>>().map_err(|_| format!("camera {k}={v}: not numbers; {usage}"))?;
            match n[..] {
                [x, y, z] if x.is_finite() && y.is_finite() && z.is_finite() => Ok(Vec3::new(x, y, z)),
                _ => Err(format!("camera {k}={v}: needs three numbers x,y,z")),
            }
        };
        match k.trim() {
            "pos" => pos = Some(vec(v)?),
            "look" => look = Some(vec(v)?),
            "fov" => {
                fov = v.trim().parse::<f32>().map_err(|_| format!("camera fov={v}: not a number"))?;
                if !(1.0..=170.0).contains(&fov) {
                    return Err(format!("camera fov={v}: give degrees between 1 and 170"));
                }
            }
            other => return Err(format!("unknown camera part {other:?}: {usage}")),
        }
    }
    let (Some(pos), Some(look)) = (pos, look) else { return Err(format!("camera needs both pos and look: {usage}")) };
    if (look - pos).length() < 1e-4 {
        return Err("camera pos and look are the same point; move one".into());
    }
    Ok(CameraSpec::Explicit(Camera::looking(pos, look, fov)))
}

/// The camera for a spec: named views framed to `bounds` (a 4-stud box at the origin when
/// nothing is drawn), explicit cameras as given.
pub fn resolve(spec: CameraSpec, bounds: Option<&Bounds>, aspect: f32) -> Camera {
    match spec {
        CameraSpec::View(v) => frame(v, bounds, aspect, DEFAULT_FOV),
        CameraSpec::Explicit(c) => c,
    }
}

fn fallback_bounds() -> Bounds {
    Bounds { min: [-2.0; 3], max: [2.0; 3], size: [4.0; 3] }
}

/// Frames `bounds` from a named view (shots): every corner of the box inside the picture
/// with [`MARGIN`], at vertical fov `fov` (degrees) and `aspect` = width / height, as tight
/// as perspective allows: the camera also slides sideways and up/down so the box's
/// projection is centred in the picture (the box's centre is not, under perspective).
pub fn frame(view: View, bounds: Option<&Bounds>, aspect: f32, fov: f32) -> Camera {
    let fb = fallback_bounds();
    let b = bounds.unwrap_or(&fb);
    frame_dir(view.direction(), view.up(), b, aspect, fov, Fit::Tight)
}

/// As [`frame`], but looking at the box's centre (the window: it orbits around `look`).
pub fn frame_centred(view: View, bounds: Option<&Bounds>, aspect: f32, fov: f32) -> Camera {
    let fb = fallback_bounds();
    let b = bounds.unwrap_or(&fb);
    frame_dir(view.direction(), view.up(), b, aspect, fov, Fit::Centred)
}

/// How [`frame_dir`] places the camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// `look` is the box's centre; the distance fits the farthest-out corner.
    Centred,
    /// The camera slides in its own plane so the corners' projection is centred, then the
    /// distance fits it exactly on the tighter axis.
    Tight,
}

/// As [`frame`] for any direction (target -> camera).
pub fn frame_dir(dir: Vec3, up: Vec3, b: &Bounds, aspect: f32, fov: f32, fit: Fit) -> Camera {
    let dir = dir.normalize();
    let center = b.center();
    let fwd = -dir;
    let right = fwd.cross(up).normalize();
    let cam_up = right.cross(fwd);
    let tan_v = (fov.to_radians() * 0.5).tan() / MARGIN;
    let tan_h = tan_v * aspect.max(1e-3);
    let corners = b.corners().map(|c| {
        let p = c - center;
        (p.dot(right), p.dot(cam_up), p.dot(dir))
    });
    let (mut a, mut v, mut dist) = (0.0f32, 0.0f32, 0.0f32);
    match fit {
        Fit::Centred => {
            for (x, y, z) in corners {
                dist = dist.max(z + x.abs() / tan_h).max(z + y.abs() / tan_v);
            }
        }
        Fit::Tight => {
            // A corner (x, y, z) is inside when |x - a| <= tan_h * (dist - z) (and so for y):
            // x + tan_h z <= a + tan_h dist and x - tan_h z >= a - tan_h dist. The tightest
            // camera puts a midway between the extremes and dist at their half-spread.
            let spread = |t: f32, k: fn(&(f32, f32, f32)) -> f32| {
                let hi = corners.iter().map(|c| k(c) + t * c.2).fold(f32::MIN, f32::max);
                let lo = corners.iter().map(|c| k(c) - t * c.2).fold(f32::MAX, f32::min);
                ((hi + lo) * 0.5, (hi - lo) * 0.5 / t)
            };
            let (ah, dh) = spread(tan_h, |c| c.0);
            let (av, dv) = spread(tan_v, |c| c.1);
            dist = dh.max(dv);
            // On the looser axis dist is more than its own fit, so its midpoint above no
            // longer centres it: find the offset whose projection is symmetric (the sum of
            // the extreme projections falls as the offset grows, so bisect).
            let centre = |k: fn(&(f32, f32, f32)) -> f32, guess: f32| {
                let lo_hi = corners.iter().map(k).fold((f32::MAX, f32::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
                let sum = |o: f32| {
                    let ps = corners.iter().map(|c| (k(c) - o) / (dist - c.2));
                    let (lo, hi) = ps.fold((f32::MAX, f32::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
                    lo + hi
                };
                let (mut lo, mut hi) = lo_hi;
                if !(sum(lo) >= 0.0 && sum(hi) <= 0.0) {
                    return guess;
                }
                for _ in 0..60 {
                    let mid = (lo + hi) * 0.5;
                    if sum(mid) > 0.0 { lo = mid } else { hi = mid }
                }
                (lo + hi) * 0.5
            };
            a = if dh >= dv { ah } else { centre(|c| c.0, ah) };
            v = if dv >= dh { av } else { centre(|c| c.1, av) };
        }
    }
    let radius = Vec3::from(b.size).length() * 0.5;
    let nearest = corners.iter().map(|c| c.2).fold(f32::MIN, f32::max);
    // In front of every corner (the near plane is 0.9 of the nearest depth).
    let dist = dist.max(nearest + radius * 0.01).max(radius * 0.05).max(0.5);
    let look = center + right * a + cam_up * v;
    Camera { pos: look + dir * dist, look, up, fov }
}

/// Unit vector from target to camera for a yaw (radians, 0 = front, toward +X positive) and
/// pitch (radians, negative = camera above, looking down).
pub fn orbit_direction(yaw: f32, pitch: f32) -> Vec3 {
    let c = pitch.cos();
    Vec3::new(yaw.sin() * c, -pitch.sin(), -yaw.cos() * c)
}

/// The window's orbit camera: around `target` at `distance`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Orbit {
    pub target: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub fov: f32,
}

/// Pitch stays short of straight up/down so the up vector stays defined.
pub const PITCH_LIMIT: f32 = 89.0 * std::f32::consts::PI / 180.0;

impl Orbit {
    /// The orbit that reproduces `cam` (yaw/pitch from its direction).
    pub fn from_camera(cam: &Camera) -> Orbit {
        let d = cam.pos - cam.look;
        let distance = d.length().max(1e-3);
        let n = d / distance;
        let pitch = (-n.y).clamp(-1.0, 1.0).asin().clamp(-PITCH_LIMIT, PITCH_LIMIT);
        let yaw = n.x.atan2(-n.z);
        Orbit { target: cam.look, yaw, pitch, distance, fov: cam.fov }
    }

    pub fn camera(&self) -> Camera {
        let dir = orbit_direction(self.yaw, self.pitch);
        Camera { pos: self.target + dir * self.distance, look: self.target, up: Vec3::Y, fov: self.fov }
    }

    /// Mouse drag in radians (dx turns around Y, dy tilts).
    pub fn rotate(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw = (self.yaw + dyaw).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + dpitch).clamp(-PITCH_LIMIT, PITCH_LIMIT);
    }

    /// Wheel: `factor` < 1 moves closer.
    pub fn zoom(&mut self, factor: f32) {
        self.distance = (self.distance * factor).clamp(0.05, 1.0e6);
    }

    /// Looks around from where the camera is (Studio's right drag); angles as [`Orbit::rotate`].
    pub fn look(&mut self, dyaw: f32, dpitch: f32) {
        let pos = self.camera().pos;
        self.rotate(dyaw, dpitch);
        self.target = pos - orbit_direction(self.yaw, self.pitch) * self.distance;
    }

    /// The camera's right, up and forward.
    pub fn axes(&self) -> (Vec3, Vec3, Vec3) {
        let fwd = -orbit_direction(self.yaw, self.pitch);
        let right = fwd.cross(Vec3::Y).normalize_or(Vec3::X);
        (right, right.cross(fwd), fwd)
    }

    /// Flies by `v` studs: x right, y up, z forward.
    pub fn fly(&mut self, v: Vec3) {
        let (r, u, f) = self.axes();
        self.target += r * v.x + u * v.y + f * v.z;
    }

    /// The world direction through a point of the picture (-1..1, y up).
    pub fn ray(&self, ndc: (f32, f32), aspect: f32) -> Vec3 {
        let (r, u, f) = self.axes();
        let t = (self.fov.to_radians() * 0.5).tan();
        (f + r * (ndc.0 * t * aspect) + u * (ndc.1 * t)).normalize()
    }

    /// Moves the pivot along the view to `distance`; the picture doesn't change.
    pub fn pivot_at(&mut self, distance: f32) {
        let cam = self.camera();
        self.distance = distance.clamp(0.05, 1.0e6);
        self.target = cam.pos + cam.forward() * self.distance;
    }

    /// Turns to a named view, around the same target.
    pub fn face(&mut self, view: View) {
        (self.yaw, self.pitch) = match view {
            View::Top => (0.0, -PITCH_LIMIT),
            View::Bottom => (std::f32::consts::PI, PITCH_LIMIT),
            v => {
                let d = v.direction();
                (d.x.atan2(-d.z), (-d.y).asin())
            }
        };
    }

    /// Moves the target in the view plane; `dx`, `dy` in fractions of the view height.
    pub fn pan(&mut self, dx: f32, dy: f32) {
        let (right, up, _) = self.axes();
        let h = 2.0 * self.distance * (self.fov.to_radians() * 0.5).tan();
        self.target += (right * -dx + up * dy) * h;
    }

    /// Frame-all / `F`: look at `bounds` from the current direction.
    pub fn frame(&mut self, bounds: &Bounds, aspect: f32) {
        let cam = frame_dir(orbit_direction(self.yaw, self.pitch), Vec3::Y, bounds, aspect, self.fov, Fit::Centred);
        self.target = cam.look;
        self.distance = (cam.pos - cam.look).length();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(min: [f32; 3], max: [f32; 3]) -> Bounds {
        Bounds::from_points([Vec3::from(min), Vec3::from(max)]).unwrap()
    }

    fn ndc(cam: &Camera, aspect: f32, b: &Bounds, p: Vec3) -> Vec3 {
        cam.view_proj(aspect, Some(b)).project_point3(p)
    }

    #[test]
    fn camera_named_views_axes_and_mirror() {
        let b = bounds([-1., -1., -1.], [1., 1., 1.]);
        let front = frame(View::Front, Some(&b), 1.0, 70.0);
        assert!(front.pos.z < 0.0 && front.pos.x.abs() < 1e-5 && front.pos.y.abs() < 1e-5, "{:?}", front.pos);
        // Seen from the front, world +X is on the left of the picture; +Y up.
        assert!(ndc(&front, 1.0, &b, Vec3::X).x < 0.0);
        assert!(ndc(&front, 1.0, &b, Vec3::Y).y > 0.0);
        let back = frame(View::Back, Some(&b), 1.0, 70.0);
        assert!(back.pos.z > 0.0 && ndc(&back, 1.0, &b, Vec3::X).x > 0.0);
        assert!(frame(View::Left, Some(&b), 1.0, 70.0).pos.x < 0.0);
        assert!(frame(View::Right, Some(&b), 1.0, 70.0).pos.x > 0.0);
        let top = frame(View::Top, Some(&b), 1.0, 70.0);
        assert!(top.pos.y > 0.0);
        // Top keeps the back (+Z) at the top of the picture, front at the bottom.
        assert!(ndc(&top, 1.0, &b, Vec3::Z).y > 0.0);
        let bottom = frame(View::Bottom, Some(&b), 1.0, 70.0);
        assert!(bottom.pos.y < 0.0 && ndc(&bottom, 1.0, &b, Vec3::Z).y > 0.0);
        let iso = frame(View::Iso, Some(&b), 1.0, 70.0);
        assert!(iso.pos.x > 0.0 && iso.pos.y > 0.0 && iso.pos.z < 0.0, "{:?}", iso.pos);
        let d = (iso.pos - iso.look).normalize();
        assert!((d.y - 0.5).abs() < 1e-4, "pitch -30 => sin 0.5 up: {d}");
        assert!((d.x + d.z).abs() < 1e-4, "yaw 45: {d}");
        assert_eq!(View::parse("FIT"), Some(View::Iso));
        assert_eq!(View::parse("sideways"), None);
    }

    #[test]
    fn camera_framing_fits_bounds_with_margin() {
        // A flat, wide, off-centre box, framed at two aspects: every corner inside the
        // picture, and the tightest edge close to the margin (not lost in empty space).
        let b = bounds([10., 0., -3.], [50., 2., 5.]);
        for view in View::ALL {
            for aspect in [1.0f32, 16.0 / 9.0, 0.5] {
                let cam = frame(view, Some(&b), aspect, 70.0);
                let mut worst: f32 = 0.0;
                for c in b.corners() {
                    let p = ndc(&cam, aspect, &b, c);
                    assert!(p.x.abs() <= 1.0 && p.y.abs() <= 1.0 && (0.0..=1.0).contains(&p.z), "{view:?} {aspect} corner {c} -> {p}");
                    worst = worst.max(p.x.abs()).max(p.y.abs());
                }
                // Tight: the picture's margin is reached on one axis, and the projection is
                // centred on both.
                assert!(worst > 0.99 / MARGIN, "{view:?} {aspect}: framed loosely ({worst})");
                let ps: Vec<Vec3> = b.corners().iter().map(|c| ndc(&cam, aspect, &b, *c)).collect();
                for k in [0usize, 1] {
                    let hi = ps.iter().map(|p| p[k]).fold(f32::MIN, f32::max);
                    let lo = ps.iter().map(|p| p[k]).fold(f32::MAX, f32::min);
                    assert!((hi + lo).abs() < 1e-3, "{view:?} {aspect}: axis {k} not centred ({lo}..{hi})");
                }
                let centred = frame_centred(view, Some(&b), aspect, 70.0);
                assert!(centred.look.distance(b.center()) < 1e-4);
                assert!(centred.pos.distance(centred.look) >= cam.pos.distance(cam.look) - 1e-3, "{view:?} {aspect}: tight is never farther");
            }
        }
        // Nothing drawn: still a finite camera.
        let c = resolve(CameraSpec::View(View::Iso), None, 1.0);
        assert!(c.pos.is_finite() && c.pos != c.look);
    }

    #[test]
    fn camera_explicit_parse() {
        let CameraSpec::Explicit(c) = parse_camera("pos=1,2,3; look=0,0,0").unwrap() else { panic!() };
        assert_eq!((c.pos, c.look, c.fov), (Vec3::new(1., 2., 3.), Vec3::ZERO, 70.0));
        let CameraSpec::Explicit(c) = parse_camera("look=0,0,0;pos=0,10,0;fov=40").unwrap() else { panic!() };
        assert_eq!((c.fov, c.up), (40.0, Vec3::Z), "straight down gets a Z up");
        assert_eq!(parse_camera("top").unwrap(), CameraSpec::View(View::Top));
        for bad in ["pos=1,2;look=0,0,0", "pos=1,2,3", "pos=a,b,c;look=0,0,0", "pos=1,1,1;look=1,1,1", "pos=1,2,3;look=0,0,0;fov=0", "sideways", "pos=1,2,3;look=0,0,0;zoom=2"] {
            assert!(parse_camera(bad).is_err(), "{bad}");
        }
        // The JSON's camera parses back to itself.
        let again = parse_camera(&c.to_arg()).unwrap();
        assert_eq!(again, CameraSpec::Explicit(c));
    }

    #[test]
    fn camera_orbit_round_trip_and_limits() {
        let b = bounds([-1., -1., -1.], [1., 1., 1.]);
        let iso = frame(View::Iso, Some(&b), 1.0, 70.0);
        let mut o = Orbit::from_camera(&iso);
        let back = o.camera();
        assert!(back.pos.distance(iso.pos) < 1e-3, "{} vs {}", back.pos, iso.pos);
        o.rotate(0.0, -10.0);
        assert_eq!(o.pitch, -PITCH_LIMIT);
        assert!(o.camera().pos.is_finite());
        let d0 = o.distance;
        o.zoom(0.5);
        assert!((o.distance - d0 * 0.5).abs() < 1e-4);
        let t0 = o.target;
        o.pan(0.1, 0.0);
        assert!(o.target.distance(t0) > 0.0);

        // Looking around stays put; right (a positive yaw) brings what was on the right nearer
        // the middle. Orbiting the same way takes what is near the camera to the right.
        let mut o = Orbit::from_camera(&frame(View::Front, Some(&b), 1.0, 70.0));
        let (pos, (r, u, f)) = (o.camera().pos, o.axes());
        let p = pos + f * 10.0 + r * 5.0;
        let x0 = ndc(&o.camera(), 1.0, &b, p).x;
        o.look(0.1, 0.0);
        assert!(o.camera().pos.distance(pos) < 1e-4 && x0 > 0.0 && ndc(&o.camera(), 1.0, &b, p).x < x0);
        o.look(-0.1, -0.1);
        assert!(o.axes().2.y < f.y, "a negative pitch looks down");
        o.look(0.0, 0.1);
        o.fly(Vec3::new(1.0, 2.0, 3.0));
        assert!(o.camera().pos.distance(pos + r + u * 2.0 + f * 3.0) < 1e-3);
        let before = o.camera().pos;
        o.pivot_at(2.5);
        assert!(o.camera().pos.distance(before) < 1e-4 && (o.distance - 2.5).abs() < 1e-6);
        let mut o = Orbit::from_camera(&frame(View::Front, Some(&b), 1.0, 70.0));
        o.rotate(0.1, 0.0);
        assert!(ndc(&o.camera(), 1.0, &b, -Vec3::Z).x > 0.0);
        // A ray goes through the point that is drawn there.
        let q = Vec3::new(0.7, 0.4, 0.2);
        let at = ndc(&o.camera(), 1.5, &b, q);
        assert!(o.ray((at.x, at.y), 1.5).distance((q - o.camera().pos).normalize()) < 1e-3);
        for v in View::ALL {
            o.face(v);
            assert!(orbit_direction(o.yaw, o.pitch).distance(v.direction()) < 0.02, "{v:?}");
        }
        o.face(View::Top);
        assert!(o.axes().1.z > 0.9, "the back at the top of the picture");
        o.face(View::Bottom);
        assert!(o.axes().1.z > 0.9);
        o.frame(&b, 1.0);
        assert!(o.target.distance(Vec3::ZERO) < 1e-4);
    }
}

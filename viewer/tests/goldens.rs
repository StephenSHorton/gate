//! Golden images (design section 6, phase 1b): fixtures written with `rbx_binary` here, loaded
//! and rendered through the same path as `--shot` (`shots::render_views`), on the software
//! adapter only (WARP; never the hardware GPU), compared with `viewer/tests/goldens/*.png`:
//! per-channel tolerance 8, at most 0.5% of the pixels over it. `GATE_VIEW_BLESS=1` rewrites
//! them; a changed golden is looked at as an image before it is committed. A mismatch writes
//! the actual image under the target's temp folder, never into `goldens/`.
//!
//! The shapes are as measured in Studio (spike S8): wedge high at the back +Z, sloping down to
//! the front -Z; corner wedge apex over (+X, -Z).

#![cfg(windows)]

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use gate_view::camera::{CameraSpec, View};
use gate_view::load::load_bytes;
use gate_view::render::{AdapterPref, Offscreen};
use gate_view::scene::{scene_of, Scene, SceneOptions};
use gate_view::shots::{render_views, target_bounds};
use rbx_dom_weak::types::{CFrame, Color3uint8, Enum, Matrix3, NetAssetRef, Ref, Vector3};
use rbx_dom_weak::{InstanceBuilder, WeakDom};

#[path = "common/holder.rs"]
mod holder;

const TOLERANCE: u8 = 8;
const MAX_OVER: f64 = 0.005;

/// One software adapter for the whole test binary, one render at a time: a `Renderer` has one
/// camera uniform buffer, so two threads drawing at once would draw with each other's camera.
fn offscreen() -> &'static Mutex<Offscreen> {
    static OFF: OnceLock<Mutex<Offscreen>> = OnceLock::new();
    OFF.get_or_init(|| {
        let off = Offscreen::new(AdapterPref::Software).expect("the software adapter (WARP)");
        assert!(off.adapter().software, "goldens render on the software adapter only: {:?}", off.adapter());
        Mutex::new(off)
    })
}

fn item(of: &str, name: &str) -> Enum {
    let db = rbx_reflection_database::get().unwrap();
    Enum::from_u32(*db.enums.get(of).unwrap().items.get(name).unwrap())
}

fn shape(name: &str) -> Enum {
    item("PartType", name)
}

fn part(class: &str, name: &str, pos: [f32; 3], size: [f32; 3], color: [u8; 3]) -> InstanceBuilder {
    InstanceBuilder::new(class)
        .with_name(name)
        .with_property("Size", Vector3::new(size[0], size[1], size[2]))
        .with_property("CFrame", CFrame::new(Vector3::new(pos[0], pos[1], pos[2]), Matrix3::identity()))
        .with_property("Color", Color3uint8::new(color[0], color[1], color[2]))
}

const RED: [u8; 3] = [200, 60, 60];
const GREEN: [u8; 3] = [70, 170, 80];
const BLUE: [u8; 3] = [60, 100, 210];
const YELLOW: [u8; 3] = [220, 190, 50];
const PURPLE: [u8; 3] = [150, 80, 190];
const GREY: [u8; 3] = [120, 120, 120];

/// A model file built by `build` under a root Model, written with rbx_binary, read back and
/// turned into a scene as `--shot` does.
fn scene(build: impl FnOnce(&mut WeakDom, Ref)) -> Scene {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let top = dom.root_ref();
    let root = dom.insert(top, InstanceBuilder::new("Model").with_name("Root"));
    build(&mut dom, root);
    let mut bytes = vec![];
    rbx_binary::to_writer(&mut bytes, &dom, &[root]).unwrap();
    let loaded = load_bytes(&bytes).unwrap();
    scene_of(&loaded, &SceneOptions::default())
}

fn goldens_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/goldens")
}

fn decode(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut r = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size().unwrap()];
    let info = r.next_frame(&mut buf).unwrap();
    assert_eq!((info.color_type, info.bit_depth), (png::ColorType::Rgba, png::BitDepth::Eight), "goldens are RGBA8");
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

/// Renders `views` of `scene` at `size` and checks each against `<name>_<view>_<w>.png`.
fn check(name: &str, scene: &Scene, views: &[View], size: (u32, u32)) {
    let off = offscreen().lock().unwrap_or_else(|e| e.into_inner());
    let gs = off.upload(scene);
    let bounds = target_bounds(scene, None).unwrap();
    let specs: Vec<CameraSpec> = views.iter().map(|v| CameraSpec::View(*v)).collect();
    let images = render_views(&off, &gs, &specs, bounds.as_ref(), size).unwrap_or_else(|e| panic!("{name}: {}", e.message));
    drop(gs);
    drop(off);
    let bless = std::env::var("GATE_VIEW_BLESS").is_ok_and(|v| v == "1");
    let mut failures = vec![];
    for img in images {
        let file = format!("{name}_{}_{}.png", img.view.unwrap().name(), img.width);
        let path = goldens_dir().join(&file);
        let png = gate_view::render::encode_png(&img.rgba, img.width, img.height);
        if bless {
            std::fs::create_dir_all(goldens_dir()).unwrap();
            std::fs::write(&path, &png).unwrap();
            continue;
        }
        let Ok(golden) = std::fs::read(&path) else {
            failures.push(format!("{file}: no golden; run with GATE_VIEW_BLESS=1, then look at the image before committing it"));
            continue;
        };
        let (gw, gh, gpx) = decode(&golden);
        let over = if (gw, gh) != (img.width, img.height) {
            usize::MAX
        } else {
            gpx.chunks(4).zip(img.rgba.chunks(4)).filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > TOLERANCE)).count()
        };
        let total = (img.width * img.height) as usize;
        if over == usize::MAX || over as f64 > total as f64 * MAX_OVER {
            let actual = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("goldens").join(&file);
            std::fs::create_dir_all(actual.parent().unwrap()).unwrap();
            std::fs::write(&actual, &png).unwrap();
            let what = if over == usize::MAX { format!("size {gw}x{gh} vs {}x{}", img.width, img.height) } else { format!("{over} of {total} pixels differ by more than {TOLERANCE}") };
            failures.push(format!("{file}: {what}; actual image at {}", actual.display()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// One of each shape, each alone, non-cubic size 4 x 2 x 3, from iso (front-right-above).
#[test]
fn golden_each_shape_iso_128() {
    for (name, s, color) in [("block", "Block", RED), ("ball", "Ball", GREEN), ("cylinder", "Cylinder", BLUE), ("wedge", "Wedge", YELLOW), ("cornerwedge", "CornerWedge", PURPLE)] {
        let sc = scene(|dom, root| {
            dom.insert(root, part("Part", name, [0., 0., 0.], [4., 2., 3.], color).with_property("Shape", shape(s)));
        });
        check(&format!("shape_{name}"), &sc, &[View::Iso], (128, 128));
    }
}

/// A WedgePart (the legacy class) from the right (+X): its high back (+Z) is on the
/// picture's left, the slope runs down to the right (the front, -Z).
#[test]
fn golden_wedge_right_128() {
    let sc = scene(|dom, root| {
        dom.insert(root, part("WedgePart", "W", [0., 0., 0.], [2., 3., 4.], YELLOW));
    });
    check("wedgepart", &sc, &[View::Right], (128, 128));
}

/// A WedgePart turned 90 degrees about Y (CFrame.Angles(0, math.pi/2, 0)): its front (-Z)
/// now faces -X, so from the front (+X on the picture's left) the high side is on the left
/// and the slope runs down to the right.
#[test]
fn golden_rotated_wedge_front_128() {
    let ry90 = Matrix3::new(Vector3::new(0., 0., 1.), Vector3::new(0., 1., 0.), Vector3::new(-1., 0., 0.));
    let sc = scene(|dom, root| {
        dom.insert(root, part("WedgePart", "W", [0., 0., 0.], [2., 3., 4.], YELLOW).with_property("CFrame", CFrame::new(Vector3::new(0., 0., 0.), ry90)));
    });
    check("wedge_rotated", &sc, &[View::Front, View::Iso], (128, 128));
}

/// A half transparent blue block in front of (-Z side) an opaque red one, overlapping its
/// left half as seen from the front: the overlap is a red/blue mix, the red shows alone on
/// the right, the blue alone (over the background) on the left.
#[test]
fn golden_transparent_over_opaque_front_128() {
    let sc = scene(|dom, root| {
        dom.insert(root, part("Part", "Back", [0., 0., 2.], [4., 4., 1.], RED));
        // front view: +X is on the picture's left, so the glass sits left of centre at +X.
        dom.insert(root, part("Part", "Glass", [2., 0., -2.], [4., 3., 1.], BLUE).with_property("Transparency", 0.5f32));
    });
    check("transparent", &sc, &[View::Front], (128, 128));
}

/// A nested model: Root > Base (green slab 12 x 1 x 8), Building (Model) > Tower (grey
/// block 2 x 6 x 2 at the +X/+Z corner) > Roof (red wedge on the tower), and a blue ball
/// at the -X/-Z corner, from iso, front and top.
#[test]
fn golden_nested_model_views_256() {
    let sc = scene(|dom, root| {
        dom.insert(root, part("Part", "Base", [0., 0., 0.], [12., 1., 8.], GREEN));
        let b = dom.insert(root, InstanceBuilder::new("Model").with_name("Building"));
        let t = dom.insert(b, InstanceBuilder::new("Model").with_name("TowerModel"));
        dom.insert(t, part("Part", "Tower", [4., 3.5, 2.], [2., 6., 2.], GREY));
        dom.insert(t, part("WedgePart", "Roof", [4., 7.5, 2.], [2., 2., 2.], RED));
        dom.insert(root, part("Part", "Ball", [-4., 1.5, -2.], [2., 2., 2.], BLUE).with_property("Shape", shape("Ball")));
    });
    assert_eq!(sc.draws.len(), 4);
    check("nested", &sc, &[View::Iso, View::Front, View::Top], (256, 256));
}

/// Every shape in a row along +X (block, ball, cylinder, wedge, corner wedge), from iso.
#[test]
fn golden_all_shapes_iso_256() {
    let sc = scene(|dom, root| {
        for (k, (s, color)) in [("Block", RED), ("Ball", GREEN), ("Cylinder", BLUE), ("Wedge", YELLOW), ("CornerWedge", PURPLE)].into_iter().enumerate() {
            dom.insert(root, part("Part", s, [k as f32 * 6., 0., 0.], [4., 2., 3.], color).with_property("Shape", shape(s)));
        }
    });
    check("all_shapes", &sc, &[View::Iso], (256, 256));
}

/// Mesh children on parts of 4 x 2 x 3, from iso. Back row (+Z) from +X: Head, Sphere,
/// Cylinder, CylinderMesh. Front row: a tall Head (a plain cylinder), a Wedge on a Ball part, a
/// half-size BlockMesh moved up by its Offset, and a Pyramid, which Studio doesn't draw.
#[test]
fn golden_mesh_children_iso_256() {
    let special = |t: &str, scale: [f32; 3]| InstanceBuilder::new("SpecialMesh").with_property("MeshType", item("MeshType", t)).with_property("Scale", Vector3::new(scale[0], scale[1], scale[2]));
    let sc = scene(|dom, root| {
        let mut put = |k: usize, color, child| {
            let p = dom.insert(root, part("Part", "P", [(k % 4) as f32 * -5., 0., (k / 4) as f32 * -6.], [4., 2., 3.], color).with_property("Shape", shape("Ball")));
            dom.insert(p, child);
        };
        put(0, YELLOW, special("Head", [1., 1.5, 1.5]));
        put(1, GREEN, special("Sphere", [1.; 3]));
        put(2, BLUE, special("Cylinder", [1.; 3]));
        put(3, PURPLE, InstanceBuilder::new("CylinderMesh"));
        put(4, YELLOW, special("Head", [0.2, 1.8, 0.25]));
        put(5, RED, special("Wedge", [1.; 3]));
        put(6, GREY, InstanceBuilder::new("BlockMesh").with_property("Scale", Vector3::new(0.5, 0.5, 0.5)).with_property("Offset", Vector3::new(0., 2., 0.)));
        put(7, RED, special("Pyramid", [1.; 3]));
    });
    assert_eq!((sc.draws.len(), sc.approximations.len()), (7, 0));
    check("mesh_children", &sc, &[View::Iso], (256, 256));
}

/// A truss of each style, 8 studs tall, from iso and from the right (+X): an X in each cell
/// seen through both sides, one diagonal turning halfway up, none, as in S8's picture.
#[test]
fn golden_truss_styles_256() {
    let sc = scene(|dom, root| {
        for (k, (style, color)) in [("AlternatingSupports", GREY), ("BridgeStyleSupports", BLUE), ("NoSupports", RED)].into_iter().enumerate() {
            dom.insert(root, part("TrussPart", style, [0., 0., k as f32 * -3.], [2., 8., 2.], color).with_property("style", item("Style", style)));
        }
    });
    assert!(sc.approximations.is_empty());
    check("truss", &sc, &[View::Iso, View::Right], (256, 256));
}

/// Unions from the mesh in the file: an L of two colours drawn in the part's colour, the same
/// with its own colours, both twice as tall as they were made, and one half see-through.
#[test]
fn golden_unions_iso_256() {
    let mut faces = holder::cuboid([-2., -1., -1.5], [2., 0., 1.5], [0.8, 0.25, 0.25]);
    faces.extend(holder::cuboid([0., 0., -1.5], [2., 1., 1.5], [0.25, 0.4, 0.8]));
    let blob = holder::holder(&faces);
    let sc = scene(|dom, root| {
        for (k, (own, transparency)) in [(false, 0f32), (true, 0.), (true, 0.5)].into_iter().enumerate() {
            let u = part("UnionOperation", "U", [k as f32 * -6., 0., 0.], [4., 4., 3.], GREEN);
            let u = u.with_property("InitialSize", Vector3::new(4., 2., 3.)).with_property("SolidMeshHolder", NetAssetRef::new(blob.clone()));
            dom.insert(root, u.with_property("UsePartColor", !own).with_property("Transparency", transparency));
        }
    });
    assert!(sc.approximations.is_empty());
    check("unions", &sc, &[View::Iso], (256, 256));
}

/// Studio's own union (W0's `s3_union.rbxm`: a block and a ball less a post).
#[test]
fn golden_studio_union_iso_256() {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/world/s3_union.rbxm");
    let sc = scene_of(&load_bytes(&std::fs::read(file).unwrap()).unwrap(), &SceneOptions::default());
    assert!(sc.approximations.is_empty());
    check("studio_union", &sc, &[View::Iso], (256, 256));
}

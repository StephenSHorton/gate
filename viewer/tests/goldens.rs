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
use std::sync::{Arc, Mutex, OnceLock};

use gate_view::assets::Library;
use gate_view::camera::{CameraSpec, View};
use gate_view::load::load_bytes;
use gate_view::render::{AdapterPref, Offscreen};
use gate_view::scene::{scene_of, Scene, SceneOptions};
use gate_view::shots::{render_views, target_bounds};
use rbx_dom_weak::types::{CFrame, Color3, Color3uint8, Content, Enum, Matrix3, NetAssetRef, Ref, Vector3};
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
    scene_with(Library::off(), build)
}

fn scene_with(library: Library, build: impl FnOnce(&mut WeakDom, Ref)) -> Scene {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let top = dom.root_ref();
    let root = dom.insert(top, InstanceBuilder::new("Model").with_name("Root"));
    build(&mut dom, root);
    let mut bytes = vec![];
    rbx_binary::to_writer(&mut bytes, &dom, &[root]).unwrap();
    let loaded = load_bytes(&bytes).unwrap();
    scene_of(&loaded, &SceneOptions { library: Arc::new(library), ..Default::default() })
}

/// An image that shows which way up it is, which way round, and where it ends: an F, a red
/// edge at the top and a blue one on the left.
fn letter() -> Vec<u8> {
    let at = |x: i32, y: i32| {
        let f = (22..=28).contains(&x) && (16..=50).contains(&y) || (22..=44).contains(&x) && (16..=22).contains(&y) || (22..=38).contains(&x) && (30..=36).contains(&y);
        match () {
            _ if f => [20, 20, 20, 255],
            _ if y < 5 => [220, 30, 30, 255],
            _ if x < 5 => [30, 60, 220, 255],
            // Clear in the last corner: the part shows.
            _ if x > 48 && y > 48 => [0, 0, 0, 0],
            _ => [250, 240, 200, 255],
        }
    };
    let px: Vec<u8> = (0..64 * 64).flat_map(|i| at(i % 64, i / 64)).collect();
    gate_view::render::encode_png(&px, 64, 64)
}

fn uri(id: u64) -> Content {
    Content::from(format!("rbxassetid://{id}"))
}

fn stocked(assets: impl IntoIterator<Item = (u64, Vec<u8>)>) -> Library {
    let l = Library::by_hand();
    assets.into_iter().for_each(|(id, b)| l.put(id, Ok(b)));
    l
}

const FACES: [&str; 6] = ["Front", "Back", "Right", "Left", "Top", "Bottom"];

fn on_face(class: &str, face: &str) -> InstanceBuilder {
    InstanceBuilder::new(class).with_property("TextureContent", uri(1)).with_property("Face", item("NormalId", face))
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

/// The same image on every face of every shape, seen from each side as S8 took its pictures.
#[test]
fn golden_decals_on_shapes_320() {
    let sc = scene_with(stocked([(1, letter())]), |dom, root| {
        let mesh = |t: &str| InstanceBuilder::new("SpecialMesh").with_property("MeshType", item("MeshType", t));
        let plain = |s: &str| ("Part", Some(s.to_string()), None);
        let parts = [plain("Block"), ("WedgePart", None, None), ("CornerWedgePart", None, None), plain("Ball"), plain("Cylinder"), ("Part", None, Some(mesh("Head"))), ("Part", None, Some(InstanceBuilder::new("CylinderMesh")))];
        for (i, (class, shape_name, child)) in parts.into_iter().enumerate() {
            let mut p = part(class, &format!("P{i}"), [(i % 4) as f32 * 6.0, (i / 4) as f32 * 6.0, (i / 4) as f32 * 6.0], [4.0, 4.0, 4.0], GREEN);
            if let Some(s) = shape_name {
                p = p.with_property("Shape", shape(&s));
            }
            dom.insert(root, p.with_children(child).with_children(FACES.map(|f| on_face("Decal", f))));
        }
    });
    assert!(sc.approximations.is_empty(), "{:?}", sc.approximations);
    check("decals", &sc, &[View::Iso, View::Front, View::Back, View::Left, View::Right, View::Top, View::Bottom], (320, 320));
}

/// Tiled images with an offset; one over another; on a see-through part and on no part at all.
#[test]
fn golden_textures_iso_320() {
    let sc = scene_with(stocked([(1, letter())]), |dom, root| {
        let tiled = |face: &str, per: f32, off: [f32; 2]| on_face("Texture", face).with_property("StudsPerTileU", per).with_property("StudsPerTileV", per).with_property("OffsetStudsU", off[0]).with_property("OffsetStudsV", off[1]);
        dom.insert(root, part("Part", "Tiled", [0.; 3], [6., 4., 4.], GREEN).with_children([tiled("Front", 2., [0.; 2]), tiled("Right", 1., [0.; 2]), tiled("Top", 2., [1., 0.5])]));
        dom.insert(root, part("WedgePart", "Slope", [7., 0., 0.], [4., 4., 6.], BLUE).with_children([tiled("Top", 1., [0.; 2])]));
        let over = on_face("Decal", "Front").with_property("Transparency", 0.5f32).with_property("ZIndex", 2i32).with_property("Color3", rbx_dom_weak::types::Color3::new(1., 0.4, 0.4));
        dom.insert(root, part("Part", "Two", [0., 6., 0.], [4., 4., 4.], GREY).with_children([over, tiled("Front", 1., [0.; 2])]));
        dom.insert(root, part("Part", "Glass", [6., 6., -2.], [4., 4., 1.], BLUE).with_property("Transparency", 0.5f32).with_children([on_face("Decal", "Front"), on_face("Decal", "Back")]));
        dom.insert(root, part("Part", "Clear", [12., 4., 0.], [4., 4., 1.], RED).with_property("Transparency", 1f32).with_child(on_face("Decal", "Front")));
    });
    assert!(sc.approximations.is_empty(), "{:?}", sc.approximations);
    check("textures", &sc, &[View::Iso, View::Front], (320, 320));
}

/// The same image on every face of a MeshPart (test-gate's spike, off its middle) and of an L
/// shaped union, tiles on another one, and a wedge as a `FileMesh` as made and mirrored, where
/// its inside shows, as S11 saw them.
#[test]
fn golden_mesh_decals_320() {
    let mut faces = holder::cuboid([-2., -1., -1.5], [2., 0., 1.5], [0.8, 0.25, 0.25]);
    faces.extend(holder::cuboid([0., 0., -1.5], [2., 1., 1.5], [0.25, 0.4, 0.8]));
    let blob = holder::holder(&faces);
    let spike = std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spike.mesh")).unwrap();
    // A pyramid with one steep side, in the text format.
    let p = [[-1, 0, -1], [1, 0, -1], [1, 0, 1], [-1, 0, 1], [-1, 2, -1]];
    let tris = [[0, 1, 2], [0, 2, 3], [0, 4, 1], [1, 4, 2], [2, 4, 3], [3, 4, 0]];
    let corner = |i: usize, n: [i32; 3]| format!("[{},{},{}][{},{},{}][0,0,0]", p[i][0], p[i][1], p[i][2], n[0], n[1], n[2]);
    let normal = |t: [usize; 3]| {
        let d = |k: usize| [0, 1, 2].map(|a| p[t[k]][a] - p[t[0]][a]);
        let (a, b) = (d(1), d(2));
        [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
    };
    let pyramid = format!("version 1.01\n6\n{}", tris.iter().flat_map(|t| t.map(|i| corner(i, normal(*t)))).collect::<String>());
    let sc = scene_with(stocked([(1, letter()), (3, spike), (4, pyramid.into_bytes())]), |dom, root| {
        let union = |x: f32, kids: [InstanceBuilder; 6]| part("UnionOperation", "U", [x, 0., 0.], [4., 4., 3.], GREEN).with_property("InitialSize", Vector3::new(4., 2., 3.)).with_property("SolidMeshHolder", NetAssetRef::new(blob.clone())).with_children(kids);
        dom.insert(root, part("MeshPart", "Spike", [0., 0., 0.], [4., 4., 4.], RED).with_property("MeshContent", uri(3)).with_property("InitialSize", Vector3::new(2., 4., 2.)).with_children(FACES.map(|f| on_face("Decal", f))));
        dom.insert(root, union(-5., FACES.map(|f| on_face("Decal", f))));
        dom.insert(root, union(-10., FACES.map(|f| on_face("Texture", f).with_property("StudsPerTileU", 1f32).with_property("StudsPerTileV", 1f32))));
        for (k, scale) in [[1., 1., 1.], [-1., 1., 1.], [-1., 1., -1.]].into_iter().enumerate() {
            let m = InstanceBuilder::new("SpecialMesh").with_property("MeshType", item("MeshType", "FileMesh")).with_property("MeshContent", uri(4)).with_property("Scale", Vector3::new(scale[0], scale[1], scale[2]));
            dom.insert(root, part("Part", "Mirrored", [k as f32 * -4., 4., 0.], [1.; 3], YELLOW).with_child(m));
        }
    });
    assert!(sc.approximations.is_empty(), "{:?}", sc.approximations);
    check("mesh_decals", &sc, &[View::Iso, View::Front, View::Top], (320, 320));
}

/// Terrain: Studio's own capture of a scripted hill with a road cut into it and a lake (spike
/// W8), in the colours of the slots, with a part standing in the lake.
#[test]
fn golden_terrain_iso_320() {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/terrain/18_2_10.rbxm");
    let region = rbx_binary::from_reader(&std::fs::read(file).unwrap()[..]).unwrap();
    let blob = region.get_by_ref(region.root().children()[0]).unwrap().properties.get(&rbx_dom_weak::ustr("SmoothGrid")).unwrap().clone();
    let sc = scene(|dom, root| {
        dom.insert(root, InstanceBuilder::new("TerrainRegion").with_property("SmoothGrid", blob));
    });
    assert_eq!(sc.approximations.len(), 1, "{:?}", sc.approximations);
    check("terrain", &sc, &[View::Iso], (320, 320));
}

/// A small part on ground 640 studs wide: the part fills the picture, and the ground goes on
/// to the picture's edges, in front of it and behind it.
#[test]
fn golden_part_on_terrain_320() {
    use gate_view::terrain::{encode, Chunk, Grid, Plane, N, VOXELS};
    let mut ground = Chunk { slot: Plane::Same(2), solid: Plane::Same(255), liquid: Plane::Same(0) };
    // Full to half way up.
    let half = |v: u8| Plane::Each((0..VOXELS).map(|i| if i / (N * N) < N / 2 { v } else { 0 }).collect());
    (ground.slot, ground.solid) = (half(2), half(255));
    let blob = encode(&Grid { chunks: (0..25).map(|k| ([k % 5 - 2, 0, k / 5 - 2], ground.clone())).collect() });
    let sc = scene(|dom, root| {
        dom.insert(root, InstanceBuilder::new("TerrainRegion").with_property("SmoothGrid", rbx_dom_weak::types::Variant::BinaryString(blob.into())));
        dom.insert(root, part("Part", "Hut", [64., 68., 64.], [4., 4., 4.], RED));
    });
    check("part_on_terrain", &sc, &[View::Iso, View::Front], (320, 320));
}

/// Mesh files: test-gate's own two (the spike stands off its middle), at their own size and
/// stretched, with and without an image, and as a `SpecialMesh`.
#[test]
fn golden_meshes_320() {
    // Version 1: a 4 by 4 square standing up, its image on its own uvs, seen from the front.
    let corner = |x: i32, y: i32| format!("[{x},{y},0][0,0,-1][{},{},0]", (4 - x) as f32 / 4.0, y as f32 / 4.0);
    let square = format!("version 1.01\n2\n{}", [(0, 0), (0, 4), (4, 4), (0, 0), (4, 4), (4, 0)].map(|(x, y)| corner(x, y)).concat());
    let fixture = |name: &str| std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap();
    let sc = scene_with(stocked([(1, letter()), (2, fixture("hull.mesh")), (3, fixture("spike.mesh")), (4, square.into_bytes())]), |dom, root| {
        let mesh = |name: &str, id: u64, x: f32, size: [f32; 3], color| part("MeshPart", name, [x, 0., 0.], size, color).with_property("MeshContent", uri(id));
        let made = |s: [f32; 3]| Vector3::new(s[0], s[1], s[2]);
        dom.insert(root, part("Part", "Floor", [8., -3., 0.], [26., 1., 8.], GREY));
        dom.insert(root, mesh("Spike", 3, 0., [2., 4., 2.], RED).with_property("InitialSize", made([2., 4., 2.])));
        dom.insert(root, mesh("Wide", 3, 5., [4., 4., 2.], YELLOW).with_property("InitialSize", made([2., 4., 2.])));
        dom.insert(root, mesh("Hull", 2, 9., [3., 3., 3.], PURPLE).with_property("InitialSize", made([1.; 3])));
        dom.insert(root, mesh("Picture", 4, 14., [4., 4., 0.], GREEN).with_property("TextureContent", uri(1)));
        let file = InstanceBuilder::new("SpecialMesh").with_property("MeshType", item("MeshType", "FileMesh")).with_property("MeshContent", uri(4)).with_property("TextureContent", uri(1));
        dom.insert(root, part("Part", "Special", [0., 5., 0.], [1., 1., 1.], BLUE).with_child(file.with_property("Scale", Vector3::new(1.5, 1., 1.)).with_property("VertexColor", Vector3::new(1., 0.6, 0.6))));
    });
    assert!(sc.approximations.is_empty(), "{:?}", sc.approximations);
    check("meshes", &sc, &[View::Iso, View::Front], (320, 320));
}

/// A place: `parts` in a Workspace, and its Lighting.
fn place(library: Library, parts: Vec<InstanceBuilder>, lighting: InstanceBuilder) -> Scene {
    let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(InstanceBuilder::new("Workspace").with_name("Workspace").with_children(parts)).with_child(lighting));
    let mut bytes = vec![];
    rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
    let loaded = load_bytes(&bytes).unwrap();
    scene_of(&loaded, &SceneOptions { library: Arc::new(library), ..Default::default() })
}

fn lighting(clock: f32, brightness: f32, ambient: f32) -> InstanceBuilder {
    let time = format!("{:02}:{:02}:00", clock as u32, (clock.fract() * 60.0) as u32);
    let ambient = Color3::new(ambient, ambient, ambient);
    InstanceBuilder::new("Lighting").with_property("TimeOfDay", time).with_property("Brightness", brightness).with_property("Ambient", ambient).with_property("OutdoorAmbient", ambient)
}

const WOOD: [u8; 3] = [160, 110, 65];
const STONE: [u8; 3] = [150, 150, 152];
const CLAY: [u8; 3] = [175, 85, 60];
const LEAF: [u8; 3] = [85, 130, 60];
const PALE: [u8; 3] = [225, 235, 240];
const EARTH: [u8; 3] = [130, 100, 70];

/// Every material, a sheet a family: a block and a ball of each, in colours people give them.
#[test]
fn golden_materials_320() {
    type Family<'a> = (&'a str, &'a [(&'a str, [u8; 3])]);
    let families: [Family; 6] = [
        ("wood_cloth", &[("Wood", WOOD), ("WoodPlanks", WOOD), ("Cardboard", WOOD), ("Fabric", RED), ("Carpet", BLUE), ("Leather", WOOD), ("Rubber", GREY), ("Plaster", PALE)]),
        ("laid", &[("Brick", CLAY), ("Pavement", STONE), ("Cobblestone", STONE), ("Pebble", STONE), ("CeramicTiles", PALE), ("ClayRoofTiles", CLAY), ("RoofShingles", GREY), ("Concrete", STONE)]),
        ("stone", &[("Marble", PALE), ("Granite", STONE), ("Slate", GREY), ("Basalt", GREY), ("Rock", STONE), ("Limestone", PALE), ("Sandstone", EARTH), ("CrackedLava", [255, 90, 20])]),
        ("metal_light", &[("Metal", STONE), ("DiamondPlate", STONE), ("CorrodedMetal", STONE), ("Foil", STONE), ("Glass", BLUE), ("Neon", GREEN), ("ForceField", BLUE), ("SmoothPlastic", RED)]),
        ("ground", &[("Grass", LEAF), ("LeafyGrass", LEAF), ("Ground", EARTH), ("Mud", EARTH), ("Sand", [215, 195, 150]), ("Asphalt", GREY), ("Salt", PALE), ("Plastic", YELLOW)]),
        ("cold", &[("Snow", PALE), ("Ice", [170, 205, 235]), ("Glacier", [150, 195, 230]), ("Water", BLUE), ("Air", GREY)]),
    ];
    for (family, list) in families {
        let parts = list.iter().enumerate().flat_map(|(k, (name, color))| {
            // Four across, right to left, as seen from the front.
            let (x, y) = (-10.0 * (k % 4) as f32, -19.0 * (k / 4) as f32);
            let material = item("Material", name);
            let block = part("Part", name, [x, y, 0.], [8., 8., 8.], *color).with_property("Material", material);
            let ball = part("Part", name, [x, y - 9., 0.], [8., 8., 8.], *color).with_property("Material", material).with_property("Shape", shape("Ball"));
            [block, ball]
        });
        let sc = place(Library::off(), parts.collect(), lighting(13.0, 3.0, 0.27).with_property("GeographicLatitude", -30.0f32));
        assert!(sc.approximations.iter().all(|a| a.path.ends_with("ForceField")), "{:?}", sc.approximations);
        check(&format!("materials_{family}"), &sc, &[View::Front], (320, 320));
    }
}

/// Patterns on every shape, on a turned part and at the size of a wall: never stretched, and
/// still from far away.
#[test]
fn golden_materials_on_shapes_320() {
    let sc = scene(|dom, root| {
        let brick = |class: &str, name: &str, pos: [f32; 3], size: [f32; 3]| part(class, name, pos, size, CLAY).with_property("Material", item("Material", "Brick"));
        dom.insert(root, brick("Part", "Block", [0., 0., 0.], [4., 4., 4.]));
        dom.insert(root, brick("Part", "Long", [0., -3.5, 0.], [26., 1., 5.]));
        dom.insert(root, brick("WedgePart", "Wedge", [6., 0., 0.], [4., 4., 4.]));
        dom.insert(root, brick("CornerWedgePart", "Corner", [11., 0., 0.], [4., 4., 4.]));
        dom.insert(root, brick("Part", "Cylinder", [-5., 0., 0.], [5., 4., 4.]).with_property("Shape", shape("Cylinder")));
        dom.insert(root, brick("Part", "Ball", [-10.5, 0., 0.], [4., 4., 4.]).with_property("Shape", shape("Ball")));
        let turn = CFrame::new(Vector3::new(0., 6., 0.), Matrix3::new(Vector3::new(0.8, -0.6, 0.), Vector3::new(0.6, 0.8, 0.), Vector3::new(0., 0., 1.)));
        dom.insert(root, brick("Part", "Turned", [0.; 3], [6., 3., 3.]).with_property("CFrame", turn));
    });
    check("materials_shapes", &sc, &[View::Iso], (320, 320));
    let wall = scene(|dom, root| {
        dom.insert(root, part("Part", "Wall", [0., 0., 0.], [400., 400., 4.], CLAY).with_property("Material", item("Material", "Brick")));
    });
    check("materials_far", &wall, &[View::Iso], (320, 320));
}

/// What the light falls on in the two next: a hut on a lawn, with posts.
fn yard() -> Vec<InstanceBuilder> {
    let of = |name: &str, pos, size, color, material: &str| part("Part", name, pos, size, color).with_property("Material", item("Material", material));
    vec![
        of("Lawn", [0., -0.5, 0.], [44., 1., 44.], LEAF, "Grass"),
        of("Walls", [0., 4., 4.], [14., 8., 10.], CLAY, "Brick"),
        of("Roof", [0., 8.5, 4.], [17., 1., 13.], WOOD, "WoodPlanks"),
        of("Post", [12., 4., -8.], [1.5, 8., 1.5], STONE, "Metal"),
        of("Ball", [-11., 3., -9.], [6., 6., 6.], PALE, "SmoothPlastic").with_property("Shape", shape("Ball")),
    ]
}

/// A place's own sun in the afternoon, and its night: moonlight that can be read.
#[test]
fn golden_lit_places_320() {
    for (name, clock, kept) in [("place_day", 15.5, 0.27), ("place_night", 0.0, 0.0)] {
        let sc = place(Library::off(), yard(), lighting(clock, 2.0, kept));
        assert_eq!(sc.lighting.as_ref().unwrap().raised, clock == 0.0);
        check(name, &sc, &[View::Iso], (320, 320));
    }
}

/// The three kinds of light at night.
#[test]
fn golden_lamps_320() {
    let light = |class: &str, range: f32, color: [f32; 3]| InstanceBuilder::new(class).with_property("Range", range).with_property("Brightness", 4.0f32).with_property("Color", Color3::new(color[0], color[1], color[2]));
    let down = |l: InstanceBuilder| l.with_property("Face", item("NormalId", "Bottom")).with_property("Angle", 80.0f32);
    let mut parts = yard();
    parts.push(part("Part", "Bulb", [12., 8.5, -8.], [1., 1., 1.], YELLOW).with_property("Material", item("Material", "Neon")).with_child(light("PointLight", 14., [1., 0.8, 0.4])));
    parts.push(part("Part", "Spot", [-11., 13., -9.], [1., 1., 1.], GREY).with_child(down(light("SpotLight", 20., [0.4, 0.6, 1.]))));
    parts.push(part("Part", "Panel", [0., 7.7, -2.], [8., 0.4, 2.], GREY).with_child(down(light("SurfaceLight", 12., [1., 0.4, 0.4]))));
    let sc = place(Library::off(), parts, lighting(0.0, 0.5, 0.0));
    assert_eq!(sc.lamps.len(), 3);
    check("lamps", &sc, &[View::Iso, View::Front], (320, 320));
}

/// A `SurfaceAppearance` on a square that stands up: its maps one at a time, all of them, and
/// what its alpha does.
#[test]
fn golden_surface_appearances_320() {
    let corner = |x: i32, y: i32| format!("[{x},{y},0][0,0,-1][{},{},0]", (4 - x) as f32 / 4.0, y as f32 / 4.0);
    let square = format!("version 1.01\n2\n{}", [(0, 0), (0, 4), (4, 4), (0, 0), (4, 4), (4, 0)].map(|(x, y)| corner(x, y)).concat());
    let map = |f: &dyn Fn(f32, f32) -> [f32; 4]| {
        let px: Vec<u8> = (0..64 * 64).flat_map(|i| f((i % 64) as f32 / 63.0, (i / 64) as f32 / 63.0)).map(|v| (v * 255.0).round() as u8).collect();
        gate_view::render::encode_png(&px, 64, 64)
    };
    // A dome in the middle; rough at the top and smooth below; metal on the right half.
    let dome = map(&|x, y| {
        let (a, b) = ((x - 0.5) * 2.4, (y - 0.5) * 2.4);
        let d = (a * a + b * b).sqrt();
        let (a, b) = if d < 1.0 { (a * 0.8, b * 0.8) } else { (0.0, 0.0) };
        [0.5 + 0.5 * a, 0.5 - 0.5 * b, 0.5 + 0.5 * (1.0 - a * a - b * b).sqrt(), 1.0]
    });
    let rough = map(&|_, y| [1.0 - y, 1.0 - y, 1.0 - y, 1.0]);
    let metal = map(&|x, _| [f32::from(x > 0.5), 0.0, 0.0, 1.0]);
    let assets = [(1, letter()), (2, dome), (3, rough), (4, metal), (5, square.into_bytes())];
    let maps = ["ColorMapContent", "NormalMapContent", "RoughnessMapContent", "MetalnessMapContent"];
    let parts = [("Color", 0b0001, "Overlay"), ("Holes", 0b0001, "Transparency"), ("Tint", 0b0001, "TintMask"), ("Dome", 0b0010, "Overlay"), ("Metal", 0b1100, "Overlay"), ("All", 0b1111, "Opaque")].into_iter().enumerate().map(|(k, (name, which, mode))| {
        let sa = InstanceBuilder::new("SurfaceAppearance").with_property("AlphaMode", item("AlphaMode", mode));
        let sa = (0..4u64).filter(|m| which >> m & 1 == 1).fold(sa, |sa, m| sa.with_property(maps[m as usize], uri(m + 1)));
        part("MeshPart", name, [-5.0 * (k % 3) as f32, -5.0 * (k / 3) as f32, 0.], [4., 4., 0.], GREEN).with_property("MeshContent", uri(5)).with_child(sa)
    });
    let back = part("Part", "Back", [-5., -2.5, 3.], [18., 12., 1.], STONE);
    let sc = place(stocked(assets), parts.chain([back]).collect(), lighting(11.0, 3.0, 0.27).with_property("GeographicLatitude", -10.0f32));
    assert!(sc.approximations.is_empty(), "{:?}", sc.approximations);
    check("surface_appearance", &sc, &[View::Front], (320, 320));
}

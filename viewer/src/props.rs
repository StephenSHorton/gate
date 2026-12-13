//! An instance's properties as text, for the window's right panel. Pure: no egui, no GPU.

use rbx_dom_weak::types::{Attributes, Axes, CFrame, Color3, ContentType, Faces, PhysicalProperties, Ref, UDim, Variant, Vector2, Vector3};
use rbx_dom_weak::WeakDom;
use rbx_reflection::DataType;

/// The most of a value that is shown.
const MAX_CHARS: usize = 300;
const MAX_LINES: usize = 6;

/// One property or attribute.
#[derive(Debug, Clone, PartialEq)]
pub struct Prop {
    pub name: String,
    pub value: String,
    /// All of the value, to copy; None for an empty or a binary one.
    pub copy: Option<String>,
    /// A colour's sample.
    pub color: Option<[u8; 3]>,
    /// The instance a reference points at.
    pub target: Option<Ref>,
}

/// What the right panel says about an instance. Properties are the ones the file holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Details {
    pub name: String,
    pub class: String,
    pub path: String,
    pub props: Vec<Prop>,
    pub attributes: Vec<Prop>,
    pub tags: Vec<String>,
}

/// Reads an instance, its properties and attributes by name.
pub fn details(dom: &WeakDom, id: Ref) -> Option<Details> {
    let inst = dom.get_by_ref(id)?;
    let class = inst.class.as_str();
    let mut d = Details { name: one_line(&inst.name), class: class.into(), path: path_of(dom, id)?, props: vec![], attributes: vec![], tags: vec![] };
    // What the viewer itself keeps there isn't the file's.
    for (name, v) in inst.properties.iter().filter(|(name, _)| name.as_str() != crate::scene::SLOTS_BESIDE) {
        match v {
            Variant::Attributes(a) => d.attributes.extend(attributes(dom, a)),
            Variant::Tags(t) => d.tags.extend(t.iter().map(str::to_string)),
            _ => d.props.push(prop(dom, class, name.as_str(), v)),
        }
    }
    d.props.sort_by(|a, b| a.name.cmp(&b.name));
    d.attributes.sort_by(|a, b| a.name.cmp(&b.name));
    d.tags.sort();
    Some(d)
}

fn attributes<'a>(dom: &'a WeakDom, a: &'a Attributes) -> impl Iterator<Item = Prop> + 'a {
    a.iter().map(|(name, v)| prop(dom, "", name, v))
}

fn prop(dom: &WeakDom, class: &str, name: &str, v: &Variant) -> Prop {
    let color = match v {
        Variant::Color3(c) => Some(rgb(c)),
        Variant::Color3uint8(c) => Some([c.r, c.g, c.b]),
        Variant::BrickColor(b) => {
            let c = b.to_color3uint8();
            Some([c.r, c.g, c.b])
        }
        _ => None,
    };
    let target = match v {
        Variant::Ref(r) => Some(*r),
        Variant::Content(c) => c.as_object(),
        _ => None,
    };
    let text = |exact| match v {
        Variant::Enum(e) => enum_name(enum_of(class, name), e.to_u32()),
        _ => format(dom, v, exact),
    };
    let copy = (!is_binary(v)).then(|| text(true)).filter(|t| !t.is_empty());
    Prop { name: one_line(name), value: shorten(&text(false)), copy, color, target: target.filter(|r| dom.get_by_ref(*r).is_some()) }
}

/// An instance's dot path from the file's root, as [`crate::scene::Draw::path`].
pub fn path_of(dom: &WeakDom, id: Ref) -> Option<String> {
    let mut names = vec![];
    let mut at = dom.get_by_ref(id)?;
    while at.referent() != dom.root_ref() {
        names.push(at.name.as_str());
        at = dom.get_by_ref(at.parent())?;
    }
    names.reverse();
    Some(names.join("."))
}

/// `s` on one line, for names.
pub fn one_line(s: &str) -> String {
    let mut out: String = s.chars().take(MAX_CHARS).map(|c| if c.is_control() { ' ' } else { c }).collect();
    if s.chars().nth(MAX_CHARS).is_some() {
        out.push('…');
    }
    out
}

/// The start of a long text, and how long it is.
fn shorten(s: &str) -> String {
    let mut end = s.char_indices().nth(MAX_CHARS).map_or(s.len(), |(i, _)| i);
    if let Some((i, _)) = s[..end].match_indices('\n').nth(MAX_LINES - 1) {
        end = i;
    }
    if end == s.len() {
        return s.to_string();
    }
    format!("{}… ({} characters)", s[..end].trim_end(), s.chars().count())
}

/// The enum a class's property takes its items from.
fn enum_of(class: &str, name: &str) -> Option<&'static str> {
    let db = rbx_reflection_database::get().ok()?;
    db.superclasses_iter(db.classes.get(class)?).find_map(|c| match c.properties.get(name)?.data_type {
        DataType::Enum(e) => Some(e),
        _ => None,
    })
}

/// An enum item's name, or its number when the reflection database doesn't know it.
fn enum_name(ty: Option<&str>, value: u32) -> String {
    let items = ty.and_then(|t| rbx_reflection_database::get().ok()?.enums.get(t)).map(|e| &e.items);
    // Old names can share a number: always the same one.
    let name = items.and_then(|i| i.iter().filter(|(_, v)| **v == value).map(|(k, _)| *k).min());
    name.map_or_else(|| value.to_string(), str::to_string)
}

/// A number as it is shown, or exactly, to copy.
fn num(x: f32, exact: bool) -> String {
    if exact {
        x.to_string()
    } else {
        short_num(x.into())
    }
}

/// Three decimals, as Studio shows; more for what that would round to 0.
fn short_num(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.into();
    }
    if x != 0.0 && !(0.0005..1e9).contains(&x.abs()) {
        return format!("{:.3e}", x);
    }
    let s = format!("{x:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0" } else { s }.into()
}

fn nums(v: impl IntoIterator<Item = f32>, exact: bool) -> String {
    v.into_iter().map(|x| num(x, exact)).collect::<Vec<_>>().join(", ")
}

fn v2(v: &Vector2, exact: bool) -> String {
    nums([v.x, v.y], exact)
}

fn v3(v: &Vector3, exact: bool) -> String {
    nums([v.x, v.y, v.z], exact)
}

fn udim(u: &UDim, exact: bool) -> String {
    format!("{{{}, {}}}", num(u.scale, exact), u.offset)
}

fn rgb(c: &Color3) -> [u8; 3] {
    [c.r, c.g, c.b].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn bytes(what: &str, n: usize) -> String {
    match n {
        0 => "empty".into(),
        1 => format!("1 byte of {what}"),
        n => format!("{n} bytes of {what}"),
    }
}

/// Studio's `Orientation`, in degrees (turned about Y, then X, then Z).
fn orientation(cf: &CFrame) -> [f32; 3] {
    let o = &cf.orientation;
    let x = (-o.y.z).clamp(-1.0, 1.0).asin();
    let (y, z) = if o.y.z.abs() > 0.99999 { ((-o.z.x).atan2(o.x.x), 0.0) } else { (o.x.z.atan2(o.z.z), o.y.x.atan2(o.y.y)) };
    [x, y, z].map(f32::to_degrees)
}

fn cframe(cf: &CFrame, exact: bool) -> String {
    let o = &cf.orientation;
    if exact {
        // What `CFrame.new` takes: the position, then the rotation's rows.
        return [&cf.position, &o.x, &o.y, &o.z].map(|v| v3(v, true)).join(", ");
    }
    format!("{}\nturned {}", v3(&cf.position, false), nums(orientation(cf), false))
}

fn set(items: &[(bool, &str)]) -> String {
    let on: Vec<&str> = items.iter().filter(|i| i.0).map(|i| i.1).collect();
    if on.is_empty() {
        "none".into()
    } else {
        on.join(", ")
    }
}

fn reference(dom: &WeakDom, r: Ref) -> String {
    if r.is_none() {
        return "none".into();
    }
    path_of(dom, r).unwrap_or_else(|| "not in this file".into())
}

/// Bytes that are text.
fn readable(b: &[u8]) -> Option<&str> {
    std::str::from_utf8(b).ok().filter(|s| !s.chars().any(|c| c.is_control() && !c.is_whitespace()))
}

/// Values shown only as a size.
fn is_binary(v: &Variant) -> bool {
    match v {
        Variant::BinaryString(b) => readable(b.as_ref()).is_none(),
        Variant::SharedString(_) | Variant::NetAssetRef(_) | Variant::MaterialColors(_) => true,
        _ => false,
    }
}

/// A value as text: rounded as Studio shows it, or exactly.
fn format(dom: &WeakDom, v: &Variant, exact: bool) -> String {
    match v {
        Variant::Axes(a) => set(&[(a.contains(Axes::X), "X"), (a.contains(Axes::Y), "Y"), (a.contains(Axes::Z), "Z")]),
        Variant::Faces(f) => set(&[
            (f.contains(Faces::TOP), "Top"),
            (f.contains(Faces::BOTTOM), "Bottom"),
            (f.contains(Faces::LEFT), "Left"),
            (f.contains(Faces::RIGHT), "Right"),
            (f.contains(Faces::FRONT), "Front"),
            (f.contains(Faces::BACK), "Back"),
        ]),
        Variant::Bool(b) => b.to_string(),
        Variant::Float32(x) => num(*x, exact),
        Variant::Float64(x) => if exact { x.to_string() } else { short_num(*x) },
        Variant::Int32(x) => x.to_string(),
        Variant::Int64(x) => x.to_string(),
        Variant::String(s) => s.clone(),
        Variant::BinaryString(b) => {
            let b: &[u8] = b.as_ref();
            readable(b).map_or_else(|| bytes("data", b.len()), str::to_string)
        }
        Variant::SharedString(s) => bytes("data", s.data().len()),
        Variant::NetAssetRef(s) => bytes("data", s.data().len()),
        Variant::MaterialColors(m) => bytes("terrain colors", m.encode().len()),
        Variant::Enum(e) => e.to_u32().to_string(),
        Variant::EnumItem(e) => enum_name(Some(&e.ty), e.value),
        Variant::BrickColor(b) => b.to_string(),
        Variant::Color3(c) => rgb(c).map(|x| x.to_string()).join(", "),
        Variant::Color3uint8(c) => [c.r, c.g, c.b].map(|x| x.to_string()).join(", "),
        Variant::Vector2(v) => v2(v, exact),
        Variant::Vector2int16(v) => format!("{}, {}", v.x, v.y),
        Variant::Vector3(v) => v3(v, exact),
        Variant::Vector3int16(v) => format!("{}, {}, {}", v.x, v.y, v.z),
        Variant::CFrame(c) | Variant::OptionalCFrame(Some(c)) => cframe(c, exact),
        Variant::OptionalCFrame(None) => "none".into(),
        Variant::UDim(u) => udim(u, exact),
        Variant::UDim2(u) => format!("{}, {}", udim(&u.x, exact), udim(&u.y, exact)),
        Variant::Rect(r) => format!("{} to {}", v2(&r.min, exact), v2(&r.max, exact)),
        Variant::Ray(r) => format!("{} toward {}", v3(&r.origin, exact), v3(&r.direction, exact)),
        Variant::Region3(r) => format!("{} to {}", v3(&r.min, exact), v3(&r.max, exact)),
        Variant::Region3int16(r) => format!("{}, {}, {} to {}, {}, {}", r.min.x, r.min.y, r.min.z, r.max.x, r.max.y, r.max.z),
        Variant::NumberRange(r) => format!("{} to {}", num(r.min, exact), num(r.max, exact)),
        Variant::NumberSequence(s) => {
            let at = |k: &rbx_dom_weak::types::NumberSequenceKeypoint| {
                let spread = if k.envelope == 0.0 { String::new() } else { format!(" ± {}", num(k.envelope, exact)) };
                format!("{}: {}{spread}", num(k.time, exact), num(k.value, exact))
            };
            s.keypoints.iter().map(at).collect::<Vec<_>>().join("\n")
        }
        Variant::ColorSequence(s) => s.keypoints.iter().map(|k| format!("{}: {}", num(k.time, exact), rgb(&k.color).map(|x| x.to_string()).join(", "))).collect::<Vec<_>>().join("\n"),
        Variant::PhysicalProperties(PhysicalProperties::Default) => "default".into(),
        Variant::PhysicalProperties(PhysicalProperties::Custom(p)) => [
            ("density", p.density()),
            ("friction", p.friction()),
            ("elasticity", p.elasticity()),
            ("friction weight", p.friction_weight()),
            ("elasticity weight", p.elasticity_weight()),
            ("acoustic absorption", p.acoustic_absorption()),
        ]
        .map(|(k, x)| format!("{k} {}", num(x, exact)))
        .join("\n"),
        Variant::Font(f) => format!("{}, {:?}, {:?}", f.family, f.weight, f.style),
        Variant::ContentId(c) => c.as_str().into(),
        Variant::Content(c) => match c.value() {
            ContentType::None => String::new(),
            ContentType::Uri(u) => u.clone(),
            ContentType::Object(r) => reference(dom, *r),
            other => format!("{other:?}"),
        },
        Variant::Ref(r) => reference(dom, *r),
        Variant::UniqueId(u) => u.to_string(),
        Variant::SecurityCapabilities(c) => c.bits().to_string(),
        Variant::Tags(t) => t.iter().collect::<Vec<_>>().join(", "),
        Variant::Attributes(a) => format!("{} attributes", a.len()),
        // New kinds of value in a later rbx_types.
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{
        BinaryString, BrickColor, Color3uint8, Content, CustomPhysicalProperties, Enum, EnumItem, Matrix3, NumberSequence, NumberSequenceKeypoint, SharedString, Tags, UDim2,
    };
    use rbx_dom_weak::InstanceBuilder;

    fn text(v: impl Into<Variant>) -> String {
        shorten(&format(&WeakDom::new(InstanceBuilder::new("DataModel")), &v.into(), false))
    }

    #[test]
    fn props_copy_is_the_whole_value() {
        let dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let copy = |v: Variant| prop(&dom, "Part", "Any", &v).copy;
        let is = |v: Variant, want: &str| assert_eq!(copy(v).as_deref(), Some(want));
        is(0.1f32.into(), "0.1");
        is(1.234567f32.into(), "1.234567");
        is(0.00001f32.into(), "0.00001");
        is(1.23456789012f64.into(), "1.23456789012");
        is(Vector3::new(1.23456, 2.0, -3.5).into(), "1.23456, 2, -3.5");
        is(CFrame::new(Vector3::new(1.23456, 2.0, 3.0), Matrix3::identity()).into(), "1.23456, 2, 3, 1, 0, 0, 0, 1, 0, 0, 0, 1");
        let long = "é\n".repeat(5000);
        is(long.as_str().into(), &long);
        is(BinaryString::from(b"plain".to_vec()).into(), "plain");
        assert_eq!(copy(BinaryString::from(vec![0u8, 1]).into()), None);
        assert_eq!(copy(SharedString::new(vec![7; 9]).into()), None);
        assert_eq!(copy("".into()), None);
    }

    #[test]
    fn props_values_read_as_in_studio() {
        assert_eq!(text(0.1f32), "0.1");
        assert_eq!(text(12.0f32), "12");
        assert_eq!(text(-0.0f32), "0");
        assert_eq!(text(0.00001f32), "1.000e-5");
        assert_eq!(text(f32::INFINITY), "inf");
        assert_eq!(text(Vector3::new(1.0, -2.5, 3.21987)), "1, -2.5, 3.22");
        assert_eq!(text(Color3::new(1.0, 0.5, 0.0)), "255, 128, 0");
        assert_eq!(text(BrickColor::ReallyRed), "Really red");
        assert_eq!(text(UDim2::new(UDim::new(0.5, 10), UDim::new(1.0, -4))), "{0.5, 10}, {1, -4}");
        assert_eq!(text(Faces::TOP), "Top");
        assert_eq!(text(Axes::all()), "X, Y, Z");
        assert_eq!(text(Axes::empty()), "none");
        assert_eq!(text(PhysicalProperties::Default), "default");
        assert!(text(PhysicalProperties::Custom(CustomPhysicalProperties::new(0.7, 0.3, 0.5, 1.0, 1.0, 1.0))).starts_with("density 0.7\nfriction 0.3\n"));
        assert_eq!(text(NumberSequence { keypoints: vec![NumberSequenceKeypoint::new(0.0, 1.0, 0.0), NumberSequenceKeypoint::new(1.0, 0.0, 0.25)] }), "0: 1\n1: 0 ± 0.25");
        assert_eq!(text(EnumItem { ty: "PartType".into(), value: 0 }), "Ball");
        assert_eq!(text(Content::from_uri("rbxassetid://5")), "rbxassetid://5");
    }

    #[test]
    fn props_orientation_is_studios() {
        // CFrame.Angles(0, pi/2, 0), and one looking straight up (no single Y and Z there).
        let ry = Matrix3::new(Vector3::new(0., 0., 1.), Vector3::new(0., 1., 0.), Vector3::new(-1., 0., 0.));
        assert_eq!(text(CFrame::new(Vector3::new(1.0, 2.0, 3.0), ry)), "1, 2, 3\nturned 0, 90, 0");
        let rx = Matrix3::new(Vector3::new(1., 0., 0.), Vector3::new(0., 0., -1.), Vector3::new(0., 1., 0.));
        assert_eq!(text(CFrame::new(Vector3::new(0.0, 0.0, 0.0), rx)), "0, 0, 0\nturned 90, 0, 0");
    }

    #[test]
    fn props_long_and_opaque_values_are_short() {
        let long = "é".repeat(5000);
        assert_eq!(text(long.as_str()), format!("{}… (5000 characters)", "é".repeat(MAX_CHARS)));
        assert_eq!(text("a\nb\nc\nd\ne\nf\ng"), "a\nb\nc\nd\ne\nf… (13 characters)");
        assert_eq!(text(BinaryString::from(vec![0u8, 1, 2])), "3 bytes of data");
        assert_eq!(text(SharedString::new(vec![7; 4096])), "4096 bytes of data");
        assert_eq!(one_line("two\nlines"), "two lines");
    }

    #[test]
    fn props_details_name_enums_references_attributes_and_tags() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let model = dom.insert(dom.root_ref(), InstanceBuilder::new("Model").with_name("Crane"));
        let mut tags = Tags::new();
        tags.push("Solid");
        tags.push("Big");
        let material = rbx_reflection_database::get().unwrap().enums["Material"].items["Neon"];
        let part = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Hook")
                .with_property(crate::scene::SLOTS_BESIDE, BinaryString::from(vec![1]))
                .with_property("Material", Enum::from_u32(material))
                .with_property("Color", Color3uint8::new(1, 2, 3))
                .with_property("Anchored", true)
                .with_property("Tags", tags)
                .with_property("Attributes", Attributes::new().with("Weight", 5.5f64).with("Kind", "steel")),
        );
        dom.get_by_ref_mut(model).unwrap().properties.insert("PrimaryPart".into(), part.into());
        let d = details(&dom, part).unwrap();
        assert_eq!((d.name.as_str(), d.class.as_str(), d.path.as_str()), ("Hook", "Part", "Crane.Hook"));
        let pairs = |p: &[Prop]| p.iter().map(|p| format!("{}={}", p.name, p.value)).collect::<Vec<_>>();
        assert_eq!(pairs(&d.props), ["Anchored=true", "Color=1, 2, 3", "Material=Neon"]);
        assert_eq!(d.props[1].color, Some([1, 2, 3]));
        assert_eq!(pairs(&d.attributes), ["Kind=steel", "Weight=5.5"]);
        assert_eq!(d.tags, ["Big", "Solid"]);
        let m = details(&dom, model).unwrap();
        assert_eq!(pairs(&m.props), ["PrimaryPart=Crane.Hook"]);
        assert_eq!(m.props[0].target, Some(part));
        // A reference out of the file says so, and goes nowhere.
        dom.get_by_ref_mut(model).unwrap().properties.insert("PrimaryPart".into(), Ref::new().into());
        let m = details(&dom, model).unwrap();
        assert_eq!((m.props[0].value.as_str(), m.props[0].target), ("not in this file", None));
    }
}

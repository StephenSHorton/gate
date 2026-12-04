//! Units in words: the textconv dump `git diff` shows for `world/**/*.rbxm`, and one-line
//! descriptions of values and changes.
//!
//! The dump is one block per instance (depth-first, as in the file): a header line with its
//! path, class and `GateId`, then its properties sorted by name (`@name` for attributes, `tags`
//! for the tag set). Properties nobody can read as text (`SharedString`, binary) show their size
//! and a short hash; opaque chunks (types gate doesn't decode) close the dump. A derived subtree
//! (`tree::DERIVED`) is one line with its instance count. It only reads.

use super::rbxm::sha256_hex;
use super::tree::{db, Tree};
use rbx_dom_weak::types::{CFrame, PhysicalProperties, Variant, Vector3};
use rbx_reflection::DataType;

/// The enum a property holds, if it holds one.
pub fn enum_of(class: &str, prop: &str) -> Option<&'static str> {
    let d = db();
    let c = d.classes.get(class)?;
    for cls in d.superclasses_iter(c) {
        if let Some(p) = cls.properties.get(prop) {
            return match &p.data_type {
                DataType::Enum(e) => Some(*e),
                _ => None,
            };
        }
    }
    None
}

fn enum_item(e: &str, value: u32) -> String {
    db().enums.get(e).and_then(|d| d.items.iter().find(|(_, v)| **v == value).map(|(n, _)| format!("{e}.{n}"))).unwrap_or_else(|| format!("{e}({value})"))
}

fn v3(v: &Vector3) -> String {
    format!("({}, {}, {})", v.x, v.y, v.z)
}

fn is_identity(c: &CFrame) -> bool {
    let o = &c.orientation;
    [o.x.x, o.x.y, o.x.z, o.y.x, o.y.y, o.y.z, o.z.x, o.z.y, o.z.z] == [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]
}

fn cframe(c: &CFrame) -> String {
    let o = &c.orientation;
    if is_identity(c) {
        format!("pos {} rot identity", v3(&c.position))
    } else {
        format!("pos {} rot [{} {} {}; {} {} {}; {} {} {}]", v3(&c.position), o.x.x, o.x.y, o.x.z, o.y.x, o.y.y, o.y.z, o.z.x, o.z.y, o.z.z)
    }
}

fn blob(kind: &str, b: &[u8]) -> String {
    format!("<{kind} {} bytes {}>", b.len(), &sha256_hex(b)[..12])
}

/// A value in words. `class`/`prop` name the enum for `Enum` values; `tree` resolves refs.
pub fn words(v: &Variant, tree: &Tree, class: &str, prop: &str) -> String {
    match v {
        Variant::Bool(b) => b.to_string(),
        Variant::Int32(n) => n.to_string(),
        Variant::Int64(n) => n.to_string(),
        Variant::Float32(x) => x.to_string(),
        Variant::Float64(x) => x.to_string(),
        Variant::String(s) => format!("{s:?}"),
        Variant::ContentId(c) => format!("{:?}", c.as_str()),
        Variant::Content(c) => match c.as_uri() {
            Some(u) => format!("Content({u:?})"),
            None => "Content(none)".into(),
        },
        Variant::BinaryString(b) => match std::str::from_utf8(b.as_ref()) {
            Ok(t) if t.len() <= 200 && !t.chars().any(|c| c.is_control() && c != '\n' && c != '\t') => format!("{t:?}"),
            _ => blob("binary", b.as_ref()),
        },
        Variant::SharedString(s) => blob("shared", s.data()),
        Variant::Vector2(p) => format!("({}, {})", p.x, p.y),
        Variant::Vector3(p) => v3(p),
        Variant::Vector2int16(p) => format!("({}, {})", p.x, p.y),
        Variant::Vector3int16(p) => format!("({}, {}, {})", p.x, p.y, p.z),
        Variant::CFrame(c) => cframe(c),
        Variant::OptionalCFrame(None) => "none".into(),
        Variant::OptionalCFrame(Some(c)) => cframe(c),
        Variant::Color3(c) => format!("Color3({}, {}, {})", c.r, c.g, c.b),
        Variant::Color3uint8(c) => format!("RGB({}, {}, {})", c.r, c.g, c.b),
        Variant::BrickColor(b) => format!("BrickColor({})", *b as u16),
        Variant::Enum(e) => match enum_of(class, prop) {
            Some(name) => enum_item(name, e.to_u32()),
            None => format!("Enum({})", e.to_u32()),
        },
        Variant::EnumItem(e) => enum_item(&e.ty, e.value),
        Variant::UDim(u) => format!("UDim({}, {})", u.scale, u.offset),
        Variant::UDim2(u) => format!("UDim2({}, {}, {}, {})", u.x.scale, u.x.offset, u.y.scale, u.y.offset),
        Variant::Rect(r) => format!("Rect({}, {}, {}, {})", r.min.x, r.min.y, r.max.x, r.max.y),
        Variant::NumberRange(r) => format!("NumberRange({}, {})", r.min, r.max),
        Variant::NumberSequence(s) => format!("NumberSequence[{}]", s.keypoints.iter().map(|k| format!("{} {} {}", k.time, k.value, k.envelope)).collect::<Vec<_>>().join("; ")),
        Variant::ColorSequence(s) => {
            format!("ColorSequence[{}]", s.keypoints.iter().map(|k| format!("{} ({}, {}, {})", k.time, k.color.r, k.color.g, k.color.b)).collect::<Vec<_>>().join("; "))
        }
        Variant::Font(f) => format!("Font({:?}, {}, {:?})", f.family, f.weight.as_u16(), f.style),
        Variant::PhysicalProperties(PhysicalProperties::Default) => "default".into(),
        Variant::PhysicalProperties(PhysicalProperties::Custom(p)) => format!(
            "PhysicalProperties({}, {}, {}, {}, {}, {})",
            p.density(),
            p.friction(),
            p.elasticity(),
            p.friction_weight(),
            p.elasticity_weight(),
            p.acoustic_absorption()
        ),
        Variant::Ref(r) if r.is_none() => "nil".into(),
        Variant::Ref(r) => match tree.node_of_ref(r) {
            Some(i) => format!("ref {}{}", tree.path(i), tree.nodes[i].gid.as_deref().map(|g| format!(" ({g})")).unwrap_or_default()),
            None => "ref (outside the unit)".into(),
        },
        Variant::Tags(t) => format!("[{}]", t.iter().collect::<Vec<_>>().join(", ")),
        other => format!("<{:?}>", other.ty()),
    }
}

/// How a value changed, in words: `moved 4 studs (...) -> (...)` for a CFrame, else
/// `old -> new`.
pub fn change_words(old: Option<&Variant>, new: Option<&Variant>, old_tree: &Tree, new_tree: &Tree, class: &str, prop: &str) -> String {
    if let (Some(Variant::CFrame(a)), Some(Variant::CFrame(b))) = (old, new) {
        let d = Vector3::new(b.position.x - a.position.x, b.position.y - a.position.y, b.position.z - a.position.z);
        let dist = ((d.x as f64).powi(2) + (d.y as f64).powi(2) + (d.z as f64).powi(2)).sqrt();
        let mut parts = vec![];
        if dist > 0.0 {
            parts.push(format!("moved {} studs {} -> {}", round(dist), v3(&a.position), v3(&b.position)));
        }
        if a.orientation != b.orientation {
            parts.push(format!("rotated {}", cframe(b).split(" rot ").nth(1).unwrap_or("")));
        }
        return parts.join(", ");
    }
    let w = |v: Option<&Variant>, t: &Tree| v.map(|v| words(v, t, class, prop)).unwrap_or_else(|| "(none)".into());
    format!("{} -> {}", w(old, old_tree), w(new, new_tree))
}

fn round(x: f64) -> String {
    if x >= 0.01 {
        format!("{:.2}", x).trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        format!("{x:e}")
    }
}

/// The textconv dump of a unit.
pub fn dump(tree: &Tree) -> String {
    let mut out = String::from("# gate world unit: one block per instance; `gate world textconv` (diff driver gate-world)\n");
    for (i, n) in tree.nodes.iter().enumerate() {
        if n.derived {
            // a derived subtree is one line: Studio regenerates it, nobody edits it
            if n.parent.is_some_and(|p| !tree.nodes[p].derived) {
                let mut count = 0;
                let mut stack = vec![i];
                while let Some(x) = stack.pop() {
                    count += 1;
                    stack.extend(&tree.nodes[x].children);
                }
                out.push_str(&format!("{}  [{}]  derived: {count} instances (Studio regenerates it; not compared)\n", tree.path(i), n.class));
            }
            continue;
        }
        out.push_str(&format!("{}  [{}]  id {}\n", tree.path(i), n.class, n.gid.as_deref().unwrap_or("(none)")));
        let mut lines: Vec<(String, String)> = vec![];
        for (k, v) in &n.props {
            lines.push((k.clone(), words(v, tree, &n.class, k)));
        }
        for (k, v) in &n.attrs {
            lines.push((format!("@{k}"), words(v, tree, &n.class, k)));
        }
        if !n.tags.is_empty() {
            lines.push(("tags".into(), format!("[{}]", n.tags.join(", "))));
        }
        lines.sort();
        for (k, v) in lines {
            if v.contains("\\n") && v.starts_with('"') {
                // multi-line text (a script's Source): one line per line, so diffs stay readable
                if let Variant::String(s) = n.props.get(&k).cloned().unwrap_or(Variant::Bool(false)) {
                    out.push_str(&format!("  {k} =\n"));
                    for l in s.split('\n') {
                        out.push_str(&format!("    | {}\n", l.trim_end_matches('\r')));
                    }
                    continue;
                }
            }
            out.push_str(&format!("  {k} = {v}\n"));
        }
    }
    for o in &tree.opaque {
        out.push_str(&format!("# opaque {}.{} (type 0x{:02x}) {}\n", o.class, o.prop, o.ty, &o.sha[..12]));
    }
    out
}

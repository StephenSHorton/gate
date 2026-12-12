//! The values world ops carry between gate and the plugin, as tagged JSON (design 5.3).
//!
//! The plugin compares an op's `expect` with what Studio holds and writes `value` only when they
//! are equal, so both must be exact:
//! - Floats travel as decimal strings that parse back to the same double (`{:e}`, Rust's
//!   shortest round-trip form; `inf`, `-inf`, `nan` spelled out). JSON numbers would lose
//!   non-finite values, and the plugin's `tonumber` reads these exactly (W-S2 sent `%.17g`
//!   strings and got byte-equal units).
//! - A float32 property travels as the double it widens to, which is what Luau reads.
//! - Quantized types are compared in their stored form: `Color3uint8` (`Part.Color`) as its
//!   three bytes (`C3u8`), never as floats.
//! - Enums carry their enum's name, so the plugin can look the item up (`Enum[e]:FromValue`).
//! - References inside the unit carry the target's `GateId`.

use super::tree::{db, Tree};
use rbx_dom_weak::types::{
    BrickColor, CFrame, Color3, Color3uint8, ColorSequence, ColorSequenceKeypoint, Content, ContentId, CustomPhysicalProperties, Enum, EnumItem, Font,
    FontStyle, FontWeight, Matrix3, NumberRange, NumberSequence, NumberSequenceKeypoint, PhysicalProperties, Rect, Ref, UDim, UDim2, Variant, Vector2,
    Vector2int16, Vector3, Vector3int16,
};
use rbx_reflection::{DataType, PropertyKind, Scriptability};
use serde_json::{json, Value};

/// A float as an exact decimal string.
pub fn num(x: f64) -> Value {
    if x.is_nan() {
        json!("nan")
    } else if x.is_infinite() {
        json!(if x > 0.0 { "inf" } else { "-inf" })
    } else {
        json!(format!("{x:e}"))
    }
}

pub fn parse_num(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => match s.as_str() {
            "nan" => Some(f64::NAN),
            "inf" => Some(f64::INFINITY),
            "-inf" => Some(f64::NEG_INFINITY),
            _ => s.parse().ok(),
        },
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

fn f(x: f32) -> Value {
    num(x as f64)
}

fn v3(v: &Vector3) -> [Value; 3] {
    [f(v.x), f(v.y), f(v.z)]
}

fn cf(c: &CFrame) -> Value {
    let o = &c.orientation;
    let mut out: Vec<Value> = v3(&c.position).into();
    for row in [&o.x, &o.y, &o.z] {
        out.extend(v3(row));
    }
    Value::Array(out)
}

/// What a plugin may set on `class.prop`: whether it is a scriptable read-write property, and
/// its enum's name when it is an enum. None: not settable (a `replace` delivers it).
pub fn settable(class: &str, prop: &str) -> Option<Option<&'static str>> {
    if prop == "Name" {
        return Some(None);
    }
    let d = db();
    let c = d.classes.get(class)?;
    for cls in d.superclasses_iter(c) {
        if let Some(p) = cls.properties.get(prop) {
            if !matches!(p.kind, PropertyKind::Canonical { .. }) || !matches!(p.scriptability, Scriptability::ReadWrite) {
                return None;
            }
            return Some(match &p.data_type {
                DataType::Enum(e) => Some(*e),
                _ => None,
            });
        }
    }
    None
}

/// The tagged JSON of `v`, read from `tree` (references become `GateId`s), or None when the
/// plugin couldn't set or compare it. `enum_name` is the property's enum, for `Enum` values.
pub fn encode(v: &Variant, tree: &Tree, enum_name: Option<&str>) -> Option<Value> {
    Some(match v {
        Variant::Bool(b) => json!({"t": "bool", "v": b}),
        Variant::Int32(n) => json!({"t": "int", "v": n}),
        // past 2^53 a JSON number (a Luau double) isn't exact: a `replace` delivers it
        Variant::Int64(n) if n.unsigned_abs() <= 1 << 53 => json!({"t": "int", "v": n}),
        Variant::Float32(x) => json!({"t": "num", "v": f(*x)}),
        Variant::Float64(x) => json!({"t": "num", "v": num(*x)}),
        Variant::String(s) => json!({"t": "str", "v": s}),
        // string attributes decode as BinaryString; Studio sets and reads them as strings
        Variant::BinaryString(b) => json!({"t": "str", "v": std::str::from_utf8(b.as_ref()).ok()?}),
        Variant::ContentId(c) => json!({"t": "str", "v": c.as_str()}),
        Variant::Content(c) => match c.as_uri() {
            Some(u) => json!({"t": "content", "v": u}),
            None if *c == Content::none() => json!({"t": "content", "v": null}),
            None => return None,
        },
        Variant::Vector2(p) => json!({"t": "V2", "v": [f(p.x), f(p.y)]}),
        Variant::Vector3(p) => json!({"t": "V3", "v": v3(p)}),
        Variant::Vector2int16(p) => json!({"t": "V2i16", "v": [p.x, p.y]}),
        Variant::Vector3int16(p) => json!({"t": "V3i16", "v": [p.x, p.y, p.z]}),
        Variant::CFrame(c) => json!({"t": "CF", "v": cf(c)}),
        Variant::Color3(c) => json!({"t": "C3", "v": [f(c.r), f(c.g), f(c.b)]}),
        Variant::Color3uint8(c) => json!({"t": "C3u8", "v": [c.r, c.g, c.b]}),
        Variant::BrickColor(b) => json!({"t": "BC", "v": *b as u16}),
        Variant::Enum(e) => json!({"t": "enum", "e": enum_name?, "v": e.to_u32()}),
        Variant::EnumItem(e) => json!({"t": "enum", "e": e.ty, "v": e.value}),
        Variant::UDim(u) => json!({"t": "UD", "v": [f(u.scale), u.offset]}),
        Variant::UDim2(u) => json!({"t": "UD2", "v": [f(u.x.scale), u.x.offset, f(u.y.scale), u.y.offset]}),
        Variant::Rect(r) => json!({"t": "Rect", "v": [f(r.min.x), f(r.min.y), f(r.max.x), f(r.max.y)]}),
        Variant::NumberRange(r) => json!({"t": "NR", "v": [f(r.min), f(r.max)]}),
        Variant::NumberSequence(s) => json!({"t": "NS", "v": s.keypoints.iter().map(|k| json!([f(k.time), f(k.value), f(k.envelope)])).collect::<Vec<_>>()}),
        Variant::ColorSequence(s) => {
            json!({"t": "CS", "v": s.keypoints.iter().map(|k| json!([f(k.time), f(k.color.r), f(k.color.g), f(k.color.b)])).collect::<Vec<_>>()})
        }
        Variant::Font(ft) => json!({"t": "Font", "v": [ft.family, ft.weight.as_u16(), ft.style.as_u8()]}),
        Variant::PhysicalProperties(PhysicalProperties::Default) => json!({"t": "PP", "v": null}),
        Variant::PhysicalProperties(PhysicalProperties::Custom(p)) => json!({"t": "PP", "v": [
            f(p.density()), f(p.friction()), f(p.elasticity()), f(p.friction_weight()), f(p.elasticity_weight()), f(p.acoustic_absorption())
        ]}),
        Variant::Ref(r) => {
            if r.is_none() {
                json!({"t": "ref", "v": null})
            } else {
                let i = tree.node_of_ref(r)?;
                json!({"t": "ref", "v": tree.nodes[i].gid.as_deref()?})
            }
        }
        _ => return None,
    })
}

fn nums(v: &Value) -> Option<Vec<f64>> {
    v.as_array()?.iter().map(parse_num).collect()
}

fn f32s<const N: usize>(v: &Value) -> Option<[f32; N]> {
    let n = nums(v)?;
    let a: Vec<f32> = n.iter().map(|x| *x as f32).collect();
    a.try_into().ok()
}

/// The value a tagged JSON value sets, shaped like `like` (the property's current value: an
/// `Int32` stays `Int32`, a `Float32` stays `Float32`). For the fake plugin in tests, which
/// applies ops to an `rbx_dom_weak` tree; `resolve` maps a `GateId` to the instance.
pub fn decode(tv: &Value, like: Option<&Variant>, resolve: &dyn Fn(&str) -> Option<Ref>) -> Option<Variant> {
    let v = &tv["v"];
    Some(match tv["t"].as_str()? {
        "bool" => Variant::Bool(v.as_bool()?),
        "int" => match like {
            Some(Variant::Int64(_)) => Variant::Int64(v.as_i64()?),
            _ => Variant::Int32(v.as_i64()? as i32),
        },
        "num" => {
            let x = parse_num(v)?;
            match like {
                Some(Variant::Float32(_)) => Variant::Float32(x as f32),
                _ => Variant::Float64(x),
            }
        }
        "str" => match like {
            Some(Variant::ContentId(_)) => Variant::ContentId(ContentId::from(v.as_str()?)),
            Some(Variant::BinaryString(_)) => Variant::BinaryString(v.as_str()?.as_bytes().to_vec().into()),
            _ => Variant::String(v.as_str()?.to_string()),
        },
        "content" => Variant::Content(match v.as_str() {
            Some(u) => Content::from_uri(u),
            None => Content::none(),
        }),
        "V2" => {
            let [x, y] = f32s::<2>(v)?;
            Variant::Vector2(Vector2::new(x, y))
        }
        "V3" => {
            let [x, y, z] = f32s::<3>(v)?;
            Variant::Vector3(Vector3::new(x, y, z))
        }
        "V2i16" => {
            let a = v.as_array()?;
            Variant::Vector2int16(Vector2int16::new(a.first()?.as_i64()? as i16, a.get(1)?.as_i64()? as i16))
        }
        "V3i16" => {
            let a = v.as_array()?;
            Variant::Vector3int16(Vector3int16::new(a.first()?.as_i64()? as i16, a.get(1)?.as_i64()? as i16, a.get(2)?.as_i64()? as i16))
        }
        "CF" => {
            let c = f32s::<12>(v)?;
            Variant::CFrame(CFrame::new(
                Vector3::new(c[0], c[1], c[2]),
                Matrix3::new(Vector3::new(c[3], c[4], c[5]), Vector3::new(c[6], c[7], c[8]), Vector3::new(c[9], c[10], c[11])),
            ))
        }
        "C3" => {
            let [r, g, b] = f32s::<3>(v)?;
            Variant::Color3(Color3::new(r, g, b))
        }
        "C3u8" => {
            let a = v.as_array()?;
            Variant::Color3uint8(Color3uint8::new(a.first()?.as_u64()? as u8, a.get(1)?.as_u64()? as u8, a.get(2)?.as_u64()? as u8))
        }
        "BC" => Variant::BrickColor(BrickColor::from_number(v.as_u64()? as u16)?),
        "enum" => match like {
            Some(Variant::EnumItem(_)) => Variant::EnumItem(EnumItem { ty: tv["e"].as_str()?.to_string(), value: v.as_u64()? as u32 }),
            _ => Variant::Enum(Enum::from_u32(v.as_u64()? as u32)),
        },
        "UD" => {
            let a = v.as_array()?;
            Variant::UDim(UDim::new(parse_num(a.first()?)? as f32, a.get(1)?.as_i64()? as i32))
        }
        "UD2" => {
            let a = v.as_array()?;
            Variant::UDim2(UDim2::new(
                UDim::new(parse_num(a.first()?)? as f32, a.get(1)?.as_i64()? as i32),
                UDim::new(parse_num(a.get(2)?)? as f32, a.get(3)?.as_i64()? as i32),
            ))
        }
        "Rect" => {
            let [a, b, c, d] = f32s::<4>(v)?;
            Variant::Rect(Rect::new(Vector2::new(a, b), Vector2::new(c, d)))
        }
        "NR" => {
            let [a, b] = f32s::<2>(v)?;
            Variant::NumberRange(NumberRange::new(a, b))
        }
        "NS" => Variant::NumberSequence(NumberSequence {
            keypoints: v.as_array()?.iter().map(|k| f32s::<3>(k).map(|[t, x, e]| NumberSequenceKeypoint::new(t, x, e))).collect::<Option<_>>()?,
        }),
        "CS" => Variant::ColorSequence(ColorSequence {
            keypoints: v.as_array()?.iter().map(|k| f32s::<4>(k).map(|[t, r, g, b]| ColorSequenceKeypoint::new(t, Color3::new(r, g, b)))).collect::<Option<_>>()?,
        }),
        "Font" => {
            let a = v.as_array()?;
            Variant::Font(Font {
                family: a.first()?.as_str()?.to_string(),
                weight: FontWeight::from_u16(a.get(1)?.as_u64()? as u16)?,
                style: FontStyle::from_u8(a.get(2)?.as_u64()? as u8)?,
                cached_face_id: None,
            })
        }
        "PP" => Variant::PhysicalProperties(match v {
            Value::Null => PhysicalProperties::Default,
            _ => {
                let [d, fr, e, fw, ew, ac] = f32s::<6>(v)?;
                PhysicalProperties::Custom(CustomPhysicalProperties::new(d, fr, e, fw, ew, ac))
            }
        }),
        "ref" => Variant::Ref(match v.as_str() {
            Some(g) => resolve(g)?,
            None => Ref::none(),
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    /// Every property of their own the lighting look's classes serialize with is one a plugin
    /// can set, and encodes: else a change to it, on a unit's root,
    /// falls to `replace`, which a land refuses without `--replace` (W6 lighting units).
    #[test]
    fn lighting_children_properties_are_settable_and_encode() {
        let classes = ["Atmosphere", "Sky", "ColorCorrectionEffect", "BloomEffect", "SunRaysEffect", "BlurEffect", "DepthOfFieldEffect"];
        let (mut missing, mut checked) = (vec![], vec![]);
        for class in classes {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let root = dom.root_ref();
            // as Studio writes it: every serialized property, here at its default
            let d = db();
            let mut b = InstanceBuilder::new(class).with_name(class);
            for cls in d.superclasses_iter(&d.classes[class]) {
                for (k, v) in &cls.default_properties {
                    if !b.has_property(&**k as &str) {
                        b = b.with_property(&**k as &str, v.clone());
                    }
                }
            }
            let r = dom.insert(root, b);
            let mut bytes = vec![];
            rbx_binary::to_writer(&mut bytes, &dom, &[r]).unwrap();
            let tree = Tree::read(&bytes).unwrap();
            assert!(tree.opaque.is_empty(), "{class}: undecoded chunks {:?}", tree.opaque);
            // Instance's own (UniqueId, HistoryId, ...) are every class's, Parts' too
            let base = &d.classes["Instance"].properties;
            let own: Vec<(&String, &Variant)> = tree.nodes[0].props.iter().filter(|(k, _)| !base.contains_key(k.as_str())).collect();
            let known = ["Density", "SkyboxBackContent", "TintColor", "Threshold", "Spread", "Size", "FocusDistance"];
            assert!(own.iter().any(|(k, _)| known.contains(&k.as_str())), "{class}: none of its own read back: {own:?}");
            for (k, v) in own {
                checked.push(format!("{class}.{k}"));
                match settable(class, k) {
                    None => missing.push(format!("{class}.{k}: not settable")),
                    Some(e) => {
                        let e = e.or_else(|| crate::world::text::enum_of(class, k));
                        if encode(v, &tree, e).is_none() {
                            missing.push(format!("{class}.{k}: {v:?} doesn't encode"));
                        }
                    }
                }
            }
        }
        assert!(missing.is_empty(), "{missing:#?}");
        assert!(checked.len() >= 30, "{checked:?}");
    }
}

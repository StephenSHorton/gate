//! Property and attribute values a project gives an instance (Rojo's `$properties`,
//! `$attributes`, meta files, `.txt`, `.model.json`), resolved to the tagged JSON the plugin
//! sets and compares (`world::value`), and the per-instance stamp that lets a push tell a
//! person's Studio edit from gate's own write (design `docs/design/models.md`).
//!
//! Keys: a property by its name (`Value`), an attribute as `@Name`, the tag set as `Tags`.
//! Values are exact the way `world::value` is: a float32 property travels as the double the
//! float32 widens to (what Luau reads back), `BasePart.Color` as its `Color3uint8` bytes, enums
//! as their item value. A value the plugin couldn't set or compare is an error naming the
//! property, never a silent skip.

use crate::world::tree::db;
use crate::world::value::num;
use rbx_reflection::{DataType, PropertyKind, PropertySerialization, Scriptability};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// The attribute holding what gate last delivered: JSON `{key: tagged base}`.
pub const STAMP_ATTR: &str = "GateProps";
/// Strings longer than this are stamped by their git blob id (`{"t": "hash"}`), not kept twice.
pub const LONG_STRING: usize = 1024;

/// Every key gate delivers to one instance, with its tagged value.
pub type Props = BTreeMap<String, Value>;

const SCRIPT_CLASSES: [&str; 3] = ["Script", "LocalScript", "ModuleScript"];

fn f32n(x: f64) -> Value {
    num(x as f32 as f64)
}

fn arr<'a>(v: &'a Value, n: usize, what: &str) -> Result<&'a Vec<Value>, String> {
    match v.as_array() {
        Some(a) if a.len() == n => Ok(a),
        _ => Err(format!("wants {n} values for a {what}, got {v}")),
    }
}

fn number(v: &Value) -> Result<f64, String> {
    v.as_f64().ok_or_else(|| format!("wants a number, got {v}"))
}

fn int(v: &Value) -> Result<i64, String> {
    match v.as_i64() {
        Some(n) if n.unsigned_abs() <= 1 << 53 => Ok(n),
        Some(_) => Err(format!("{v} is too big to travel exactly")),
        None => Err(format!("wants a whole number, got {v}")),
    }
}

fn nums32(v: &Value, n: usize, what: &str) -> Result<Vec<Value>, String> {
    arr(v, n, what)?.iter().map(|x| number(x).map(f32n)).collect()
}

fn ints(v: &Value, n: usize, what: &str) -> Result<Vec<Value>, String> {
    arr(v, n, what)?.iter().map(|x| int(x).map(Value::from)).collect()
}

fn enum_item(enum_name: &str, v: &Value) -> Result<u32, String> {
    let e = db().enums.get(enum_name).ok_or_else(|| format!("unknown enum {enum_name}"))?;
    match v {
        Value::String(s) => {
            let s = s.strip_prefix(&format!("Enum.{enum_name}.")).unwrap_or(s);
            e.items.get(s).copied().ok_or_else(|| format!("{s} isn't an item of Enum.{enum_name}"))
        }
        Value::Number(_) => {
            let n = int(v)? as u32;
            if e.items.values().any(|x| *x == n) {
                Ok(n)
            } else {
                Err(format!("{n} isn't a value of Enum.{enum_name}"))
            }
        }
        _ => Err(format!("wants an Enum.{enum_name} item name or value, got {v}")),
    }
}

fn quantize(v: &Value) -> Result<Value, String> {
    let a = arr(v, 3, "Color3")?;
    let b: Result<Vec<Value>, String> = a.iter().map(|x| number(x).map(|x| json!((x.clamp(0.0, 1.0) * 255.0).round() as u8))).collect();
    Ok(json!({"t": "C3u8", "v": b?}))
}

fn keypoints(v: &Value) -> Result<&Vec<Value>, String> {
    v.get("keypoints").and_then(Value::as_array).or(v.as_array()).ok_or_else(|| format!("wants keypoints, got {v}"))
}

/// The tagged value of `v` read as type `ty` (a Rojo explicit type name, which is also the
/// reflection database's `VariantType` name). `attr`: as an attribute, whose numbers are doubles.
fn typed(ty: &str, v: &Value, enum_name: Option<&str>, quant: bool, attr: bool) -> Result<Value, String> {
    Ok(match ty {
        "Bool" => json!({"t": "bool", "v": v.as_bool().ok_or_else(|| format!("wants true or false, got {v}"))?}),
        "String" | "BinaryString" | "ContentId" => {
            json!({"t": "str", "v": v.as_str().ok_or_else(|| format!("wants a string, got {v}"))?})
        }
        "Content" => match v {
            Value::Null => json!({"t": "content", "v": null}),
            Value::String(s) => json!({"t": "content", "v": s}),
            Value::Object(o) if o.get("Uri").is_some() => json!({"t": "content", "v": o["Uri"]}),
            _ => return Err(format!("wants a content URI, got {v}")),
        },
        "Int32" | "Int64" if attr => json!({"t": "num", "v": num(int(v)? as f64)}),
        "Float32" | "Float64" if attr => json!({"t": "num", "v": num(number(v)?)}),
        "Int32" | "Int64" => json!({"t": "int", "v": int(v)?}),
        "Float32" => json!({"t": "num", "v": f32n(number(v)?)}),
        "Float64" => json!({"t": "num", "v": num(number(v)?)}),
        "Vector2" => json!({"t": "V2", "v": nums32(v, 2, ty)?}),
        "Vector3" => json!({"t": "V3", "v": nums32(v, 3, ty)?}),
        "Vector2int16" => json!({"t": "V2i16", "v": ints(v, 2, ty)?}),
        "Vector3int16" => json!({"t": "V3i16", "v": ints(v, 3, ty)?}),
        "Color3" if quant => quantize(v)?,
        "Color3" => json!({"t": "C3", "v": nums32(v, 3, ty)?}),
        "Color3uint8" => json!({"t": "C3u8", "v": ints(v, 3, ty)?}),
        "BrickColor" => json!({"t": "BC", "v": int(v)?}),
        "UDim" => {
            let a = arr(v, 2, ty)?;
            json!({"t": "UD", "v": [f32n(number(&a[0])?), int(&a[1])?]})
        }
        "UDim2" => {
            let a = arr(v, 2, ty)?;
            let (x, y) = (arr(&a[0], 2, "UDim")?, arr(&a[1], 2, "UDim")?);
            json!({"t": "UD2", "v": [f32n(number(&x[0])?), int(&x[1])?, f32n(number(&y[0])?), int(&y[1])?]})
        }
        "Rect" => {
            let a = arr(v, 2, ty)?;
            let (lo, hi) = (nums32(&a[0], 2, "Vector2")?, nums32(&a[1], 2, "Vector2")?);
            json!({"t": "Rect", "v": [lo[0], lo[1], hi[0], hi[1]]})
        }
        "NumberRange" => json!({"t": "NR", "v": nums32(v, 2, ty)?}),
        "CFrame" => {
            let pos = nums32(v.get("position").unwrap_or(&Value::Null), 3, "CFrame position")?;
            let rows = arr(v.get("orientation").unwrap_or(&Value::Null), 3, "CFrame orientation")?;
            let mut out = pos;
            for r in rows {
                out.extend(nums32(r, 3, "CFrame orientation row")?);
            }
            json!({"t": "CF", "v": out})
        }
        "NumberSequence" => {
            let k: Result<Vec<Value>, String> = keypoints(v)?
                .iter()
                .map(|k| {
                    let g = |f: &str| number(k.get(f).unwrap_or(&json!(0))).map(f32n);
                    Ok(json!([g("time")?, g("value")?, g("envelope")?]))
                })
                .collect();
            json!({"t": "NS", "v": k?})
        }
        "ColorSequence" => {
            let k: Result<Vec<Value>, String> = keypoints(v)?
                .iter()
                .map(|k| {
                    let c = nums32(k.get("color").unwrap_or(&Value::Null), 3, "keypoint color")?;
                    Ok(json!([f32n(number(k.get("time").unwrap_or(&Value::Null))?), c[0], c[1], c[2]]))
                })
                .collect();
            json!({"t": "CS", "v": k?})
        }
        "Font" => {
            let family = v.get("family").and_then(Value::as_str).ok_or_else(|| format!("a Font wants a family, got {v}"))?;
            let weight = enum_item("FontWeight", v.get("weight").unwrap_or(&json!("Regular")))?;
            let style = enum_item("FontStyle", v.get("style").unwrap_or(&json!("Normal")))?;
            json!({"t": "Font", "v": [family, weight, style]})
        }
        "PhysicalProperties" => match v {
            Value::String(s) if s == "Default" => json!({"t": "PP", "v": null}),
            Value::Object(o) => {
                let g = |f: &str, d: f64| o.get(f).map(number).unwrap_or(Ok(d)).map(f32n);
                json!({"t": "PP", "v": [
                    g("density", 0.7)?, g("friction", 0.3)?, g("elasticity", 0.5)?, g("frictionWeight", 1.0)?,
                    g("elasticityWeight", 1.0)?, g("acousticAbsorption", 1.0)?
                ]})
            }
            _ => return Err(format!("wants \"Default\" or custom physical properties, got {v}")),
        },
        "Enum" | "EnumItem" => {
            let e = enum_name.ok_or("an Enum value for a property that isn't an enum")?;
            json!({"t": "enum", "e": e, "v": enum_item(e, v)?})
        }
        "Tags" => tags(v)?,
        other => return Err(format!("gate can't deliver a {other} value yet")),
    })
}

/// Rojo's explicit form: an object whose only key is a type name (`{"Vector3": [1, 2, 3]}`).
fn explicit(v: &Value) -> Option<(&str, &Value)> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    let (k, inner) = o.iter().next()?;
    k.chars().next().filter(char::is_ascii_uppercase).map(|_| (k.as_str(), inner))
}

/// The tag set: sorted, without repeats.
pub fn tags(v: &Value) -> Result<Value, String> {
    let a = v.as_array().ok_or_else(|| format!("Tags wants a list of strings, got {v}"))?;
    let mut t: Vec<&str> = a.iter().map(|x| x.as_str().ok_or_else(|| format!("a tag must be a string, got {x}"))).collect::<Result<_, _>>()?;
    t.sort_unstable();
    t.dedup();
    Ok(json!({"t": "tags", "v": t}))
}

/// `class.name = v` as `(key, tagged)`: the key is the property's canonical name.
pub fn property(class: &str, name: &str, v: &Value) -> Result<(String, Value), String> {
    if matches!(name, "Name" | "Parent" | "ClassName") {
        return Err(format!("{name} can't be set as a property (it comes from the file or tree)"));
    }
    if name == "Source" && SCRIPT_CLASSES.contains(&class) {
        return Err("a script's Source comes from its file".into());
    }
    if name == "Tags" {
        let inner = match explicit(v) {
            Some(("Tags", i)) => i,
            _ => v,
        };
        return Ok(("Tags".into(), tags(inner)?));
    }
    let p = lookup(class, name)?;
    if !matches!(p.scriptability, Scriptability::ReadWrite) {
        return Err(format!("{class}.{} can't be set by a plugin, so gate can't deliver it", p.name));
    }
    let quant = matches!(&p.kind, PropertyKind::Canonical { serialization: PropertySerialization::SerializesAs(s) } if *s == "Color3uint8");
    let (ty, enum_name) = match &p.data_type {
        DataType::Enum(e) => ("Enum".to_string(), Some(*e)),
        DataType::Value(t) => (format!("{t:?}"), None),
        _ => return Err(format!("{class}.{} has a type gate doesn't know", p.name)),
    };
    let tv = match explicit(v) {
        Some((ety, inner)) => typed(ety, inner, enum_name, quant, false),
        None => typed(&ty, v, enum_name, quant, false),
    }
    .map_err(|e| format!("{class}.{}: {e}", p.name))?;
    Ok((p.name.to_string(), tv))
}

/// Attribute `name = v` as `(key, tagged)`. Implicit values: true/false, a number (a double),
/// a string; anything else is explicit (`{"Vector3": [1, 2, 3]}`).
pub fn attribute(name: &str, v: &Value) -> Result<(String, Value), String> {
    if name.starts_with("Gate") || name.starts_with("RBX") {
        return Err(format!("attribute {name}: names starting Gate or RBX are reserved"));
    }
    if name.is_empty() {
        return Err("an attribute needs a name".into());
    }
    let tv = match (explicit(v), v) {
        (Some((ty, inner)), _) => typed(ty, inner, None, false, true),
        (None, Value::Bool(_)) => typed("Bool", v, None, false, true),
        (None, Value::Number(_)) => typed("Float64", v, None, false, true),
        (None, Value::String(_)) => typed("String", v, None, false, true),
        _ => Err(format!("wants true/false, a number, a string or an explicit typed value, got {v}")),
    }
    .map_err(|e| format!("attribute {name}: {e}"))?;
    Ok((format!("@{name}"), tv))
}

/// The property `class` (or a superclass) has by `name`, an alias followed to its real one.
fn lookup(class: &str, name: &str) -> Result<&'static rbx_reflection::PropertyDescriptor<'static>, String> {
    let d = db();
    let c = d.classes.get(class).ok_or_else(|| format!("{class} isn't a class gate knows"))?;
    let p = d.superclasses_iter(c).find_map(|cls| cls.properties.get(name)).ok_or_else(|| format!("{class} has no property {name}"))?;
    if let PropertyKind::Alias { alias_for } = &p.kind {
        let canon = d.superclasses_iter(c).find_map(|cls| cls.properties.get(alias_for));
        return canon.ok_or_else(|| format!("{class}.{name} is an alias of {alias_for}, which gate can't find"));
    }
    Ok(p)
}

/// Whether `class` has this property but no plugin may set it (`HttpService.HttpEnabled`).
/// Unknown names are false: [`collect`] refuses those with its own words.
pub fn unsettable(class: &str, name: &str) -> bool {
    !matches!(name, "Tags" | "Attributes") && lookup(class, name).is_ok_and(|p| !matches!(p.scriptability, Scriptability::ReadWrite))
}

/// Everything one node gives its instance: `properties` (with Rojo's `Tags` and `Attributes`
/// pseudo-properties) and `attributes`, merged into `into`.
pub fn collect(class: &str, properties: Option<&Value>, attributes: Option<&Value>, into: &mut Props) -> Result<(), String> {
    let empty = Map::new();
    let obj = |v: Option<&Value>, what: &str| -> Result<Map<String, Value>, String> {
        match v {
            None => Ok(empty.clone()),
            Some(Value::Object(o)) => Ok(o.clone()),
            Some(v) => Err(format!("{what} must be an object, got {v}")),
        }
    };
    for (name, v) in obj(properties, "properties")? {
        if name == "Attributes" {
            let inner = match explicit(&v) {
                Some(("Attributes", i)) => i.clone(),
                _ => v,
            };
            for (a, av) in obj(Some(&inner), "Attributes")? {
                let (k, tv) = attribute(&a, &av)?;
                into.insert(k, tv);
            }
            continue;
        }
        let (k, tv) = property(class, &name, &v)?;
        into.insert(k, tv);
    }
    for (a, av) in obj(attributes, "attributes")? {
        let (k, tv) = attribute(&a, &av)?;
        into.insert(k, tv);
    }
    Ok(())
}

/// What the stamp keeps for a delivered value: the value, or a long string's blob id.
pub fn stamp_form(tv: &Value) -> Value {
    match tv.get("v").and_then(Value::as_str) {
        Some(s) if tv["t"] == "str" && s.len() > LONG_STRING => json!({"t": "hash", "v": crate::deliver::hash(s)}),
        _ => tv.clone(),
    }
}

fn strip_nulls(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.iter().filter(|(_, x)| !x.is_null()).map(|(k, x)| (k.clone(), strip_nulls(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(strip_nulls).collect()),
        _ => v.clone(),
    }
}

/// Whether two tagged values are the same (a missing field equals null).
pub fn same(a: &Value, b: &Value) -> bool {
    strip_nulls(a) == strip_nulls(b)
}

/// The stamp an instance carries, read: `{}` for none, None when it isn't gate's JSON.
pub fn parse_stamp(raw: &str) -> Option<Props> {
    serde_json::from_str(raw).ok()
}

/// A JSON file as the source of a ModuleScript returning it as a Luau table (Rojo's `.json`).
/// Keys in sorted order, tabs, LF: the text only has to be stable, since it is stamped and merged
/// like any script.
pub fn json_module(v: &Value) -> String {
    let mut out = String::from("return ");
    lua(v, 0, &mut out);
    out.push('\n');
    out
}

fn lua_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\{}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

const KEYWORDS: [&str; 22] = [
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in", "local", "nil", "not", "or",
    "repeat", "return", "then", "true", "until", "while", "continue",
];

fn ident(k: &str) -> bool {
    let mut cs = k.chars();
    cs.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !KEYWORDS.contains(&k)
}

fn lua(v: &Value, depth: usize, out: &mut String) {
    let pad = |n: usize, out: &mut String| out.extend(std::iter::repeat_n('\t', n));
    match v {
        Value::Null => out.push_str("nil"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => lua_str(s, out),
        Value::Array(a) if a.is_empty() => out.push_str("{}"),
        Value::Object(o) if o.is_empty() => out.push_str("{}"),
        Value::Array(a) => {
            out.push_str("{\n");
            for x in a {
                pad(depth + 1, out);
                lua(x, depth + 1, out);
                out.push_str(",\n");
            }
            pad(depth, out);
            out.push('}');
        }
        Value::Object(o) => {
            out.push_str("{\n");
            for (k, x) in o {
                pad(depth + 1, out);
                if ident(k) {
                    out.push_str(k);
                } else {
                    out.push('[');
                    lua_str(k, out);
                    out.push(']');
                }
                out.push_str(" = ");
                lua(x, depth + 1, out);
                out.push_str(",\n");
            }
            pad(depth, out);
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn implicit_values_follow_the_property_type() {
        assert_eq!(property("Part", "Anchored", &json!(true)).unwrap(), ("Anchored".into(), json!({"t": "bool", "v": true})));
        // float32: what Luau reads back after Studio stores it
        let (_, v) = property("Part", "Size", &json!([1, 0.1, 3])).unwrap();
        assert_eq!(v, json!({"t": "V3", "v": [num(1.0), num(0.1f32 as f64), num(3.0)]}));
        assert_ne!(v["v"][1], num(0.1));
        let (_, v) = property("Part", "Material", &json!("Neon")).unwrap();
        assert_eq!(v, json!({"t": "enum", "e": "Material", "v": 288}));
        assert_eq!(property("Part", "Material", &json!("Enum.Material.Neon")).unwrap().1, v);
        // Part.Color is stored as bytes
        assert_eq!(property("Part", "Color", &json!([1, 0.5, 0])).unwrap().1, json!({"t": "C3u8", "v": [255, 128, 0]}));
        assert_eq!(property("StringValue", "Value", &json!("hi")).unwrap().1, json!({"t": "str", "v": "hi"}));
        assert_eq!(property("IntValue", "Value", &json!(7)).unwrap().1, json!({"t": "int", "v": 7}));
        assert_eq!(property("NumberValue", "Value", &json!(0.1)).unwrap().1, json!({"t": "num", "v": num(0.1)}));
        let (_, v) = property("Frame", "Size", &json!([[0.5, 10], [1, 0]])).unwrap();
        assert_eq!(v, json!({"t": "UD2", "v": [num(0.5), 10, num(1.0), 0]}));
        // an alias goes by its canonical name
        assert_eq!(property("Part", "size", &json!([1, 1, 1])).unwrap().0, "Size");
        let (_, v) = property("Part", "CFrame", &json!({"position": [1, 2, 3], "orientation": [[1, 0, 0], [0, 1, 0], [0, 0, 1]]})).unwrap();
        assert_eq!(v["v"].as_array().unwrap().len(), 12);
        assert_eq!(property("Script", "Disabled", &json!(true)).unwrap().1, json!({"t": "bool", "v": true}));
        assert_eq!(property("Script", "RunContext", &json!("Client")).unwrap().1["e"], "RunContext");
    }

    #[test]
    fn explicit_values_and_pseudo_properties() {
        assert_eq!(property("Part", "Size", &json!({"Vector3": [1, 2, 3]})).unwrap().1["t"], "V3");
        assert_eq!(property("Part", "Material", &json!({"Enum": 288})).unwrap().1["v"], 288);
        assert_eq!(property("Part", "Tags", &json!(["b", "a", "b"])).unwrap().1, json!({"t": "tags", "v": ["a", "b"]}));
        let mut p = Props::new();
        collect("Folder", Some(&json!({"Attributes": {"Speed": 5}})), Some(&json!({"On": true, "Where": {"Vector3": [1, 2, 3]}})), &mut p).unwrap();
        assert_eq!(p["@Speed"], json!({"t": "num", "v": num(5.0)}));
        assert_eq!(p["@On"], json!({"t": "bool", "v": true}));
        assert_eq!(p["@Where"]["t"], "V3");
    }

    #[test]
    fn values_gate_cant_deliver_are_errors_that_name_them() {
        for (class, prop, v, want) in [
            ("Part", "Nope", json!(1), "has no property Nope"),
            ("Part", "Name", json!("x"), "can't be set"),
            ("Script", "Source", json!("x"), "comes from its file"),
            ("LocalizationTable", "Contents", json!("[]"), "can't be set by a plugin"),
            ("Part", "Size", json!([1, 2]), "wants 3 values"),
            ("Part", "Material", json!("Lava"), "isn't an item"),
            ("Model", "PrimaryPart", json!("x"), "can't deliver a Ref"),
            ("NotAClass", "X", json!(1), "isn't a class"),
        ] {
            let e = property(class, prop, &v).unwrap_err();
            assert!(e.contains(want), "{class}.{prop}: {e}");
        }
        assert!(attribute("GateId", &json!("x")).unwrap_err().contains("reserved"));
        assert!(attribute("A", &json!([1])).unwrap_err().contains("explicit"));
    }

    #[test]
    fn long_strings_are_stamped_by_hash_and_nulls_dont_count() {
        let short = json!({"t": "str", "v": "abc"});
        assert_eq!(stamp_form(&short), short);
        let long = json!({"t": "str", "v": "x".repeat(LONG_STRING + 1)});
        assert_eq!(stamp_form(&long), json!({"t": "hash", "v": crate::deliver::hash(&"x".repeat(LONG_STRING + 1))}));
        assert!(same(&json!({"t": "content", "v": null}), &json!({"t": "content"})));
        assert!(!same(&json!({"t": "content", "v": "a"}), &json!({"t": "content"})));
    }

    #[test]
    fn json_modules_are_stable_luau() {
        let v: Value = serde_json::from_str(r#"{"b": [1, 2.5, "x\"y\n"], "a": {"end": null, "ok_1": true, "2x": {}}}"#).unwrap();
        let want = "return {\n\ta = {\n\t\t[\"2x\"] = {},\n\t\t[\"end\"] = nil,\n\t\tok_1 = true,\n\t},\n\tb = {\n\t\t1,\n\t\t2.5,\n\t\t\"x\\\"y\\n\",\n\t},\n}\n";
        assert_eq!(json_module(&v), want);
        assert_eq!(json_module(&json!(3)), "return 3\n");
    }
}

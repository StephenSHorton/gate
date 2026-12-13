//! Roblox's datatypes for code the viewer runs. Vector3 is Luau's own vector; the rest are
//! small userdata. Sequences, ranges and every other value a script hands on without doing
//! sums with it are [`Opaque`]: carried into the tree as they are.

use glam::{EulerRot, Mat3, Quat, Vec3};
use mlua::prelude::*;
use rbx_dom_weak::types as t;

pub fn v3(v: LuaVector) -> Vec3 {
    Vec3::new(v.x(), v.y(), v.z())
}
pub fn lv(v: Vec3) -> LuaVector {
    LuaVector::new(v.x, v.y, v.z)
}

/// How Studio stores a colour channel: cut off, not rounded (S10: floor(v * 255 + 0.001)
/// gives what Studio saved for all 201 matching models, rounding for 82).
pub fn byte(v: f32) -> u8 {
    if v.is_nan() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0 + 0.001).floor() as u8
}

/// A Luau number: mlua hands over whole ones as Integer, the rest as Number.
/// A name a script passes (a child's, a class, a service, an attribute, a key): at most
/// [`NAME`] bytes are copied out of Luau, and it prints short, so an error that names it stays
/// small however long the script made it.
pub struct Name(pub String);

/// The most of a name copied out of Luau.
pub const NAME: usize = 64 << 10;

impl FromLua for Name {
    fn from_lua(v: LuaValue, _: &Lua) -> LuaResult<Name> {
        match v {
            LuaValue::String(s) => {
                let b = s.as_bytes();
                Ok(Name(String::from_utf8_lossy(&b[..b.len().min(NAME)]).into_owned()))
            }
            LuaValue::Integer(i) => Ok(Name(i.to_string())),
            LuaValue::Number(n) => Ok(Name(n.to_string())),
            o => Err(LuaError::runtime(format!("a string expected, got {}", o.type_name()))),
        }
    }
}

impl std::ops::Deref for Name {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&super::inst::short(&self.0))
    }
}

pub fn num(v: &LuaValue) -> Option<f64> {
    match v {
        LuaValue::Integer(i) => Some(*i as f64),
        LuaValue::Number(n) => Some(*n),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct CFrame {
    pub r: Mat3,
    pub p: Vec3,
}
#[derive(Clone, Copy, PartialEq)]
pub struct Color3(pub f32, pub f32, pub f32);
#[derive(Clone, Copy, PartialEq)]
pub struct Vector2(pub f32, pub f32);
#[derive(Clone, Copy, PartialEq)]
pub struct UDim(pub f32, pub i32);
#[derive(Clone, Copy, PartialEq)]
pub struct UDim2(pub UDim, pub UDim);
#[derive(Clone, PartialEq)]
pub struct EnumItem {
    pub ty: &'static str,
    pub name: &'static str,
    pub value: u32,
}
pub struct EnumType(pub &'static str);
pub struct Enums;
/// Any other value: carried, not computed with.
#[derive(Clone)]
pub struct Opaque(pub t::Variant);

impl CFrame {
    pub const ID: CFrame = CFrame { r: Mat3::IDENTITY, p: Vec3::ZERO };
    pub fn mul(&self, o: &CFrame) -> CFrame {
        CFrame { r: self.r * o.r, p: self.r * o.p + self.p }
    }
    pub fn inv(&self) -> CFrame {
        let r = self.r.transpose();
        CFrame { r, p: -(r * self.p) }
    }
    pub fn look(at: Vec3, to: Vec3, up: Vec3) -> CFrame {
        let z = (at - to).normalize_or_zero();
        if z == Vec3::ZERO {
            return CFrame { r: Mat3::IDENTITY, p: at };
        }
        let mut x = up.cross(z).normalize_or_zero();
        // Straight up or down: which roll Studio picks isn't measured.
        if x == Vec3::ZERO {
            x = Vec3::X;
        }
        CFrame { r: Mat3::from_cols(x, z.cross(x), z), p: at }
    }
    pub fn from_dom(c: &t::CFrame) -> CFrame {
        let m = c.orientation;
        CFrame { r: Mat3::from_cols_array(&[m.x.x, m.y.x, m.z.x, m.x.y, m.y.y, m.z.y, m.x.z, m.y.z, m.z.z]), p: Vec3::new(c.position.x, c.position.y, c.position.z) }
    }
    pub fn to_dom(self) -> t::CFrame {
        let r = |i: usize| {
            let v = self.r.row(i);
            t::Vector3::new(v.x, v.y, v.z)
        };
        t::CFrame::new(t::Vector3::new(self.p.x, self.p.y, self.p.z), t::Matrix3::new(r(0), r(1), r(2)))
    }
    pub fn yxz(x: f32, y: f32, z: f32) -> Mat3 {
        Mat3::from_euler(EulerRot::YXZ, y, x, z)
    }
    pub fn to_yxz(&self) -> (f32, f32, f32) {
        let (y, x, z) = self.r.to_euler(EulerRot::YXZ);
        (x, y, z)
    }
}

impl LuaUserData for CFrame {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "CFrame");
        f.add_field_method_get("Position", |_, c| Ok(lv(c.p)));
        f.add_field_method_get("Rotation", |_, c| Ok(CFrame { r: c.r, p: Vec3::ZERO }));
        f.add_field_method_get("X", |_, c| Ok(c.p.x));
        f.add_field_method_get("Y", |_, c| Ok(c.p.y));
        f.add_field_method_get("Z", |_, c| Ok(c.p.z));
        f.add_field_method_get("LookVector", |_, c| Ok(lv(-c.r.z_axis)));
        for n in ["RightVector", "XVector"] {
            f.add_field_method_get(n, |_, c| Ok(lv(c.r.x_axis)));
        }
        for n in ["UpVector", "YVector"] {
            f.add_field_method_get(n, |_, c| Ok(lv(c.r.y_axis)));
        }
        f.add_field_method_get("ZVector", |_, c| Ok(lv(c.r.z_axis)));
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_method("Inverse", |_, c, ()| Ok(c.inv()));
        m.add_method("Orthonormalize", |_, c, ()| {
            let x = c.r.x_axis.normalize_or_zero();
            let z = x.cross(c.r.y_axis).normalize_or_zero();
            Ok(CFrame { r: Mat3::from_cols(x, z.cross(x), z), p: c.p })
        });
        m.add_method("ToWorldSpace", |_, c, o: LuaUserDataRef<CFrame>| Ok(c.mul(&o)));
        m.add_method("ToObjectSpace", |_, c, o: LuaUserDataRef<CFrame>| Ok(c.inv().mul(&o)));
        m.add_method("PointToWorldSpace", |_, c, v: LuaVector| Ok(lv(c.r * v3(v) + c.p)));
        m.add_method("PointToObjectSpace", |_, c, v: LuaVector| Ok(lv(c.r.transpose() * (v3(v) - c.p))));
        m.add_method("VectorToWorldSpace", |_, c, v: LuaVector| Ok(lv(c.r * v3(v))));
        m.add_method("VectorToObjectSpace", |_, c, v: LuaVector| Ok(lv(c.r.transpose() * v3(v))));
        m.add_method("Lerp", |_, c, (o, a): (LuaUserDataRef<CFrame>, f32)| {
            let q = Quat::from_mat3(&c.r).slerp(Quat::from_mat3(&o.r), a);
            Ok(CFrame { r: Mat3::from_quat(q), p: c.p.lerp(o.p, a) })
        });
        m.add_method("GetComponents", |_, c, ()| {
            let r = c.r.transpose().to_cols_array();
            Ok(LuaMultiValue::from_iter([c.p.x, c.p.y, c.p.z].into_iter().chain(r).map(|v| LuaValue::Number(v as f64))))
        });
        for n in ["ToEulerAnglesYXZ", "ToOrientation"] {
            m.add_method(n, |_, c, ()| Ok(c.to_yxz()));
        }
        for n in ["ToEulerAnglesXYZ", "ToEulerAngles"] {
            m.add_method(n, |_, c, ()| Ok(c.r.to_euler(EulerRot::XYZ)));
        }
        m.add_method("ToAxisAngle", |_, c, ()| {
            let (a, t) = Quat::from_mat3(&c.r).to_axis_angle();
            Ok((lv(a), t))
        });
        m.add_meta_function(LuaMetaMethod::Mul, |lua, (a, b): (LuaUserDataRef<CFrame>, LuaValue)| match b {
            LuaValue::Vector(v) => lv(a.r * v3(v) + a.p).into_lua(lua),
            b => {
                let b = LuaUserDataRef::<CFrame>::from_lua(b, lua)?;
                a.mul(&b).into_lua(lua)
            }
        });
        m.add_meta_method(LuaMetaMethod::Add, |_, a, v: LuaVector| Ok(CFrame { r: a.r, p: a.p + v3(v) }));
        m.add_meta_method(LuaMetaMethod::Sub, |_, a, v: LuaVector| Ok(CFrame { r: a.r, p: a.p - v3(v) }));
        m.add_meta_method(LuaMetaMethod::Eq, |_, a, b: LuaUserDataRef<CFrame>| Ok(*a == *b));
        m.add_meta_method(LuaMetaMethod::ToString, |_, c, ()| {
            let r = c.r.transpose().to_cols_array();
            Ok([c.p.x, c.p.y, c.p.z].iter().chain(&r).map(|v| v.to_string()).collect::<Vec<_>>().join(", "))
        });
    }
}

impl LuaUserData for Color3 {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "Color3");
        f.add_field_method_get("R", |_, c| Ok(c.0));
        f.add_field_method_get("G", |_, c| Ok(c.1));
        f.add_field_method_get("B", |_, c| Ok(c.2));
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_method("Lerp", |_, c, (o, a): (LuaUserDataRef<Color3>, f32)| Ok(Color3(c.0 + (o.0 - c.0) * a, c.1 + (o.1 - c.1) * a, c.2 + (o.2 - c.2) * a)));
        m.add_method("ToHSV", |_, c, ()| {
            let (mx, mn) = (c.0.max(c.1).max(c.2), c.0.min(c.1).min(c.2));
            let d = mx - mn;
            let h = if d == 0.0 {
                0.0
            } else if mx == c.0 {
                ((c.1 - c.2) / d).rem_euclid(6.0)
            } else if mx == c.1 {
                (c.2 - c.0) / d + 2.0
            } else {
                (c.0 - c.1) / d + 4.0
            };
            Ok((h / 6.0, if mx == 0.0 { 0.0 } else { d / mx }, mx))
        });
        m.add_method("ToHex", |_, c, ()| Ok(format!("{:02x}{:02x}{:02x}", byte(c.0), byte(c.1), byte(c.2))));
        m.add_meta_method(LuaMetaMethod::Eq, |_, a, b: LuaUserDataRef<Color3>| Ok(*a == *b));
        m.add_meta_method(LuaMetaMethod::ToString, |_, c, ()| Ok(format!("{}, {}, {}", c.0, c.1, c.2)));
    }
}

impl LuaUserData for Vector2 {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "Vector2");
        f.add_field_method_get("X", |_, c| Ok(c.0));
        f.add_field_method_get("Y", |_, c| Ok(c.1));
        f.add_field_method_get("Magnitude", |_, c| Ok(c.0.hypot(c.1)));
        f.add_field_method_get("Unit", |_, c| {
            let l = c.0.hypot(c.1);
            Ok(Vector2(c.0 / l, c.1 / l))
        });
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_method("Dot", |_, c, o: LuaUserDataRef<Vector2>| Ok(c.0 * o.0 + c.1 * o.1));
        m.add_method("Cross", |_, c, o: LuaUserDataRef<Vector2>| Ok(c.0 * o.1 - c.1 * o.0));
        m.add_method("Lerp", |_, c, (o, a): (LuaUserDataRef<Vector2>, f32)| Ok(Vector2(c.0 + (o.0 - c.0) * a, c.1 + (o.1 - c.1) * a)));
        m.add_meta_method(LuaMetaMethod::Add, |_, a, b: LuaUserDataRef<Vector2>| Ok(Vector2(a.0 + b.0, a.1 + b.1)));
        m.add_meta_method(LuaMetaMethod::Sub, |_, a, b: LuaUserDataRef<Vector2>| Ok(Vector2(a.0 - b.0, a.1 - b.1)));
        m.add_meta_method(LuaMetaMethod::Unm, |_, a, ()| Ok(Vector2(-a.0, -a.1)));
        m.add_meta_method(LuaMetaMethod::Div, |_, a, b: f32| Ok(Vector2(a.0 / b, a.1 / b)));
        m.add_meta_function(LuaMetaMethod::Mul, |lua, (a, b): (LuaValue, LuaValue)| {
            let g = |v: LuaValue| -> LuaResult<Vector2> {
                match num(&v) {
                    Some(n) => Ok(Vector2(n as f32, n as f32)),
                    None => Ok(*LuaUserDataRef::<Vector2>::from_lua(v, lua)?),
                }
            };
            let (a, b) = (g(a)?, g(b)?);
            Ok(Vector2(a.0 * b.0, a.1 * b.1))
        });
        m.add_meta_method(LuaMetaMethod::Eq, |_, a, b: LuaUserDataRef<Vector2>| Ok(*a == *b));
        m.add_meta_method(LuaMetaMethod::ToString, |_, c, ()| Ok(format!("{}, {}", c.0, c.1)));
    }
}

impl LuaUserData for UDim {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "UDim");
        f.add_field_method_get("Scale", |_, c| Ok(c.0));
        f.add_field_method_get("Offset", |_, c| Ok(c.1));
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(LuaMetaMethod::Add, |_, a, b: LuaUserDataRef<UDim>| Ok(UDim(a.0 + b.0, a.1.wrapping_add(b.1))));
    }
}

impl LuaUserData for UDim2 {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "UDim2");
        for n in ["X", "Width"] {
            f.add_field_method_get(n, |_, c| Ok(c.0));
        }
        for n in ["Y", "Height"] {
            f.add_field_method_get(n, |_, c| Ok(c.1));
        }
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        let add = |a: UDim, b: UDim, k: f32| UDim(a.0 + k * b.0, a.1.wrapping_add(if k > 0.0 { b.1 } else { b.1.wrapping_neg() }));
        m.add_meta_method(LuaMetaMethod::Add, move |_, a, b: LuaUserDataRef<UDim2>| Ok(UDim2(add(a.0, b.0, 1.0), add(a.1, b.1, 1.0))));
        m.add_meta_method(LuaMetaMethod::Sub, move |_, a, b: LuaUserDataRef<UDim2>| Ok(UDim2(add(a.0, b.0, -1.0), add(a.1, b.1, -1.0))));
    }
}

impl LuaUserData for Opaque {
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(LuaMetaMethod::ToString, |_, o, ()| Ok(format!("{:?}", o.0.ty())));
    }
}

fn db() -> &'static rbx_reflection::ReflectionDatabase<'static> {
    rbx_reflection_database::get().expect("the reflection database loads")
}

fn enum_item(lua: &Lua, ty: &'static str, name: &'static str, value: u32) -> LuaResult<LuaValue> {
    let cache: LuaTable = lua.named_registry_value("enum_items")?;
    let key = format!("{ty}.{name}");
    let hit: LuaValue = cache.raw_get(key.as_str())?;
    if !hit.is_nil() {
        return Ok(hit);
    }
    let v = EnumItem { ty, name, value }.into_lua(lua)?;
    cache.raw_set(key, &v)?;
    Ok(v)
}

fn item_named(lua: &Lua, ty: &'static str, n: &str) -> LuaResult<LuaValue> {
    match db().enums.get(ty).and_then(|e| e.items.get_key_value(n)) {
        Some((n, v)) => enum_item(lua, ty, n, *v),
        None => Ok(LuaNil),
    }
}

/// The item of `ty` with this number (a property's stored value); nil when there is none.
pub fn enum_value(lua: &Lua, ty: &str, value: u32) -> LuaResult<LuaValue> {
    match db().enums.get_key_value(ty).and_then(|(k, e)| e.items.iter().find(|(_, v)| **v == value).map(|(n, _)| (*k, *n))) {
        Some((k, n)) => enum_item(lua, k, n, value),
        None => Ok(LuaNil),
    }
}

impl LuaUserData for EnumItem {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "EnumItem");
        f.add_field_method_get("Name", |_, c| Ok(c.name));
        f.add_field_method_get("Value", |_, c| Ok(c.value));
        f.add_field_method_get("EnumType", |_, c| Ok(EnumType(c.ty)));
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_method("IsA", |_, c, n: Name| Ok(c.ty == &*n));
        m.add_meta_method(LuaMetaMethod::Eq, |_, a, b: LuaUserDataRef<EnumItem>| Ok(*a == *b));
        m.add_meta_method(LuaMetaMethod::ToString, |_, c, ()| Ok(format!("Enum.{}.{}", c.ty, c.name)));
    }
}

impl LuaUserData for EnumType {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "Enum");
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_method("GetEnumItems", |lua, e, ()| {
            let mut v: Vec<_> = db().enums[e.0].items.iter().collect();
            v.sort_by_key(|(_, n)| **n);
            v.into_iter().map(|(n, x)| enum_item(lua, e.0, n, *x)).collect::<LuaResult<Vec<_>>>()
        });
        m.add_method("FromName", |lua, e, n: Name| item_named(lua, e.0, &n));
        m.add_method("FromValue", |lua, e, v: u32| enum_value(lua, e.0, v));
        m.add_meta_method(LuaMetaMethod::Index, |lua, e, n: Name| match item_named(lua, e.0, &n)? {
            LuaNil => Err(LuaError::runtime(format!("{n} is not a valid member of \"Enum.{}\"", e.0))),
            v => Ok(v),
        });
        m.add_meta_method(LuaMetaMethod::ToString, |_, e, ()| Ok(format!("Enum.{}", e.0)));
    }
}

impl LuaUserData for Enums {
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(LuaMetaMethod::Index, |_, _, n: Name| match db().enums.get_key_value(&*n) {
            Some((k, _)) => Ok(EnumType(k)),
            None => Err(LuaError::runtime(format!("{n} is not a valid member of \"Enum\""))),
        });
    }
}

/// A table of keypoints or one value, as `NumberSequence.new` takes them.
fn number_sequence(lua: &Lua, a: LuaMultiValue) -> LuaResult<t::NumberSequence> {
    let k = |time, value| t::NumberSequenceKeypoint::new(time, value, 0.0);
    let n = |i: usize| a.get(i).and_then(num).map(|v| v as f32);
    if let (Some(x), y) = (n(0), n(1)) {
        let y = y.unwrap_or(x);
        return Ok(t::NumberSequence { keypoints: vec![k(0.0, x), k(1.0, y)] });
    }
    let Some(LuaValue::Table(list)) = a.front() else { return Err(LuaError::runtime("NumberSequence.new wants numbers or a table of NumberSequenceKeypoints")) };
    let mut out = vec![];
    for v in list.sequence_values::<LuaValue>().take(20) {
        match LuaUserDataRef::<Opaque>::from_lua(v?, lua).ok().map(|o| o.0.clone()) {
            Some(t::Variant::NumberSequence(s)) if s.keypoints.len() == 1 => out.push(s.keypoints[0]),
            _ => return Err(LuaError::runtime("NumberSequence.new wants NumberSequenceKeypoints")),
        }
    }
    super::inst::heap(lua, 12 * out.len().max(2))?;
    Ok(t::NumberSequence { keypoints: out })
}

fn color_sequence(lua: &Lua, a: LuaMultiValue) -> LuaResult<t::ColorSequence> {
    let c = |v: Option<&LuaValue>| v.and_then(|v| LuaUserDataRef::<Color3>::from_lua(v.clone(), lua).ok()).map(|c| t::Color3::new(c.0, c.1, c.2));
    if let Some(x) = c(a.front()) {
        let y = c(a.get(1)).unwrap_or(x);
        return Ok(t::ColorSequence { keypoints: vec![t::ColorSequenceKeypoint::new(0.0, x), t::ColorSequenceKeypoint::new(1.0, y)] });
    }
    let Some(LuaValue::Table(list)) = a.front() else { return Err(LuaError::runtime("ColorSequence.new wants Color3s or a table of ColorSequenceKeypoints")) };
    let mut out = vec![];
    for v in list.sequence_values::<LuaValue>().take(20) {
        match LuaUserDataRef::<Opaque>::from_lua(v?, lua).ok().map(|o| o.0.clone()) {
            Some(t::Variant::ColorSequence(s)) if s.keypoints.len() == 1 => out.push(s.keypoints[0]),
            _ => return Err(LuaError::runtime("ColorSequence.new wants ColorSequenceKeypoints")),
        }
    }
    super::inst::heap(lua, 16 * out.len().max(2))?;
    Ok(t::ColorSequence { keypoints: out })
}

/// Puts the datatypes into the VM's globals.
pub fn install(lua: &Lua) -> LuaResult<()> {
    let g = lua.globals();
    lua.set_named_registry_value("enum_items", lua.create_table()?)?;
    g.set("Enum", Enums)?;

    // Vector3 is the VM's own vector: + - * / == and .X .Y .Z need no call into Rust.
    let t = lua.create_table()?;
    t.set("new", lua.create_function(|_, (x, y, z): (Option<f32>, Option<f32>, Option<f32>)| Ok(LuaVector::new(x.unwrap_or(0.), y.unwrap_or(0.), z.unwrap_or(0.))))?)?;
    for (n, v) in [("zero", Vec3::ZERO), ("one", Vec3::ONE), ("xAxis", Vec3::X), ("yAxis", Vec3::Y), ("zAxis", Vec3::Z)] {
        t.set(n, lv(v))?;
    }
    t.set("fromNormalId", lua.create_function(|_, e: LuaUserDataRef<EnumItem>| Ok(lv([Vec3::X, Vec3::Y, Vec3::Z, -Vec3::X, -Vec3::Y, -Vec3::Z][e.value as usize % 6])))?)?;
    g.set("Vector3", t)?;
    let f = lua.create_table()?;
    macro_rules! vf {
        ($n:literal, |$($a:ident),*| $e:expr) => {
            f.set($n, lua.create_function(|_, ($($a,)*): ($(vf!(@ $a),)*)| { $(let $a = v3($a);)* Ok($e) })?)?;
        };
        (@ $a:ident) => { LuaVector };
    }
    vf!("Dot", |a, b| a.dot(b));
    vf!("Cross", |a, b| lv(a.cross(b)));
    vf!("Max", |a, b| lv(a.max(b)));
    vf!("Min", |a, b| lv(a.min(b)));
    vf!("Angle", |a, b| a.angle_between(b));
    vf!("Abs", |a| lv(a.abs()));
    vf!("Floor", |a| lv(a.floor()));
    vf!("Ceil", |a| lv(a.ceil()));
    vf!("Sign", |a| lv(Vec3::from(a.to_array().map(|x| if x > 0. { 1. } else if x < 0. { -1. } else { 0. }))));
    f.set("Lerp", lua.create_function(|_, (a, b, t): (LuaVector, LuaVector, f32)| Ok(lv(v3(a).lerp(v3(b), t))))?)?;
    f.set("FuzzyEq", lua.create_function(|_, (a, b, e): (LuaVector, LuaVector, Option<f32>)| Ok((v3(a) - v3(b)).abs().max_element() <= e.unwrap_or(1e-5)))?)?;
    let m = lua.create_table()?;
    m.set(
        "__index",
        lua.create_function(move |_, (v, k): (LuaVector, Name)| match &*k {
            "Magnitude" => Ok(LuaValue::Number(v3(v).length() as f64)),
            "Unit" => Ok(LuaValue::Vector(lv(v3(v).normalize()))),
            k => {
                let h: LuaValue = f.raw_get(k)?;
                if h.is_nil() {
                    Err(LuaError::runtime(format!("{} is not a valid member of Vector3", super::inst::short(k))))
                } else {
                    Ok(h)
                }
            }
        })?,
    )?;
    m.set("__type", "Vector3")?;
    m.set("__tostring", lua.create_function(|_, v: LuaVector| Ok(format!("{}, {}, {}", v.x(), v.y(), v.z())))?)?;
    m.set("__tostring", lua.create_function(|_, v: LuaVector| Ok(format!("{}, {}, {}", v.x(), v.y(), v.z())))?)?;
    lua.set_type_metatable::<LuaVector>(Some(m));

    let t = lua.create_table()?;
    t.set("identity", CFrame::ID)?;
    t.set(
        "new",
        lua.create_function(|lua, a: LuaMultiValue| {
            if a.is_empty() {
                return Ok(CFrame::ID);
            }
            if let LuaValue::Vector(p) = a[0] {
                return Ok(match a.get(1) {
                    Some(LuaValue::Vector(l)) => CFrame::look(v3(p), v3(*l), Vec3::Y),
                    _ => CFrame { r: Mat3::IDENTITY, p: v3(p) },
                });
            }
            let n = a.iter().map(|v| f32::from_lua(v.clone(), lua)).collect::<LuaResult<Vec<_>>>()?;
            let r = match n.len() {
                3 => Mat3::IDENTITY,
                7 => Mat3::from_quat(Quat::from_xyzw(n[3], n[4], n[5], n[6]).normalize()),
                12 => Mat3::from_cols_slice(&n[3..12]).transpose(),
                k => return Err(LuaError::runtime(format!("CFrame.new can't take {k} numbers"))),
            };
            Ok(CFrame { r, p: Vec3::new(n[0], n[1], n[2]) })
        })?,
    )?;
    for n in ["Angles", "fromEulerAnglesXYZ", "fromEulerAngles"] {
        t.set(n, lua.create_function(|_, (x, y, z): (f32, f32, f32)| Ok(CFrame { r: Mat3::from_euler(EulerRot::XYZ, x, y, z), p: Vec3::ZERO }))?)?;
    }
    for n in ["fromOrientation", "fromEulerAnglesYXZ"] {
        t.set(n, lua.create_function(|_, (x, y, z): (f32, f32, f32)| Ok(CFrame { r: CFrame::yxz(x, y, z), p: Vec3::ZERO }))?)?;
    }
    t.set("fromAxisAngle", lua.create_function(|_, (a, r): (LuaVector, f32)| Ok(CFrame { r: Mat3::from_axis_angle(v3(a).normalize_or_zero(), r), p: Vec3::ZERO }))?)?;
    t.set(
        "fromMatrix",
        lua.create_function(|_, (p, x, y, z): (LuaVector, LuaVector, LuaVector, Option<LuaVector>)| {
            Ok(CFrame { r: Mat3::from_cols(v3(x), v3(y), z.map(v3).unwrap_or_else(|| v3(x).cross(v3(y)).normalize_or_zero())), p: v3(p) })
        })?,
    )?;
    t.set("lookAt", lua.create_function(|_, (p, to, up): (LuaVector, LuaVector, Option<LuaVector>)| Ok(CFrame::look(v3(p), v3(to), up.map(v3).unwrap_or(Vec3::Y))))?)?;
    t.set("lookAlong", lua.create_function(|_, (p, d, up): (LuaVector, LuaVector, Option<LuaVector>)| Ok(CFrame::look(v3(p), v3(p) + v3(d), up.map(v3).unwrap_or(Vec3::Y))))?)?;
    g.set("CFrame", t)?;

    let t = lua.create_table()?;
    t.set("new", lua.create_function(|_, (r, g, b): (Option<f32>, Option<f32>, Option<f32>)| Ok(Color3(r.unwrap_or(0.), g.unwrap_or(0.), b.unwrap_or(0.))))?)?;
    t.set("fromRGB", lua.create_function(|_, (r, g, b): (Option<f32>, Option<f32>, Option<f32>)| Ok(Color3(r.unwrap_or(0.) / 255., g.unwrap_or(0.) / 255., b.unwrap_or(0.) / 255.)))?)?;
    t.set(
        "fromHSV",
        lua.create_function(|_, (h, s, v): (f32, f32, f32)| {
            let f = |n: f32| {
                let k = (n + h * 6.0).rem_euclid(6.0);
                v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)
            };
            Ok(Color3(f(5.0), f(3.0), f(1.0)))
        })?,
    )?;
    t.set(
        "fromHex",
        lua.create_function(|_, h: Name| {
            let n = u32::from_str_radix(h.trim_start_matches('#'), 16).map_err(|_| LuaError::runtime(format!("Color3.fromHex: {h:?} isn't a hex colour", h = &*super::inst::short(&h))))?;
            Ok(Color3((n >> 16 & 255) as f32 / 255., (n >> 8 & 255) as f32 / 255., (n & 255) as f32 / 255.))
        })?,
    )?;
    g.set("Color3", t)?;

    let t = lua.create_table()?;
    t.set("new", lua.create_function(|_, (x, y): (Option<f32>, Option<f32>)| Ok(Vector2(x.unwrap_or(0.), y.unwrap_or(0.))))?)?;
    t.set("zero", Vector2(0., 0.))?;
    t.set("one", Vector2(1., 1.))?;
    g.set("Vector2", t)?;
    let t = lua.create_table()?;
    t.set("new", lua.create_function(|_, (s, o): (Option<f32>, Option<f64>)| Ok(UDim(s.unwrap_or(0.), o.unwrap_or(0.) as i32)))?)?;
    g.set("UDim", t)?;
    let t = lua.create_table()?;
    t.set(
        "new",
        lua.create_function(|lua, (a, b, c, d): (LuaValue, LuaValue, Option<f32>, Option<f64>)| {
            if a.is_userdata() {
                return Ok(UDim2(*LuaUserDataRef::<UDim>::from_lua(a, lua)?, *LuaUserDataRef::<UDim>::from_lua(b, lua)?));
            }
            Ok(UDim2(UDim(num(&a).unwrap_or(0.) as f32, num(&b).unwrap_or(0.) as i32), UDim(c.unwrap_or(0.), d.unwrap_or(0.) as i32)))
        })?,
    )?;
    t.set("fromScale", lua.create_function(|_, (x, y): (f32, f32)| Ok(UDim2(UDim(x, 0), UDim(y, 0))))?)?;
    t.set("fromOffset", lua.create_function(|_, (x, y): (f64, f64)| Ok(UDim2(UDim(0., x as i32), UDim(0., y as i32))))?)?;
    g.set("UDim2", t)?;

    // Values a script only hands on to a property: kept as the property's own type.
    let t = lua.create_table()?;
    t.set("new", lua.create_function(|_, _: LuaMultiValue| Ok(Opaque(t::Variant::PhysicalProperties(t::PhysicalProperties::Default))))?)?;
    g.set("PhysicalProperties", t)?;
    let t = lua.create_table()?;
    t.set("new", lua.create_function(|_, (a, b): (f32, Option<f32>)| Ok(Opaque(t::Variant::NumberRange(t::NumberRange::new(a, b.unwrap_or(a))))))?)?;
    g.set("NumberRange", t)?;
    let t = lua.create_table()?;
    t.set("new", lua.create_function(|lua, a: LuaMultiValue| Ok(Opaque(t::Variant::NumberSequence(number_sequence(lua, a)?))))?)?;
    g.set("NumberSequence", t)?;
    let t = lua.create_table()?;
    t.set(
        "new",
        lua.create_function(|lua, (time, value, env): (f32, f32, Option<f32>)| {
            super::inst::heap(lua, 12)?;
            Ok(Opaque(t::Variant::NumberSequence(t::NumberSequence { keypoints: vec![t::NumberSequenceKeypoint::new(time, value, env.unwrap_or(0.0))] })))
        })?,
    )?;
    g.set("NumberSequenceKeypoint", t)?;
    let t = lua.create_table()?;
    t.set("new", lua.create_function(|lua, a: LuaMultiValue| Ok(Opaque(t::Variant::ColorSequence(color_sequence(lua, a)?))))?)?;
    g.set("ColorSequence", t)?;
    let t = lua.create_table()?;
    t.set(
        "new",
        lua.create_function(|lua, (time, c): (f32, LuaUserDataRef<Color3>)| {
            super::inst::heap(lua, 16)?;
            Ok(Opaque(t::Variant::ColorSequence(t::ColorSequence { keypoints: vec![t::ColorSequenceKeypoint::new(time, t::Color3::new(c.0, c.1, c.2))] })))
        })?,
    )?;
    g.set("ColorSequenceKeypoint", t)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_colour_channels_are_cut_off_as_studio_stores_them() {
        assert_eq!((byte(0.0), byte(1.0), byte(2.0), byte(-1.0), byte(f32::NAN)), (0, 255, 255, 0, 0));
        // 0.7 * 255 = 178.5: Studio stores 178, rounding would give 179.
        assert_eq!(byte(0.7), 178);
        assert_eq!(byte(200.0 / 255.0), 200);
    }
}

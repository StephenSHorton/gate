//! `Instance` for code the viewer runs, over the run's own `WeakDom`. Properties come from the
//! reflection database. Every call into the dom checks first, so a script can't make it panic:
//! destroyed instances behave as in Roblox (their `Parent` is nil and locked, they have no
//! children) and stay in the dom, detached, until the run ends; the root and the services can't
//! be destroyed or moved. Loops over the tree look at the clock, as Luau's interrupt doesn't fire
//! inside Rust.
//!
//! What a run may take beyond Luau's own memory limit: [`World::cap`] instances and
//! [`World::byte_cap`] bytes of names, values, attributes and tags, charged when written and
//! when cloned.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use glam::{Mat3, Vec3};
use mlua::prelude::*;
use rbx_dom_weak::types::{self as t, Ref, Variant, VariantType as VT};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use rbx_reflection::{ClassTag, DataType, PropertyKind, PropertyMigration, PropertySerialization, Scriptability};

use super::types::*;
use super::{clock, Clock};

/// What a run said and what it asked for that the viewer doesn't do.
#[derive(Debug, Default, Clone)]
pub struct Notes {
    /// `print` and `warn`, cut short.
    pub printed: Vec<String>,
    pub printed_more: usize,
    /// Calls that did nothing here (`task.wait`, events), by name, with how many.
    pub quiet: BTreeMap<String, usize>,
    /// Members the viewer doesn't have.
    pub unknown: BTreeSet<String>,
    /// What can't be computed here (solid modelling).
    pub approx: BTreeSet<String>,
}

const PRINTED: usize = 50;
/// The most names kept of calls that did nothing and of members the viewer lacks, and their
/// length: a script chooses them.
const KEYS: usize = 100;
const KEY: usize = 120;

pub fn short(s: &str) -> String {
    let mut out: String = s.chars().take(KEY).collect();
    if out.len() < s.len() {
        out.push_str("...");
    }
    out
}
const PRINTED_LINE: usize = 500;

impl Notes {
    pub fn quiet(&mut self, what: &str) {
        let what = short(what);
        if self.quiet.len() < KEYS || self.quiet.contains_key(&what) {
            *self.quiet.entry(what).or_default() += 1;
        }
    }
    pub fn unknown(&mut self, what: &str) {
        if self.unknown.len() < KEYS {
            self.unknown.insert(short(what));
        }
    }
    pub fn print(&mut self, kind: &str, line: &str) {
        if self.printed.len() >= PRINTED {
            self.printed_more += 1;
            return;
        }
        let cut: String = line.chars().take(PRINTED_LINE).collect();
        let more = if cut.len() < line.len() { "..." } else { "" };
        self.printed.push(format!("{kind}: {cut}{more}"));
    }
    /// One line each, for the JSON.
    pub fn lines(&self) -> Vec<String> {
        let mut out: Vec<String> = self.printed.clone();
        if self.printed_more > 0 {
            out.push(format!("and {} more printed lines", self.printed_more));
        }
        out.extend(self.approx.iter().cloned());
        for (what, n) in &self.quiet {
            out.push(format!("{what} did nothing here ({n} call{})", if *n == 1 { "" } else { "s" }));
        }
        out.extend(self.unknown.iter().map(|u| format!("{u} isn't in the viewer")));
        out
    }
}

pub struct World {
    pub dom: WeakDom,
    ids: HashMap<Ref, i64>,
    /// Instances made so far, and how many a run may make.
    pub made: usize,
    pub cap: usize,
    /// Bytes of names, values, attributes and tags written or cloned, and how many a run may.
    pub bytes: usize,
    pub byte_cap: usize,
    destroyed: HashSet<Ref>,
    /// The root and the services: never destroyed or moved.
    pub locked: HashSet<Ref>,
    /// Services the code asked for that the tree didn't have.
    pub services_made: Vec<Ref>,
    /// Every instance that was ever without a parent: what is still so at the end goes.
    pub loose: Vec<Ref>,
    pub notes: Notes,
    /// Where paths start (a model file's staged Workspace, else the root).
    pub top: Ref,
}

pub type W = Rc<RefCell<World>>;

impl World {
    pub fn new(dom: WeakDom, cap: usize, byte_cap: usize) -> World {
        let mut locked = HashSet::new();
        locked.insert(dom.root_ref());
        for c in dom.root().children() {
            if dom.get_by_ref(*c).is_some_and(|i| is_service(&i.class)) {
                locked.insert(*c);
            }
        }
        World { dom, ids: HashMap::new(), made: 0, cap, bytes: 0, byte_cap, destroyed: HashSet::new(), locked, services_made: vec![], loose: vec![], notes: Notes::default(), top: Ref::none() }
    }

    /// Takes out everything left without a parent: destroyed instances and ones never placed.
    pub fn sweep(&mut self) {
        let root = self.dom.root_ref();
        for r in std::mem::take(&mut self.loose) {
            if r != root && self.dom.get_by_ref(r).is_some_and(|i| i.parent().is_none()) {
                self.dom.destroy(r);
            }
        }
    }

    fn charge(&mut self, n: usize) -> LuaResult<()> {
        self.bytes = self.bytes.saturating_add(n);
        if self.bytes > self.byte_cap {
            return err(format!("stopped: the code's names, text and values came to more than {} MB", self.byte_cap >> 20));
        }
        Ok(())
    }
    fn room(&self) -> usize {
        self.byte_cap.saturating_sub(self.bytes)
    }
    fn count(&mut self, n: usize) -> LuaResult<()> {
        self.made = self.made.saturating_add(n);
        if self.made > self.cap {
            return err(format!("stopped: the code made more than {} instances", self.cap));
        }
        Ok(())
    }
    fn get(&self, r: Ref) -> LuaResult<&rbx_dom_weak::Instance> {
        self.dom.get_by_ref(r).ok_or_else(|| LuaError::runtime("the instance is gone"))
    }
    fn is_destroyed(&self, r: Ref) -> bool {
        self.destroyed.contains(&r)
    }
    fn parent(&self, r: Ref) -> Ref {
        match self.dom.get_by_ref(r) {
            Some(i) if !self.is_destroyed(r) => i.parent(),
            _ => Ref::none(),
        }
    }
    fn children(&self, r: Ref) -> Vec<Ref> {
        match self.dom.get_by_ref(r) {
            Some(i) if !self.is_destroyed(r) => i.children().to_vec(),
            _ => vec![],
        }
    }
    /// `r` and everything under it, in tree order, as the dom holds them.
    fn subtree(&self, r: Ref, clock: Clock) -> LuaResult<Vec<Ref>> {
        if self.dom.get_by_ref(r).is_none() {
            return Ok(vec![]);
        }
        let mut out = vec![];
        for (k, i) in self.dom.descendants_of(r).enumerate() {
            if k % 4096 == 4095 {
                clock.check()?;
            }
            out.push(i.referent());
        }
        Ok(out)
    }
    /// What a script sees under `r`: nothing under a destroyed one.
    fn descendants(&self, r: Ref, clock: Clock) -> LuaResult<Vec<Ref>> {
        if self.is_destroyed(r) {
            return Ok(vec![]);
        }
        let mut v = self.subtree(r, clock)?;
        if !v.is_empty() {
            v.remove(0);
        }
        Ok(v)
    }
    /// Parents up to the root, nearest first.
    fn ancestors(&self, r: Ref, clock: Clock) -> LuaResult<Vec<Ref>> {
        let (mut out, mut at) = (vec![], self.parent(r));
        while at.is_some() {
            if out.len() % 4096 == 4095 {
                clock.check()?;
            }
            out.push(at);
            at = self.parent(at);
        }
        Ok(out)
    }
    fn class(&self, r: Ref) -> LuaResult<rbx_dom_weak::Ustr> {
        Ok(self.get(r)?.class)
    }
    fn name(&self, r: Ref) -> String {
        self.dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default()
    }

    fn set_parent(&mut self, r: Ref, p: Ref, clock: Clock) -> LuaResult<()> {
        let name = self.name(r);
        if self.locked.contains(&r) || self.is_destroyed(r) {
            return err(format!("The Parent property of {name} is locked"));
        }
        self.get(r)?;
        if p.is_some() {
            self.get(p)?;
        }
        // Only an instance with children can end up above itself.
        let leaf = self.get(r)?.children().is_empty() && p != r;
        if p.is_some() && !leaf {
            // The dom's own parents, destroyed or not: a circle there would hang every walk.
            let mut at = p;
            let mut k = 0usize;
            while at.is_some() {
                if at == r {
                    return err(format!("Attempt to set parent of {name} to {} would result in circular reference", self.name(p)));
                }
                k += 1;
                if k.is_multiple_of(4096) {
                    clock.check()?;
                }
                at = self.dom.get_by_ref(at).map(|i| i.parent()).unwrap_or(Ref::none());
            }
        }
        // Listed once each time it loses its parent, not on every `Parent = nil`.
        let had = self.dom.get_by_ref(r).is_some_and(|i| i.parent().is_some());
        self.dom.transfer_within(r, p);
        if p.is_none() && had {
            self.loose.push(r);
        }
        Ok(())
    }

    fn destroy(&mut self, r: Ref, clock: Clock) -> LuaResult<()> {
        if self.locked.contains(&r) {
            return err(format!("The Parent property of {} is locked", self.name(r)));
        }
        if self.dom.get_by_ref(r).is_none() || self.is_destroyed(r) {
            return Ok(());
        }
        for d in self.subtree(r, clock)? {
            self.destroyed.insert(d);
        }
        if self.dom.get_by_ref(r).is_some_and(|i| i.parent().is_some()) {
            self.dom.transfer_within(r, Ref::none());
        }
        self.loose.push(r);
        Ok(())
    }

    fn insert(&mut self, parent: Ref, b: InstanceBuilder) -> Ref {
        let r = self.dom.insert(parent, b);
        if parent.is_none() {
            self.loose.push(r);
        }
        r
    }
}

pub struct Inst(pub Ref);
type Other = LuaUserDataRef<Inst>;

/// Charges `n` bytes a script made outside Luau's own memory (a copy, a name kept in a
/// userdata) to the run's byte budget; nothing when there is no run (the datatypes' tests).
pub fn heap(lua: &Lua, n: usize) -> LuaResult<()> {
    let w = lua.app_data_ref::<W>().map(|w| w.clone());
    match w {
        Some(w) => w.borrow_mut().charge(n),
        None => Ok(()),
    }
}

fn world(lua: &Lua) -> W {
    lua.app_data_ref::<W>().expect("the run's world is set").clone()
}
fn err<T>(s: String) -> LuaResult<T> {
    Err(LuaError::runtime(s))
}
fn db() -> &'static rbx_reflection::ReflectionDatabase<'static> {
    rbx_reflection_database::get().expect("the reflection database loads")
}

pub fn is_a(class: &str, want: &str) -> bool {
    let mut c = Some(class);
    let mut k = 0;
    while let Some(n) = c {
        if n == want {
            return true;
        }
        k += 1;
        if k > 64 {
            return false;
        }
        c = db().classes.get(n).and_then(|d| d.superclass);
    }
    false
}
pub fn is_service(c: &str) -> bool {
    db().classes.get(c).is_some_and(|d| d.tags.contains(&ClassTag::Service))
}
fn default_of(class: &str, prop: &str) -> Option<Variant> {
    let mut c = db().classes.get(class);
    while let Some(d) = c {
        if let Some(v) = d.default_properties.get(prop) {
            return Some(v.clone());
        }
        c = d.superclass.and_then(|s| db().classes.get(s));
    }
    None
}

/// One userdata per instance while Luau holds it, so `==` and table keys work.
pub fn wrap(lua: &Lua, r: Ref) -> LuaResult<LuaValue> {
    if r.is_none() {
        return Ok(LuaNil);
    }
    let id = {
        let w = world(lua);
        let mut w = w.borrow_mut();
        let n = w.ids.len() as i64 + 1;
        *w.ids.entry(r).or_insert(n)
    };
    let cache: LuaTable = lua.named_registry_value("instances")?;
    let hit: LuaValue = cache.raw_get(id)?;
    if !hit.is_nil() {
        return Ok(hit);
    }
    let u = lua.create_userdata(Inst(r))?;
    cache.raw_set(id, &u)?;
    Ok(LuaValue::UserData(u))
}
fn list(lua: &Lua, v: Vec<Ref>) -> LuaResult<LuaTable> {
    let t = lua.create_table_with_capacity(v.len(), 0)?;
    for r in v {
        t.raw_push(wrap(lua, r)?)?;
    }
    Ok(t)
}

/// What a property's value weighs against the byte budget.
pub fn weight(v: &Variant) -> usize {
    32 + match v {
        Variant::String(s) => s.len(),
        Variant::BinaryString(b) => AsRef::<[u8]>::as_ref(b).len(),
        Variant::ContentId(c) => c.as_str().len(),
        Variant::Content(c) => c.as_uri().map(str::len).unwrap_or(0),
        Variant::SharedString(s) => s.data().len(),
        Variant::Attributes(a) => a.iter().map(|(k, v)| k.len() + weight(v)).sum(),
        Variant::Tags(t) => t.iter().map(|s| s.len() + 8).sum(),
        Variant::NumberSequence(s) => s.keypoints.len() * 12,
        Variant::ColorSequence(s) => s.keypoints.len() * 16,
        Variant::Font(f) => f.family.len() + f.cached_face_id.as_ref().map_or(0, String::len),
        _ => 0,
    }
}
fn instance_weight(i: &rbx_dom_weak::Instance) -> usize {
    64 + i.name.len() + i.properties.values().map(|v| 16 + weight(v)).sum::<usize>()
}

/// The property a script's name means on a class: (stored name, type). None when it isn't one.
fn prop(class: &str, name: &str, depth: usize) -> Option<(&'static str, &'static DataType<'static>, Scriptability)> {
    let mut c = db().classes.get(class);
    while let Some(d) = c {
        if let Some(p) = d.properties.get(name) {
            return match &p.kind {
                PropertyKind::Alias { alias_for } if depth < 4 => prop(class, alias_for, depth + 1).map(|(n, t, _)| (n, t, p.scriptability)),
                PropertyKind::Canonical { serialization: PropertySerialization::Migrate(m) } if depth < 4 => match m.new_property_names().first() {
                    Some(n) if *n != name => prop(class, n, depth + 1).or(Some((p.name, &p.data_type, p.scriptability))),
                    _ => Some((p.name, &p.data_type, p.scriptability)),
                },
                _ => Some((p.name, &p.data_type, p.scriptability)),
            };
        }
        c = d.superclass.and_then(|s| db().classes.get(s));
    }
    None
}
/// An old name Roblox moved to new properties (TextLabel.Font -> FontFace).
fn moved(class: &str, name: &str) -> Option<(&'static DataType<'static>, &'static PropertyMigration<'static>)> {
    let mut c = db().classes.get(class);
    while let Some(d) = c {
        if let Some(p) = d.properties.get(name) {
            return match &p.kind {
                PropertyKind::Canonical { serialization: PropertySerialization::Migrate(m) } => Some((&p.data_type, m)),
                _ => None,
            };
        }
        c = d.superclass.and_then(|s| db().classes.get(s));
    }
    None
}

fn read(w: &W, r: Ref, class: &str, name: &str) -> Option<Variant> {
    w.borrow().dom.get_by_ref(r)?.properties.get(&name.into()).cloned().or_else(|| default_of(class, name))
}
fn write(w: &W, r: Ref, name: &str, v: Variant) -> LuaResult<()> {
    let mut w = w.borrow_mut();
    // What it grows by: writing the same property again and again takes nothing more.
    let old = w.dom.get_by_ref(r).and_then(|i| i.properties.get(&name.into())).map(|o| weight(o) + name.len()).unwrap_or(0);
    w.charge((weight(&v) + name.len()).saturating_sub(old))?;
    if let Some(i) = w.dom.get_by_ref_mut(r) {
        i.properties.insert(name.into(), v);
    }
    Ok(())
}

pub fn to_lua(lua: &Lua, v: &Variant, ty: Option<&str>) -> LuaResult<LuaValue> {
    Ok(match v {
        Variant::Bool(b) => LuaValue::Boolean(*b),
        Variant::Int32(n) => LuaValue::Number(*n as f64),
        Variant::Int64(n) => LuaValue::Number(*n as f64),
        Variant::Float32(n) => LuaValue::Number(*n as f64),
        Variant::Float64(n) => LuaValue::Number(*n),
        Variant::String(s) => s.as_str().into_lua(lua)?,
        Variant::BinaryString(s) => LuaValue::String(lua.create_string(AsRef::<[u8]>::as_ref(s))?),
        Variant::ContentId(s) => s.as_str().into_lua(lua)?,
        Variant::Content(c) => c.as_uri().unwrap_or("").into_lua(lua)?,
        Variant::Vector3(a) => LuaValue::Vector(LuaVector::new(a.x, a.y, a.z)),
        Variant::CFrame(c) | Variant::OptionalCFrame(Some(c)) => CFrame::from_dom(c).into_lua(lua)?,
        Variant::OptionalCFrame(None) | Variant::PhysicalProperties(t::PhysicalProperties::Default) => LuaNil,
        Variant::Color3(c) => Color3(c.r, c.g, c.b).into_lua(lua)?,
        Variant::Color3uint8(c) => Color3(c.r as f32 / 255., c.g as f32 / 255., c.b as f32 / 255.).into_lua(lua)?,
        Variant::Vector2(a) => Vector2(a.x, a.y).into_lua(lua)?,
        Variant::UDim(a) => UDim(a.scale, a.offset).into_lua(lua)?,
        Variant::UDim2(a) => UDim2(UDim(a.x.scale, a.x.offset), UDim(a.y.scale, a.y.offset)).into_lua(lua)?,
        Variant::Enum(e) => enum_value(lua, ty.unwrap_or(""), e.to_u32())?,
        Variant::EnumItem(e) => enum_value(lua, &e.ty, e.value)?,
        Variant::Ref(r) => {
            let there = world(lua).borrow().dom.get_by_ref(*r).is_some();
            if there {
                wrap(lua, *r)?
            } else {
                LuaNil
            }
        }
        o => {
            // A copy outside Luau's memory: what it holds on the heap is charged.
            let heap = weight(o) - 32;
            if heap > 0 {
                world(lua).borrow_mut().charge(heap)?;
            }
            Opaque(o.clone()).into_lua(lua)?
        }
    })
}

/// A script's value as the property's type (`ty` None = an attribute: the value's own type).
/// `store` is the type the files hold it as, when that differs (a part's Color is bytes).
/// Strings longer than `room` aren't copied out of Luau.
fn from_lua(v: LuaValue, ty: Option<&DataType>, store: Option<VT>, room: usize) -> Result<Variant, String> {
    let got = match &v {
        LuaValue::UserData(u) => u.type_name().ok().map(|s| s.to_string_lossy()).unwrap_or_else(|| "userdata".into()),
        o => o.type_name().to_string(),
    };
    let want = match ty {
        Some(DataType::Enum(e)) => format!("Enum.{e}"),
        Some(DataType::Value(t)) => format!("{t:?}"),
        _ => "an attribute value".into(),
    };
    let bad = || Err(format!("{want} expected, got {got}"));
    if let Some(DataType::Enum(e)) = ty {
        let n = match &v {
            LuaValue::UserData(u) => u.borrow::<EnumItem>().ok().filter(|i| i.ty == *e).map(|i| i.value),
            LuaValue::String(s) => db().enums.get(*e).and_then(|d| d.items.get(s.to_string_lossy().as_str()).copied()),
            // A number only when it is one of the enum's items, as in Roblox.
            o => num(o).filter(|n| n.fract() == 0.0 && (0.0..=u32::MAX as f64).contains(n)).map(|n| n as u32).filter(|n| db().enums.get(*e).is_some_and(|d| d.items.values().any(|v| v == n))),
        };
        return match n {
            Some(n) => Ok(Variant::Enum(t::Enum::from_u32(n))),
            None => bad(),
        };
    }
    let vt = match ty {
        Some(DataType::Value(t)) => Some(store.unwrap_or(*t)),
        _ => None,
    };
    if let Some(n) = num(&v) {
        return match vt {
            None | Some(VT::Float64) => Ok(Variant::Float64(n)),
            Some(VT::Float32) => Ok(Variant::Float32(n as f32)),
            Some(VT::Int32) => Ok(Variant::Int32(n as i32)),
            Some(VT::Int64) => Ok(Variant::Int64(n as i64)),
            Some(VT::String) => Ok(Variant::String(n.to_string())),
            _ => bad(),
        };
    }
    match &v {
        LuaValue::Boolean(b) if matches!(vt, None | Some(VT::Bool)) => Ok(Variant::Bool(*b)),
        LuaValue::String(s) => {
            if s.as_bytes().len() > room {
                return Err(format!("stopped: the code's names, text and values came to more than the run may keep (a string of {} bytes)", s.as_bytes().len()));
            }
            match vt {
                None | Some(VT::String) => Ok(Variant::String(s.to_string_lossy())),
                Some(VT::ContentId) => Ok(Variant::ContentId(s.to_string_lossy().into())),
                Some(VT::Content) => Ok(Variant::Content(t::Content::from_uri(s.to_string_lossy()))),
                Some(VT::BinaryString) => Ok(Variant::BinaryString(s.as_bytes().to_vec().into())),
                _ => bad(),
            }
        }
        LuaValue::Vector(a) if matches!(vt, None | Some(VT::Vector3)) => Ok(Variant::Vector3(t::Vector3::new(a.x(), a.y(), a.z()))),
        LuaValue::Nil => match vt {
            Some(VT::Ref) => Ok(Variant::Ref(Ref::none())),
            Some(VT::PhysicalProperties) => Ok(Variant::PhysicalProperties(t::PhysicalProperties::Default)),
            Some(VT::OptionalCFrame) => Ok(Variant::OptionalCFrame(None)),
            _ => bad(),
        },
        LuaValue::UserData(u) => {
            if let Ok(c) = u.borrow::<CFrame>() {
                return match vt {
                    Some(VT::OptionalCFrame) => Ok(Variant::OptionalCFrame(Some(c.to_dom()))),
                    None | Some(VT::CFrame) => Ok(Variant::CFrame(c.to_dom())),
                    _ => bad(),
                };
            }
            if let Ok(c) = u.borrow::<Color3>() {
                return match vt {
                    Some(VT::Color3uint8) => Ok(Variant::Color3uint8(t::Color3uint8::new(byte(c.0), byte(c.1), byte(c.2)))),
                    None | Some(VT::Color3) => Ok(Variant::Color3(t::Color3::new(c.0, c.1, c.2))),
                    _ => bad(),
                };
            }
            if let (Ok(i), Some(VT::Ref)) = (u.borrow::<Inst>(), vt) {
                return Ok(Variant::Ref(i.0));
            }
            if let (Ok(a), None | Some(VT::Vector2)) = (u.borrow::<Vector2>(), vt) {
                return Ok(Variant::Vector2(t::Vector2::new(a.0, a.1)));
            }
            if let (Ok(a), None | Some(VT::UDim)) = (u.borrow::<UDim>(), vt) {
                return Ok(Variant::UDim(t::UDim::new(a.0, a.1)));
            }
            if let (Ok(a), None | Some(VT::UDim2)) = (u.borrow::<UDim2>(), vt) {
                return Ok(Variant::UDim2(t::UDim2::new(t::UDim::new(a.0 .0, a.0 .1), t::UDim::new(a.1 .0, a.1 .1))));
            }
            if let (Ok(e), None) = (u.borrow::<EnumItem>(), vt) {
                return Ok(Variant::EnumItem(t::EnumItem { ty: e.ty.into(), value: e.value }));
            }
            if let Ok(o) = u.borrow::<Opaque>() {
                if vt.is_none_or(|t| t == o.0.ty()) {
                    return Ok(o.0.clone());
                }
            }
            bad()
        }
        _ => bad(),
    }
}

/// Position/Orientation are views of CFrame on parts and attachments.
fn spatial(class: &str, name: &str) -> bool {
    matches!(name, "Position" | "Orientation" | "Rotation") && (is_a(class, "BasePart") || is_a(class, "Attachment"))
}
fn cframe(w: &W, r: Ref, class: &str) -> CFrame {
    match read(w, r, class, "CFrame") {
        Some(Variant::CFrame(c)) => CFrame::from_dom(&c),
        _ => CFrame::ID,
    }
}
/// A part's pivot: its CFrame and PivotOffset.
fn part_pivot(w: &W, r: Ref, class: &str) -> CFrame {
    let off = match read(w, r, class, "PivotOffset") {
        Some(Variant::CFrame(c)) => CFrame::from_dom(&c),
        _ => CFrame::ID,
    };
    cframe(w, r, class).mul(&off)
}
/// An instance's pivot. Not recursive: a model's PrimaryPart counts only when it is a part.
fn pivot(w: &W, r: Ref, clock: Clock) -> LuaResult<CFrame> {
    let class = w.borrow().class(r)?;
    if is_a(&class, "BasePart") {
        return Ok(part_pivot(w, r, &class));
    }
    if let Some(Variant::Ref(p)) = read(w, r, &class, "PrimaryPart") {
        let pc = w.borrow().dom.get_by_ref(p).map(|i| i.class);
        if let Some(pc) = pc.filter(|c| is_a(c, "BasePart")) {
            return Ok(part_pivot(w, p, &pc));
        }
    }
    if let Some(Variant::OptionalCFrame(Some(c))) = read(w, r, &class, "WorldPivotData") {
        return Ok(CFrame::from_dom(&c));
    }
    let (lo, hi) = bounds(w, r, clock)?;
    Ok(CFrame { r: Mat3::IDENTITY, p: if lo.x > hi.x { Vec3::ZERO } else { (lo + hi) / 2. } })
}
/// The world box around the parts at and under `r`.
fn bounds(w: &W, r: Ref, clock: Clock) -> LuaResult<(Vec3, Vec3)> {
    let all = { w.borrow().descendants(r, clock)? };
    let (mut lo, mut hi) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
    let w = w.borrow();
    for (k, d) in std::iter::once(r).chain(all).enumerate() {
        if k % 4096 == 4095 {
            clock.check()?;
        }
        let Some(i) = w.dom.get_by_ref(d) else { continue };
        if !is_a(&i.class, "BasePart") {
            continue;
        }
        let s = match i.properties.get(&"Size".into()).cloned().or_else(|| default_of(&i.class, "Size")) {
            Some(Variant::Vector3(s)) => s,
            _ => continue,
        };
        let c = match i.properties.get(&"CFrame".into()) {
            Some(Variant::CFrame(c)) => CFrame::from_dom(c),
            _ => CFrame::ID,
        };
        let h = Vec3::new(s.x, s.y, s.z) / 2.;
        let e = c.r.x_axis.abs() * h.x + c.r.y_axis.abs() * h.y + c.r.z_axis.abs() * h.z;
        (lo, hi) = (lo.min(c.p - e), hi.max(c.p + e));
    }
    Ok((lo, hi))
}
/// Moves every part and model pivot at and under `r` by `by` (as `PivotTo` and a generator's
/// results do).
pub fn move_all(w: &W, r: Ref, by: &CFrame, clock: Clock) -> LuaResult<()> {
    let all = { w.borrow().subtree(r, clock)? };
    for (k, d) in all.into_iter().enumerate() {
        if k % 4096 == 4095 {
            clock.check()?;
        }
        let Ok(class) = w.borrow().class(d) else { continue };
        if is_a(&class, "BasePart") {
            let c = cframe(w, d, &class);
            write(w, d, "CFrame", Variant::CFrame(by.mul(&c).to_dom()))?;
        } else {
            // Read first: the borrow ends before the write.
            let at = w.borrow().dom.get_by_ref(d).and_then(|i| i.properties.get(&"WorldPivotData".into()).cloned());
            if let Some(Variant::OptionalCFrame(Some(c))) = at {
                write(w, d, "WorldPivotData", Variant::OptionalCFrame(Some(by.mul(&CFrame::from_dom(&c)).to_dom())))?;
            }
        }
    }
    Ok(())
}

fn attrs(w: &W, r: Ref) -> t::Attributes {
    match w.borrow().dom.get_by_ref(r).and_then(|i| i.properties.get(&"Attributes".into()).cloned()) {
        Some(Variant::Attributes(a)) => a,
        _ => t::Attributes::new(),
    }
}
fn tags(w: &W, r: Ref) -> Vec<String> {
    match w.borrow().dom.get_by_ref(r).and_then(|i| i.properties.get(&"Tags".into()).cloned()) {
        Some(Variant::Tags(a)) => a.iter().map(str::to_string).collect(),
        _ => vec![],
    }
}
fn find(w: &W, r: Ref, deep: bool, f: impl Fn(&rbx_dom_weak::Instance) -> bool, clock: Clock) -> LuaResult<Ref> {
    let w = w.borrow();
    let all = if deep { w.descendants(r, clock)? } else { w.children(r) };
    Ok(all.into_iter().find(|c| w.dom.get_by_ref(*c).is_some_and(&f)).unwrap_or(Ref::none()))
}
fn up(w: &W, r: Ref, f: impl Fn(&rbx_dom_weak::Instance) -> bool, clock: Clock) -> LuaResult<Ref> {
    let w = w.borrow();
    Ok(w.ancestors(r, clock)?.into_iter().find(|a| w.dom.get_by_ref(*a).is_some_and(&f)).unwrap_or(Ref::none()))
}

/// Events: there to connect to, never fired.
pub struct Signal(pub String);
pub struct Connection;
const EVENTS: [&str; 16] = [
    "Changed",
    "ChildAdded",
    "ChildRemoved",
    "DescendantAdded",
    "DescendantRemoving",
    "AncestryChanged",
    "AttributeChanged",
    "Destroying",
    "Touched",
    "TouchEnded",
    "Heartbeat",
    "Stepped",
    "RenderStepped",
    "PreSimulation",
    "PostSimulation",
    "Completed",
];

impl LuaUserData for Signal {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "RBXScriptSignal");
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        for n in ["Connect", "Once", "ConnectParallel"] {
            m.add_method(n, move |lua, s, _: LuaMultiValue| {
                world(lua).borrow_mut().notes.quiet(&format!("{}:{n}", s.0));
                Ok(Connection)
            });
        }
        m.add_method("Wait", |lua, s, ()| {
            world(lua).borrow_mut().notes.quiet(&format!("{}:Wait", s.0));
            Ok(())
        });
    }
}
impl LuaUserData for Connection {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "RBXScriptConnection");
        f.add_field_method_get("Connected", |_, _| Ok(false));
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_method("Disconnect", |_, _, ()| Ok(()));
    }
}

/// What a call that plays something gives back: every method does nothing.
pub struct Nothing(pub String);
impl LuaUserData for Nothing {
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(LuaMetaMethod::Index, |lua, n, k: Name| {
            if EVENTS.contains(&&*k) {
                return Signal(format!("{}.{k}", n.0)).into_lua(lua);
            }
            let what = format!("{}:{k}", n.0);
            heap(lua, what.len())?;
            lua.create_function(move |lua, _: LuaMultiValue| {
                world(lua).borrow_mut().notes.quiet(&what);
                Ok(())
            })
            .map(LuaValue::Function)
        });
    }
}

fn class_of(lua: &Lua, i: &Inst) -> LuaResult<rbx_dom_weak::Ustr> {
    world(lua).borrow().class(i.0)
}
fn not_member<T>(lua: &Lua, name: &str, class: &str) -> LuaResult<T> {
    world(lua).borrow_mut().notes.unknown(&format!("{class}.{}", short(name)));
    err(format!("{} is not a valid member of {class}", short(name)))
}
/// A member's name; one longer than any name is no member, and isn't copied out of Luau.
fn key(lua: &Lua, i: &Inst, name: &LuaString) -> LuaResult<String> {
    if name.as_bytes().len() > 1000 {
        let class = class_of(lua, i)?;
        return not_member(lua, &short_lua(name), &class);
    }
    Ok(name.to_string_lossy())
}
/// A name from the script, cut before it is copied out of Luau.
fn short_lua(s: &LuaString) -> String {
    let b = s.as_bytes();
    short(&String::from_utf8_lossy(&b[..b.len().min(KEY * 4)]))
}
fn want(lua: &Lua, i: &Inst, class: &str, name: &str) -> LuaResult<()> {
    let c = class_of(lua, i)?;
    if c != class {
        return not_member(lua, name, &c);
    }
    Ok(())
}
fn string_arg(lua: &Lua, s: &LuaString) -> LuaResult<String> {
    let room = world(lua).borrow().room();
    if s.as_bytes().len() > room {
        return err(format!("stopped: the code's names, text and values came to more than the run may keep (a string of {} bytes)", s.as_bytes().len()));
    }
    Ok(s.to_string_lossy())
}
/// A Roblox attribute name: up to 100 letters, digits and underscores.
fn attribute_name(n: &str) -> LuaResult<()> {
    if n.is_empty() || n.len() > 100 || !n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') || n.starts_with("RBX") {
        return err(format!("{:?} isn't a valid attribute name", n.chars().take(120).collect::<String>()));
    }
    Ok(())
}

impl LuaUserData for Inst {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "Instance");
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(LuaMetaMethod::ToString, |lua, i, ()| Ok(world(lua).borrow().name(i.0)));
        m.add_meta_method(LuaMetaMethod::Eq, |_, a, b: Other| Ok(a.0 == b.0));
        m.add_meta_method(LuaMetaMethod::Index, |lua, i, name: LuaString| {
            let name = key(lua, i, &name)?;
            let w = world(lua);
            let class = w.borrow().class(i.0)?;
            match name.as_str() {
                "ClassName" => return class.as_str().into_lua(lua),
                "Name" => return w.borrow().name(i.0).into_lua(lua),
                "Parent" => {
                    let p = w.borrow().parent(i.0);
                    return wrap(lua, p);
                }
                "Workspace" | "workspace" if class == "DataModel" => {
                    let r = find(&w, i.0, false, |c| c.class == "Workspace", clock(lua))?;
                    return wrap(lua, r);
                }
                n if EVENTS.contains(&n) => return Signal(format!("{class}.{n}")).into_lua(lua),
                _ => {}
            }
            if spatial(&class, &name) {
                let c = cframe(&w, i.0, &class);
                return Ok(LuaValue::Vector(if name == "Position" {
                    lv(c.p)
                } else {
                    let (x, y, z) = c.to_yxz();
                    lv(Vec3::new(x, y, z) * (180. / std::f32::consts::PI))
                }));
            }
            if let Some((stored, ty, can)) = prop(&class, &name, 0) {
                // As in Roblox: what scripts can't read isn't there for them (Attributes, Tags).
                if matches!(can, Scriptability::None | Scriptability::Write) || matches!(ty, DataType::Value(VT::Attributes | VT::Tags | VT::SharedString)) {
                    return not_member(lua, &name, &class);
                }
                let en = match ty {
                    DataType::Enum(e) => Some(*e),
                    _ => None,
                };
                return match read(&w, i.0, &class, stored) {
                    Some(v) => to_lua(lua, &v, en),
                    None => Ok(LuaNil),
                };
            }
            let c = find(&w, i.0, false, |c| c.name == name, clock(lua))?;
            if c.is_some() {
                return wrap(lua, c);
            }
            not_member(lua, &name, &class)
        });
        m.add_meta_method(LuaMetaMethod::NewIndex, |lua, i, (name, v): (LuaString, LuaValue)| {
            let name = key(lua, i, &name)?;
            let w = world(lua);
            let class = w.borrow().class(i.0)?;
            match name.as_str() {
                "Name" => {
                    let s = match &v {
                        LuaValue::String(s) => string_arg(lua, s)?,
                        o => match num(o) {
                            Some(n) => n.to_string(),
                            None => return err(format!("Name wants a string, got {}", o.type_name())),
                        },
                    };
                    let mut w = w.borrow_mut();
                    if w.locked.contains(&i.0) && i.0 == w.dom.root_ref() {
                        return Ok(());
                    }
                    let old = w.name(i.0).len();
                    w.charge(s.len().saturating_sub(old))?;
                    if let Some(inst) = w.dom.get_by_ref_mut(i.0) {
                        inst.name = s;
                    }
                    return Ok(());
                }
                "Parent" => {
                    let p = match &v {
                        LuaValue::Nil => Ref::none(),
                        v => v.as_userdata().and_then(|u| u.borrow::<Inst>().ok().map(|x| x.0)).ok_or_else(|| LuaError::runtime("Parent wants an Instance or nil"))?,
                    };
                    return w.borrow_mut().set_parent(i.0, p, clock(lua));
                }
                "ClassName" => return err("Unable to assign property ClassName. Property is read only".into()),
                _ => {}
            }
            if spatial(&class, &name) {
                let a = v3(LuaVector::from_lua(v, lua)?);
                let mut c = cframe(&w, i.0, &class);
                if name == "Position" {
                    c.p = a
                } else {
                    let a = a * (std::f32::consts::PI / 180.);
                    c.r = CFrame::yxz(a.x, a.y, a.z)
                }
                return write(&w, i.0, "CFrame", Variant::CFrame(c.to_dom()));
            }
            let room = w.borrow().room();
            if let Some((ty, m)) = moved(&class, &name) {
                let v = from_lua(v, Some(ty), None, room).map_err(|e| LuaError::runtime(format!("{class}.{name}: {e}")))?;
                // rbx_reflection 7's font move knows fonts 0-45; others keep the old name.
                match m.perform(&v) {
                    Ok(v) => {
                        for n in m.new_property_names() {
                            write(&w, i.0, n, v.clone())?;
                        }
                    }
                    Err(_) => write(&w, i.0, &name, v)?,
                }
                return Ok(());
            }
            let Some((stored, ty, can)) = prop(&class, &name, 0) else {
                return not_member(lua, &name, &class);
            };
            if matches!(can, Scriptability::Read | Scriptability::None) {
                return err(format!("Unable to assign property {name}. Property is read only"));
            }
            if name == "PrimaryPart" {
                if let Some(Ok(p)) = v.as_userdata().map(|u| u.borrow::<Inst>()) {
                    let pc = w.borrow().class(p.0)?;
                    if !is_a(&pc, "BasePart") {
                        return err(format!("{class}.PrimaryPart wants a BasePart, got a {pc}"));
                    }
                }
            }
            let store = match (default_of(&class, stored), ty) {
                (Some(d), DataType::Value(_)) => Some(d.ty()),
                _ => None,
            };
            let mut v = from_lua(v, Some(ty), store, room).map_err(|e| LuaError::runtime(format!("{class}.{name}: {e}")))?;
            // Roblox holds a part's size to 0.001-2048 studs on each axis.
            if let (Variant::Vector3(s), "Size") = (&mut v, stored) {
                if is_a(&class, "BasePart") {
                    for k in [&mut s.x, &mut s.y, &mut s.z] {
                        *k = if k.is_nan() { 0.001 } else { k.clamp(0.001, 2048.0) };
                    }
                }
            }
            if let Variant::Ref(r) = v {
                if r.is_some() {
                    w.borrow().get(r)?;
                }
            }
            write(&w, i.0, stored, v)
        });

        m.add_method("IsA", |lua, i, c: Name| Ok(is_a(&class_of(lua, i)?, &c)));
        m.add_method("GetChildren", |lua, i, ()| {
            let v = world(lua).borrow().children(i.0);
            list(lua, v)
        });
        m.add_method("GetDescendants", |lua, i, ()| {
            let v = world(lua).borrow().descendants(i.0, clock(lua))?;
            list(lua, v)
        });
        m.add_method("FindFirstChild", |lua, i, (n, d): (Name, Option<bool>)| {
            let r = find(&world(lua), i.0, d == Some(true), |c| c.name == *n, clock(lua))?;
            wrap(lua, r)
        });
        m.add_method("WaitForChild", |lua, i, (n, t): (Name, Option<f64>)| {
            let r = find(&world(lua), i.0, false, |c| c.name == *n, clock(lua))?;
            if r.is_none() && t.is_none() {
                return err(format!("WaitForChild(\"{n}\") would wait forever: no child of that name, and the viewer runs nothing else"));
            }
            wrap(lua, r)
        });
        m.add_method("FindFirstChildOfClass", |lua, i, n: Name| {
            let r = find(&world(lua), i.0, false, |c| c.class == *n, clock(lua))?;
            wrap(lua, r)
        });
        m.add_method("FindFirstChildWhichIsA", |lua, i, (n, d): (Name, Option<bool>)| {
            let r = find(&world(lua), i.0, d == Some(true), |c| is_a(&c.class, &n), clock(lua))?;
            wrap(lua, r)
        });
        m.add_method("FindFirstDescendant", |lua, i, n: Name| {
            let r = find(&world(lua), i.0, true, |c| c.name == *n, clock(lua))?;
            wrap(lua, r)
        });
        m.add_method("FindFirstAncestor", |lua, i, n: Name| {
            let r = up(&world(lua), i.0, |c| c.name == *n, clock(lua))?;
            wrap(lua, r)
        });
        m.add_method("FindFirstAncestorOfClass", |lua, i, n: Name| {
            let r = up(&world(lua), i.0, |c| c.class == *n, clock(lua))?;
            wrap(lua, r)
        });
        m.add_method("FindFirstAncestorWhichIsA", |lua, i, n: Name| {
            let r = up(&world(lua), i.0, |c| is_a(&c.class, &n), clock(lua))?;
            wrap(lua, r)
        });
        m.add_method("IsDescendantOf", |lua, i, o: Other| Ok(world(lua).borrow().ancestors(i.0, clock(lua))?.contains(&o.0)));
        m.add_method("IsAncestorOf", |lua, i, o: Other| Ok(world(lua).borrow().ancestors(o.0, clock(lua))?.contains(&i.0)));
        m.add_method("GetFullName", |lua, i, ()| {
            let w = world(lua);
            let w = w.borrow();
            let root = w.dom.root_ref();
            let mut names: Vec<String> = vec![];
            let mut size = 0usize;
            for a in std::iter::once(i.0).chain(w.ancestors(i.0, clock(lua))?) {
                if a == root {
                    break;
                }
                let n = w.name(a);
                size += n.len() + 1;
                if size > 1 << 20 {
                    return err("GetFullName: the name would be over 1 MB".into());
                }
                names.push(n);
            }
            names.reverse();
            Ok(names.join("."))
        });
        m.add_method("Clone", |lua, i, ()| {
            let w = world(lua);
            let c = clock(lua);
            let r = {
                let mut w = w.borrow_mut();
                let inst = w.get(i.0)?;
                if matches!(inst.properties.get(&"Archivable".into()), Some(Variant::Bool(false))) {
                    return Ok(LuaNil);
                }
                if w.is_destroyed(i.0) {
                    // Its children were destroyed with it: a copy of it alone.
                    let b = InstanceBuilder::new(inst.class).with_name(inst.name.clone()).with_properties(inst.properties.iter().map(|(k, v)| (*k, v.clone())));
                    let weight = instance_weight(inst);
                    w.count(1)?;
                    w.charge(weight)?;
                    w.insert(Ref::none(), b)
                } else {
                    let all = w.subtree(i.0, c)?;
                    let mut weight = 0usize;
                    for (k, d) in all.iter().enumerate() {
                        if k % 4096 == 4095 {
                            c.check()?;
                        }
                        weight = weight.saturating_add(w.dom.get_by_ref(*d).map(instance_weight).unwrap_or(0));
                    }
                    w.count(all.len())?;
                    w.charge(weight)?;
                    let r = w.dom.clone_within(i.0);
                    w.loose.push(r);
                    r
                }
            };
            wrap(lua, r)
        });
        for n in ["Destroy", "Remove"] {
            m.add_method(n, |lua, i, ()| world(lua).borrow_mut().destroy(i.0, clock(lua)));
        }
        m.add_method("ClearAllChildren", |lua, i, ()| {
            let w = world(lua);
            let mut w = w.borrow_mut();
            for c in w.children(i.0) {
                if !w.locked.contains(&c) {
                    w.destroy(c, clock(lua))?;
                }
            }
            Ok(())
        });
        m.add_method("GetAttribute", |lua, i, n: Name| {
            let v = match world(lua).borrow().dom.get_by_ref(i.0).and_then(|x| x.properties.get(&"Attributes".into())) {
                Some(Variant::Attributes(a)) => a.get(&*n).cloned(),
                _ => None,
            };
            match v {
                Some(v) => to_lua(lua, &v, None),
                None => Ok(LuaNil),
            }
        });
        m.add_method("GetAttributes", |lua, i, ()| {
            let t = lua.create_table()?;
            for (k, v) in attrs(&world(lua), i.0).iter() {
                t.raw_set(k.as_str(), to_lua(lua, v, None)?)?;
            }
            Ok(t)
        });
        m.add_method("SetAttribute", |lua, i, (n, v): (Name, LuaValue)| {
            attribute_name(&n)?;
            let w = world(lua);
            let new = if v.is_nil() {
                None
            } else {
                if matches!(&v, LuaValue::UserData(u) if u.borrow::<Inst>().is_ok()) {
                    return err(format!("SetAttribute: {n}: an Instance can't be an attribute"));
                }
                let room = w.borrow().room();
                Some(from_lua(v, None, None, room).map_err(|e| LuaError::runtime(format!("SetAttribute {n}: {e}")))?)
            };
            let mut w = w.borrow_mut();
            w.get(i.0)?;
            // Changed in place: copying the whole map for each would take time in square.
            let old = match w.dom.get_by_ref(i.0).and_then(|x| x.properties.get(&"Attributes".into())) {
                Some(Variant::Attributes(a)) => a.get(&*n).map(|o| n.len() + weight(o)).unwrap_or(0),
                _ => 0,
            };
            if let Some(v) = &new {
                w.charge((n.len() + weight(v)).saturating_sub(old))?;
            }
            let Some(inst) = w.dom.get_by_ref_mut(i.0) else { return Ok(()) };
            let slot = inst.properties.entry("Attributes".into()).or_insert_with(|| Variant::Attributes(t::Attributes::new()));
            if !matches!(slot, Variant::Attributes(_)) {
                *slot = Variant::Attributes(t::Attributes::new());
            }
            if let Variant::Attributes(a) = slot {
                match new {
                    Some(v) => {
                        a.insert(n.0, v);
                    }
                    None => {
                        a.remove(&*n);
                    }
                }
            }
            Ok(())
        });
        for (m_name, what) in [("GetAttributeChangedSignal", "AttributeChanged"), ("GetPropertyChangedSignal", "Changed")] {
            m.add_method(m_name, move |lua, _, n: LuaString| {
                let s = format!("{what} {}", short_lua(&n));
                heap(lua, s.len())?;
                Ok(Signal(s))
            });
        }
        // Instance:AddTag(tag), and CollectionService:AddTag(instance, tag).
        m.add_method("AddTag", |lua, i, (a, b): (LuaValue, Option<LuaString>)| {
            let (r, n) = tag_args(lua, i, a, b)?;
            let w = world(lua);
            let mut v = tags(&w, r);
            if !v.contains(&n) {
                w.borrow_mut().charge(n.len() + 8)?;
                v.push(n);
            }
            write(&w, r, "Tags", Variant::Tags(v.into()))
        });
        m.add_method("RemoveTag", |lua, i, (a, b): (LuaValue, Option<LuaString>)| {
            let (r, n) = tag_args(lua, i, a, b)?;
            let w = world(lua);
            let mut v = tags(&w, r);
            v.retain(|t| *t != n);
            write(&w, r, "Tags", Variant::Tags(v.into()))
        });
        m.add_method("HasTag", |lua, i, (a, b): (LuaValue, Option<LuaString>)| {
            let (r, n) = tag_args(lua, i, a, b)?;
            Ok(tags(&world(lua), r).contains(&n))
        });
        m.add_method("GetTags", |lua, i, a: Option<Other>| Ok(tags(&world(lua), a.map(|a| a.0).unwrap_or(i.0))));
        m.add_method("GetTagged", |lua, i, n: Name| {
            want(lua, i, "CollectionService", "GetTagged")?;
            let w = world(lua);
            let v = {
                let w = w.borrow();
                let root = w.dom.root_ref();
                let all = w.descendants(root, clock(lua))?;
                all.into_iter()
                    .filter(|r| matches!(w.dom.get_by_ref(*r).and_then(|i| i.properties.get(&"Tags".into())), Some(Variant::Tags(t)) if t.iter().any(|x| x == &*n)))
                    .collect()
            };
            list(lua, v)
        });
        m.add_method("SetPrimaryPartCFrame", |lua, i, to: LuaUserDataRef<CFrame>| pivot_to(lua, i, &to));
        // A generator's output folder sets its ProceduralModel's PrimaryPart.
        m.add_method("SetPrimaryPart", |lua, i, p: Option<Other>| {
            want(lua, i, "GeneratedFolder", "SetPrimaryPart")?;
            let w = world(lua);
            let up = w.borrow().parent(i.0);
            if up.is_none() {
                return Ok(());
            }
            let to = match p {
                Some(p) => {
                    let c = w.borrow().class(p.0)?;
                    if !is_a(&c, "BasePart") {
                        return err(format!("SetPrimaryPart wants a BasePart, got a {c}"));
                    }
                    p.0
                }
                None => Ref::none(),
            };
            write(&w, up, "PrimaryPart", Variant::Ref(to))
        });
        m.add_method("GetPivot", |lua, i, ()| pivot(&world(lua), i.0, clock(lua)));
        m.add_method("PivotTo", |lua, i, to: LuaUserDataRef<CFrame>| pivot_to(lua, i, &to));
        m.add_method("GetBoundingBox", |lua, i, ()| {
            let (lo, hi) = bounds(&world(lua), i.0, clock(lua))?;
            if lo.x > hi.x {
                return Ok((CFrame::ID, lv(Vec3::ZERO)));
            }
            Ok((CFrame { r: Mat3::IDENTITY, p: (lo + hi) / 2. }, lv(hi - lo)))
        });
        m.add_method("GetExtentsSize", |lua, i, ()| {
            let (lo, hi) = bounds(&world(lua), i.0, clock(lua))?;
            Ok(lv(if lo.x > hi.x { Vec3::ZERO } else { hi - lo }))
        });
        for n in ["GetService", "FindService"] {
            m.add_method(n, move |lua, i, s: Name| {
                let w = world(lua);
                let class = w.borrow().class(i.0)?;
                if class != "DataModel" {
                    return not_member(lua, n, &class);
                }
                if !is_service(&s) {
                    return err(format!("'{s}' is not a valid Service name"));
                }
                let mut r = find(&w, i.0, false, |c| c.class == *s, clock(lua))?;
                if r.is_none() && n == "GetService" {
                    let mut w = w.borrow_mut();
                    r = w.dom.insert(i.0, InstanceBuilder::new(&*s));
                    w.locked.insert(r);
                    w.services_made.push(r);
                }
                wrap(lua, r)
            });
        }
        for (n, v) in [("IsRunning", false), ("IsRunMode", false), ("IsClient", false), ("IsStudio", true), ("IsEdit", true), ("IsServer", true)] {
            m.add_method(n, move |lua, i, ()| {
                want(lua, i, "RunService", n)?;
                Ok(v)
            });
        }
        m.add_method("Create", |lua, i, _: LuaMultiValue| {
            want(lua, i, "TweenService", "Create")?;
            Ok(Nothing("Tween".into()))
        });
        // Solid modelling can't be computed here: an error the code's own fallback can catch.
        for n in ["IntersectAsync", "SubtractAsync", "UnionAsync"] {
            m.add_method(n, move |lua, _, _: LuaMultiValue| -> LuaResult<()> {
                world(lua).borrow_mut().notes.approx.insert(format!("{n}: solid modelling isn't computed in the viewer, so the code's own fallback (if it has one) is drawn"));
                err(format!("{n}: solid modelling isn't available in the viewer"))
            });
        }
    }
}

/// `(instance, tag)` from `x:AddTag(tag)` or `CollectionService:AddTag(x, tag)`.
fn tag_args(lua: &Lua, i: &Inst, a: LuaValue, b: Option<LuaString>) -> LuaResult<(Ref, String)> {
    match (a, b) {
        (LuaValue::UserData(u), Some(t)) => Ok((u.borrow::<Inst>()?.0, string_arg(lua, &t)?)),
        (LuaValue::String(t), None) => Ok((i.0, string_arg(lua, &t)?)),
        _ => err("a tag wants a string".into()),
    }
}

fn pivot_to(lua: &Lua, i: &Inst, to: &CFrame) -> LuaResult<()> {
    let (w, c) = (world(lua), clock(lua));
    let class = w.borrow().class(i.0)?;
    if is_a(&class, "BasePart") {
        let off = match read(&w, i.0, &class, "PivotOffset") {
            Some(Variant::CFrame(c)) => CFrame::from_dom(&c),
            _ => CFrame::ID,
        };
        return write(&w, i.0, "CFrame", Variant::CFrame(to.mul(&off.inv()).to_dom()));
    }
    let by = to.mul(&pivot(&w, i.0, c)?.inv());
    move_all(&w, i.0, &by, c)?;
    if is_a(&class, "Model") {
        write(&w, i.0, "WorldPivotData", Variant::OptionalCFrame(Some(to.to_dom())))?;
    }
    Ok(())
}

pub fn install(lua: &Lua, world: W) -> LuaResult<()> {
    lua.set_app_data(world);
    let (t, mt) = (lua.create_table()?, lua.create_table()?);
    mt.set("__mode", "v")?;
    t.set_metatable(Some(mt))?;
    lua.set_named_registry_value("instances", t)?;
    let t = lua.create_table()?;
    t.set(
        "new",
        lua.create_function(|lua, (c, p): (Name, Option<Other>)| {
            let creatable = db().classes.get(&*c).is_some_and(|d| !d.tags.contains(&ClassTag::NotCreatable) && !d.tags.contains(&ClassTag::Service));
            if !creatable {
                return err(format!("Unable to create an Instance of type \"{c}\""));
            }
            let w = super::inst::world(lua);
            let r = {
                let mut w = w.borrow_mut();
                w.count(1)?;
                w.insert(Ref::none(), InstanceBuilder::new(&*c))
            };
            if let Some(p) = p {
                w.borrow_mut().set_parent(r, p.0, clock(lua))?;
            }
            wrap(lua, r)
        })?,
    )?;
    lua.globals().set("Instance", t)
}

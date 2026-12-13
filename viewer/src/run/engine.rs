//! One run: a fresh Luau VM over the run's tree, the driver, and what came of it. Called on
//! the run's own thread (`super::execute`); nothing here outlives the call.
//!
//! The VM gets the libraries that touch nothing outside it (table, string, utf8, bit32, math,
//! buffer, coroutine, vector), our datatypes and `Instance`, and none of: files, network,
//! processes, environment, `loadstring`, `getfenv`/`setfenv`, mlua's own file `require`. What a
//! fresh VM holds is checked against a list by a test.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use mlua::prelude::*;
use rbx_dom_weak::types::{Ref, Variant};

use super::inst::{self, Notes, World, W};
use super::types::{self, num, CFrame};
use super::{random, Clock, Limits};

/// What to run.
#[derive(Debug, Clone, Copy)]
pub enum Job {
    /// A ProceduralModel's Generator into a fresh GeneratedFolder, then moved to the model's
    /// pivot.
    Generate { model: Ref, folder: Ref, module: Ref, pivot: CFrame },
    Script(Ref),
    Module(Ref),
}

/// How a run ended.
pub struct Ended {
    pub error: Option<Failed>,
    pub notes: Notes,
    pub world: World,
}

/// A run's error: the message, and the script and line it came from when known.
#[derive(Debug, Clone, PartialEq)]
pub struct Failed {
    pub message: String,
    pub script: Option<String>,
    pub line: Option<u32>,
}

/// The globals a fresh VM holds, and no more (`run::tests::run_vm_holds_only_its_own_globals`).
pub const GLOBALS: [&str; 52] = [
    "CFrame",
    "Color3",
    "ColorSequence",
    "ColorSequenceKeypoint",
    "Enum",
    "Instance",
    "NumberRange",
    "NumberSequence",
    "NumberSequenceKeypoint",
    "PhysicalProperties",
    "Random",
    "UDim",
    "UDim2",
    "Vector2",
    "Vector3",
    "_G",
    "_VERSION",
    "assert",
    "bit32",
    "buffer",
    "collectgarbage",
    "coroutine",
    "debug",
    "elapsedTime",
    "error",
    "game",
    "gcinfo",
    "getmetatable",
    "ipairs",
    "math",
    "newproxy",
    "next",
    "os",
    "pairs",
    "pcall",
    "print",
    "rawequal",
    "rawget",
    "rawlen",
    "rawset",
    "select",
    "setmetatable",
    "shared",
    "string",
    "table",
    "tick",
    "time",
    "tonumber",
    "tostring",
    "type",
    "typeof",
    "unpack",
];
// Also, after the first: utf8, vector, warn, workspace, Workspace, xpcall (below).
pub const MORE_GLOBALS: [&str; 6] = ["utf8", "vector", "warn", "workspace", "Workspace", "xpcall"];

/// A fresh VM over `world`; also what the global-list test looks at.
pub fn vm(world: W, limits: &Limits, clock: Clock) -> LuaResult<Lua> {
    let libs = LuaStdLib::TABLE | LuaStdLib::STRING | LuaStdLib::UTF8 | LuaStdLib::BIT | LuaStdLib::MATH | LuaStdLib::BUFFER | LuaStdLib::COROUTINE | LuaStdLib::VECTOR;
    let lua = Lua::new_with(libs, LuaOptions::new().catch_rust_panics(true))?;
    lua.set_memory_limit(limits.lua_bytes)?;
    lua.set_app_data(clock);
    lua.set_interrupt(move |_| {
        if Instant::now() > clock.end {
            Err(LuaError::runtime(clock.stopped()))
        } else {
            Ok(LuaVmState::Continue)
        }
    });
    let g = lua.globals();
    for k in ["loadstring", "getfenv", "setfenv", "require", "dofile", "loadfile", "load"] {
        g.raw_set(k, LuaNil)?;
    }
    types::install(&lua)?;
    inst::install(&lua, world.clone())?;
    random::install(&lua)?;
    for k in ["print", "warn"] {
        let n = world.clone();
        g.set(
            k,
            lua.create_function(move |_, a: LuaMultiValue| {
                // Long strings are cut before they are copied out of Luau.
                let line = a
                    .iter()
                    .map(|v| match v {
                        LuaValue::String(s) => {
                            let b = s.as_bytes();
                            String::from_utf8_lossy(&b[..b.len().min(1000)]).into_owned()
                        }
                        LuaValue::Error(e) => message_of(e),
                        LuaValue::Vector(v) => format!("{}, {}, {}", v.x(), v.y(), v.z()),
                        v => v.to_string().unwrap_or_else(|_| v.type_name().to_string()),
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                n.borrow_mut().notes.print(k, &line);
                Ok(())
            })?,
        )?;
    }
    let started = clock.start;
    let since = move |_: &Lua, ()| Ok(started.elapsed().as_secs_f64());
    for k in ["time", "elapsedTime"] {
        g.set(k, lua.create_function(since)?)?;
    }
    g.set("tick", lua.create_function(|_, ()| Ok(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)))?)?;
    let os = lua.create_table()?;
    os.set("clock", lua.create_function(since)?)?;
    os.set("time", lua.create_function(|_, _: LuaMultiValue| Ok(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)))?)?;
    os.set("difftime", lua.create_function(|_, (a, b): (f64, Option<f64>)| Ok(a - b.unwrap_or(0.0)))?)?;
    g.set("os", os)?;
    let debug = lua.create_table()?;
    debug.set("traceback", lua.create_function(|_, m: Option<LuaValue>| Ok(m.map(|m| m.to_string().unwrap_or_default()).unwrap_or_default()))?)?;
    g.set("debug", debug)?;
    g.set("shared", lua.create_table()?)?;
    // pcall and xpcall give an error from the viewer's API as Roblox does: its message alone.
    let clean = lua.create_function(|lua, v: LuaValue| match v {
        LuaValue::Error(e) => message_of(&e).into_lua(lua),
        v => Ok(v),
    })?;
    lua.load(
        "local clean, pcall, xpcall, pack, unpack = ...
        local function out(r) if not r[1] then r[2] = clean(r[2]) end return unpack(r, 1, r.n) end
        _G.pcall = function(f, ...) return out(pack(pcall(f, ...))) end
        _G.xpcall = function(f, h, ...) return xpcall(f, function(e) return h(clean(e)) end, ...) end",
    )
    .set_name("=viewer")
    .set_mode(LuaChunkMode::Text)
    .call::<()>((clean, g.get::<LuaValue>("pcall")?, g.get::<LuaValue>("xpcall")?, lua.globals().get::<LuaTable>("table")?.get::<LuaValue>("pack")?, lua.globals().get::<LuaTable>("table")?.get::<LuaValue>("unpack")?))?;
    plain_search(&lua, clock)?;
    let root = world.borrow().dom.root_ref();
    g.set("game", inst::wrap(&lua, root)?)?;
    let ws = {
        let w = world.borrow();
        w.dom.root().children().iter().copied().find(|c| w.dom.get_by_ref(*c).is_some_and(|i| i.class == "Workspace")).unwrap_or(Ref::none())
    };
    let ws = inst::wrap(&lua, ws)?;
    g.set("workspace", ws.clone())?;
    g.set("Workspace", ws)?;
    Ok(lua)
}

/// `string.find` without a pattern and `string.split` in linear time. Luau's own compare at
/// every place in turn, inside one C call where the time limit can't stop them: a long string
/// and a long needle ("aaa...", "aa...ab") would take hours. Same answers as Luau's.
fn plain_search(lua: &Lua, clock: Clock) -> LuaResult<()> {
    let string: LuaTable = lua.globals().get("string")?;
    let (own_find, own_split) = (string.get::<LuaFunction>("find")?, string.get::<LuaFunction>("split")?);
    // Luau's own takes anything else (a pattern, numbers for strings), with its own errors.
    let find = lua.create_function(move |lua, a: LuaMultiValue| {
        let plain = |v: Option<&LuaValue>| v.is_some_and(|v| !matches!(v, LuaNil | LuaValue::Boolean(false)));
        let init = match a.get(2) {
            None | Some(LuaNil) => Some(1),
            Some(v) => num(v).filter(|n| n.fract() == 0.0 && n.abs() < 2f64.powi(31)).map(|n| n as i64),
        };
        let (Some(LuaValue::String(s)), Some(LuaValue::String(p)), Some(init)) = (a.front(), a.get(1), init) else {
            return own_find.call::<LuaMultiValue>(a);
        };
        let (hay, pat) = (s.as_bytes(), p.as_bytes());
        if !plain(a.get(3)) && pat.iter().any(|b| b"^$*+?.([%-".contains(b)) {
            return own_find.call::<LuaMultiValue>(a);
        }
        let len = hay.len() as i64;
        let init = if init < 0 { (init + len + 1).max(0) } else { init }.max(1);
        if init > len + 1 {
            return LuaNil.into_lua_multi(lua);
        }
        let from = (init - 1) as usize;
        match memchr::memmem::find(&hay[from..], &pat) {
            Some(k) => ((from + k + 1) as i64, (from + k + pat.len()) as i64).into_lua_multi(lua),
            None => LuaNil.into_lua_multi(lua),
        }
    })?;
    let split = lua.create_function(move |lua, a: LuaMultiValue| {
        let (s, sep) = match (a.front(), a.get(1)) {
            (Some(LuaValue::String(s)), None | Some(LuaNil)) => (s.clone(), b",".to_vec()),
            (Some(LuaValue::String(s)), Some(LuaValue::String(p))) => (s.clone(), p.as_bytes().to_vec()),
            _ => return own_split.call::<LuaMultiValue>(a),
        };
        let hay = s.as_bytes();
        let out = lua.create_table()?;
        let mut k = 0usize;
        let mut push = |piece: &[u8]| -> LuaResult<()> {
            k += 1;
            if k.is_multiple_of(4096) {
                clock.check()?;
            }
            out.raw_push(lua.create_string(piece)?)
        };
        if sep.is_empty() {
            for b in hay.chunks(1) {
                push(b)?;
            }
        } else {
            let mut start = 0;
            for at in memchr::memmem::find_iter(&hay, &sep) {
                push(&hay[start..at])?;
                start = at + sep.len();
            }
            push(&hay[start..])?;
        }
        out.into_lua_multi(lua)
    })?;
    string.raw_set("find", find)?;
    string.raw_set("split", split)
}

/// Runs `job` over `world` and gives the world back with what came of it.
pub fn run(world: World, job: Job, limits: &Limits) -> Ended {
    let clock = Clock::new(limits.time);
    let w: W = Rc::new(RefCell::new(world));
    // The scripts compiled, by chunk number: paths are worked out only for an error.
    let names: Rc<RefCell<Vec<Ref>>> = Rc::default();
    let error = match go(&w, &names, job, limits, clock) {
        Ok(()) => None,
        Err(e) => {
            let (names, w) = (names.borrow(), w.borrow());
            let name_of = |id: usize| names.get(id).map(|r| super::path_below(&w.dom, *r, w.top));
            Some(locate(&e, &name_of, limits))
        }
    };
    let world = match Rc::try_unwrap(w) {
        Ok(c) => c.into_inner(),
        // Something still holds it: take the world out.
        Err(rc) => {
            let mut b = rc.borrow_mut();
            let dom = std::mem::replace(&mut b.dom, rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel")));
            let mut out = World::new(dom, 0, 0);
            out.loose = std::mem::take(&mut b.loose);
            out.services_made = std::mem::take(&mut b.services_made);
            out.notes = std::mem::take(&mut b.notes);
            out
        }
    };
    Ended { error, notes: world.notes.clone(), world }
}

fn go(w: &W, names: &Rc<RefCell<Vec<Ref>>>, job: Job, limits: &Limits, clock: Clock) -> LuaResult<()> {
    let lua = vm(w.clone(), limits, clock)?;
    let source_room = limits.source;
    let (ww, nn) = (w.clone(), names.clone());
    let compile = lua.create_function(move |lua, m: LuaUserDataRef<inst::Inst>| {
        let r = m.0;
        let src = {
            let w = ww.borrow();
            let i = w.dom.get_by_ref(r).ok_or_else(|| LuaError::runtime("the script is gone"))?;
            let bytes: &[u8] = match i.properties.get(&"Source".into()) {
                Some(Variant::String(s)) => s.as_bytes(),
                Some(Variant::BinaryString(b)) => b.as_ref(),
                _ => &[],
            };
            // Luau's compiler works outside its memory limit and between its time checks.
            if bytes.len() > source_room {
                let path = cut(&super::path_below(&w.dom, r, w.top), 300);
                return Err(LuaError::runtime(format!("{path}'s Source is {} bytes, more than the {} MB a script may be here", bytes.len(), source_room >> 20)));
            }
            String::from_utf8_lossy(bytes).into_owned()
        };
        let id = {
            let mut n = nn.borrow_mut();
            n.push(r);
            n.len() - 1
        };
        // `script` is the chunk's first argument; on the first line, so lines stay as written.
        // Text only: Luau doesn't check bytecode, and a Source is never meant to be any.
        lua.load(format!("local script = ...; {src}")).set_name(format!("={}", mark(id))).set_mode(LuaChunkMode::Text).into_function()
    })?;
    let ww = w.clone();
    let quiet = lua.create_function(move |_, what: String| {
        ww.borrow_mut().notes.quiet(&what);
        Ok(())
    })?;
    let wrap = |r| inst::wrap(&lua, r);
    let (mode, a, b, c) = match job {
        Job::Generate { model, folder, module, .. } => ("generate", wrap(model)?, wrap(folder)?, wrap(module)?),
        Job::Script(s) => ("script", wrap(s)?, LuaNil, LuaNil),
        Job::Module(s) => ("module", wrap(s)?, LuaNil, LuaNil),
    };
    lua.load(include_str!("driver.luau")).set_name("=viewer").set_mode(LuaChunkMode::Text).call::<()>((compile, quiet, mode, a, b, c))?;
    if let Job::Generate { folder, pivot, .. } = job {
        inst::move_all(w, folder, &pivot, clock)?;
    }
    Ok(())
}

/// A script's chunk name: a mark no name can be mistaken for, read back by [`locate`].
fn mark(id: usize) -> String {
    format!("\u{1}{id}\u{1}")
}

/// An error's message as a script sees it in Roblox: no traceback, no "runtime error".
fn message_of(e: &LuaError) -> String {
    let m = match innermost(e) {
        LuaError::RuntimeError(s) => s.clone(),
        LuaError::MemoryError(s) => s.clone(),
        o => o.to_string(),
    };
    // An error that came through a call from Rust carries mlua's traceback.
    match m.split_once("\nstack traceback:") {
        Some((m, _)) => m.to_string(),
        None => m,
    }
}

/// The innermost message of an error (mlua wraps one from Rust in callback errors).
fn innermost(e: &LuaError) -> &LuaError {
    match e {
        LuaError::CallbackError { cause, .. } => innermost(cause),
        LuaError::WithContext { cause, .. } => innermost(cause),
        e => e,
    }
}

/// The message, with the script and line it came from.
pub fn locate(e: &LuaError, name_of: &dyn Fn(usize) -> Option<String>, limits: &Limits) -> Failed {
    let inner = innermost(e);
    let message = match inner {
        LuaError::RuntimeError(s) | LuaError::SyntaxError { message: s, .. } => s.as_str(),
        _ => "",
    };
    // Cut before any copy: a script chooses its message.
    let message = match inner {
        LuaError::MemoryError(_) => format!("stopped: the code took more than {} MB of memory", limits.lua_bytes >> 20),
        LuaError::RuntimeError(_) | LuaError::SyntaxError { .. } => cut(message, MESSAGE * 8),
        o => cut(&o.to_string(), MESSAGE * 8),
    };
    // The innermost place one of our scripts is named: in the message, else in the tracebacks
    // of the calls from Rust it came through.
    let mut all = message.clone();
    let mut at_e = e;
    loop {
        match at_e {
            LuaError::CallbackError { traceback, cause } => {
                all.push('\n');
                all.push_str(&cut(traceback, 64 << 10));
                at_e = cause;
            }
            LuaError::WithContext { cause, .. } => at_e = cause,
            _ => break,
        }
    }
    let mut at: Option<(String, u32)> = None;
    let mut rest = all.as_str();
    while let Some(k) = rest.find('\u{1}') {
        let tail = &rest[k + 1..];
        let Some(end) = tail.find('\u{1}') else { break };
        let id: Option<usize> = tail[..end].parse().ok();
        let after = &tail[end + 1..];
        let line = after.strip_prefix(':').and_then(|s| s.split(':').next()).and_then(|n| n.parse::<u32>().ok());
        if let (Some(id), Some(line)) = (id, line) {
            if let Some(n) = name_of(id) {
                at = Some((n, line));
                break;
            }
        }
        rest = after;
    }
    // Chunk marks in the text read as the scripts' paths.
    let mut text = String::new();
    let mut parts = message.split('\u{1}');
    text.push_str(parts.next().unwrap_or(""));
    let mut marks = 0;
    while let Some(p) = parts.next() {
        match p.parse::<usize>().ok().filter(|_| marks < 20).and_then(name_of) {
            Some(n) => {
                marks += 1;
                text.push_str(&cut(&n, 300));
                text.push_str(parts.next().unwrap_or(""));
            }
            None => text.push_str(p),
        }
    }
    Failed { message: trim(&text), script: at.as_ref().map(|a| a.0.clone()), line: at.map(|a| a.1) }
}

/// The most of an error's message kept: a script chooses it.
const MESSAGE: usize = 1000;

/// A message without Luau's traceback, cut short.
fn trim(m: &str) -> String {
    let m = m.split("\nstack traceback:").next().unwrap_or(m).trim_end();
    cut(m, MESSAGE)
}

fn cut(m: &str, most: usize) -> String {
    if m.len() <= most {
        return m.to_string();
    }
    let mut end = most;
    while !m.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &m[..end])
}

//! Running code: the staircase fixture, every probe of spike S10 and every crash the
//! cross-check found (`viewer-spikes/check/p`, `q`), each by name. Limits are small here so
//! the probes stop quickly; what is checked is the error, never the process's memory.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rbx_dom_weak::types::{Attributes, CFrame as DomCFrame, Matrix3, Ref, Variant, Vector3};
use rbx_dom_weak::{InstanceBuilder, WeakDom};

use super::*;
use crate::load::{Format, Kind, Loaded};
use crate::scene::{scene_of, SceneOptions};

const STAIRCASE: &str = include_str!("../../tests/fixtures/run/staircase.luau");
const STEPS: &str = include_str!("../../tests/fixtures/run/Steps.luau");

fn small() -> Limits {
    Limits { time: Duration::from_millis(700), lua_bytes: 64 << 20, instances: 100_000, bytes: 64 << 20, source: 4 << 20 }
}

/// A model file: a Model `M` holding a script `S` of `class` with `src`.
fn script_file(src: &str, class: &str) -> Loaded {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let m = dom.insert(root, InstanceBuilder::new("Model").with_name("M"));
    dom.insert(m, InstanceBuilder::new(class).with_name("S").with_property("Source", src.to_string()));
    Loaded { dom, format: Format::Binary, kind: Kind::Model, warnings: vec![] }
}

/// Runs `M.S` with `limits`; on a failure the file is the one built again.
fn script(src: &str, class: &str, limits: Limits) -> (Loaded, Ran) {
    let start = Instant::now();
    let out = run(script_file(src, class), "M.S", &Outside::default(), &limits, &|| Ok(script_file(src, class))).expect("the file reads");
    assert!(start.elapsed() < limits.time + Duration::from_secs(20), "the run ended in time");
    out
}

fn message(r: &Ran) -> &str {
    r.error.as_ref().map(|e| e.message.as_str()).unwrap_or("")
}

fn stopped(src: &str, why: &str) {
    stopped_within(src, why, small());
}

/// The caps take longer to reach than the time limit in a debug build.
fn capped(src: &str, why: &str) {
    stopped_within(src, why, Limits { time: Duration::from_secs(60), ..small() });
}

fn stopped_within(src: &str, why: &str, limits: Limits) {
    let (loaded, ran) = script(src, "Script", limits);
    assert!(!ran.ok, "{src}: {ran:?}");
    assert!(message(&ran).contains(why), "{src}: {}", message(&ran));
    // Shown as saved: just the model and its script.
    assert_eq!(loaded.dom.descendants().count(), 3);
}

fn ok(src: &str) -> (Loaded, Ran) {
    let (l, r) = script(src, "Script", small());
    assert!(r.ok, "{src}: {r:?}");
    (l, r)
}

fn printed(r: &Ran) -> String {
    r.notes.join("\n")
}

/// A model file with the staircase generator beside a ProceduralModel at x = 10.
pub(crate) fn staircase_file(generator_set: bool) -> Loaded {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let code = dom.insert(root, InstanceBuilder::new("Folder").with_name("Code"));
    let gen = dom.insert(code, InstanceBuilder::new("ModuleScript").with_name("Gen").with_property("Source", STAIRCASE.to_string()));
    dom.insert(code, InstanceBuilder::new("ModuleScript").with_name("Steps").with_property("Source", STEPS.to_string()));
    let mut attrs = Attributes::new();
    attrs.insert("StepHeight".into(), Variant::Float64(2.0));
    attrs.insert("GateId".into(), Variant::String("u1".into()));
    let pivot = DomCFrame::new(Vector3::new(10.0, 0.0, 0.0), Matrix3::identity());
    let mut b = InstanceBuilder::new("ProceduralModel")
        .with_name("Stairs")
        .with_property("Size", Vector3::new(4.0, 6.0, 8.0))
        .with_property("WorldPivotData", Variant::OptionalCFrame(Some(pivot)))
        .with_property("Attributes", attrs);
    if generator_set {
        b = b.with_property("Generator", Variant::Ref(gen));
    }
    let pm = dom.insert(root, b);
    let old = dom.insert(pm, InstanceBuilder::new("GeneratedFolder").with_name("Generated"));
    dom.insert(old, InstanceBuilder::new("Part").with_name("Saved"));
    Loaded { dom, format: Format::Binary, kind: Kind::Model, warnings: vec![] }
}

fn part(dom: &WeakDom, path: &str) -> Ref {
    *find_path(dom, path).first().unwrap_or_else(|| panic!("{path} is there"))
}
fn cframe(dom: &WeakDom, r: Ref) -> DomCFrame {
    match dom.get_by_ref(r).unwrap().properties.get(&"CFrame".into()) {
        Some(Variant::CFrame(c)) => *c,
        o => panic!("no CFrame: {o:?}"),
    }
}

#[test]
fn run_staircase_generator_builds_its_steps_at_the_models_pivot() {
    let reload = || Ok(staircase_file(true));
    let (loaded, ran) = run(staircase_file(true), "Stairs", &Outside::default(), &Limits::default(), &reload).unwrap();
    assert!(ran.ok, "{ran:?}");
    assert_eq!(ran.class, "ProceduralModel");
    let dom = &loaded.dom;
    // 6 high, steps of 2 (the model's attribute over the module's 1): three steps and a rail.
    assert_eq!(find_path(dom, "Stairs.Generated").len(), 1, "the old folder went, the new keeps its name");
    assert!(find_path(dom, "Stairs.Generated.Saved").is_empty());
    let flight = part(dom, "Stairs.Generated.Flight");
    assert_eq!(dom.get_by_ref(flight).unwrap().children().len(), 4);
    // Step 1 sits at the bottom front, then moved 10 along x by the model's pivot.
    let c = cframe(dom, part(dom, "Stairs.Generated.Flight.Step1"));
    assert!((c.position.x - 10.0).abs() < 1e-5 && (c.position.y + 2.0).abs() < 1e-5 && (c.position.z + 8.0 / 3.0).abs() < 1e-4, "{c:?}");
    let step = dom.get_by_ref(part(dom, "Stairs.Generated.Flight.Step2")).unwrap();
    assert!(matches!(step.properties.get(&"Color".into()), Some(Variant::Color3uint8(_))), "stored as Studio stores a part's colour");
    assert!(matches!(step.properties.get(&"Material".into()), Some(Variant::Enum(e)) if e.to_u32() == 512), "Wood");
    let f = dom.get_by_ref(flight).unwrap();
    assert!(matches!(f.properties.get(&"Tags".into()), Some(Variant::Tags(t)) if t.iter().any(|t| t == "Stairs")));
    assert!(printed(&ran).contains("steps 3 Vector3 Instance 4"), "{:?}", ran.notes);
    assert!(printed(&ran).contains("Pause did nothing here (3 calls)"), "{:?}", ran.notes);
    // Nothing staged is left: the file's two roots, no Workspace.
    let roots: Vec<String> = dom.root().children().iter().map(|r| dom.get_by_ref(*r).unwrap().name.clone()).collect();
    assert_eq!(roots, ["Code", "Stairs"]);
    // The scene draws what the code left: three steps and the rail.
    let report = scene_of(&loaded, &SceneOptions::default()).report("stairs.rbxm");
    assert_eq!(report.counts.parts, 4);
}

#[test]
fn run_without_its_generator_keeps_the_saved_children_and_says_why() {
    let (loaded, ran) = run(staircase_file(false), "Stairs", &Outside::default(), &Limits::default(), &|| Ok(staircase_file(false))).unwrap();
    assert!(!ran.ok);
    assert!(message(&ran).contains("no gate project was found"), "{}", message(&ran));
    assert_eq!(find_path(&loaded.dom, "Stairs.Generated.Saved").len(), 1);
    assert!(ran.line().contains("Shown as saved"));
}

#[test]
fn run_takes_a_script_a_module_or_a_procedural_model_only() {
    let file = script_file("", "Script");
    let (_, ran) = run(file, "M", &Outside::default(), &small(), &|| Ok(script_file("", "Script"))).unwrap();
    assert!(message(&ran).contains("is a Model"), "{ran:?}");
    let (_, ran) = run(script_file("", "Script"), "M.Nope", &Outside::default(), &small(), &|| Ok(script_file("", "Script"))).unwrap();
    assert!(message(&ran).starts_with("nothing at M.Nope"), "{ran:?}");
    let (_, ran) = ok("print(script.Name, script.Parent.Name, workspace.Name)");
    assert!(printed(&ran).contains("print: S M Workspace"), "{:?}", ran.notes);
    let (loaded, ran) = script("Instance.new('Part', script.Parent).Name = 'Made' return {}", "ModuleScript", small());
    assert!(ran.ok, "{ran:?}");
    assert_eq!(find_path(&loaded.dom, "M.Made").len(), 1);
}

#[test]
fn run_errors_name_the_script_and_line() {
    let (_, ran) = script("local x = 1\n\nerror('boom')", "Script", small());
    let e = ran.error.unwrap();
    assert!(e.message.contains("boom"), "{e:?}");
    assert_eq!((e.script.as_deref(), e.line), (Some("M.S"), Some(3)));
    // An error raised by the viewer's own Instance API, in a required module.
    let (_, ran) = script("local p = Instance.new('Part')\np.Nope = 1", "Script", small());
    let e = ran.error.unwrap();
    assert!(e.message.contains("Nope is not a valid member of Part"), "{e:?}");
    assert_eq!((e.script.as_deref(), e.line), (Some("M.S"), Some(2)), "{e:?}");
    let (_, ran) = script("local x = = 1", "Script", small());
    let e = ran.error.unwrap();
    assert_eq!((e.script.as_deref(), e.line), (Some("M.S"), Some(1)), "{e:?}");
}

#[test]
fn run_vm_holds_only_its_own_globals() {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(root, InstanceBuilder::new("Workspace"));
    let world = std::rc::Rc::new(std::cell::RefCell::new(inst::World::new(dom, 10, 1 << 20)));
    let lua = engine::vm(world, &small(), Clock::new(Duration::from_secs(5))).unwrap();
    let mut got: Vec<String> = lua.globals().pairs::<String, mlua::Value>().map(|p| p.unwrap().0).collect();
    got.sort();
    let mut want: Vec<String> = engine::GLOBALS.iter().chain(&engine::MORE_GLOBALS).map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(got, want);
    // Nothing that reaches outside: files, network, processes, environment, loading code.
    let none: Vec<String> = ["io", "package", "require", "loadstring", "load", "dofile", "loadfile", "getfenv", "setfenv"]
        .iter()
        .filter(|k| !lua.globals().get::<mlua::Value>(**k).unwrap().is_nil())
        .map(|s| s.to_string())
        .collect();
    assert!(none.is_empty(), "{none:?}");
    let os: mlua::Table = lua.globals().get("os").unwrap();
    let mut keys: Vec<String> = os.pairs::<String, mlua::Value>().map(|p| p.unwrap().0).collect();
    keys.sort();
    assert_eq!(keys, ["clock", "difftime", "time"]);
}

#[test]
fn run_bytecode_as_a_source_is_text_and_fails_to_parse() {
    // check/p/bytecode: loadstring isn't there.
    stopped("local f, e = loadstring('\\6\\3garbage') print(f, e)", "attempt to call a nil value");
    // A ModuleScript whose Source is Luau bytecode is read as text.
    let (_, ran) = script("\u{6}\u{3}\u{1}\u{0}garbage", "ModuleScript", small());
    assert!(!ran.ok && ran.error.unwrap().line == Some(1));
}

#[test]
fn run_require_reads_no_files() {
    stopped("require('./x')", "require wants a ModuleScript");
    stopped("require(12345)", "require wants a ModuleScript");
}

// Spike S10's probes (viewer-spikes/s10/probes).

#[test]
fn run_probe_clone_bomb_stops_at_the_instance_cap() {
    capped("local m = Instance.new('Model')\nfor i = 1, 40 do local c = m:Clone() c.Parent = m end", "more than 100000 instances");
}

#[test]
fn run_probe_instances_stops_at_the_instance_cap() {
    capped("while true do Instance.new('Part') end", "more than 100000 instances");
}

#[test]
fn run_probe_loop_stops_in_time() {
    stopped("while true do end", "stopped: still running");
}

#[test]
fn run_probe_loop_pcall_stops_in_time() {
    stopped("while true do pcall(function() while true do end end) end", "stopped: still running");
}

#[test]
fn run_probe_loop_xpcall_stops_in_time() {
    stopped("local function spin() xpcall(function() while true do end end, function() while true do end end) end\nwhile true do spin() end", "stopped: still running");
}

#[test]
fn run_probe_loop_coroutine_stops_in_time() {
    stopped(
        "local co = coroutine.create(function() while true do pcall(function() while true do end end) end end)\nprint(coroutine.resume(co))\nwhile true do end",
        "stopped: still running",
    );
}

#[test]
fn run_probe_mem_pcall_stops_at_the_memory_limit() {
    let (_, ran) = script("local keep = {}\nwhile true do pcall(function() while true do table.insert(keep, table.create(1000, 1)) end end) end", "Script", small());
    assert!(!ran.ok);
    assert!(message(&ran).contains("memory") || message(&ran).contains("still running"), "{}", message(&ran));
}

#[test]
fn run_probe_mem_reverse_stops() {
    let (_, ran) = script("local big = string.rep('ab', 5000000)\nwhile true do local _ = string.reverse(big) end", "Script", small());
    assert!(!ran.ok);
    assert!(message(&ran).contains("memory") || message(&ran).contains("still running"), "{}", message(&ran));
}

#[test]
fn run_probe_mem_string_stops_at_the_memory_limit() {
    stopped("local s = string.rep('x', 1000000000)\nprint(#s)", "memory");
}

#[test]
fn run_probe_mem_table_stops_at_the_memory_limit() {
    let (_, ran) = script("local t = {}\nwhile true do table.insert(t, { 1, 2, 3, 'x' .. #t }) end", "Script", small());
    assert!(!ran.ok);
    assert!(message(&ran).contains("memory") || message(&ran).contains("still running"), "{}", message(&ran));
}

#[test]
fn run_probe_pattern_ends() {
    let (_, ran) = script("local s = string.rep('a', 40000)\nprint(string.find(s, '.-.-.-.-b'))", "Script", small());
    assert!(ran.ok || message(&ran).contains("still running"), "{ran:?}");
}

#[test]
fn run_probe_recurse_is_a_plain_error() {
    let (_, ran) = script("local function f(n) return f(n + 1) + 1 end\nf(1)", "Script", small());
    assert!(!ran.ok);
    assert!(message(&ran).contains("stack overflow") || message(&ran).contains("memory"), "{}", message(&ran));
}

#[test]
fn run_probe_sort_stops_in_time() {
    stopped("local t = {} for i = 1, 100000 do t[i] = i end\nwhile true do table.sort(t, function(a, b) return a > b end) end", "stopped: still running");
}

#[test]
fn run_probe_types_behave_as_in_studio() {
    let (_, ran) = ok(r#"
print("typeof", typeof(Vector3.new(1, 2, 3)), typeof(Color3.new()), typeof(CFrame.new()), typeof(Enum.Material.Wood), typeof(Enum.Material), typeof(Instance.new("Part")), typeof(UDim2.new()), typeof(Random.new(1)), type(Vector3.new()))
local p = Instance.new("Part")
p.CFrame = CFrame.new(1, 2, 3) * CFrame.Angles(0, math.rad(90), 0)
print("Position", p.Position, tostring(p.Position) == "1, 2, 3")
p.Position = Vector3.new(7, 8, 9)
print("CFrame after Position", p.CFrame.Position)
print("table key", ({ [p] = 1 })[p], Enum.Material.Wood == Enum.Material.Wood, ({ [Enum.Material.Wood] = 1 })[Enum.Material.Wood])
p.Material = "Wood" print("from string", p.Material)
p:PivotTo(CFrame.new(1, 1, 1)) print("PivotTo", p.Position)
print("WaitForChild", p:WaitForChild("x", 1))
print("parent arg", Instance.new("Part", p).Parent == p)
print("bad class", pcall(function() return Instance.new("Nope") end))
print("read only", pcall(function() p.ClassName = "x" end))
print("event", typeof(p.Changed), typeof(p.Changed:Connect(function() end)))
print("Sequence", pcall(function() local b = Instance.new("Beam") b.Transparency = NumberSequence.new(0.5) end))
local m = Instance.new("SpecialMesh") m.MeshType = Enum.MeshType.Sphere m.MeshId = "rbxassetid://5" print("mesh", m.MeshId)
print("sandbox", io, package, loadstring, getfenv)
"#);
    let p = printed(&ran);
    for want in [
        "typeof Vector3 Color3 CFrame EnumItem Enum Instance UDim2 Random vector",
        "Position 1, 2, 3 true",
        "CFrame after Position 7, 8, 9",
        "table key 1 true 1",
        "from string Enum.Material.Wood",
        "PivotTo 1, 1, 1",
        "WaitForChild nil",
        "parent arg true",
        "bad class false",
        "read only false",
        "event RBXScriptSignal RBXScriptConnection",
        "Sequence true",
        "mesh rbxassetid://5",
        "sandbox nil nil nil nil",
        "Connect did nothing here",
    ] {
        assert!(p.contains(want), "{want:?} in\n{p}");
    }
}

// The cross-check's crashes (viewer-spikes/check/p and q).

#[test]
fn run_check_destroyed_instances_behave_as_in_roblox() {
    let (_, ran) = ok(r#"
local m = Instance.new("Model") Instance.new("Part", m) m:Destroy()
print("children", #m:GetChildren(), "desc", #m:GetDescendants(), "name", m.Name, "parent", m.Parent)
print("clone", typeof(m:Clone()))
print("isdesc", m:IsDescendantOf(game))
print("bb", m:GetBoundingBox())
print("new", Instance.new("Part", m).Parent == m)
print("locked", pcall(function() m.Parent = workspace end))
m:Destroy()
"#);
    let p = printed(&ran);
    for want in ["children 0 desc 0 name Model parent nil", "clone Instance", "isdesc false", "new true", "locked false"] {
        assert!(p.contains(want), "{want:?} in\n{p}");
    }
    assert!(p.contains("The Parent property of Model is locked"), "{p}");
}

#[test]
fn run_check_root_cannot_be_destroyed_or_moved() {
    let (loaded, ran) = ok(r#"
print("destroy", pcall(function() game:Destroy() end))
print("parent", pcall(function() game.Parent = nil end))
print("service", pcall(function() game:GetService("Lighting"):Destroy() end))
print("after", Instance.new("Part", workspace).Parent == workspace)
"#);
    let p = printed(&ran);
    assert!(p.contains("destroy false") && p.contains("parent false") && p.contains("service false") && p.contains("after true"), "{p}");
    // A model file's staged Workspace and the asked-for Lighting are gone again; the part made in
    // the Workspace stays with the model's roots.
    let roots: Vec<&str> = loaded.dom.root().children().iter().map(|r| loaded.dom.get_by_ref(*r).unwrap().class.as_str()).collect();
    assert_eq!(roots, ["Model", "Part"]);
}

#[test]
fn run_check_primary_part_on_itself_is_no_loop() {
    let (_, ran) = ok(r#"
local a = Instance.new("Model")
print("set", pcall(function() a.PrimaryPart = a end))
print("pivot", pcall(function() return a:GetPivot() end))
local b = Instance.new("Model") local p = Instance.new("Part", b) p.Position = Vector3.new(0, 5, 0)
b.PrimaryPart = p print("pp", b:GetPivot().Position)
"#);
    let p = printed(&ran);
    assert!(p.contains("set false") && p.contains("pivot true") && p.contains("pp 0, 5, 0"), "{p}");
}

#[test]
fn run_check_big_names_are_charged_to_the_byte_budget() {
    // p/bigname, p/bigclone and q/big3.
    capped("local big = string.rep('x', 10000000)\nfor i = 1, 60 do local p = Instance.new('Part') p.Name = big end", "names, text and values came to more than");
    capped("local p = Instance.new('Part') p.Name = string.rep('x', 10000000)\nfor i = 1, 100 do local _ = p:Clone() end", "names, text and values came to more than");
    let (_, ran) = script("local p=Instance.new('Part') p.Name=string.rep('x',50000000) for i=1,60 do local c=p:Clone() end", "Script", small());
    assert!(!ran.ok && (message(&ran).contains("more than") || message(&ran).contains("memory")), "{ran:?}");
}

#[test]
fn run_check_big_attributes_are_charged_to_the_byte_budget() {
    capped("local big = string.rep('x', 1000000)\nlocal p = Instance.new('Part')\nfor i = 1, 500 do p:SetAttribute('a'..i, big) end", "names, text and values came to more than");
    // Writing the same one again takes nothing more.
    let (_, ran) = script("local big = string.rep('x', 1000000)\nlocal p = Instance.new('Part')\nfor i = 1, 500 do p:SetAttribute('a', big) p.Name = big end", "Script", Limits { time: Duration::from_secs(60), ..small() });
    assert!(ran.ok, "{ran:?}");
}

#[test]
fn run_check_names_the_script_chooses_are_kept_short() {
    let (_, ran) = script(r#"
local p = Instance.new("Part")
local big = string.rep("x", 100000)
for i = 1, 1000 do pcall(function() return p[big .. i] end) end
for i = 1, 1000 do p:GetPropertyChangedSignal(big .. i):Connect(function() end) end
for i = 1, 1000 do pcall(function() return p["n" .. i] end) end
print("long key", pcall(function() return p[string.rep("y", 5000000)] end))
"#, "Script", Limits { time: Duration::from_secs(60), ..small() });
    assert!(ran.ok, "{ran:?}");
    assert!(ran.notes.len() < 300, "{}", ran.notes.len());
    assert!(ran.notes.iter().all(|n| n.len() < 1000));
    assert!(printed(&ran).contains("long key false"));
}

#[test]
fn run_check_properties_scripts_cant_read_arent_there() {
    let (_, ran) = ok(r#"
local p = Instance.new("Part") p:SetAttribute("A", 1) p:AddTag("T")
print("attributes", pcall(function() return p.Attributes end))
print("tags", pcall(function() return p.Tags end))
print("size", typeof(p.Size))
"#);
    let p = printed(&ran);
    assert!(p.contains("attributes false Attributes is not a valid member of Part"), "{p}");
    assert!(p.contains("tags false") && p.contains("size Vector3"), "{p}");
}

#[test]
fn run_check_prints_are_kept_short() {
    let (_, ran) = ok("local big = string.rep('x', 1000000)\nfor i = 1, 500 do print(big) end");
    assert!(ran.notes.iter().map(String::len).sum::<usize>() < 64 << 10);
    assert!(printed(&ran).contains("and 450 more printed lines"));
}

#[test]
fn run_check_deep_trees_need_no_stack() {
    let src = "local top = Instance.new('Folder') local c = top\nfor i = 1, 45000 do local n = Instance.new('Folder', c) c = n end\nprint('desc', #top:GetDescendants())\nlocal k = top:Clone() print('cloned')\ntop:Destroy() print('destroyed')";
    let (_, ran) = script(src, "Script", Limits { time: Duration::from_secs(20), ..small() });
    assert!(ran.ok, "{ran:?}");
    assert!(printed(&ran).contains("desc 45000") && printed(&ran).contains("destroyed"), "{:?}", ran.notes);
}

#[test]
fn run_check_deep_full_names_stop_in_time() {
    stopped("local top = Instance.new('Folder') local c = top\nfor i = 1, 30000 do local n = Instance.new('Folder', c) c = n end\nwhile true do c:GetFullName() end", "stopped: still running");
}

#[test]
fn run_check_many_children_moved_end_in_time() {
    // p/quad: 90,000 children moved one by one; it ends, one way or the other.
    let (_, ran) = script("local f = Instance.new('Folder', game)\nfor i = 1, 90000 do Instance.new('Folder', f) end\nfor _, c in f:GetChildren() do c.Parent = game end", "Script", small());
    assert!(ran.ok || message(&ran).contains("still running"), "{ran:?}");
}

#[test]
fn run_check_random_and_services_are_plain_errors() {
    // p/services, q/rest.
    let (_, ran) = ok(r#"
print("shuffle", pcall(function() local t={} for i=1,10 do t[i]=i end Random.new(1):Shuffle(t) end))
print("big", pcall(function() return Random.new(1):NextInteger(1, 1e300) end))
print("wide", pcall(function() return Random.new(1):NextInteger(-9.3e18, 9.3e18) end))
print("pivot", pcall(function() return Instance.new("Part"):GetPivot() end))
print("getfenv", pcall(function() return getfenv(0).game end))
print("run", game:GetService("RunService"):IsRunning(), game:GetService("RunService"):IsStudio())
print("tween", pcall(function() game:GetService("TweenService"):Create(Instance.new("Part"), nil, {}):Play() end))
print("csg", pcall(function() return Instance.new("Part"):SubtractAsync({}) end))
print("tags", pcall(function() local p = Instance.new("Part", workspace) game:GetService("CollectionService"):AddTag(p, "T") return #game:GetService("CollectionService"):GetTagged("T") end))
"#);
    let p = printed(&ran);
    for want in ["shuffle true", "pivot true", "getfenv false", "run false true", "tween true", "csg false", "tags true 1", "solid modelling isn't computed"] {
        assert!(p.contains(want), "{want:?} in\n{p}");
    }
}

#[test]
fn run_generated_folder_sets_its_models_primary_part() {
    let mut file = staircase_file(true);
    let gen = find_path(&file.dom, "Code.Gen")[0];
    if let Some(i) = file.dom.get_by_ref_mut(gen) {
        i.properties.insert("Source".into(), Variant::String("return { OnGenerate = function(_, target) local p = Instance.new('Part', target) p.Name = 'Body' target:SetPrimaryPart(p) end }".into()));
    }
    let (loaded, ran) = run(file, "Stairs", &Outside::default(), &small(), &|| Ok(staircase_file(true))).unwrap();
    assert!(ran.ok, "{ran:?}");
    let body = part(&loaded.dom, "Stairs.Generated.Body");
    let stairs = loaded.dom.get_by_ref(part(&loaded.dom, "Stairs")).unwrap();
    assert_eq!(stairs.properties.get(&"PrimaryPart".into()), Some(&Variant::Ref(body)));
}

#[test]
fn run_check_shuffle_stops_in_time() {
    stopped("local t={} for i=1,3000000 do t[i]=i end\nlocal r=Random.new(1) while true do r:Shuffle(t) end", "stopped");
}

#[test]
fn run_check_clear_all_children_then_parent_under_it() {
    // q/clr.
    let (_, ran) = ok("local p=Instance.new('Part') p.Name='a' local f=Instance.new('Folder') p.Parent=f f:ClearAllChildren() print(pcall(function() return p.Name end)) local q=Instance.new('Part') q.Parent=p");
    assert!(printed(&ran).contains("print: true a"), "{:?}", ran.notes);
}

#[test]
fn run_leaves_nothing_loose_and_writes_nothing_back() {
    let (loaded, ran) = ok("Instance.new('Part').Name = 'Loose' local k = Instance.new('Part', script.Parent) k.Name = 'Kept' game:GetService('Lighting').ClockTime = 3");
    let names: Vec<String> = loaded.dom.descendants().map(|i| i.name.clone()).collect();
    assert!(names.contains(&"Kept".to_string()) && !names.contains(&"Loose".to_string()), "{names:?}");
    assert!(!names.contains(&"Lighting".to_string()), "a service the code asked for isn't shown");
    assert!(ran.ms >= 0.0);
}

// Code outside the file: a gate project's refs.json and built modules.

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn scratch(name: &str) -> Scratch {
    let d = std::env::temp_dir().join(format!("gate-view-run-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Scratch(d)
}
fn write(p: &Path, s: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// A roblox-ts project's layout: `ReplicatedStorage.TS` = `out`, a unit beside its refs.json.
fn project(name: &str, target: &str) -> (Scratch, PathBuf) {
    let s = scratch(name);
    write(&s.0.join("default.project.json"), r#"{"name": "t", "globIgnorePaths": ["out/**/*.spec.luau"], "tree": {"$className": "DataModel", "ReplicatedStorage": {"TS": {"$path": "out"}}}}"#);
    write(&s.0.join("out/gym/Gen.luau"), &STAIRCASE.replace("script.Parent.Steps", "game:GetService('ReplicatedStorage').TS.gym.Steps"));
    write(&s.0.join("out/gym/Steps.luau"), STEPS);
    write(&s.0.join("out/gym/Gen.spec.luau"), "error('a spec is never mounted')");
    let unit = s.0.join("world/units/u1.rbxm");
    write(&unit.with_file_name("u1.refs.json"), &format!(r#"[{{"instance": "u1", "property": "Generator", "target": "{target}"}}]"#));
    (s, unit)
}

/// The unit's file as loaded: the ProceduralModel alone, its Generator nil.
fn unit_file() -> Loaded {
    let mut l = staircase_file(false);
    let code = l.dom.root().children()[0];
    l.dom.destroy(code);
    l
}

#[test]
fn run_takes_a_units_generator_from_the_project() {
    let (_s, unit) = project("found", "ReplicatedStorage.TS.gym.Gen");
    let outside = Outside::find(&unit);
    assert!(outside.project.is_some() && outside.links.len() == 1, "{outside:?}");
    let (loaded, ran) = run(unit_file(), "Stairs", &outside, &Limits::default(), &|| Ok(unit_file())).unwrap();
    assert!(ran.ok, "{ran:?}");
    assert_eq!(find_path(&loaded.dom, "Stairs.Generated.Flight").len(), 1);
    // The project's code isn't shown: the file's one root.
    assert_eq!(loaded.dom.root().children().len(), 1);
    assert!(find_path(&loaded.dom, "ReplicatedStorage").is_empty());
}

#[test]
fn run_says_when_a_units_generator_isnt_built() {
    let (_s, unit) = project("missing", "ReplicatedStorage.TS.gym.Nope");
    let outside = Outside::find(&unit);
    let (loaded, ran) = run(unit_file(), "Stairs", &outside, &Limits::default(), &|| Ok(unit_file())).unwrap();
    assert!(!ran.ok);
    assert!(message(&ran).contains("build the project"), "{ran:?}");
    assert!(ran.notes.iter().any(|n| n.contains("ReplicatedStorage.TS.gym.Nope isn't in the file")), "{:?}", ran.notes);
    assert_eq!(find_path(&loaded.dom, "Stairs.Generated.Saved").len(), 1, "the saved children stay");
    assert_eq!(loaded.dom.root().children().len(), 1);
}

#[test]
fn run_project_mount_skips_ignored_files() {
    let (_s, unit) = project("ignored", "ReplicatedStorage.TS.gym.Gen");
    let outside = Outside::find(&unit);
    let mut l = unit_file();
    let mut notes = vec![];
    let made = outside.mount(&mut l.dom, &mut notes);
    assert_eq!(made.len(), 1);
    assert_eq!(find_path(&l.dom, "ReplicatedStorage.TS.gym.Gen").len(), 1);
    assert!(find_path(&l.dom, "ReplicatedStorage.TS.gym.Gen.spec").is_empty());
}

#[test]
fn run_project_walk_stops_at_its_limit() {
    // A `$path` that names a big folder (here, above the project) is looked through only so far.
    let s = scratch("walk");
    write(&s.0.join("p/default.project.json"), r#"{"name": "t", "tree": {"$className": "DataModel", "ReplicatedStorage": {"Up": {"$path": ".."}}}}"#);
    for i in 0..(super::outside::ENTRIES + 20) {
        std::fs::create_dir_all(s.0.join(format!("d{i}/e"))).unwrap();
    }
    let outside = Outside::find(&s.0.join("p/u.rbxm"));
    assert!(outside.project.is_some());
    let mut l = unit_file();
    let mut notes = vec![];
    outside.mount(&mut l.dom, &mut notes);
    assert!(notes.iter().any(|n| n.contains("the rest weren't read")), "{notes:?}");
    assert!(l.dom.descendants().count() < super::outside::ENTRIES + 10, "{}", l.dom.descendants().count());
}

#[test]
fn run_check_pivot_to_a_model_holding_a_moved_model() {
    // A model with a pivot of its own, inside one moved (also how a generator's output moves):
    // the outer pivot is the part's centre, so both end at 5.
    let (_, ran) = ok("local o = Instance.new('Model', workspace) local m = Instance.new('Model', o) local p = Instance.new('Part', m)\nm:PivotTo(CFrame.new(1, 0, 0)) o:PivotTo(CFrame.new(5, 0, 0)) print(p.Position, m:GetPivot().Position)");
    assert!(printed(&ran).contains("print: 5, 0, 0 5, 0, 0"), "{:?}", ran.notes);
}

#[test]
fn run_check_get_service_on_another_instance_is_a_plain_error() {
    let (_, ran) = script("workspace:GetService('Lighting')", "Script", small());
    assert!(message(&ran).contains("GetService is not a valid member of Workspace"), "{ran:?}");
}

#[test]
fn run_check_errors_are_short_and_have_no_traceback() {
    let (_, ran) = script("error(string.rep('x', 1000000))", "Script", small());
    let e = ran.error.unwrap();
    assert!(e.message.len() < 2000 && e.message.ends_with("..."), "{}", e.message.len());
    assert_eq!((e.script.as_deref(), e.line), (Some("M.S"), Some(1)));
    let (_, ran) = script("require(script)", "Script", small());
    assert!(!message(&ran).contains("traceback") && message(&ran).contains("require wants a ModuleScript"), "{}", message(&ran));
}

#[test]
fn run_check_enum_numbers_must_be_items() {
    let (_, ran) = ok("local p = Instance.new('Part') p.Material = 512 print(p.Material) print(pcall(function() p.Material = 1e300 end)) print(pcall(function() p.Material = 3 end))");
    let out = printed(&ran);
    assert!(out.contains("print: Enum.Material.Wood"), "{out}");
    assert_eq!(out.matches("print: false").count(), 2, "{out}");
}

#[test]
fn run_check_big_sequences_read_from_the_file_are_charged() {
    // A file's own sequence is copied out of Luau's memory on each read.
    let keypoints: Vec<_> = (0..100_000).map(|i| rbx_dom_weak::types::NumberSequenceKeypoint::new(i as f32 / 100_000.0, 1.0, 0.0)).collect();
    let file = || {
        let mut l = script_file("local e = script.Parent.E local t = {} for i = 1, 100000 do t[i] = e.Size end", "Script");
        let m = l.dom.root().children()[0];
        l.dom.insert(m, InstanceBuilder::new("ParticleEmitter").with_name("E").with_property("Size", rbx_dom_weak::types::NumberSequence { keypoints: keypoints.clone() }));
        l
    };
    let (_, ran) = run(file(), "M.S", &Outside::default(), &small(), &|| Ok(file())).unwrap();
    assert!(message(&ran).contains("names, text and values came to more than"), "{ran:?}");
}

#[test]
fn run_check_part_sizes_are_held_as_roblox_holds_them() {
    let (_, ran) = ok("local p = Instance.new('Part') p.Size = Vector3.new(-5, 1e30, 0/0) print(p.Size) local m = Instance.new('Model') print(pcall(function() m.Size = 1 end))");
    assert!(printed(&ran).contains("print: 0.001, 2048, 0.001"), "{:?}", ran.notes);
}

#[test]
fn run_check_plain_search_stops_in_time() {
    // Luau's own plain find and split compare at every place in one C call: hours here.
    let src = "local s = string.rep('a', 2^25) local p = string.rep('a', 2^24) .. 'b'\nprint(s:find(p, 1, true)) print(#s:split(p)) while true do end";
    stopped_within(src, "stopped: still running", Limits { lua_bytes: 256 << 20, ..small() });
}

#[test]
fn run_check_plain_search_answers_as_luau_does() {
    // Every answer, against Luau's own functions in a plain VM.
    let src = r##"local out = {}
        local function put(...) local t = table.pack(...) for i = 1, t.n do out[#out + 1] = tostring(t[i]) end out[#out + 1] = "/" end
        local s = "a,b,,c"
        put(s:find("b")) put(s:find(",", 3)) put(s:find("x")) put(s:find("", 4)) put(s:find("", 7)) put(s:find("", 8)) put(s:find("c", -1)) put(s:find("a", -100)) put(s:find("a", 10))
        put(("a.b"):find(".", 1, true)) put(("a.b"):find("%.")) put(("a.b"):find(".")) put(("a\0b"):find("\0")) put(string.find(12345, 34)) put(("ab"):find("b", 1.0))
        for _, sep in {",", ",,", "", "x", "a,b,,c,", nil} do local t = s:split(sep) put(#t, table.concat(t, "|")) end
        put(#(""):split(","), #(""):split(""), table.concat(("abc"):split(""), "|"), table.concat(("aaaa"):split("aa"), "|"), table.concat(("aaa"):split("aa"), "|"))
        put(pcall(string.find)) put(pcall(string.find, "a", "a", "x")) put((pcall(string.split, {})))
        return table.concat(out, " ")"##;
    let plain = mlua::Lua::new();
    let want: String = plain.load(src).eval().unwrap();
    let (_, ran) = ok(&format!("print((function() {src} end)())"));
    let got = printed(&ran);
    assert_eq!(got.trim_start_matches("print: "), want);
}

#[test]
fn run_check_errors_that_name_a_long_string_stay_small() {
    // An error object a script keeps holds its message outside Luau's memory.
    let (_, ran) = ok("local big = string.rep('x', 1000000)\nfor _, f in {function() game:GetService(big) end, function() Instance.new(big) end, function() workspace:SetAttribute(big, 1) end, function() return Enum[big] end, function() return Vector3.zero[big] end, function() workspace:WaitForChild(big) end} do local co = coroutine.create(f) local _, e = coroutine.resume(co) print(#tostring(e)) end");
    let sizes: Vec<usize> = ran.notes.iter().filter_map(|n| n.strip_prefix("print: ")?.parse().ok()).collect();
    assert!(sizes.len() == 6 && sizes.iter().all(|s| *s < 1000), "{:?}", ran.notes);
}

#[test]
fn run_check_values_kept_outside_luau_are_charged() {
    let tight = Limits { bytes: 1 << 20, ..small() };
    for src in [
        "local k = {} for i = 1, 20 do k[i] = NumberSequenceKeypoint.new((i - 1) / 19, i) end local keep = {} for i = 1, 100000 do keep[i] = NumberSequence.new(k) end",
        "local n = string.rep('a', 120) local keep = {} for i = 1, 100000 do keep[i] = workspace:GetPropertyChangedSignal(n) end",
    ] {
        stopped_within(src, "names, text and values came to more than", tight);
    }
}

#[test]
fn run_check_many_modules_keep_no_paths() {
    // A chunk's path is worked out only for an error, not kept for each module required.
    let src = "local c = script.Parent for i = 1, 20 do local f = Instance.new('Folder', c) f.Name = string.rep('n', 1000) c = f end\nfor i = 1, 2000 do local m = Instance.new('ModuleScript', c) m.Source = 'return 1' require(m) end\nlocal m = Instance.new('ModuleScript', c) m.Name = 'Bad' m.Source = 'error(\"boom\")' require(m)";
    let (_, ran) = script(src, "Script", Limits { time: Duration::from_secs(30), ..small() });
    let e = ran.error.unwrap();
    assert!(e.script.as_deref().is_some_and(|s| s.ends_with(".Bad")) && e.line == Some(1), "{e:?}");
    assert!(e.message.len() <= 1003, "{}", e.message.len());
}

#[test]
fn run_check_every_method_takes_any_arguments_without_a_panic() {
    // Every Instance method, with no arguments and wrong ones, on the root, a service, a
    // destroyed part, a model holding a model with its own pivot, a GeneratedFolder and the
    // services the API knows: plain errors or answers, never a panic (`gate bug`).
    let src = r#"
        local methods = {"AddTag", "ClearAllChildren", "Clone", "Create", "FindFirstAncestor", "FindFirstAncestorOfClass", "FindFirstAncestorWhichIsA", "FindFirstChild", "FindFirstChildOfClass", "FindFirstChildWhichIsA", "FindFirstDescendant", "GetAttribute", "GetAttributes", "GetBoundingBox", "GetChildren", "GetDescendants", "GetExtentsSize", "GetFullName", "GetPivot", "GetTagged", "GetTags", "HasTag", "IsA", "IsAncestorOf", "IsDescendantOf", "PivotTo", "RemoveTag", "SetAttribute", "SetPrimaryPart", "SetPrimaryPartCFrame", "WaitForChild", "Destroy", "Remove", "GetService", "FindService", "IsRunning", "IsRunMode", "IsClient", "IsStudio", "IsEdit", "IsServer", "IntersectAsync", "SubtractAsync", "UnionAsync", "GetAttributeChangedSignal", "GetPropertyChangedSignal"}
        local function targets()
            local outer = Instance.new("Model", workspace)
            local inner = Instance.new("Model", outer)
            local p = Instance.new("Part", inner)
            inner:PivotTo(CFrame.new(1, 2, 3))
            inner.PrimaryPart = p
            local gone = Instance.new("Part", workspace)
            gone:Destroy()
            local gf = Instance.new("GeneratedFolder")
            gf.Parent = outer
            return {game, workspace, outer, inner, p, gone, gf, game:GetService("CollectionService"), game:GetService("RunService"), game:GetService("TweenService")}
        end
        local bad = 0
        for _, args in {{}, {nil}, {1}, {"x"}, {"Part"}, {{}}, {CFrame.new()}, {true, true}, {nil, "x"}} do
            for _, m in methods do
                for _, t in targets() do
                    local ok, e = pcall(function() return t[m](t, table.unpack(args)) end)
                    local s = tostring(e)
                    if s:find("gate bug") or s:find("borrow") or s:find("panic") then bad += 1 print(m, s) end
                end
            end
            for _, t in targets() do
                for _, k in {"Name", "Parent", "Size", "CFrame", "Position", "PrimaryPart", "WorldPivot", "Color", "Material", "Attributes", "Tags", "Source", "ClassName"} do
                    local ok, e = pcall(function() t[k] = args[1] end)
                    local s = tostring(e)
                    if s:find("gate bug") or s:find("borrow") or s:find("panic") then bad += 1 print(k, s) end
                    pcall(function() return t[k] end)
                end
            end
        end
        print("bad", bad)"#;
    let (_, ran) = script(src, "Script", Limits { time: Duration::from_secs(60), ..small() });
    assert!(ran.ok, "{ran:?}");
    assert!(printed(&ran).contains("print: bad 0"), "{:?}", ran.notes);
}

#[test]
fn run_check_big_sources_are_refused_before_compiling() {
    // Luau's compiler isn't held by the memory limit or the clock.
    let (_, ran) = script("local m = Instance.new('ModuleScript') m.Source = string.rep('a=1 ', 300000) require(m)", "Script", Limits { source: 1 << 20, ..small() });
    assert!(message(&ran).contains("Source is 1200000 bytes, more than the 1 MB a script may be here"), "{ran:?}");
    let (_, ran) = script("local m = Instance.new('ModuleScript') m.Source = string.rep('a=1 ', 20000) print(require(m))", "Script", Limits { source: 1 << 20, time: Duration::from_secs(10), ..small() });
    assert!(ran.ok, "{ran:?}");
}

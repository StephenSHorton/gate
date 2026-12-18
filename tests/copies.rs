//! Copies end to end without Roblox or Studio: a fixture place made with rbx_binary goes through
//! the base cache and `Copies::create`, and the built CLI lists and removes the copies in a
//! temp home. Nothing here downloads, signs in, or opens Studio.

use gate::copies::{Base, Copies, CopyState, NewCopy};
use gate::rbxl::{raw_chunks, read_marker, Marker};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use rbx_types::{Attributes, Variant};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-it-copies-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A small place: services, a part with attributes and tags, scripts, ServerStorage with an
/// attribute of its own.
fn fixture() -> Vec<u8> {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let ws = dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
    let mut attrs = Attributes::new();
    attrs.insert("Hp".into(), Variant::Float64(12.5));
    dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("Crate")
            .with_property("Attributes", attrs)
            .with_property("Tags", rbx_types::Tags::from(vec!["Box".to_string()]))
            .with_property("Size", rbx_types::Vector3::new(2.0, 3.0, 4.0)),
    );
    let rs = dom.insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"));
    dom.insert(rs, InstanceBuilder::new("ModuleScript").with_name("Shared").with_property("Source", "return 42\n"));
    let mut ss_attrs = Attributes::new();
    ss_attrs.insert("Owner".into(), Variant::String("team".into()));
    let ss = dom.insert(root, InstanceBuilder::new("ServerStorage").with_name("ServerStorage").with_property("Attributes", ss_attrs));
    dom.insert(ss, InstanceBuilder::new("Folder").with_name("AgentTools"));
    let mut out = vec![];
    rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
    out
}

fn base_of(c: &Copies, place: u64, bytes: &[u8]) -> Base {
    let write = |_: Option<u64>, tmp: &Path| {
        std::fs::write(tmp, bytes).unwrap();
        Ok(Some(3))
    };
    c.ensure_base(place, None, &|| Some(3), &write).unwrap()
}

/// Every instance as (path, class, sorted properties) with ServerStorage's attributes left out.
fn tree(bytes: &[u8]) -> Vec<String> {
    let dom = rbx_binary::from_reader(bytes).unwrap();
    let mut out = vec![];
    let mut stack: Vec<(rbx_dom_weak::types::Ref, String)> = dom.root().children().iter().map(|r| (*r, String::new())).collect();
    while let Some((r, parent)) = stack.pop() {
        let i = dom.get_by_ref(r).unwrap();
        let path = format!("{parent}/{}", i.name);
        let mut props: Vec<String> = i
            .properties
            .iter()
            .filter(|(k, _)| !(i.class == "ServerStorage" && k.as_str() == "Attributes"))
            .map(|(k, v)| format!("{k}={v:?}"))
            .collect();
        props.sort();
        out.push(format!("{path} {} {props:?}", i.class));
        stack.extend(i.children().iter().map(|c| (*c, path.clone())));
    }
    out.sort();
    out
}

/// A 127.0.0.1 port nothing listens on, so `copy list`/`copy rm` never reach a gate serve
/// running on this computer.
fn dead_port() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port().to_string()
}

fn fake_studio() -> std::path::PathBuf {
    let exe = std::env::current_exe().unwrap();
    let fake = exe.parent().unwrap().parent().unwrap().join("examples").join(format!("gate-fake-studio{}", std::env::consts::EXE_SUFFIX));
    assert!(fake.is_file(), "{} is missing: run plain `cargo test`", fake.display());
    fake
}

fn gate(home: &Path, cwd: &Path, args: &[&str]) -> (i32, Value) {
    let mut args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    if args.len() >= 2 && args[0] == "copy" && (args[1] == "list" || args[1] == "rm" || args[1] == "prune") {
        args.extend(["--port".into(), dead_port()]);
    }
    let out = Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(&args)
        .current_dir(cwd)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env_remove("ROBLOX_API_KEY")
        .env("GATE_STUDIO_EXE", fake_studio())
        // never Studio's own folder
        .env("GATE_AUTOSAVES_DIR", home.join("AutoSaves"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("not one JSON object: {text:?}"));
    (out.status.code().unwrap(), v)
}

#[test]
fn copy_carries_the_marker_and_nothing_else_changes() {
    let home = tmp("make");
    let dot = home.join(".gate");
    let c = Copies::new(&dot);
    let place = 96587548194166;
    let original = fixture();
    let base = base_of(&c, place, &original);
    assert_eq!((base.version, base.cached), (Some(3), false));
    assert_eq!(std::fs::read(&base.file).unwrap(), original, "the cached base is the download, byte for byte");

    let req = NewCopy { id: None, default_id: "my-wt".into(), place, worktree: Some(home.clone()), commit: Some("abc".into()), project: None, made_by: None };
    let a = c.create(&req, &base).unwrap();
    assert_eq!(a.id, "my-wt");
    assert_eq!(a.file, dot.join("copies").join("my-wt").join("gate-my-wt.rbxl"));
    assert_eq!(a.studio_name(), "gate-my-wt.rbxl");
    assert_eq!((a.source_place, a.version, a.state, a.base.clone()), (place, Some(3), CopyState::Down, base.sha256.clone()));

    let copy = std::fs::read(&a.file).unwrap();
    assert_eq!(read_marker(&copy).unwrap(), Some(Marker { id: "my-wt".into(), source_place: place }));
    assert_eq!(read_marker(&original).unwrap(), None);

    // every chunk but one is byte-equal, and the header too
    assert_eq!(copy[..32], original[..32]);
    let (ca, cb) = (raw_chunks(&original).unwrap(), raw_chunks(&copy).unwrap());
    assert_eq!(ca.len(), cb.len());
    let changed: Vec<_> = ca.iter().zip(&cb).filter(|(x, y)| x != y).collect();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0 .0, "PROP");

    // the whole tree reads the same, ServerStorage keeps its own attribute next to the marker
    assert_eq!(tree(&copy), tree(&original));
    let dom = rbx_binary::from_reader(&copy[..]).unwrap();
    let ss = dom.root().children().iter().map(|r| dom.get_by_ref(*r).unwrap()).find(|i| i.class == "ServerStorage").unwrap();
    let Some(Variant::Attributes(attrs)) = ss.properties.get(&"Attributes".into()) else { panic!("no attributes") };
    assert!(attrs.get("Owner").is_some());
    assert_eq!(attrs.get("GateCopySourcePlace"), Some(&Variant::Float64(place as f64)));

    // the second copy from the same worktree name gets -2 and shares the cached base
    let again = base_of(&c, place, b"never used: the cache answers");
    assert!(again.cached);
    let b = c.create(&req, &again).unwrap();
    assert_eq!(b.id, "my-wt-2");
    assert_eq!(read_marker(&std::fs::read(&b.file).unwrap()).unwrap().unwrap().id, "my-wt-2");
    // an explicit id that's taken is refused, a bad one too
    let taken = NewCopy { id: Some("my-wt".into()), ..req };
    assert!(c.create(&taken, &again).unwrap_err().contains("already exists"));
    let bad = NewCopy { id: Some("My_WT".into()), default_id: "x".into(), place, worktree: None, commit: None, project: None, made_by: None };
    assert!(c.create(&bad, &again).unwrap_err().contains("isn't valid"));
    // `test-*` ids belong to gate test's places (the plugin runs Jest in those)
    let reserved = NewCopy { id: Some("test-1".into()), default_id: "x".into(), place, worktree: None, commit: None, project: None, made_by: None };
    assert!(c.create(&reserved, &again).unwrap_err().contains("gate test"));
    assert_eq!(c.load().unwrap().copies.len(), 2);

    // the CLI sees them
    let (code, v) = gate(&home, &home, &["copy", "list", "--json"]);
    assert_eq!(code, 0, "{v}");
    let list = v["copies"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["id"], "my-wt");
    assert_eq!(list[0]["state"], "down");
    assert_eq!(list[0]["studioName"], "gate-my-wt.rbxl");
    assert_eq!(list[0]["sourcePlace"], place);
    assert_eq!(list[0]["version"], 3);
    assert_eq!(list[0]["commit"], "abc");

    // rm is refused while a Studio has the file open (its lock plus a process naming the file),
    // then works once that Studio is gone even though it left its lock behind (killed)
    let lock = a.lock_file();
    std::fs::write(&lock, b"").unwrap();
    let mut studio = Command::new(fake_studio()).arg(&a.file).args(["--sleep-ms", "60000"]).spawn().unwrap();
    let (code, v) = gate(&home, &home, &["copy", "rm", "my-wt", "--json"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Studio still has"), "{v}");
    assert!(a.file.exists());
    studio.kill().unwrap();
    studio.wait().unwrap();
    assert!(lock.exists(), "a killed Studio leaves its lock");
    let (code, v) = gate(&home, &home, &["copy", "rm", "my-wt", "--json"]);
    assert_eq!((code, &v["removed"], &v["id"]), (0, &Value::Bool(true), &Value::from("my-wt")), "{v}");
    assert!(!dot.join("copies").join("my-wt").exists());
    assert!(b.file.exists(), "the other copy stays");
    let (code, v) = gate(&home, &home, &["copy", "rm", "my-wt", "--json"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("no copy my-wt"));
    assert_eq!(gate(&home, &home, &["copy", "list", "--json"]).1["copies"].as_array().unwrap().len(), 1);
    assert!(base.file.exists(), "bases outlive copies");
    let _ = std::fs::remove_dir_all(&home);
}

/// A Studio opened through File > Open names no file on its command line, but the lock names its
/// pid: `copy rm` is refused while it runs and works once it is gone.
#[cfg(windows)]
#[test]
fn rm_refuses_a_lock_whose_pid_is_a_live_studio_not_naming_the_file() {
    use std::os::windows::process::CommandExt;
    let home = tmp("rmpid");
    let c = Copies::new(&home.join(".gate"));
    let base = base_of(&c, 5, &fixture());
    let req = NewCopy { id: Some("held".into()), default_id: "x".into(), place: 5, worktree: Some(home.clone()), commit: None, project: None, made_by: None };
    let a = c.create(&req, &base).unwrap();
    let mut studio = Command::new(fake_studio())
        .args(["--sleep-ms", "60000"])
        .stdin(std::process::Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .unwrap();
    let host = gate::runner::computer_names().into_iter().next().unwrap();
    // written after the Studio started, as Studio writes its own
    std::fs::write(a.lock_file(), format!("{}\nRobloxStudioBeta\n{host}\nd7bf6215-0000-4000-8000-000000000000\n\n", studio.id())).unwrap();
    let (code, v) = gate(&home, &home, &["copy", "rm", "held", "--json"]);
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("Studio still has") && e.contains(&format!("pid {}", studio.id())), "{v}");
    assert!(a.file.exists());
    studio.kill().unwrap();
    studio.wait().unwrap();
    let (code, v) = gate(&home, &home, &["copy", "rm", "held", "--json"]);
    assert_eq!((code, &v["removed"]), (0, &Value::Bool(true)), "{v}");
    assert!(!a.lock_file().exists() && !c.dir("held").exists());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn copy_new_says_which_place_to_pass() {
    let home = tmp("which");
    let work = home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    // no project, no --place
    let (code, v) = gate(&home, &work, &["copy", "new", "--json"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("--place"), "{v}");
    // a project with several places
    std::fs::write(work.join("default.project.json"), r#"{"name": "g", "servePlaceIds": [1, 2], "tree": {"$className": "DataModel"}}"#).unwrap();
    let (code, v) = gate(&home, &work, &["copy", "new", "--json"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("several places"), "{v}");
    // none
    std::fs::write(work.join("default.project.json"), r#"{"name": "g", "tree": {"$className": "DataModel"}}"#).unwrap();
    let (code, v) = gate(&home, &work, &["copy", "new", "--json"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("no servePlaceIds"), "{v}");
    // a missing --project
    let (code, v) = gate(&home, &work, &["copy", "new", "--project", "nope.project.json", "--json"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("doesn't exist"), "{v}");
    // a bad --id fails first
    let (code, v) = gate(&home, &work, &["copy", "new", "--id", "Bad Id", "--place", "1", "--json"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("isn't valid"), "{v}");
    // empty list
    let (code, v) = gate(&home, &work, &["copy", "list", "--json"]);
    assert_eq!((code, v["copies"].as_array().unwrap().len()), (0, 0));
    let _ = std::fs::remove_dir_all(&home);
}

/// `gate copy new --tests`: loadstring on in the file, and still on after a refresh; a plain
/// copy never gets it.
#[test]
fn a_copy_for_tests_has_loadstring_on_and_a_refresh_keeps_it() {
    let home = tmp("fortests");
    let c = Copies::new(&home.join(".gate"));
    let save = |name: &str| {
        let mut dom = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        dom.insert(root, rbx_dom_weak::InstanceBuilder::new("ServerStorage").with_name("ServerStorage").with_child(rbx_dom_weak::InstanceBuilder::new("Folder").with_name(name)));
        dom.insert(root, rbx_dom_weak::InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService").with_property("LoadStringEnabled", false));
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
        out
    };
    let on = |file: &Path| {
        let dom = rbx_binary::from_reader(&std::fs::read(file).unwrap()[..]).unwrap();
        let s = dom.root().children().iter().map(|r| dom.get_by_ref(*r).unwrap()).find(|i| i.class == "ServerScriptService").unwrap();
        s.properties.get(&"LoadStringEnabled".into()) == Some(&rbx_dom_weak::types::Variant::Bool(true))
    };
    let base = base_of(&c, 5, &save("one"));
    let req = |id: &str| NewCopy { id: Some(id.into()), default_id: "x".into(), place: 5, worktree: Some(home.clone()), commit: None, project: None, made_by: None };
    let plain = c.create(&req("plain"), &base).unwrap();
    let t = c.create_with(&req("t"), &base, true).unwrap();
    assert_eq!((on(&plain.file), on(&t.file)), (false, true));
    assert_eq!(read_marker(&std::fs::read(&t.file).unwrap()).unwrap().unwrap().id, "t");
    let newer = base_of(&c, 5, &save("two"));
    for (id, want) in [("plain", false), ("t", true)] {
        let entry = c.get(id).unwrap().unwrap(); // as the registry file holds it
        let marked = Copies::marked_base(id, 5, &newer, gate::copies::for_tests(&entry)).unwrap();
        c.refresh(id, &newer, 5, &marked).unwrap();
        assert_eq!(on(&entry.file), want, "{id}");
        assert_eq!(gate::copies::for_tests(&c.get(id).unwrap().unwrap()), want, "{id}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// Without a serve, `gate copy list` marks stale copies (a down copy whose worktree is gone; never
/// a gate test place, which only a serve can tell is done) and `gate copy prune` removes exactly those.
#[test]
fn prune_removes_stale_copies_only() {
    let home = tmp("prune");
    let dot = home.join(".gate");
    let c = Copies::new(&dot);
    let place = 77;
    let base = base_of(&c, place, &fixture());
    let live_wt = home.join("wt-live");
    let gone_wt = home.join("wt-gone");
    std::fs::create_dir_all(&live_wt).unwrap();
    std::fs::create_dir_all(&gone_wt).unwrap();
    let req = |id: &str, wt: &Path| NewCopy { id: Some(id.into()), default_id: "x".into(), place, worktree: Some(wt.to_path_buf()), commit: None, project: None, made_by: None };
    c.create(&req("keep", &live_wt), &base).unwrap();
    c.create(&req("gone", &gone_wt), &base).unwrap();
    std::fs::remove_dir_all(&gone_wt).unwrap();
    let t = gate::testrun::create_copy(&c, &home.join("p.json"), 3).unwrap();
    // a killed test Studio leaves its lock file behind
    std::fs::write(t.lock_file(), b"").unwrap();

    let (code, v) = gate(&home, &home, &["copy", "list", "--json"]);
    assert_eq!(code, 0, "{v}");
    let stale = |id: &str| v["copies"].as_array().unwrap().iter().find(|x| x["id"] == id).unwrap()["stale"].clone();
    // a test place isn't stale without a serve: a serve on another port may be running it
    // (serve start removes the ones a dead serve left)
    assert_eq!((stale("keep"), stale("gone"), stale("test-3")), (Value::Bool(false), Value::Bool(true), Value::Bool(false)), "{v}");

    let (code, v) = gate(&home, &home, &["copy", "prune", "--json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["removed"], serde_json::json!(["gone"]), "{v}");
    let mut left: Vec<String> = c.load().unwrap().copies.iter().map(|x| x.id.clone()).collect();
    left.sort();
    assert_eq!(left, vec!["keep".to_string(), "test-3".to_string()]);
    assert!(!c.dir("gone").exists() && c.dir("test-3").exists() && t.lock_file().exists() && c.dir("keep").exists());
    // serve start's sweep removes the test place
    assert_eq!(gate::testrun::remove_stale(&c), vec!["test-3".to_string()]);
    // nothing left to prune
    let (code, v) = gate(&home, &home, &["copy", "prune", "--json"]);
    assert_eq!((code, v["removed"].as_array().unwrap().len()), (0, 0), "{v}");
    let _ = std::fs::remove_dir_all(&home);
}

/// `gate copy rm` and `gate copy prune` move the copy's auto-recovery files, and nothing else in
/// that folder, to `~/.gate/recovery-moved`; a file that stays never fails them.
#[test]
fn rm_and_prune_move_the_copys_auto_recovery_files() {
    let home = tmp("recovery");
    let c = Copies::new(&home.join(".gate"));
    let saves = home.join("AutoSaves");
    std::fs::create_dir_all(&saves).unwrap();
    let base = base_of(&c, 5, &fixture());
    // ids of this run alone: the Studios of the whole computer are asked
    let id = format!("rm{}", std::process::id());
    let ids = [id.clone(), format!("{id}-2"), format!("{id}-3")];
    let gone_wt = home.join("wt-gone");
    std::fs::create_dir_all(&gone_wt).unwrap();
    for (i, id) in ids.iter().enumerate() {
        let wt = if i == 1 { &gone_wt } else { &home };
        let req = NewCopy { id: Some(id.clone()), default_id: "x".into(), place: 5, worktree: Some(wt.clone()), commit: None, project: None, made_by: None };
        let e = c.create(&req, &base).unwrap();
        std::fs::copy(&e.file, saves.join(format!("gate-{id}_AutoRecovery_0.rbxl"))).unwrap();
    }
    std::fs::remove_dir_all(&gone_wt).unwrap();
    // cut off by a kill, and the copy's lock isn't one gate can read: it moves all the same
    let cut_off = format!("gate-{id}_AutoRecovery_1.rbxl");
    std::fs::write(saves.join(&cut_off), b"<roblox!cut").unwrap();
    std::fs::write(c.get(&id).unwrap().unwrap().lock_file(), b"4\nRobloxStudioBeta\nSOME-OTHER-PC-0\n\n").unwrap();
    let persons = saves.join(format!("gate-{id}_AutoRecovery_9.rbxl"));
    std::fs::write(&persons, fixture()).unwrap(); // no copy's mark in it
    let there = || ids.iter().map(|id| saves.join(format!("gate-{id}_AutoRecovery_0.rbxl")).exists()).collect::<Vec<_>>();

    let (code, v) = gate(&home, &home, &["copy", "rm", &id, "--json"]);
    assert_eq!((code, &v["removed"]), (0, &Value::Bool(true)), "{v}");
    assert_eq!(there(), [false, true, true]);
    let to = PathBuf::from(v["recoveryMoved"].as_str().unwrap());
    assert_eq!(to.parent().unwrap(), home.join(".gate").join("recovery-moved"));
    assert_eq!(std::fs::read(to.join(&cut_off)).unwrap(), b"<roblox!cut");
    assert!(to.join(format!("gate-{id}_AutoRecovery_0.rbxl")).exists() && !saves.join(&cut_off).exists());
    assert!(v["recoveryKept"].as_str().unwrap().contains("_AutoRecovery_9.rbxl"), "{v}");
    let (code, v) = gate(&home, &home, &["copy", "prune", "--json"]);
    assert_eq!((code, &v["removed"]), (0, &serde_json::json!([ids[1]])), "{v}");
    assert_eq!(there(), [false, false, true]);
    assert!(persons.exists());
    let moved = std::fs::read_dir(to.parent().unwrap()).unwrap().any(|d| d.unwrap().path().join(format!("gate-{}_AutoRecovery_0.rbxl", ids[1])).exists());
    assert!(moved, "prune moves them too");
    let _ = std::fs::remove_dir_all(&home);
}

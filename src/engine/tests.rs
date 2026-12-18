use super::*;

fn spec(instance: &str, root: &str, tag: Option<&str>) -> Spec {
    let r: Vec<&str> = root.split('/').collect();
    let parts: Vec<&str> = instance.split('/').collect();
    let file = parts[r.len() - 1..].join("/");
    Spec { instance: instance.into(), root: root.into(), file: file.clone(), source: None, pattern: format!("(^|/){}$", file.replace('.', "\\.")), tag: tag.map(String::from) }
}

fn job(code: i64, output: Vec<Value>, unemulated: Option<Value>) -> Value {
    let mut summary = json!({"status": "ok", "output": output, "frames": 5});
    if let Some(u) = unemulated {
        summary["unemulated"] = u;
    }
    json!({"id": "0", "code": code, "wallSeconds": 1.5, "summary": summary})
}

fn line(nonce: &str, result: &Value) -> Value {
    json!({"kind": "print", "message": format!("{MARKER}{nonce}@@{result}")})
}

fn result(file: &str, tests: &[(&str, &str, &str)]) -> Value {
    let passed = tests.iter().filter(|t| t.1 == "passed").count();
    let failed = tests.iter().filter(|t| t.1 == "failed").count();
    json!({
        "numPassed": passed, "numFailed": failed, "numPending": 0, "numTodo": 0, "numTotal": tests.len(),
        "numSuites": 1, "numFailedSuites": usize::from(failed > 0),
        "tests": tests.iter().map(|(n, s, m)| json!({"file": file, "name": n, "status": s, "failureMessages": if m.is_empty() { vec![] } else { vec![*m] }, "durationMs": 1})).collect::<Vec<_>>(),
        "suites": [{"file": file}],
    })
}

#[test]
fn workers_fit_idle_cores_free_ram_and_the_cap() {
    // a quiet 16-core PC with plenty of RAM: the cap
    assert_eq!(workers(None, Some(16), Some(0.1), Some(32_000), 6144, 100), (4, "cap"));
    // a busy CPU: idle cores minus one for the person
    assert_eq!(workers(None, Some(16), Some(0.85), Some(32_000), 6144, 100), (1, "cpu"));
    assert_eq!(workers(None, Some(8), Some(0.5), Some(32_000), 6144, 100), (3, "cpu"));
    // little RAM above serve's floor: 300 MB a worker
    assert_eq!(workers(None, Some(16), Some(0.0), Some(6144 + 650), 6144, 100), (2, "ram"));
    // below the floor: still one
    assert_eq!(workers(None, Some(16), Some(0.0), Some(4000), 6144, 100).0, 1);
    // fewer files than that
    assert_eq!(workers(None, Some(16), Some(0.0), Some(32_000), 6144, 2), (2, "files"));
    assert_eq!(workers(None, Some(16), Some(0.0), Some(32_000), 6144, 0).0, 1);
}

#[test]
fn requested_workers_win_but_stay_within_files_and_16() {
    assert_eq!(workers(Some(8), Some(2), Some(0.99), None, 6144, 100), (8, "requested"));
    // never past free RAM: serve's watchdog would stop Studios
    assert_eq!(workers(Some(8), Some(2), Some(0.99), Some(6144 + 650), 6144, 100), (2, "ram"));
    assert_eq!(workers(Some(8), None, None, Some(100), 6144, 100), (1, "ram"));
    assert_eq!(workers(Some(3), None, None, Some(32_000), 6144, 100), (3, "requested"));
    assert_eq!(workers(Some(40), None, None, None, 0, 100), (16, "requested"));
    assert_eq!(workers(Some(0), None, None, None, 0, 100), (1, "requested"));
    assert_eq!(workers(Some(8), None, None, None, 0, 3), (3, "files"));
}

#[test]
fn unknown_cpu_or_ram_skips_that_limit() {
    assert_eq!(workers(None, None, None, None, 6144, 100), (4, "cap"));
    // the meter's first reading is None: CPU is skipped, RAM still counts
    assert_eq!(workers(None, Some(16), None, Some(6144 + 300), 6144, 100), (1, "ram"));
    assert_eq!(workers(None, Some(4), Some(0.0), None, 6144, 100), (3, "cpu"));
}

#[test]
fn job_args_pin_identity_load_string_unemulated_physics_and_caps() {
    let c = JobContext { root: "ServerScriptService/TS", pattern: r"(^|/)TS/a\.spec$", name_pattern: Some("adds"), jest_path: "ReplicatedStorage/rbxts_include/node_modules/@rbxts/jest/src", nonce: "n1" };
    let a = job_args(Path::new("C:/p/test.project.json"), &c, 77);
    let after = |flag: &str| a.iter().position(|x| x == flag).map(|i| a[i + 1].clone());
    assert_eq!(after("--harness").as_deref(), Some("GateTest.luau"));
    assert_eq!(after("--rojo").as_deref(), Some("C:/p/test.project.json"));
    assert_eq!(after("--mode").as_deref(), Some("play"));
    assert_eq!(after("--run-context").as_deref(), Some("server"));
    assert_eq!(after("--identity").as_deref(), Some("5"));
    assert!(a.contains(&"--load-string".to_string()));
    assert_eq!(after("--unemulated").as_deref(), Some("error"));
    assert_eq!(after("--physics").as_deref(), Some("off"));
    assert_eq!(after("--seconds").as_deref(), Some("600"));
    assert_eq!(after("--max-wall-seconds").as_deref(), Some("77"));
    assert_eq!(after("--script-timeout").as_deref(), Some("0"));
    assert!(!a.iter().any(|x| x == "--service"));
    let ctx: Value = serde_json::from_str(&after("--context").unwrap()).unwrap();
    assert_eq!((ctx["Root"].as_str(), ctx["Pattern"].as_str(), ctx["NamePattern"].as_str(), ctx["Nonce"].as_str()), (Some("ServerScriptService/TS"), Some(r"(^|/)TS/a\.spec$"), Some("adds"), Some("n1")));
    assert_eq!(ctx["Anchor"], crate::testrun::RUNTIME_ANCHOR);
    assert_eq!(ctx["JestConfig"], crate::testrun::JEST_CONFIG_SOURCE);
    let none = job_args(Path::new("p.json"), &JobContext { name_pattern: None, ..c }, 1);
    let ctx: Value = serde_json::from_str(&none[none.iter().position(|x| x == "--context").unwrap() + 1]).unwrap();
    assert!(ctx.get("NamePattern").is_none());
    // the batch: workers always written, each job carries the runner as its harness
    let b = batch_json(3, vec![("0".into(), a.clone()), ("1".into(), a)]);
    assert_eq!(b["workers"], 3);
    assert_eq!(b["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(b["jobs"][1]["id"], "1");
    assert_eq!(b["jobs"][0]["harness"], RUNNER);
}

#[test]
fn blocked_and_unemulated_route_the_whole_file() {
    let r = result("TS/u.spec", &[("csg unions", "failed", "Error: [string \"ServerScriptService.TS.u.spec\"]:8: BasePart.UnionAsync is not emulated"), ("other", "passed", "")]);
    let o = read_job(&job(0, vec![line("n", &r)], Some(json!([{"member": "BasePart.UnionAsync", "count": 1, "first": "x:8"}]))), "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["blocked", "unemulated"]);
    assert!(!o.trusted());
    assert!(o.detail[0].contains("BasePart.UnionAsync is not emulated"), "{:?}", o.detail);
    assert_eq!((o.engine["blocked"].as_u64(), o.engine["failed"].as_u64(), o.engine["passed"].as_u64()), (Some(1), Some(0), Some(1)));
    assert_eq!(o.engine["tests"][0]["blocked"], true);
    // a pcall hid the error: every test passed, but the summary lists the member
    let r = result("TS/h.spec", &[("hidden", "passed", "")]);
    let o = read_job(&job(0, vec![line("n", &r)], Some(json!([{"member": "UserInputService.GetImageForKeyCode", "count": 9, "first": "y:2"}]))), "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["unemulated"]);
    assert!(o.detail[0].contains("GetImageForKeyCode"));
    // routed results never count, and the file is listed
    let specs = [spec("ServerScriptService/TS/h.spec", "ServerScriptService/TS", None)];
    let v = assemble(&specs, &[None], &[Some(o)], &Studio::NotAsked);
    assert_eq!((v["numTotal"].as_u64(), v["complete"].as_bool()), (Some(0), Some(false)));
    assert_eq!(v["routed"], json!(["TS/h.spec"]));
    assert_eq!(v["files"][0]["tier"], "none");
    assert_eq!(reasons_of(&v["files"][0]), vec!["unemulated"]);
}

#[test]
fn bad_code_no_result_and_suite_mismatch_route_the_file() {
    for (code, says) in [(124, "--file-timeout"), (126, "script timeouts"), (1, "code 1"), (101, "panicked")] {
        let mut j = job(code, vec![], None);
        j["summary"]["failure"] = json!("boom");
        let o = read_job(&j, "n", false, Some(MAX_FRAMES));
        assert_eq!(o.reasons, vec!["engineError"], "{code}");
        assert!(o.detail[0].contains(says) && o.detail[0].contains("boom"), "{:?}", o.detail);
        assert_eq!(o.engine["code"], code);
    }
    // a refused job: no summary
    let o = read_job(&json!({"id": "0", "code": 1, "error": "unknown argument --nope"}), "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["engineError"]);
    assert_eq!(o.engine["error"], "unknown argument --nope");
    // code 0 but no result line: yielded past --seconds
    let mut j = job(0, vec![json!({"kind": "print", "message": "still waiting"})], None);
    j["summary"]["status"] = json!("yielded");
    let o = read_job(&j, "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["noResult"]);
    assert_eq!(o.engine["outputTail"], json!(["still waiting"]));
    // two suites for one file
    let mut r = result("TS/a.spec", &[("a", "passed", "")]);
    r["numSuites"] = json!(2);
    let o = read_job(&job(0, vec![line("n", &r)], None), "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["suiteMismatch"]);
}

#[test]
fn a_fake_result_line_without_the_nonce_is_ignored() {
    let good = result("TS/a.spec", &[("a", "passed", "")]);
    let fake = result("TS/a.spec", &[("a", "failed", "x")]);
    // a spec printing a result line with another nonce (or none) doesn't count
    let o = read_job(&job(0, vec![line("other", &fake), json!({"kind": "print", "message": format!("{MARKER}@@{fake}")})], None), "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["noResult"]);
    // the runner's own line counts, also with a spec's warn of the same text after it
    let o = read_job(&job(0, vec![line("n", &good), json!({"kind": "warn", "message": format!("{MARKER}n@@{fake}")})], None), "n", false, Some(MAX_FRAMES));
    assert!(o.trusted());
    assert_eq!(o.result.unwrap()["numPassed"], 1);
}

#[test]
fn jest_errors_in_every_file_are_one_run_error() {
    let specs = [spec("ServerScriptService/TS/a.spec", "ServerScriptService/TS", None), spec("ServerScriptService/TS/b.spec", "ServerScriptService/TS", None)];
    let o = || Some(read_job(&job(0, vec![line("n", &json!({"error": "ReplicatedStorage/x/jest isn't in r-engine's DataModel"}))], None), "n", false, Some(MAX_FRAMES)));
    let v = assemble(&specs, &[None, None], &[o(), o()], &Studio::NotAsked);
    assert!(v["error"].as_str().unwrap().contains("Jest couldn't run in r-engine") && v["error"].as_str().unwrap().contains("jest isn't"), "{v}");
    assert_eq!(crate::testrun::exit_code(&v), 1);
    // one file only: that file is routed, the rest counts, and with no Studio verdict the file
    // is an unconfirmed failure (Jest not running in it is no pass)
    let ok = Some(read_job(&job(0, vec![line("n", &result("TS/b.spec", &[("b", "passed", "")]))], None), "n", false, Some(MAX_FRAMES)));
    let v = assemble(&specs, &[None, None], &[o(), ok], &Studio::NotAsked);
    assert!(v["error"].is_null(), "{v}");
    assert_eq!(reasons_of(&v["files"][0]), vec!["engineError"]);
    assert_eq!((crate::testrun::exit_code(&v), v["unconfirmed"].clone()), (2, json!(["TS/a.spec"])), "{v}");
}

#[test]
fn studio_only_globs_match_jest_and_instance_paths() {
    let specs = [
        spec("ServerScriptService/common/move/climb.spec", "ServerScriptService/common", None),
        spec("ReplicatedStorage/common/move/climb.spec", "ReplicatedStorage/common", None),
        spec("ServerScriptService/TS/ways/bake.spec", "ServerScriptService/TS", None),
        spec("StarterPlayer/StarterPlayerScripts/TS/ui.spec", "StarterPlayer/StarterPlayerScripts/TS", None),
    ];
    // a Jest path glob matches both roots of that name
    let (r, un) = pre_route(&specs, &["common/move/**".into()]).unwrap();
    assert!(r[0].is_some() && r[1].is_some() && r[2].is_none());
    assert_eq!(r[0].as_ref().unwrap(), &PreRoute { reason: "studioOnly", detail: "common/move/**".into() });
    assert!(un.is_empty());
    // an instance path glob tells them apart
    let (r, _) = pre_route(&specs, &["ReplicatedStorage/**".into(), "StarterPlayer/**".into()]).unwrap();
    assert_eq!(r.iter().map(Option::is_some).collect::<Vec<_>>(), vec![false, true, false, true]);
    // an exact file
    let (r, _) = pre_route(&specs, &["TS/ways/bake.spec".into()]).unwrap();
    assert!(r[2].is_some() && r[0].is_none());
    // case-sensitive
    let (r, un) = pre_route(&specs, &["ts/ways/bake.spec".into()]).unwrap();
    assert!(r.iter().all(Option::is_none) && un.len() == 1);
}

#[test]
fn studio_only_tag_is_read_from_the_compiled_spec() {
    let src = "-- Compiled with roblox-ts v3.0.0\nlocal TS = require(x)\n-- gate-test: studio-only (NPC climbs need real humanoid physics)\nreturn nil\n";
    assert_eq!(studio_only_tag(src).as_deref(), Some("NPC climbs need real humanoid physics"));
    assert_eq!(studio_only_tag("  --gate-test:studio-only\n").as_deref(), Some(""));
    assert_eq!(studio_only_tag("-- gate-test: studio-onlyish\n"), None);
    assert_eq!(studio_only_tag("-- gate-test: engine\n"), None);
    assert_eq!(studio_only_tag("local x = '-- gate-test: studio-only'\n"), None);
    // only the first 40 lines
    let late = format!("{}-- gate-test: studio-only\n", "x\n".repeat(40));
    assert_eq!(studio_only_tag(&late), None);
    // a tagged spec is routed before running, with its reason; a glob wins over the tag
    let specs = [spec("ServerScriptService/TS/a.spec", "ServerScriptService/TS", Some("physics")), spec("ServerScriptService/TS/b.spec", "ServerScriptService/TS", Some(""))];
    let (r, _) = pre_route(&specs, &[]).unwrap();
    assert_eq!(r[0], Some(PreRoute { reason: "tagged", detail: "physics".into() }));
    assert_eq!(r[1].as_ref().unwrap().detail, "gate-test: studio-only");
    let (r, _) = pre_route(&specs, &["TS/a.spec".into()]).unwrap();
    assert_eq!(r[0].as_ref().unwrap().reason, "studioOnly");
}

#[test]
fn unmatched_globs_warn_and_bad_globs_refuse() {
    let specs = [spec("ServerScriptService/TS/a.spec", "ServerScriptService/TS", None)];
    let (_, un) = pre_route(&specs, &["TS/a.spec".into(), "TS/renamed/**".into()]).unwrap();
    assert_eq!(un, vec!["TS/renamed/**".to_string()]);
    let e = pre_route(&specs, &["TS/[a.spec".into()]).unwrap_err();
    assert!(e.contains("TS/[a.spec") && e.contains("studioOnly"), "{e}");
    // the config's own checks
    // an older config's trustRoots still parses (it does nothing now)
    let p = json!({"gate": {"world": "world", "test": {"studioOnly": ["a/**"], "engine": {"workers": 3, "fileTimeoutSecs": 30, "trustRoots": ["ReplicatedStorage/common"], "maxFrames": 120}}}});
    let cfg = test_config(&p, "p").unwrap();
    assert_eq!(cfg, TestConfig { studio_only: vec!["a/**".into()], workers: Some(3), file_timeout_secs: Some(30), trust_roots: vec!["ReplicatedStorage/common".into()], max_frames: Some(Some(120)) });
    assert_eq!(cfg.frames_threshold(), Some(120));
    assert_eq!(test_config(&json!({"name": "x"}), "p").unwrap(), TestConfig::default());
    assert_eq!(TestConfig::default().frames_threshold(), Some(MAX_FRAMES));
    // false: never route by frames
    assert_eq!(test_config(&json!({"gate": {"test": {"engine": {"maxFrames": false}}}}), "p").unwrap().frames_threshold(), None);
    for (bad, says) in [
        (json!({"studioOnly": "a/**"}), "list of globs"),
        (json!({"studioOnly": [1]}), "not a glob"),
        (json!({"engine": {"workers": 0}}), "workers"),
        (json!({"engine": {"workers": 17}}), "workers"),
        (json!({"engine": {"fileTimeoutSecs": 0}}), "fileTimeoutSecs"),
        (json!({"engine": {"maxFrames": 0}}), "maxFrames"),
        (json!({"engine": {"maxFrames": true}}), "maxFrames"),
        (json!({"engine": {"maxFrames": "60"}}), "maxFrames"),
    ] {
        let e = test_config(&json!({"gate": {"test": bad}}), "p.json").unwrap_err();
        assert!(e.contains(says) && e.contains("p.json"), "{e}");
    }
    // a malformed trustRoots does nothing either: kept as text, so the run only warns
    for (bad, kept) in [(json!("ReplicatedStorage/**"), vec!["\"ReplicatedStorage/**\"".to_string()]), (json!([2, "a"]), vec!["2".into(), "a".into()]), (json!(false), vec!["false".into()])] {
        assert_eq!(test_config(&json!({"gate": {"test": {"engine": {"trustRoots": bad}}}}), "p.json").unwrap().trust_roots, kept);
    }
}

#[test]
fn counts_take_only_trusted_and_studio_files() {
    let specs = [
        spec("ServerScriptService/TS/a.spec", "ServerScriptService/TS", None),
        spec("ServerScriptService/TS/u.spec", "ServerScriptService/TS", None),
        spec("ServerScriptService/TS/s.spec", "ServerScriptService/TS", None),
    ];
    let a = read_job(&job(0, vec![line("n", &result("TS/a.spec", &[("a1", "passed", ""), ("a2", "passed", "")]))], None), "n", false, Some(MAX_FRAMES));
    let u = read_job(&job(0, vec![line("n", &result("TS/u.spec", &[("u", "failed", "BasePart.UnionAsync is not emulated")]))], None), "n", false, Some(MAX_FRAMES));
    let pre = [None, None, Some(PreRoute { reason: "studioOnly", detail: "TS/s.spec".into() })];
    let studio = json!({
        "numPassed": 2, "numFailed": 0, "numSkipped": 0, "numTotal": 2, "numSuites": 2, "numFailedSuites": 0,
        "tests": [{"file": "TS/u.spec", "name": "u", "status": "passed", "failureMessages": []}, {"file": "TS/s.spec", "name": "s", "status": "passed", "failureMessages": []}],
        "failures": [], "suiteErrors": [], "error": null, "id": "test-1",
    });
    let v = assemble(&specs, &pre, &[Some(a.clone()), Some(u.clone()), None], &Studio::Ran(vec![StudioRun { roots: vec!["ServerScriptService/TS".into()], value: studio }]));
    assert_eq!((v["numPassed"].as_u64(), v["numFailed"].as_u64(), v["numTotal"].as_u64()), (Some(4), Some(0), Some(4)), "{v}");
    let tiers: Vec<(&str, &str)> = v["tests"].as_array().unwrap().iter().map(|t| (t["name"].as_str().unwrap(), t["tier"].as_str().unwrap())).collect();
    assert_eq!(tiers, vec![("a1", "engine"), ("a2", "engine"), ("u", "studio"), ("s", "studio")]);
    assert_eq!(v["unconfirmed"], json!([]));
    assert_eq!(v["files"].as_array().unwrap().iter().map(|f| f["tier"].as_str().unwrap()).collect::<Vec<_>>(), vec!["engine", "studio", "studio"]);
    assert_eq!(v["files"][1]["studio"], "passed");
    assert!(v["files"][2]["engine"].is_null());
    assert_eq!(v["complete"], true);
    assert_eq!(v["studio"]["id"], "test-1");
    // the Studio run failed as a whole: an error, the routed files not run
    let v = assemble(&specs, &pre, &[Some(a.clone()), Some(u.clone()), None], &Studio::Ran(vec![StudioRun { roots: vec!["ServerScriptService/TS".into()], value: json!({"error": "no Studio slot"}) }]));
    assert!(v["error"].as_str().unwrap().contains("Studio run of the routed files failed: no Studio slot"));
    assert_eq!(v["numTotal"], 2);
    // serve down under auto
    let v = assemble(&specs, &pre, &[Some(a), Some(u), None], &Studio::Skipped("serve not running".into()));
    assert_eq!(v["studio"], json!({"ran": false, "reason": "serve not running"}));
    assert_eq!(v["complete"], false);
}

#[test]
fn exit_codes_for_engine_runs() {
    let specs = [spec("ServerScriptService/TS/a.spec", "ServerScriptService/TS", None), spec("ServerScriptService/TS/b.spec", "ServerScriptService/TS", None)];
    let pass = |f: &str| Some(read_job(&job(0, vec![line("n", &result(f, &[("t", "passed", "")]))], None), "n", false, Some(MAX_FRAMES)));
    let fail = |f: &str| Some(read_job(&job(0, vec![line("n", &result(f, &[("t", "failed", "Expected")]))], None), "n", false, Some(MAX_FRAMES)));
    let routed = Some(PreRoute { reason: "studioOnly", detail: "x".into() });
    let code = |pre: &[Option<PreRoute>], o: &[Option<Outcome>]| crate::testrun::exit_code(&assemble(&specs, pre, o, &Studio::NotAsked));
    // all pass
    assert_eq!(code(&[None, None], &[pass("TS/a.spec"), pass("TS/b.spec")]), 0);
    // an r-engine fail with no Studio verdict: routed, but counted as unconfirmed, so still 2
    assert_eq!(code(&[None, None], &[pass("TS/a.spec"), fail("TS/b.spec")]), 2);
    // every file routed and not run
    let v = assemble(&specs, &[routed.clone(), routed.clone()], &[None, None], &Studio::NotAsked);
    assert_eq!(crate::testrun::exit_code(&v), 1);
    assert!(v["error"].as_str().unwrap().contains("--then-studio"), "{v}");
    // routed not run, the rest green: 0, incomplete
    let v = assemble(&specs, &[None, routed], &[pass("TS/a.spec"), None], &Studio::NotAsked);
    assert_eq!((crate::testrun::exit_code(&v), v["complete"].as_bool()), (0, Some(false)));
    assert!(text(&v, 0).contains("routed and not run") && text(&v, 0).ends_with(&format!("{INNER_LOOP_LINE}\n")));
    // no test counted (-t matched nothing)
    let none = Some(read_job(&job(0, vec![line("n", &result("TS/a.spec", &[]))], None), "n", true, Some(MAX_FRAMES)));
    assert_eq!(code(&[None, None], &[none.clone(), none]), 1);
}

#[test]
fn version_lines_parse_and_old_versions_are_refused() {
    assert_eq!(parse_version("r-engine 0.32.0\n"), Some((0, 32, 0)));
    assert_eq!(parse_version("r-engine 1.2.3-beta"), Some((1, 2, 3)));
    assert_eq!(parse_version("rojo 7.4.0"), None);
    assert_eq!(parse_version("r-engine 0.32"), None);
    let p = Path::new("r-engine");
    assert_eq!(check_version(p, "r-engine 0.32.0").unwrap(), ("0.32.0".into(), None));
    let (v, w) = check_version(p, "r-engine 0.33.1").unwrap();
    assert_eq!(v, "0.33.1");
    assert!(w.unwrap().contains("measured on 0.32.0"));
    let e = check_version(p, "r-engine 0.31.9").unwrap_err();
    assert!(e.contains("older than 0.32.0") && e.contains("gate engine install"), "{e}");
    assert!(check_version(p, "hello").unwrap_err().contains("is it r-engine"));
}

#[test]
fn lookup_prefers_env_then_install_then_path() {
    let home = std::env::temp_dir().join(format!("gate-engine-find-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let on_path = home.join("bin");
    std::fs::create_dir_all(&on_path).unwrap();
    std::fs::write(on_path.join(exe_name()), "x").unwrap();
    let path_var = Some(std::env::join_paths([home.join("nothing"), on_path.clone()]).unwrap());
    assert_eq!(find(None, &home, path_var.clone()).unwrap(), (on_path.join(exe_name()), "path"));
    let inst = install_dir(&home);
    std::fs::create_dir_all(&inst).unwrap();
    std::fs::write(inst.join(exe_name()), "x").unwrap();
    assert_eq!(find(None, &home, path_var.clone()).unwrap().1, "install");
    let env = home.join("mine.exe");
    std::fs::write(&env, "x").unwrap();
    assert_eq!(find(Some(env.clone().into()), &home, path_var.clone()).unwrap(), (env, "env"));
    // an empty variable counts as unset; one that names no file is an error, not a fallback
    assert_eq!(find(Some("".into()), &home, path_var.clone()).unwrap().1, "install");
    assert!(find(Some(home.join("gone.exe").into()), &home, path_var).unwrap_err().contains(ENV));
    // nothing anywhere: install steps
    let e = find(None, &home.join("empty"), None).unwrap_err();
    assert!(e.contains("gate engine install") && e.contains("GPL") && e.contains("Plain gate test runs in Studio"), "{e}");
    let _ = std::fs::remove_dir_all(&home);
}

/// A zip of `files`, deflated, as a release zip is (flat, no folders).
pub(crate) fn make_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut out = vec![];
    let mut central = vec![];
    for (name, body) in files {
        let mut enc = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
        enc.write_all(body).unwrap();
        let comp = enc.finish().unwrap();
        let mut c = flate2::Crc::new();
        c.update(body);
        let offset = out.len() as u32;
        let head = |sig: u32, central: bool| {
            let mut h = vec![];
            h.extend(sig.to_le_bytes());
            if central {
                h.extend(20u16.to_le_bytes());
            }
            h.extend(20u16.to_le_bytes());
            h.extend(0u16.to_le_bytes());
            h.extend(8u16.to_le_bytes());
            h.extend(0u32.to_le_bytes());
            h.extend(c.sum().to_le_bytes());
            h.extend((comp.len() as u32).to_le_bytes());
            h.extend((body.len() as u32).to_le_bytes());
            h.extend((name.len() as u16).to_le_bytes());
            h.extend(0u16.to_le_bytes());
            if central {
                h.extend([0u8; 10]);
                h.extend(offset.to_le_bytes());
            }
            h.extend(name.as_bytes());
            h
        };
        out.extend(head(0x0403_4b50, false));
        out.extend(&comp);
        central.extend(head(0x0201_4b50, true));
    }
    let cd_at = out.len() as u32;
    let n = files.len() as u16;
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend(n.to_le_bytes());
    out.extend(n.to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(cd_at.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

#[test]
fn install_checks_the_pinned_sha_before_unzipping() {
    let home = std::env::temp_dir().join(format!("gate-engine-install-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let dest = install_dir(&home);
    let exe = exe_name();
    let zip = make_zip(&[(exe.as_str(), b"binary"), ("LICENSE", b"GPL"), ("SOURCE.md", b"source")]);
    // a wrong pin: refused, nothing written
    let e = verify_and_unzip(&zip, &"0".repeat(64), &dest).unwrap_err();
    assert!(e.contains("SHA-256") && e.contains("nothing was installed"), "{e}");
    let siblings = || std::fs::read_dir(dest.parent().unwrap()).map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n != "r-engine-0.32.0").collect::<Vec<_>>()).unwrap_or_default();
    assert!(!dest.exists() && siblings().is_empty(), "{:?}", siblings());
    // the right one: every file kept beside the binary
    let files = verify_and_unzip(&zip, &sha256_hex(&zip), &dest).unwrap();
    assert_eq!(files, vec![exe.clone(), "LICENSE".into(), "SOURCE.md".into()]);
    assert_eq!(std::fs::read(dest.join(&exe)).unwrap(), b"binary");
    assert_eq!(std::fs::read(dest.join("LICENSE")).unwrap(), b"GPL");
    // again, over the old one: replaced, no folder left beside it
    let zip2 = make_zip(&[(exe.as_str(), b"binary 2"), ("LICENSE", b"GPL")]);
    verify_and_unzip(&zip2, &sha256_hex(&zip2), &dest).unwrap();
    assert_eq!(std::fs::read(dest.join(&exe)).unwrap(), b"binary 2");
    assert!(!dest.join("SOURCE.md").exists() && siblings().is_empty(), "{:?}", siblings());
    assert!(installed(&dest));
    // Windows: while r-engine runs from it (a file open without delete sharing), the old
    // install stays whole and nothing is left beside it
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(dest.join(&exe)).unwrap();
        let e = verify_and_unzip(&zip, &sha256_hex(&zip), &dest).unwrap_err();
        assert!(e.contains("untouched"), "{e}");
        drop(held);
        assert_eq!(std::fs::read(dest.join(&exe)).unwrap(), b"binary 2");
        assert!(dest.join("LICENSE").is_file() && siblings().is_empty(), "{:?}", siblings());
    }
    // a zip with a path in it, or without the binary, is refused
    let bad = make_zip(&[("../evil", b"x")]);
    assert!(verify_and_unzip(&bad, &sha256_hex(&bad), &dest).unwrap_err().contains("plain file names"));
    let none = make_zip(&[("LICENSE", b"x")]);
    assert!(verify_and_unzip(&none, &sha256_hex(&none), &dest).unwrap_err().contains("has no"));
    // the pins themselves
    assert_eq!(pin_for("windows", "x86_64").unwrap().2, "965c9f2301c11a68306b6d02e71959919d401424d617076b6310e11fb901481f");
    assert!(pin_for("windows", "aarch64").is_none());
    assert!(ENGINE_PINS.iter().all(|p| p.2.len() == 64 && p.1.contains(PINNED)));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn runner_text_carries_the_marker_and_every_context_field() {
    assert!(RUNNER.contains(&format!("\"{MARKER}\"")));
    assert!(RUNNER.contains("print(\"@done\")"));
    let c = JobContext { root: "r", pattern: "p", name_pattern: Some("n"), jest_path: "j", nonce: "x" };
    let a = job_args(Path::new("p.json"), &c, 1);
    let ctx: Value = serde_json::from_str(&a[a.iter().position(|x| x == "--context").unwrap() + 1]).unwrap();
    for k in ctx.as_object().unwrap().keys() {
        assert!(RUNNER.contains(&format!("Context.{k}")), "the runner never reads Context.{k}");
    }
    assert!(RUNNER.contains("Context.ReadSource") && RUNNER.contains("Context.StandIn"));
}

#[test]
fn every_root_is_trusted_and_studio_only_keeps_one_on_studio() {
    let specs = [
        spec("ServerScriptService/common/a.spec", "ServerScriptService/common", None),
        spec("ServerScriptService/TS/b.spec", "ServerScriptService/TS", None),
        spec("ReplicatedStorage/common/c.spec", "ReplicatedStorage/common", None),
        spec("StarterPlayer/StarterPlayerScripts/TS/d.spec", "StarterPlayer/StarterPlayerScripts/TS", None),
        spec("ReplicatedStorage/TS/e.spec", "ReplicatedStorage/TS", Some("physics")),
    ];
    let (r, _) = pre_route(&specs, &[]).unwrap();
    let reasons: Vec<Option<&str>> = r.iter().map(|p| p.as_ref().map(|p| p.reason)).collect();
    // client and shared roots reach r-engine too; only the tag routes
    assert_eq!(reasons, vec![None, None, None, None, Some("tagged")]);
    // a whole root stays on Studio through an instance path glob
    let (r, _) = pre_route(&specs, &["StarterPlayer/**".into()]).unwrap();
    let reasons: Vec<Option<&str>> = r.iter().map(|p| p.as_ref().map(|p| p.reason)).collect();
    assert_eq!(reasons, vec![None, None, None, Some("studioOnly"), Some("tagged")]);
}

#[test]
fn a_file_with_no_tests_is_routed_unless_t_was_given_or_it_failed_to_load() {
    let empty = result("TS/a.spec", &[]);
    let o = read_job(&job(0, vec![line("n", &empty)], None), "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["noTests"]);
    assert!(!o.trusted());
    // -t selected nothing in it: expected
    assert!(read_job(&job(0, vec![line("n", &empty)], None), "n", true, Some(MAX_FRAMES)).trusted());
    // it failed to load: never routed for having no tests, but an r-engine non-pass Studio decides
    let mut broke = empty.clone();
    broke["numFailedSuites"] = json!(1);
    broke["suites"] = json!([{"file": "TS/a.spec", "error": "Requested module was required recursively"}]);
    let o = read_job(&job(0, vec![line("n", &broke)], None), "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["engineFail"]);
    assert!(o.detail[0].contains("failed to load"), "{:?}", o.detail);
}

#[test]
fn routed_files_sharing_a_jest_path_run_in_studio_one_root_at_a_time() {
    let specs = [
        spec("ServerScriptService/TS/x.spec", "ServerScriptService/TS", None),
        spec("ReplicatedStorage/TS/x.spec", "ReplicatedStorage/TS", None),
        spec("ReplicatedStorage/TS/y.spec", "ReplicatedStorage/TS", None),
        spec("ServerScriptService/common/z.spec", "ServerScriptService/common", None),
    ];
    // no clash: one run for all
    assert_eq!(studio_groups(&specs, &[2, 3]), vec![(vec!["ReplicatedStorage/TS".to_string(), "ServerScriptService/common".to_string()], vec![r"(^|/)TS/y\.spec$".to_string(), r"(^|/)common/z\.spec$".to_string()])]);
    // TS/x.spec in two roots, both routed: a run each
    let g = studio_groups(&specs, &[0, 1, 2]);
    assert_eq!(g.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>(), vec![vec!["ReplicatedStorage/TS".to_string()], vec!["ServerScriptService/TS".to_string()]]);
    assert_eq!(g[0].1, vec![r"(^|/)TS/x\.spec$".to_string(), r"(^|/)TS/y\.spec$".to_string()]);
    // the other root's x is trusted: a run of both roots would run it in Studio too
    assert_eq!(studio_groups(&specs, &[1, 3]).len(), 1);
    let mut more = specs.to_vec();
    more.push(spec("ServerScriptService/TS/w.spec", "ServerScriptService/TS", None));
    let g = studio_groups(&more, &[1, 4]);
    assert_eq!(g, vec![(vec!["ReplicatedStorage/TS".to_string()], vec![r"(^|/)TS/x\.spec$".to_string()]), (vec!["ServerScriptService/TS".to_string()], vec![r"(^|/)TS/w\.spec$".to_string()])]);
    // each file's status comes from its own root's run only
    let pre = [None, Some(PreRoute { reason: "studioOnly", detail: String::new() }), None, None];
    let pass = |f: &str| Some(read_job(&job(0, vec![line("n", &result(f, &[("t", "passed", "")]))], None), "n", false, Some(MAX_FRAMES)));
    let fail = Some(read_job(&job(0, vec![line("n", &result("TS/x.spec", &[("blocked", "failed", "BasePart.UnionAsync is not emulated")]))], None), "n", false, Some(MAX_FRAMES)));
    let run = |roots: &[&str], status: &str| StudioRun {
        roots: roots.iter().map(|r| r.to_string()).collect(),
        value: json!({"numPassed": u64::from(status == "passed"), "numFailed": u64::from(status == "failed"), "numSkipped": 0, "numTotal": 1, "numSuites": 1, "numFailedSuites": u64::from(status == "failed"),
            "tests": [{"file": "TS/x.spec", "name": "t", "status": status, "failureMessages": []}], "failures": [], "suiteErrors": [], "id": format!("test-{}", roots[0])}),
    };
    let v = assemble(&specs, &pre, &[fail, None, pass("TS/y.spec"), pass("common/z.spec")], &Studio::Ran(vec![run(&["ReplicatedStorage/TS"], "passed"), run(&["ServerScriptService/TS"], "failed")]));
    assert_eq!(v["files"][0]["studio"], "failed", "{v}");
    assert_eq!(v["files"][1]["studio"], "passed", "{v}");
    assert_eq!((v["numTotal"].as_u64(), v["numFailed"].as_u64()), (Some(4), Some(1)), "{v}");
    assert_eq!(v["studio"]["runs"].as_array().unwrap().len(), 2);
    assert_eq!(v["studio"]["runs"][1]["roots"], json!(["ServerScriptService/TS"]));
    // auto: a run that couldn't start leaves its files not run, without an error
    let skipped = StudioRun { roots: vec!["ServerScriptService/TS".into()], value: json!({"ran": false, "reason": "no room for a test Studio"}) };
    let v = assemble(&specs, &pre, &[Some(read_job(&job(0, vec![line("n", &result("TS/x.spec", &[("b", "failed", "BasePart.UnionAsync is not emulated")]))], None), "n", false, Some(MAX_FRAMES))), None, pass("TS/y.spec"), pass("common/z.spec")], &Studio::Ran(vec![run(&["ReplicatedStorage/TS"], "passed"), skipped]));
    assert!(v["error"].is_null(), "{v}");
    assert_eq!((v["files"][0]["studio"].as_str(), v["complete"].as_bool()), (Some("notRun"), Some(false)));
}

#[test]
fn a_split_follow_up_records_as_one_run_that_fails_if_any_failed() {
    let run = |status: &str, n: u64| json!({"numPassed": u64::from(status == "passed") * n, "numFailed": u64::from(status == "failed"), "numSkipped": 0, "numTotal": n, "numSuites": 1, "numFailedSuites": u64::from(status == "failed"),
        "tests": [{"file": "TS/x.spec", "name": "t", "status": status}], "failures": [], "suiteErrors": [], "error": null});
    let v = combined(&[run("failed", 1), run("passed", 2)]);
    assert_eq!((v["numTotal"].as_u64(), v["numFailed"].as_u64(), v["tests"].as_array().unwrap().len()), (Some(3), Some(1), 2));
    assert_eq!(crate::testrun::exit_code(&v), 2);
    assert_eq!(crate::testrun::exit_code(&combined(&[run("passed", 1), run("passed", 1)])), 0);
}

#[test]
fn an_engine_fail_is_routed_and_studio_decides_else_it_counts_unconfirmed() {
    let specs = [spec("ServerScriptService/TS/a.spec", "ServerScriptService/TS", None), spec("ReplicatedStorage/common/x.spec", "ReplicatedStorage/common", None)];
    let pass = Some(read_job(&job(0, vec![line("n", &result("TS/a.spec", &[("t", "passed", "")]))], None), "n", false, Some(MAX_FRAMES)));
    // x: one plain failure, one Blocked test, one pass
    let x = read_job(&job(0, vec![line("n", &result("common/x.spec", &[("doors swing", "failed", "Expected: 90"), ("unions", "failed", "BasePart.UnionAsync is not emulated"), ("ok", "passed", "")]))], None), "n", false, Some(MAX_FRAMES));
    assert_eq!(x.reasons, vec!["engineFail", "blocked"]);
    assert!(!x.trusted());
    let studio = |status: &str| StudioRun {
        roots: vec!["ReplicatedStorage/common".into()],
        value: json!({"numPassed": u64::from(status == "passed"), "numFailed": u64::from(status == "failed"), "numSkipped": 0, "numTotal": 1, "numSuites": 1, "numFailedSuites": u64::from(status == "failed"),
            "tests": [{"file": "common/x.spec", "name": "doors swing", "status": status, "failureMessages": []}],
            "failures": if status == "failed" { json!([{"file": "common/x.spec", "test": "doors swing", "message": "Expected: 90"}]) } else { json!([]) }, "suiteErrors": [], "error": null}),
    };
    // Studio passes it: the r-engine failure was false, the run is green and complete
    let v = assemble(&specs, &[None, None], &[pass.clone(), Some(x.clone())], &Studio::Ran(vec![studio("passed")]));
    assert_eq!((crate::testrun::exit_code(&v), v["complete"].as_bool(), v["numFailed"].as_u64()), (0, Some(true), Some(0)), "{v}");
    assert_eq!((v["files"][1]["tier"].as_str(), v["files"][1]["studio"].as_str()), (Some("studio"), Some("passed")));
    assert_eq!(v["unconfirmed"], json!([]));
    // Studio fails it too: confirmed, exit 2 from Studio's failure
    let v = assemble(&specs, &[None, None], &[pass.clone(), Some(x.clone())], &Studio::Ran(vec![studio("failed")]));
    assert_eq!(crate::testrun::exit_code(&v), 2);
    assert_eq!((v["failures"][0]["tier"].as_str(), v["failures"][0]["unconfirmed"].is_null()), (Some("studio"), true), "{v}");
    // no Studio verdict: its r-engine results count (Blocked left out), marked unconfirmed
    for studio in [Studio::NotAsked, Studio::Skipped("serve not running".into())] {
        let v = assemble(&specs, &[None, None], &[pass.clone(), Some(x.clone())], &studio);
        assert_eq!(crate::testrun::exit_code(&v), 2, "{v}");
        assert_eq!((v["numPassed"].as_u64(), v["numFailed"].as_u64(), v["numTotal"].as_u64()), (Some(2), Some(1), Some(3)), "{v}");
        assert_eq!((v["unconfirmed"].clone(), v["numUnconfirmedFailed"].as_u64(), v["complete"].as_bool()), (json!(["common/x.spec"]), Some(1), Some(false)));
        let f = &v["files"][1];
        assert_eq!((f["tier"].as_str(), f["studio"].as_str(), f["unconfirmed"].as_bool()), (Some("none"), Some("notRun"), Some(true)));
        assert_eq!(v["failures"].as_array().unwrap().len(), 1);
        assert_eq!((v["failures"][0]["test"].as_str(), v["failures"][0]["unconfirmed"].as_bool()), (Some("doors swing"), Some(true)));
        let t = text(&v, 2);
        assert!(t.contains("[engine, unconfirmed] FAIL  common/x.spec  doors swing") && t.contains("UNCONFIRMED: 1 failures in 1 files") && t.contains("--then-studio"), "{t}");
    }
    // a single file that only failed to load in r-engine: exit 2, never "no test was counted"
    let mut broke = result("common/x.spec", &[]);
    broke["numFailedSuites"] = json!(1);
    broke["suites"] = json!([{"file": "common/x.spec", "error": "attempt to index nil"}]);
    let o = read_job(&job(0, vec![line("n", &broke)], None), "n", false, Some(MAX_FRAMES));
    let v = assemble(&specs[1..], &[None], &[Some(o)], &Studio::NotAsked);
    assert_eq!((crate::testrun::exit_code(&v), v["error"].is_null(), v["numUnconfirmedFailed"].as_u64()), (2, true, Some(1)), "{v}");
    assert_eq!(v["suiteErrors"][0]["unconfirmed"], true);
    // only Blocked failures: routed and not run, never counted
    let b = read_job(&job(0, vec![line("n", &result("common/x.spec", &[("unions", "failed", "BasePart.UnionAsync is not emulated")]))], None), "n", false, Some(MAX_FRAMES));
    let v = assemble(&specs, &[None, None], &[pass, Some(b)], &Studio::NotAsked);
    assert_eq!((crate::testrun::exit_code(&v), v["unconfirmed"].clone(), v["complete"].as_bool()), (0, json!([]), Some(false)), "{v}");
}

#[test]
fn a_job_past_the_frames_threshold_is_routed_even_when_it_passed() {
    let pass = result("TS/a.spec", &[("walks", "passed", "")]);
    let framed = |frames: u64| {
        let mut j = job(0, vec![line("n", &pass)], None);
        j["summary"]["frames"] = json!(frames);
        j
    };
    let o = read_job(&framed(61), "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["virtualTime"]);
    assert!(o.detail[0].contains("61 frames") && o.detail[0].contains("maxFrames 60"), "{:?}", o.detail);
    assert_eq!(o.engine["frames"], 61);
    // at the threshold, or with it off: trusted
    assert!(read_job(&framed(60), "n", false, Some(MAX_FRAMES)).trusted());
    assert!(read_job(&framed(5000), "n", false, None).trusted());
    assert!(read_job(&framed(200), "n", false, Some(300)).trusted());
}

#[test]
fn a_job_with_no_whole_frame_count_is_read_as_a_float_or_routed() {
    let pass = result("TS/a.spec", &[("walks", "passed", "")]);
    let with = |frames: Value| {
        let mut j = job(0, vec![line("n", &pass)], None);
        j["summary"]["frames"] = frames;
        j
    };
    // a float count is read as one
    let o = read_job(&with(json!(61.0)), "n", false, Some(MAX_FRAMES));
    assert_eq!((o.reasons.clone(), o.engine["frames"].as_u64()), (vec!["virtualTime"], Some(61)));
    assert!(read_job(&with(json!(12.0)), "n", false, Some(MAX_FRAMES)).trusted());
    // no count (missing, renamed, not a number) with the rule on: routed, never trusted silently
    for f in [Value::Null, json!("61"), json!(-1.0)] {
        let o = read_job(&with(f.clone()), "n", false, Some(MAX_FRAMES));
        assert_eq!((o.reasons.clone(), o.engine["framesMissing"].as_bool()), (vec!["virtualTime"], Some(true)), "{f}");
        assert!(o.detail[0].contains("no frames in r-engine's summary"), "{:?}", o.detail);
    }
    // with the rule off, a missing count doesn't matter
    assert!(read_job(&with(Value::Null), "n", false, None).trusted());
}

#[test]
fn a_crash_hang_or_missing_job_with_no_studio_verdict_is_an_unconfirmed_failure() {
    let specs = [spec("ServerScriptService/TS/a.spec", "ServerScriptService/TS", None), spec("ServerScriptService/TS/b.spec", "ServerScriptService/TS", None)];
    let pass = Some(read_job(&job(0, vec![line("n", &result("TS/a.spec", &[("t", "passed", "")]))], None), "n", false, Some(MAX_FRAMES)));
    let mut crashed = job(101, vec![], None);
    crashed["summary"]["failure"] = json!("boom");
    let mut hung = job(0, vec![json!({"kind": "print", "message": "waiting"})], None);
    hung["summary"]["status"] = json!("yielded");
    for (b, says) in [
        (Some(read_job(&crashed, "n", false, Some(MAX_FRAMES))), "panicked"),
        (Some(read_job(&job(124, vec![], None), "n", false, Some(MAX_FRAMES))), "--file-timeout"),
        (Some(read_job(&hung, "n", false, Some(MAX_FRAMES))), "no result line"),
        (None, "no result for this job"),
    ] {
        for studio in [Studio::NotAsked, Studio::Skipped("serve not running".into())] {
            let v = assemble(&specs, &[None, None], &[pass.clone(), b.clone()], &studio);
            assert_eq!(crate::testrun::exit_code(&v), 2, "{says}: {v}");
            assert_eq!((v["unconfirmed"].clone(), v["numUnconfirmedFailed"].as_u64(), v["complete"].as_bool()), (json!(["TS/b.spec"]), Some(1), Some(false)), "{v}");
            assert_eq!((v["numTotal"].as_u64(), v["numSuites"].as_u64(), v["numFailedSuites"].as_u64()), (Some(1), Some(2), Some(1)), "{v}");
            let e = &v["suiteErrors"][0];
            assert_eq!((e["file"].as_str(), e["tier"].as_str(), e["unconfirmed"].as_bool()), (Some("TS/b.spec"), Some("engine"), Some(true)), "{v}");
            assert!(e["message"].as_str().unwrap().contains(says), "{v}");
            let f = &v["files"][1];
            assert_eq!((f["tier"].as_str(), f["studio"].as_str(), f["unconfirmed"].as_bool()), (Some("none"), Some("notRun"), Some(true)));
        }
        // Studio's verdict replaces it
        let run = StudioRun { roots: vec!["ServerScriptService/TS".into()], value: json!({"numPassed": 1, "numFailed": 0, "numSkipped": 0, "numTotal": 1, "numSuites": 1, "numFailedSuites": 0,
            "tests": [{"file": "TS/b.spec", "name": "t", "status": "passed", "failureMessages": []}], "failures": [], "suiteErrors": [], "error": null}) };
        let v = assemble(&specs, &[None, None], &[pass.clone(), b], &Studio::Ran(vec![run]));
        assert_eq!((crate::testrun::exit_code(&v), v["unconfirmed"].clone()), (0, json!([])), "{v}");
    }
    // distrust alone (virtualTime, suiteMismatch, noTests, a studioOnly glob) stays exit 0, incomplete
    let mut framed = job(0, vec![line("n", &result("TS/b.spec", &[("t", "passed", "")]))], None);
    framed["summary"]["frames"] = json!(400);
    let v = assemble(&specs, &[None, None], &[pass.clone(), Some(read_job(&framed, "n", false, Some(MAX_FRAMES)))], &Studio::NotAsked);
    assert_eq!((crate::testrun::exit_code(&v), v["complete"].as_bool(), v["unconfirmed"].clone()), (0, Some(false), json!([])), "{v}");
    let v = assemble(&specs, &[None, Some(PreRoute { reason: "studioOnly", detail: "x".into() })], &[pass, None], &Studio::NotAsked);
    assert_eq!((crate::testrun::exit_code(&v), v["unconfirmed"].clone()), (0, json!([])), "{v}");
}

#[test]
fn a_failed_suite_with_no_failed_test_or_error_text_is_an_engine_fail() {
    let specs = [spec("ServerScriptService/TS/a.spec", "ServerScriptService/TS", None)];
    // Jest failed the suite (a hook) with every test passed and no testExecError
    let mut r = result("TS/a.spec", &[("t", "passed", "")]);
    r["numFailedSuites"] = json!(1);
    let o = read_job(&job(0, vec![line("n", &r)], None), "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["engineFail"]);
    assert!(o.detail[0].contains("no failed test or error text"), "{:?}", o.detail);
    let v = assemble(&specs, &[None], &[Some(o)], &Studio::NotAsked);
    assert_eq!((crate::testrun::exit_code(&v), v["numUnconfirmedFailed"].as_u64(), v["numPassed"].as_u64()), (2, Some(1), Some(1)), "{v}");
    assert_eq!(v["suiteErrors"][0]["unconfirmed"], true, "{v}");
    // a failed status with numFailed 0 counts too
    let mut r = result("TS/a.spec", &[("t", "failed", "Expected: 1")]);
    r["numFailed"] = json!(0);
    r["numFailedSuites"] = json!(0);
    assert_eq!(read_job(&job(0, vec![line("n", &r)], None), "n", false, Some(MAX_FRAMES)).reasons, vec!["engineFail"]);
    // a suite failed only by a Blocked test stays routed, not failed
    let r = result("TS/a.spec", &[("unions", "failed", "BasePart.UnionAsync is not emulated")]);
    assert_eq!(read_job(&job(0, vec![line("n", &r)], None), "n", false, Some(MAX_FRAMES)).reasons, vec!["blocked"]);
}

#[test]
fn an_unconfirmed_job_that_ran_two_files_counts_only_its_own() {
    let specs = [spec("ServerScriptService/TS/a.spec", "ServerScriptService/TS", None)];
    // a's job also ran b (suiteMismatch); b's test failed, a's passed
    let mut r = result("TS/a.spec", &[("a1", "passed", "")]);
    r["tests"].as_array_mut().unwrap().push(json!({"file": "TS/b.spec", "name": "b1", "status": "failed", "failureMessages": ["Expected: 1"], "durationMs": 1}));
    r["numFailed"] = json!(1);
    r["numTotal"] = json!(2);
    r["numSuites"] = json!(2);
    r["numFailedSuites"] = json!(1);
    let o = read_job(&job(0, vec![line("n", &r)], None), "n", false, Some(MAX_FRAMES));
    assert_eq!(o.reasons, vec!["engineFail", "suiteMismatch"]);
    let v = assemble(&specs, &[None], &[Some(o)], &Studio::NotAsked);
    // b1 isn't counted here (b's own job counts it); a still fails, by its synthetic suite error
    assert!(v["tests"].as_array().unwrap().iter().all(|t| t["file"] == "TS/a.spec"), "{v}");
    assert_eq!((crate::testrun::exit_code(&v), v["numTotal"].as_u64(), v["numFailed"].as_u64(), v["numFailedSuites"].as_u64()), (2, Some(1), Some(0), Some(1)), "{v}");
}

#[test]
fn a_shared_datamodel_load_error_is_found_and_the_file_alone_replaces_it() {
    let group = json!({
        "id": "test-1", "exitCode": 2, "error": null,
        "numPassed": 1, "numFailed": 0, "numSkipped": 0, "numTotal": 1, "numSuites": 3, "numFailedSuites": 2,
        "tests": [{"file": "TS/a.spec", "name": "a", "status": "passed"}],
        "failures": [],
        "suiteErrors": [
            {"file": "TS/b.spec", "message": "JestRuntime:1184: ServerScriptService.TS.net:12: [Blink]: An instance of blink is already running with the remote scope \"BASE\""},
            {"file": "TS/c.spec", "message": "attempt to index nil with 'x'"},
        ],
    });
    // only the Blink clash, not an ordinary load error
    assert_eq!(clashed(&group), vec!["TS/b.spec".to_string()]);
    let alone = json!({"id": "test-2", "error": null, "numPassed": 2, "numFailed": 0, "numSkipped": 0, "numTotal": 2, "numSuites": 1, "numFailedSuites": 0,
        "tests": [{"file": "TS/b.spec", "name": "b1", "status": "passed"}, {"file": "TS/b.spec", "name": "b2", "status": "passed"}], "failures": [], "suiteErrors": []});
    let v = rerun_merged(&group, "TS/b.spec", &alone);
    assert_eq!((v["numPassed"].as_u64(), v["numTotal"].as_u64(), v["numSuites"].as_u64(), v["numFailedSuites"].as_u64()), (Some(3), Some(3), Some(3), Some(1)), "{v}");
    assert_eq!(v["suiteErrors"].as_array().unwrap().len(), 1);
    assert_eq!(v["rerunAlone"], json!([{"file": "TS/b.spec", "id": "test-2"}]));
    assert_eq!(v["exitCode"], 2, "c still failed to load");
    assert_eq!(studio_status(&v, "TS/b.spec"), "passed");
    // a rerun that couldn't start: the clash no longer fails the file, it is not run
    let v = rerun_merged(&group, "TS/b.spec", &json!({"ran": false, "reason": "no RAM"}));
    assert_eq!((v["numSuites"].as_u64(), v["numFailedSuites"].as_u64(), studio_status(&v, "TS/b.spec")), (Some(2), Some(1), "notRun"), "{v}");
    assert_eq!(v["rerunAlone"][0]["error"], "no RAM");
    // the merged runs record as one: the cleared clash isn't a failure there
    assert_eq!(crate::testrun::exit_code(&combined(&[rerun_merged(&group, "TS/b.spec", &alone)])), 2);
}

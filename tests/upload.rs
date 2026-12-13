//! `gate upload` and `gate upload record`: files staged into a temp folder standing in for
//! `~/RobloxUploads`, the ledger beside a temp project. Temp homes and `GATE_UPLOAD_DIR` only:
//! never the real `~/RobloxUploads`, never Studio, never the network.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

static N: AtomicU32 = AtomicU32::new(0);

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-upload-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A project folder with `default.project.json` (and `creator` as its `gate.assetCreator`).
fn project(root: &Path, creator: Option<&str>) -> PathBuf {
    let p = root.join("proj");
    std::fs::create_dir_all(&p).unwrap();
    let gate = creator.map(|c| format!(r#","gate":{{"assetCreator":{c}}}"#)).unwrap_or_default();
    std::fs::write(p.join("default.project.json"), format!(r#"{{"name":"t","tree":{{"$className":"DataModel"}}{gate}}}"#)).unwrap();
    p
}

/// Runs gate in `cwd` with `root/home` as home and `root/up` as the upload folder; (exit code,
/// stdout as one JSON object, stderr).
fn run(root: &Path, cwd: &Path, args: &[&str]) -> (i32, Value, String) {
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(args)
        .current_dir(cwd)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("GATE_UPLOAD_DIR", root.join("up"))
        .env_remove("GATE_UPLOADER")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let v: Value = serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("stdout isn't one JSON object: {text:?} (stderr {})", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(text.trim().lines().count(), 1, "one line of JSON: {text:?}");
    (out.status.code().unwrap(), v, String::from_utf8_lossy(&out.stderr).to_string())
}

#[test]
fn upload_stages_prints_the_call_then_record_makes_it_uploaded() {
    let root = temp("flow");
    let p = project(&root, Some(r#"{"group":77}"#));
    std::fs::write(p.join("hen.png"), b"hen pixels").unwrap();
    std::fs::write(p.join("coop.glb"), b"glTF coop").unwrap();
    // no ledger yet
    let (code, v, err) = run(&root, &p, &["upload", "hen.png", "coop.glb", "--json"]);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["creator"]["group"], 77);
    assert_eq!(v["warnings"].as_array().unwrap().len(), 0, "{v}");
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    let hen = &files[0];
    assert_eq!((hen["state"].as_str(), hen["assetType"].as_str()), (Some("staged"), Some("Image")));
    assert_eq!(files[1]["assetType"], "Model");
    let staged = PathBuf::from(hen["staged"].as_str().unwrap());
    assert!(staged.starts_with(root.join("up")), "{staged:?}");
    assert_eq!(std::fs::read(&staged).unwrap(), b"hen pixels");
    let sha = hen["sha256"].as_str().unwrap();
    assert_eq!(staged.file_name().unwrap().to_string_lossy(), format!("{}-hen.png", &sha[..12]));
    let inv = &hen["invoke"];
    assert_eq!((inv["method"].as_str(), inv["endpoint"].as_str()), (Some("POST"), Some("/assets/v1/assets")));
    assert_eq!(inv["files"][0]["name"], "fileContent");
    assert_eq!(inv["files"][0]["path"], staged.display().to_string());
    let body: Value = serde_json::from_str(inv["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["request"]["creationContext"]["creator"]["groupId"], "77");
    assert!(hen["record"].as_str().unwrap().starts_with("gate upload record "), "{hen}");
    assert!(!p.join("gate-uploads.json").exists(), "staging writes no ledger");

    // again: the same staged file, kept
    let (code, v, _) = run(&root, &p, &["upload", "hen.png", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["files"][0]["alreadyStaged"], true);

    // record (from the staged copy: same bytes, original name kept)
    let (code, v, err) = run(&root, &p, &["upload", "record", staged.to_str().unwrap(), "--asset-id", "555", "--moderation", "Approved", "--by", "card-9", "--json"]);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["state"], "recorded");
    assert_eq!(v["content"], "rbxassetid://555");
    let ledger: Value = serde_json::from_str(&std::fs::read_to_string(p.join("gate-uploads.json")).unwrap()).unwrap();
    let e = &ledger["uploads"][0];
    assert_eq!((e["sha256"].as_str(), e["assetId"].as_u64(), e["assetType"].as_str(), e["name"].as_str(), e["uploader"].as_str(), e["moderation"].as_str()), (Some(sha), Some(555), Some("Image"), Some("hen.png"), Some("card-9"), Some("Approved")));
    assert!(e["date"].as_str().unwrap().ends_with('Z'));

    // now the hen is uploaded: its id, nothing staged; a copy under another name too
    std::fs::remove_dir_all(root.join("up")).unwrap();
    std::fs::write(p.join("hen-copy.png"), b"hen pixels").unwrap();
    let (code, v, _) = run(&root, &p, &["upload", "hen.png", "hen-copy.png", "coop.glb", "--json"]);
    assert_eq!(code, 0);
    for f in &v["files"].as_array().unwrap()[..2] {
        assert_eq!((f["state"].as_str(), f["assetId"].as_u64(), f["content"].as_str()), (Some("uploaded"), Some(555), Some("rbxassetid://555")), "{f}");
        assert!(f.get("staged").is_none() && f.get("invoke").is_none());
    }
    assert_eq!(v["files"][2]["state"], "staged");
    let up: Vec<_> = std::fs::read_dir(root.join("up")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(up.len(), 1, "only the coop staged: {up:?}");

    // the same id again is fine; another id is refused and changes nothing
    let (code, v, _) = run(&root, &p, &["upload", "record", "hen.png", "--asset-id", "555", "--json"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyRecorded")));
    let before = std::fs::read(p.join("gate-uploads.json")).unwrap();
    let (code, v, _) = run(&root, &p, &["upload", "record", "hen.png", "--asset-id", "556", "--json"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("rbxassetid://555"), "{v}");
    assert_eq!(std::fs::read(p.join("gate-uploads.json")).unwrap(), before);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn one_refused_file_stages_nothing() {
    let root = temp("refuse");
    let p = project(&root, None);
    std::fs::write(p.join("ok.png"), b"x").unwrap();
    std::fs::write(p.join("anim.gif"), b"x").unwrap();
    std::fs::File::create(p.join("big.mp3")).unwrap().set_len(20 * 1024 * 1024 + 1).unwrap();
    std::fs::write(p.join("sprite.aseprite"), b"x").unwrap();
    for (file, words) in [("anim.gif", "can't upload .gif"), ("big.mp3", "20 MB"), ("sprite.aseprite", "--asset-type")] {
        let (code, v, _) = run(&root, &p, &["upload", "ok.png", file, "--json"]);
        assert_eq!(code, 2, "{file}: {v}");
        let e = v["error"].as_str().unwrap();
        assert!(e.contains(words) && e.contains("Nothing was staged"), "{file}: {e}");
        assert!(!root.join("up").exists(), "{file}: something was staged");
    }
    // a missing file is an error (1)
    let (code, v, _) = run(&root, &p, &["upload", "gone.png", "--json"]);
    assert_eq!(code, 1, "{v}");
    // .aseprite with its type goes
    let (code, v, _) = run(&root, &p, &["upload", "sprite.aseprite", "--asset-type", "Image", "--json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["files"][0]["assetType"], "Image");
    assert!(v["files"][0]["record"].as_str().unwrap().contains("--asset-type Image"), "{v}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn no_creator_warns_and_leaves_a_placeholder_and_flags_override() {
    let root = temp("creator");
    let p = project(&root, None);
    std::fs::write(p.join("moo.ogg"), b"moo").unwrap();
    let (code, v, _) = run(&root, &p, &["upload", "moo.ogg", "--json"]);
    assert_eq!(code, 0, "{v}");
    assert!(v["creator"].is_null());
    assert!(v["warnings"][0].as_str().unwrap().contains("assetCreator"), "{v}");
    assert!(v["files"][0]["invoke"]["body"].as_str().unwrap().contains("<your Roblox userId>"));
    assert_eq!(v["files"][0]["assetType"], "Audio");
    let (code, v, _) = run(&root, &p, &["upload", "moo.ogg", "--user", "12", "--json"]);
    assert_eq!(code, 0);
    assert!(v["warnings"].as_array().unwrap().is_empty());
    assert!(v["files"][0]["invoke"]["body"].as_str().unwrap().contains(r#""userId":"12""#));
    // --dir wins over GATE_UPLOAD_DIR
    let other = root.join("other");
    let (code, v, _) = run(&root, &p, &["upload", "moo.ogg", "--dir", other.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0);
    assert!(v["files"][0]["staged"].as_str().unwrap().starts_with(other.to_str().unwrap()), "{v}");
    // a relative --dir comes out absolute, without `..`
    std::fs::create_dir_all(root.join("rel")).unwrap();
    let (code, v, _) = run(&root, &p, &["upload", "moo.ogg", "--dir", "../rel/./up", "--json"]);
    assert_eq!(code, 0, "{v}");
    let staged = v["files"][0]["staged"].as_str().unwrap();
    assert!(Path::new(staged).is_absolute() && !staged.contains("..") && !staged.contains("/./"), "{staged}");
    // compared canonical on both sides (Windows gives `\\?\` paths, macOS /private/var)
    assert!(std::fs::canonicalize(staged).unwrap().starts_with(std::fs::canonicalize(root.join("rel")).unwrap().join("up")), "{staged}");
    assert_eq!(v["files"][0]["invoke"]["files"][0]["path"], staged);
    // a name the staged file can't keep goes into the record line, and the ledger keeps it
    std::fs::write(p.join("big moo.ogg"), b"big moo").unwrap();
    let (code, v, _) = run(&root, &p, &["upload", "big moo.ogg", "--json"]);
    assert_eq!(code, 0, "{v}");
    let line = v["files"][0]["record"].as_str().unwrap();
    assert!(line.contains("--name 'big moo.ogg'"), "{line}");
    let staged = v["files"][0]["staged"].as_str().unwrap();
    let (code, v, _) = run(&root, &p, &["upload", "record", staged, "--asset-id", "8", "--name", "big moo.ogg", "--json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["entry"]["name"], "big moo.ogg");
    assert!(!v["files"].is_array());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn without_a_project_upload_says_to_pass_one() {
    let root = temp("noproj");
    let d = root.join("empty");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("a.png"), b"a").unwrap();
    let (code, v, _) = run(&root, &d, &["upload", "a.png", "--json"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("--project"), "{v}");
    let (code, v, _) = run(&root, &d, &["upload", "--json"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("gate upload <file>"), "{v}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_relative_project_comes_out_absolute_in_the_record_line() {
    let root = temp("relproj");
    let p = project(&root, Some(r#"{"user":5}"#));
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("hen.png"), b"hen").unwrap();
    let (code, v, _) = run(&root, &work, &["upload", "hen.png", "--project", "../proj/default.project.json", "--json"]);
    assert_eq!(code, 0, "{v}");
    let line = v["files"][0]["record"].as_str().unwrap();
    let want = format!("--project {}", std::fs::canonicalize(&p).unwrap().join("default.project.json").display());
    // a Windows path is quoted for the shell (`shell_word`): take the quotes off
    let got = line.split(" --project ").nth(1).map(|r| format!("--project {}", r.trim_matches('\''))).unwrap_or_default();
    // the temp folder may sit behind a symlink (macOS /var -> /private/var): compare canonical paths
    let got_path = std::fs::canonicalize(got.trim_start_matches("--project ")).unwrap();
    assert!(!got.contains(".."), "{line}");
    assert_eq!(format!("--project {}", got_path.display()), want, "{line}");
    // and it runs from another folder
    let staged = v["files"][0]["staged"].as_str().unwrap().to_string();
    let proj = got.trim_start_matches("--project ").to_string();
    let (code, v, _) = run(&root, &root, &["upload", "record", &staged, "--asset-id", "3", "--project", &proj, "--json"]);
    assert_eq!(code, 0, "{v}");
    assert!(p.join("gate-uploads.json").is_file());
    let _ = std::fs::remove_dir_all(&root);
}

/// Found, not given (`./default.project.json`): the record line still names the project, as an
/// absolute path. A file gate already staged, given again, is reused as it is (no second
/// prefix) and recorded under its own name.
#[test]
fn a_found_project_is_named_and_a_staged_file_is_reused_as_it_is() {
    let root = temp("staged-again");
    let p = project(&root, Some(r#"{"user":5}"#));
    std::fs::write(p.join("hen.png"), b"hen again").unwrap();
    let (code, v, err) = run(&root, &p, &["upload", "hen.png", "--json"]);
    assert_eq!(code, 0, "{v} {err}");
    let line = v["files"][0]["record"].as_str().unwrap().to_string();
    let proj = line.split(" --project ").nth(1).unwrap_or_else(|| panic!("no --project in {line}")).trim_matches('\'').to_string();
    assert!(Path::new(&proj).is_absolute(), "{line}");
    assert_eq!(std::fs::canonicalize(&proj).unwrap(), std::fs::canonicalize(p.join("default.project.json")).unwrap(), "{line}");
    let staged = v["files"][0]["staged"].as_str().unwrap().to_string();
    let (code, v, err) = run(&root, &p, &["upload", &staged, "--json"]);
    assert_eq!(code, 0, "{v} {err}");
    let f = &v["files"][0];
    assert_eq!((f["staged"].as_str(), f["alreadyStaged"].as_bool()), (Some(staged.as_str()), Some(true)), "{f}");
    let up: Vec<_> = std::fs::read_dir(root.join("up")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(up.len(), 1, "nothing staged twice: {up:?}");
    let body: Value = serde_json::from_str(f["invoke"]["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["request"]["displayName"], "hen", "{body}");
    assert!(!f["record"].as_str().unwrap().contains("--name"), "{f}");
    let (code, v, err) = run(&root, &root, &["upload", "record", &staged, "--asset-id", "8", "--project", &proj, "--json"]);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["entry"]["name"], "hen.png", "{v}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn no_creator_warning_when_every_file_is_already_uploaded() {
    let root = temp("nowarn");
    let p = project(&root, None);
    std::fs::write(p.join("hen.png"), b"hen").unwrap();
    let (code, v, _) = run(&root, &p, &["upload", "record", "hen.png", "--asset-id", "9", "--json"]);
    assert_eq!(code, 0, "{v}");
    let (code, v, _) = run(&root, &p, &["upload", "hen.png", "--json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["files"][0]["state"], "uploaded");
    assert!(v["warnings"].as_array().unwrap().is_empty(), "{v}");
    let _ = std::fs::remove_dir_all(&root);
}

//! `gate skill install`: writes the built-in roblox-gate skill, never into the real home.

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-skill-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Runs the built CLI with `home` as its home folder.
fn gate(home: &PathBuf, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_gate")).args(args).env("CODEX_HOME", home.join("custom")).env("USERPROFILE", home).env("HOME", home).output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

#[test]
fn skill_install_defaults_to_the_claude_skills_folder() {
    let home = temp_root("home");
    let (code, out, err) = gate(&home, &["skill", "install", "--json"]);
    assert_eq!(code, 0, "{err}");
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    let dir = home.join(".claude").join("skills").join("roblox-gate");
    assert_eq!(v["skill"], "roblox-gate");
    assert_eq!(v["dir"], dir.display().to_string());
    assert_eq!(v["changed"], true);
    assert_eq!(v["exitCode"], 0);
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), gate::SKILL_FILES.len());
    assert!(files.iter().all(|f| f["state"] == "new"), "{v}");
    for (rel, text) in gate::SKILL_FILES {
        assert_eq!(std::fs::read_to_string(dir.join(rel)).unwrap(), *text, "{rel}");
    }

    let (_, out, _) = gate(&home, &["skill", "install", "--json"]);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["changed"], false);
    assert!(v["files"].as_array().unwrap().iter().all(|f| f["state"] == "current"), "{v}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn skill_install_path_text_mode() {
    let root = temp_root("path");
    let dir = root.join("my-skill");
    let d = dir.to_string_lossy().to_string();
    let (code, out, err) = gate(&root, &["skill", "install", "--path", &d]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("installed the roblox-gate skill") && out.contains("new "), "{out}");
    assert!(dir.join("SKILL.md").is_file() && dir.join("scripts").join("AgentCoord.luau").is_file());
    assert!(!root.join(".claude").exists(), "wrote into the home folder too");

    let (_, out, _) = gate(&root, &["skill", "install", "--path", &d]);
    assert!(out.contains("already holds this version"), "{out}");

    std::fs::write(dir.join("SKILL.md"), "old").unwrap();
    let (_, out, _) = gate(&root, &["skill", "install", "--path", &d]);
    assert!(out.contains("updated ") && out.contains("SKILL.md") && !out.contains("AgentCoord"), "{out}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn skill_install_error_is_json() {
    let root = temp_root("err");
    // a file where the skill folder should be
    let blocker = root.join("taken");
    std::fs::write(&blocker, "x").unwrap();
    let b = blocker.to_string_lossy().to_string();
    let (code, out, _) = gate(&root, &["skill", "install", "--path", &b, "--json"]);
    assert_eq!(code, 1);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["exitCode"], 1);
    assert!(v["error"].as_str().unwrap().contains("taken"), "{v}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn codex_skill_uses_codex_home() {
    let home = temp_root("codex");
    let (code, _, err) = gate(&home, &["skill", "install", "--codex"]);
    assert_eq!(code, 0, "{err}");
    let skill = std::fs::read_to_string(home.join("custom/skills/roblox-gate/SKILL.md")).unwrap();
    assert!(skill.contains("gate workflow --json"));
    assert!(!home.join(".claude").exists());
    assert_eq!(gate(&home, &["skill", "install", "--codex", "--path", "unused"]).0, 2);
    let _ = std::fs::remove_dir_all(home);
}

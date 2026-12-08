//! How a Studio is started. Everything that differs between the two routes is decided by a
//! [`Route`]; the two starts themselves are `launch::start`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Why gate refuses a Studio that isn't in its own copy of the app (design sections 20, 21): one
/// started from the installed app is where the person's opens would go.
pub const NOT_A_COPY: &str = "gate starts a Studio on a Mac only from its own copy of the Studio app (in \
~/.gate/studio-apps), so the places you open never go to a hidden one. This program isn't in such a copy: \
leave the Studio to gate (unset GATE_STUDIO_EXE) and it makes the copy itself";

/// How long macOS may take to open an app. Serve stops waiting long before; the holder doesn't,
/// so it can kill one that comes late.
pub const OPEN_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Route {
    /// Route A: the holder runs the program itself, suspended, in its own process group. With
    /// `--background` ([`args`]) Studio takes no focus (second spike), so it is the default.
    #[default]
    Exec,
    /// Route B: macOS opens the app (LaunchServices), so launchd is the parent.
    Open,
}

impl Route {
    /// The route to use: what was asked for, else A.
    pub fn pick(asked: Option<Route>) -> Route {
        asked.unwrap_or_default()
    }

    /// Whether the holder is the Studio's parent. Then the pid can't be reused until the holder
    /// reaps it, so it is killed without further proof, and the exit code
    /// is known. If not, the start time in the record is the only proof.
    pub fn is_parent(self) -> bool {
        self == Route::Exec
    }

    /// Whether it starts stopped, to run only once the record names it.
    pub fn starts_suspended(self) -> bool {
        self == Route::Exec
    }
}

/// Tests only: `exec` or `open`, the route of a program that isn't an app, so the fake Studio can
/// be run under both.
pub const ROUTE_ENV: &str = "GATE_HOLD_ROUTE";

/// The route [`ROUTE_ENV`] asks for. Never for an app.
pub fn asked_by_test(exe: &Path, value: Option<&str>) -> Option<Route> {
    match value.filter(|_| app_of(exe).is_none())? {
        "exec" => Some(Route::Exec),
        "open" => Some(Route::Open),
        _ => None,
    }
}

/// The `.app` folder a program is in, if any.
pub fn app_of(exe: &Path) -> Option<PathBuf> {
    exe.ancestors().find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))).map(Path::to_path_buf)
}

/// Refuses a real Studio unless it is in gate's own copy of the app: a bundle in
/// `studio-apps/<version>/` with gate's notes beside it ([`crate::app_copy`]). A program that is
/// neither in an app nor named like Studio (the fake) passes. Callers pass the path with links
/// resolved too.
pub fn check(exe: &Path) -> Result<(), String> {
    let studio = exe.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().starts_with("robloxstudio"));
    match app_of(exe) {
        Some(app) if is_gate_copy(&app) => Ok(()),
        None if !studio => Ok(()),
        _ => Err(NOT_A_COPY.into()),
    }
}

/// Whether `app` is one of gate's copies: `<home>/studio-apps/<version>/<app>` with `copy.json`
/// beside it.
pub fn is_gate_copy(app: &Path) -> bool {
    let Some(dir) = app.parent() else { return false };
    dir.parent().and_then(|r| r.file_name()).is_some_and(|n| n == crate::app_copy::DIR) && dir.join(crate::app_copy::NOTES).is_file()
}

/// The arguments to start with: a Studio run directly also gets its flag not to take focus. With
/// that flag Studio ignores a file given as a bare argument and opens no place at all, so a lone
/// file becomes `--task EditFile --localPlaceFile <file>`.
pub fn args(route: Route, exe: &Path, args: &[String]) -> Vec<String> {
    let mut out = vec![];
    if route == Route::Exec && app_of(exe).is_some() {
        out.push("--background".into());
        if let [file] = args {
            if !file.starts_with('-') {
                out.extend(["--task", "EditFile", "--localPlaceFile"].map(String::from));
            }
        }
    }
    out.extend_from_slice(args);
    out
}

/// Whether a process that route B was given is one this launch started. macOS may open the app
/// that is already running instead: that one is the person's, and is never tracked.
pub fn is_new(created: u64, asked_at: u64) -> bool {
    created >= asked_at
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = "/Applications/RobloxStudio.app/Contents/MacOS/RobloxStudio";

    #[test]
    fn a_real_studio_runs_only_from_gates_copy() {
        for p in [REAL, "/Users/x/Applications/Roblox Studio.APP/Contents/MacOS/thing", "/tmp/RobloxStudio"] {
            assert_eq!(check(Path::new(p)), Err(NOT_A_COPY.to_string()), "{p}");
        }
        assert_eq!(check(Path::new("/tmp/target/debug/examples/gate-fake-studio")), Ok(()));
        let home = std::env::temp_dir().join(format!("gate-route-copy-{}", std::process::id()));
        let dir = home.join(crate::app_copy::DIR).join("0.749.0.1");
        let exe = dir.join("RobloxStudio.app").join("Contents").join("MacOS").join("RobloxStudio");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        // The folder alone isn't enough: gate's notes must be beside the app.
        assert_eq!(check(&exe), Err(NOT_A_COPY.to_string()));
        std::fs::write(dir.join(crate::app_copy::NOTES), b"{}").unwrap();
        assert_eq!(check(&exe), Ok(()));
        // The same layout under another folder name isn't gate's.
        let other = home.join("apps").join("0.749.0.1").join("RobloxStudio.app").join("Contents").join("MacOS").join("RobloxStudio");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(home.join("apps").join("0.749.0.1").join(crate::app_copy::NOTES), b"{}").unwrap();
        assert_eq!(check(&other), Err(NOT_A_COPY.to_string()));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn exec_is_the_default_and_each_routes_rules_follow() {
        let (real, fake) = (Path::new(REAL), Path::new("/tmp/gate-fake-studio"));
        assert_eq!(Route::pick(None), Route::Exec);
        assert_eq!(Route::pick(Some(Route::Exec)), Route::Exec);
        assert_eq!(Route::pick(Some(Route::Open)), Route::Open);
        assert!(!Route::Open.is_parent() && !Route::Open.starts_suspended());
        assert!(Route::Exec.is_parent() && Route::Exec.starts_suspended());
        let a = vec!["/x/gate-a.rbxl".to_string()];
        assert_eq!(args(Route::Open, real, &a), a);
        assert_eq!(
            args(Route::Exec, real, &a),
            ["--background", "--task", "EditFile", "--localPlaceFile", "/x/gate-a.rbxl"]
        );
        let flags = vec!["--task".to_string(), "RunScript".to_string()];
        assert_eq!(args(Route::Exec, real, &flags), ["--background", "--task", "RunScript"]);
        assert_eq!(args(Route::Exec, fake, &a), a);
    }

    #[test]
    fn only_a_program_that_is_no_app_takes_its_route_from_the_environment() {
        let (real, fake) = (Path::new(REAL), Path::new("/tmp/gate-fake-studio"));
        assert_eq!(asked_by_test(fake, Some("open")), Some(Route::Open));
        assert_eq!(asked_by_test(fake, Some("exec")), Some(Route::Exec));
        assert_eq!((asked_by_test(fake, Some("x")), asked_by_test(fake, None)), (None, None));
        assert_eq!((asked_by_test(real, Some("open")), asked_by_test(real, Some("exec"))), (None, None));
    }

    #[test]
    fn a_studio_that_was_already_running_is_not_ours() {
        assert!(!is_new(999, 1000));
        assert!(is_new(1000, 1000) && is_new(1001, 1000));
    }
}

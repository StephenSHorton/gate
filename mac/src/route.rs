//! How a Studio is started. Everything that differs between the two routes is decided by a
//! [`Route`]; the two starts themselves are `launch::start`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Why gate starts no real Studio on a Mac yet (design section 5).
pub const MAC_UNPROVEN: &str = "hidden Studios on macOS aren't proven yet: gate starts none on this Mac, so no \
window can show. Run this on the Windows PC.";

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
    /// reaps it, so it and its process group are killed without further proof, and the exit code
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

/// Refuses a real Studio. Callers pass the path with links resolved.
pub fn check(exe: &Path) -> Result<(), String> {
    let studio = exe.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().starts_with("robloxstudio"));
    if studio || app_of(exe).is_some() {
        return Err(MAC_UNPROVEN.into());
    }
    Ok(())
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
    fn a_real_studio_is_refused() {
        for p in [REAL, "/Users/x/Applications/Roblox Studio.APP/Contents/MacOS/thing", "/tmp/RobloxStudio"] {
            assert_eq!(check(Path::new(p)), Err(MAC_UNPROVEN.to_string()), "{p}");
        }
        assert_eq!(check(Path::new("/tmp/target/debug/examples/gate-fake-studio")), Ok(()));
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

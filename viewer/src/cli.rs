//! gate-view's command line (design section 1, "Commands"): one [`Args`] struct for every
//! flag, checked into one [`Mode`]. `gate view` passes its arguments through unchanged.
//!
//! Exit codes (as `docs/agents.md`): 0 ok, 1 error, 2 refused (`--register` without `--take`
//! over another app's extension) and usage errors (as clap and gate do). With `--json`,
//! stdout holds exactly one JSON object on every path, errors included.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::Parser;
use serde_json::json;

use crate::camera::{parse_camera, CameraSpec, View};
use crate::render::AdapterPref;

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_REFUSED: i32 = 2;

/// Default image size for `--shot`/`--shots`.
pub const DEFAULT_SIZE: (u32, u32) = (1024, 768);
/// Default views for `--shots`.
pub const DEFAULT_VIEWS: [View; 3] = [View::Iso, View::Front, View::Top];

#[derive(Debug, Clone, Parser)]
#[command(name = "gate-view", version, about = "View Roblox model and place files (.rbxm, .rbxmx, .rbxl, .rbxlx), a gate project's world folder or one of its terrain boxes (.vox); read-only")]
pub struct Raw {
    /// The file to view, or a gate project's world folder (or the folder of a project with one).
    pub file: Option<PathBuf>,
    /// Window: select and frame this instance (dot path, `Workspace.Map.Harbor`).
    #[arg(long)]
    pub select: Option<String>,
    /// Window: wait until it is closed instead of returning at once.
    #[arg(long)]
    pub wait: bool,
    /// Headless: render one PNG to this file and exit.
    #[arg(long, value_name = "OUT.PNG")]
    pub shot: Option<PathBuf>,
    /// Headless: render several views into this folder, `<dir>/<view>.png` each.
    #[arg(long, value_name = "DIR")]
    pub shots: Option<PathBuf>,
    /// `--shots` views, comma separated (iso,front,back,left,right,top,bottom).
    #[arg(long, value_name = "LIST")]
    pub views: Option<String>,
    /// Image size, WxH.
    #[arg(long, value_name = "WxH")]
    pub size: Option<String>,
    /// fit (default, = iso), a view name, or pos=x,y,z;look=x,y,z[;fov=70].
    #[arg(long, value_name = "CAM", allow_hyphen_values = true)]
    pub camera: Option<String>,
    /// Frame this instance's subtree instead of everything.
    #[arg(long, value_name = "PATH")]
    pub focus: Option<String>,
    /// Don't draw this subtree (repeatable).
    #[arg(long, value_name = "PATH")]
    pub hide: Vec<String>,
    /// No render: tree summary, bounds, counts, what would be approximated.
    #[arg(long)]
    pub info: bool,
    /// One JSON object on stdout.
    #[arg(long)]
    pub json: bool,
    /// Meshes and images from Roblox. cache: what is on this computer (default without a
    /// window). fetch: download the rest with gate's sign-in (default for the window). off.
    #[arg(long, value_name = "MODE")]
    pub assets: Option<String>,
    /// auto (default), hardware, software. Also GATE_VIEW_ADAPTER.
    #[arg(long, value_name = "WHICH")]
    pub adapter: Option<String>,
    /// Run this ProceduralModel's Generator, Script or ModuleScript (dot path) in a sandbox
    /// first, and show the tree it leaves. Nothing is written back.
    #[arg(long, value_name = "PATH")]
    pub run: Option<String>,
    /// Make gate-view the viewer for .rbxm/.rbxmx (opt-in file association).
    #[arg(long)]
    pub register: bool,
    /// Remove exactly what --register wrote.
    #[arg(long)]
    pub unregister: bool,
    /// What is registered, where it points, whether it's stale or overridden.
    #[arg(long)]
    pub status: bool,
    /// --register: places too (.rbxl/.rbxlx), as "Open with" only unless --take.
    #[arg(long)]
    pub places: bool,
    /// --register: take extensions another app holds.
    #[arg(long)]
    pub take: bool,
}

/// Where meshes and images come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assets {
    Cache,
    Fetch,
    Off,
}

/// What to do, after the flags were checked against each other.
#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    Window { file: PathBuf, select: Option<String>, wait: bool },
    Shot { file: PathBuf, out: PathBuf, camera: CameraSpec },
    Shots { file: PathBuf, dir: PathBuf, views: Vec<View> },
    Info { file: PathBuf },
    Register { places: bool, take: bool },
    Unregister,
    Status,
}

/// Every flag, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub mode: Mode,
    pub json: bool,
    pub size: (u32, u32),
    pub focus: Option<String>,
    pub hide: Vec<String>,
    pub assets: Assets,
    pub adapter: AdapterPref,
    /// `--run`: what to run before showing the file.
    pub run: Option<String>,
}

/// A usage error: exit 2, message says what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError {
    pub message: String,
    /// clap's --help/--version: print `message` to stdout and exit 0.
    pub display_only: bool,
}

fn usage(msg: impl Into<String>) -> UsageError {
    UsageError { message: msg.into(), display_only: false }
}

pub fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let (w, h) = s.trim().split_once(['x', 'X']).ok_or_else(|| format!("--size {s}: give WxH, e.g. 1024x768"))?;
    let n = |v: &str| v.trim().parse::<u32>().ok().filter(|n| (1..=16384).contains(n));
    match (n(w), n(h)) {
        (Some(w), Some(h)) => Ok((w, h)),
        _ => Err(format!("--size {s}: width and height from 1 to 16384, e.g. 1024x768")),
    }
}

pub fn parse_views(s: &str) -> Result<Vec<View>, String> {
    let mut out = vec![];
    for name in s.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        let v = View::parse(name).ok_or_else(|| format!("--views: unknown view {name:?}; use iso, front, back, left, right, top, bottom"))?;
        if !out.contains(&v) {
            out.push(v);
        }
    }
    if out.is_empty() {
        return Err("--views is empty; e.g. --views iso,front,top".into());
    }
    Ok(out)
}

/// Parses gate-view's arguments (`argv[0]` first). `env_adapter` is `GATE_VIEW_ADAPTER`.
pub fn parse<I, T>(argv: I, env_adapter: Option<&str>) -> Result<Args, UsageError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let raw = Raw::try_parse_from(argv).map_err(|e| {
        let display_only = matches!(e.kind(), clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion);
        UsageError { message: e.to_string().trim_end().to_string(), display_only }
    })?;
    check(raw, env_adapter)
}

fn check(r: Raw, env_adapter: Option<&str>) -> Result<Args, UsageError> {
    let modes: Vec<&str> = [
        (r.shot.is_some(), "--shot"),
        (r.shots.is_some(), "--shots"),
        (r.info, "--info"),
        (r.register, "--register"),
        (r.unregister, "--unregister"),
        (r.status, "--status"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, n)| *n)
    .collect();
    if modes.len() > 1 {
        return Err(usage(format!("{} can't be used together; pick one", modes.join(" and "))));
    }
    let mode_name = modes.first().copied().unwrap_or("the window");
    let only = |on: bool, flag: &str, allowed: &[&str]| -> Result<(), UsageError> {
        if on && !allowed.contains(&mode_name) {
            return Err(usage(format!("{flag} works only with {}", allowed.join(" or "))));
        }
        Ok(())
    };
    only(r.select.is_some(), "--select", &["the window"])?;
    only(r.wait, "--wait", &["the window"])?;
    only(r.views.is_some(), "--views", &["--shots"])?;
    only(r.camera.is_some(), "--camera", &["--shot"])?;
    only(r.size.is_some(), "--size", &["--shot", "--shots"])?;
    only(r.assets.is_some(), "--assets", &["--shot", "--shots", "--info", "the window"])?;
    only(r.adapter.is_some(), "--adapter", &["--shot", "--shots", "the window"])?;
    only(r.focus.is_some(), "--focus", &["--shot", "--shots", "--info"])?;
    only(!r.hide.is_empty(), "--hide", &["--shot", "--shots", "--info"])?;
    only(r.run.is_some(), "--run", &["--shot", "--shots", "--info", "the window"])?;
    only(r.places, "--places", &["--register"])?;
    only(r.take, "--take", &["--register"])?;
    only(r.json, "--json", &["--shot", "--shots", "--info", "--register", "--unregister", "--status"])?;

    let file_modes = ["the window", "--shot", "--shots", "--info"];
    let file = match (&r.file, file_modes.contains(&mode_name)) {
        (Some(f), true) => Some(f.clone()),
        (None, true) => {
            return Err(usage(format!(
                "{} needs a file: gate-view <file.rbxm|.rbxmx|.rbxl|.rbxlx, or a world folder>{}",
                if mode_name == "the window" { "gate-view" } else { mode_name },
                if mode_name == "the window" { String::new() } else { format!(" {mode_name} ...") }
            )))
        }
        (Some(f), false) => return Err(usage(format!("{mode_name} takes no file (got {})", f.display()))),
        (None, false) => None,
    };

    let size = match &r.size {
        Some(s) => parse_size(s).map_err(usage)?,
        None => DEFAULT_SIZE,
    };
    let assets = match r.assets.as_deref().map(|s| s.trim().to_ascii_lowercase()) {
        // Shots make no network call unless asked to.
        None if mode_name == "the window" => Assets::Fetch,
        None => Assets::Cache,
        Some(s) if s == "cache" => Assets::Cache,
        Some(s) if s == "fetch" => Assets::Fetch,
        Some(s) if s == "off" => Assets::Off,
        Some(s) => return Err(usage(format!("--assets {s}: use cache, fetch or off"))),
    };
    let adapter = match r.adapter.as_deref().or(env_adapter.filter(|s| !s.trim().is_empty())) {
        None => AdapterPref::Auto,
        Some(s) => AdapterPref::parse(s).ok_or_else(|| usage(format!("adapter {s:?} (--adapter or GATE_VIEW_ADAPTER): use auto, hardware or software")))?,
    };

    let mode = match mode_name {
        "--shot" => {
            let camera = match &r.camera {
                Some(c) => parse_camera(c).map_err(|e| usage(format!("--camera: {e}")))?,
                None => CameraSpec::View(View::Iso),
            };
            Mode::Shot { file: file.expect("checked"), out: r.shot.clone().expect("mode"), camera }
        }
        "--shots" => {
            let views = match &r.views {
                Some(v) => parse_views(v).map_err(usage)?,
                None => DEFAULT_VIEWS.to_vec(),
            };
            Mode::Shots { file: file.expect("checked"), dir: r.shots.clone().expect("mode"), views }
        }
        "--info" => Mode::Info { file: file.expect("checked") },
        "--register" => Mode::Register { places: r.places, take: r.take },
        "--unregister" => Mode::Unregister,
        "--status" => Mode::Status,
        _ => Mode::Window { file: file.expect("checked"), select: r.select.clone(), wait: r.wait },
    };
    if r.run.as_deref().is_some_and(|p| p.trim().is_empty()) {
        return Err(usage("--run needs a dot path, e.g. --run Model.Stairs"));
    }
    Ok(Args { mode, json: r.json, size, focus: r.focus, hide: r.hide, assets, adapter, run: r.run })
}

/// A failure of a mode: message (what to do next) and exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub message: String,
    pub code: i32,
}

impl Failure {
    pub fn error(msg: impl Into<String>) -> Failure {
        Failure { message: msg.into(), code: EXIT_ERROR }
    }
}

/// Runs one mode; each returns the JSON object to print on success. The window lives in
/// `window.rs`, the headless modes in `shots.rs`, the file association in `assoc.rs`.
pub fn dispatch(args: &Args) -> Result<serde_json::Value, Failure> {
    match &args.mode {
        Mode::Window { .. } => crate::window::run(args),
        Mode::Shot { .. } | Mode::Shots { .. } | Mode::Info { .. } => crate::shots::run_for_cli(args),
        Mode::Register { .. } | Mode::Unregister | Mode::Status => crate::assoc::run(args),
    }
}

/// Prints an error the way the flags ask: one JSON object on stdout with `--json`, else
/// `gate-view: <message>` on stderr.
pub fn report_error(json: bool, message: &str, code: i32) {
    if json {
        println!("{}", json!({"error": message, "exitCode": code}));
    } else {
        eprintln!("gate-view: {message}");
    }
}

/// The whole program: parse, dispatch, print, exit code.
pub fn run<I, T>(argv: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let argv: Vec<OsString> = argv.into_iter().map(Into::into).collect();
    let wants_json = argv.iter().skip(1).any(|a| a == "--json");
    let env = std::env::var("GATE_VIEW_ADAPTER").ok();
    let args = match parse(argv, env.as_deref()) {
        Ok(a) => a,
        Err(e) if e.display_only => {
            println!("{}", e.message);
            return EXIT_OK;
        }
        Err(e) => {
            report_error(wants_json, &e.message, EXIT_REFUSED);
            return EXIT_REFUSED;
        }
    };
    match dispatch(&args) {
        Ok(v) => {
            // A mode may answer with a report and a non-zero `exitCode` (`--register` refused
            // over a held extension: exit 2 with the whole report as the JSON).
            let code = v.get("exitCode").and_then(|c| c.as_i64()).map(|c| c as i32).unwrap_or(EXIT_OK);
            if args.json {
                let mut v = v;
                if let Some(o) = v.as_object_mut() {
                    o.entry("exitCode").or_insert(json!(EXIT_OK));
                }
                println!("{v}");
            } else if code != EXIT_OK {
                if let Some(e) = v.get("error").and_then(|e| e.as_str()) {
                    eprintln!("gate-view: {e}");
                }
            }
            code
        }
        Err(f) => {
            report_error(args.json, &f.message, f.code);
            f.code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Camera;
    use glam::Vec3;

    fn p(args: &[&str]) -> Result<Args, UsageError> {
        parse(std::iter::once("gate-view").chain(args.iter().copied()), None)
    }

    #[test]
    fn cli_parses_every_mode() {
        let a = p(&["m.rbxm"]).unwrap();
        assert_eq!(a.mode, Mode::Window { file: "m.rbxm".into(), select: None, wait: false });
        assert_eq!((a.size, a.assets, a.adapter, a.json), (DEFAULT_SIZE, Assets::Fetch, AdapterPref::Auto, false));
        for mode in [&["--shot", "o.png"][..], &["--shots", "out"], &["--info"]] {
            let with = |more: &[&str]| p(&[&["m.rbxm"], mode, more].concat()).unwrap().assets;
            assert_eq!((with(&[]), with(&["--assets", "fetch"])), (Assets::Cache, Assets::Fetch), "no network unless asked: {mode:?}");
        }
        let a = p(&["m.rbxl", "--select", "Workspace.Map", "--wait"]).unwrap();
        assert_eq!(a.mode, Mode::Window { file: "m.rbxl".into(), select: Some("Workspace.Map".into()), wait: true });

        let a = p(&["m.rbxm", "--shot", "o.png", "--size", "128x96", "--camera", "pos=1,2,3;look=0,0,0;fov=50", "--focus", "M.A", "--hide", "M.B", "--hide", "M.C", "--assets", "off", "--adapter", "software", "--json"]).unwrap();
        assert_eq!(
            a.mode,
            Mode::Shot { file: "m.rbxm".into(), out: "o.png".into(), camera: CameraSpec::Explicit(Camera::looking(Vec3::new(1., 2., 3.), Vec3::ZERO, 50.0)) }
        );
        assert_eq!((a.size, a.focus.as_deref(), a.hide.len(), a.assets, a.adapter, a.json), ((128, 96), Some("M.A"), 2, Assets::Off, AdapterPref::Software, true));
        assert_eq!(p(&["m.rbxm", "--shot", "o.png"]).unwrap().mode, Mode::Shot { file: "m.rbxm".into(), out: "o.png".into(), camera: CameraSpec::View(View::Iso) });

        let a = p(&["m.rbxm", "--shots", "out", "--views", "top, iso,top"]).unwrap();
        assert_eq!(a.mode, Mode::Shots { file: "m.rbxm".into(), dir: "out".into(), views: vec![View::Top, View::Iso] });
        assert_eq!(p(&["m.rbxm", "--shots", "out"]).unwrap().mode, Mode::Shots { file: "m.rbxm".into(), dir: "out".into(), views: DEFAULT_VIEWS.to_vec() });
        assert_eq!(p(&["m.rbxm", "--info", "--json"]).unwrap().mode, Mode::Info { file: "m.rbxm".into() });
        assert_eq!(p(&["--register", "--places", "--take", "--json"]).unwrap().mode, Mode::Register { places: true, take: true });
        assert_eq!(p(&["--unregister"]).unwrap().mode, Mode::Unregister);
        assert_eq!(p(&["--status", "--json"]).unwrap().mode, Mode::Status);
        for mode in [&[][..], &["--shot", "o.png"], &["--shots", "out"], &["--info"]] {
            assert_eq!(p(&[&["m.rbxm", "--run", "M.Gen"], mode].concat()).unwrap().run.as_deref(), Some("M.Gen"), "{mode:?}");
        }
        assert_eq!(p(&["m.rbxm"]).unwrap().run, None, "no flag, no code");
        // GATE_VIEW_ADAPTER, the flag wins over it.
        let env = parse(["gate-view", "m.rbxm", "--shot", "o.png"], Some("software")).unwrap();
        assert_eq!(env.adapter, AdapterPref::Software);
        let flag = parse(["gate-view", "m.rbxm", "--shot", "o.png", "--adapter", "hardware"], Some("software")).unwrap();
        assert_eq!(flag.adapter, AdapterPref::Hardware);
    }

    #[test]
    fn cli_refuses_bad_combinations() {
        for (args, needle) in [
            (&["m.rbxm", "--shot", "a.png", "--info"][..], "can't be used together"),
            (&["--shot", "a.png"][..], "needs a file"),
            (&[][..], "needs a file"),
            (&["m.rbxm", "--register"][..], "takes no file"),
            (&["m.rbxm", "--shots", "d", "--camera", "top"][..], "--camera works only with --shot"),
            (&["m.rbxm", "--shot", "a.png", "--views", "iso"][..], "--views works only with --shots"),
            (&["m.rbxm", "--places"][..], "--places works only with --register"),
            (&["m.rbxm", "--json"][..], "--json works only"),
            (&["m.rbxm", "--info", "--select", "A"][..], "--select works only"),
            (&["m.rbxm", "--shot", "a.png", "--size", "100"][..], "WxH"),
            (&["m.rbxm", "--shot", "a.png", "--size", "0x10"][..], "1 to 16384"),
            (&["m.rbxm", "--shots", "d", "--views", "iso,sideways"][..], "unknown view"),
            (&["m.rbxm", "--shot", "a.png", "--camera", "pos=1,2"][..], "--camera"),
            (&["m.rbxm", "--shot", "a.png", "--assets", "maybe"][..], "cache, fetch or off"),
            (&["--status", "--assets", "off"], "--assets works only with"),
            (&["m.rbxm", "--shot", "a.png", "--adapter", "quantum"][..], "auto, hardware or software"),
            (&["m.rbxm", "--frobnicate"][..], "--frobnicate"),
            (&["--status", "--run", "M"][..], "--run works only"),
            (&["m.rbxm", "--info", "--run", " "][..], "--run needs a dot path"),
        ] {
            let e = p(args).expect_err(&format!("{args:?}"));
            assert!(!e.display_only && e.message.contains(needle), "{args:?}: {}", e.message);
        }
        assert!(p(&["--help"]).unwrap_err().display_only);
    }
}

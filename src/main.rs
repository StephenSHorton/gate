use clap::{Parser, Subcommand};
use gate::mirror::Mirror;
use gate::server::{serve, Gate, Served};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EXIT_CODES: &str = "\
Exit codes (push, status, plugin install):
  0  ok
  1  error: no gate serve, no Studio connected, a bad project, or Studio never applied the push
  2  push only: some scripts were refused (clash with a Studio edit) or not applied

`--json` prints exactly one JSON object on stdout (errors too: {\"error\", \"exitCode\"}).
Guide for AI agents: docs/agents.md";

#[derive(Parser)]
#[command(
    name = "gate",
    version,
    about = "Your Roblox code in git, delivered into live Team Create places without overwriting anyone",
    after_help = EXIT_CODES
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Serve projects to the Studios that have the Gate plugin (and optionally mirror them to git).
    /// One serve per computer handles every place: give one --project per place's project.
    Serve {
        /// Rojo-format project file (repeatable: one per place, e.g. a lobby and a game place).
        /// Each is bound to the places in its "servePlaceIds". Defaults to default.project.json
        /// when it exists.
        #[arg(long)]
        project: Vec<PathBuf>,
        /// Also commit everything Studio holds to this repo, branch studio/<placeId> per place.
        #[arg(long)]
        mirror: Option<PathBuf>,
        /// A place to serve (repeatable). With one --project it is added to that project's
        /// servePlaceIds; with none it limits a mirror-only serve. Not allowed with several
        /// projects: put servePlaceIds in each.
        #[arg(long)]
        place: Vec<u64>,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
        /// Mirror: commit once Studio has been quiet this many seconds.
        #[arg(long, default_value_t = 15)]
        quiet: u64,
        /// Mirror: push the branch to `origin` after each commit.
        #[arg(long)]
        git_push: bool,
        /// Push `refs/gate/bases` (the texts gate merges against) to the project repo's
        /// origin after each push, so pushes from other machines can merge too. Worktrees of
        /// one repo share them without this.
        #[arg(long)]
        share_bases: bool,
    },
    /// Deliver a project into its place in Studio now (after a build).
    #[command(after_help = EXIT_CODES)]
    Push {
        /// The project file to deliver. It must be a served project or one in the same git
        /// repo (another worktree), and list the place in `servePlaceIds`.
        #[arg(long, default_value = "default.project.json")]
        project: PathBuf,
        /// The place to deliver to, when the project could go to several connected places.
        #[arg(long)]
        place: Option<u64>,
        /// Show what the push would do (ops, refusals, merges) without changing Studio.
        #[arg(long)]
        dry_run: bool,
        /// Print one JSON object on stdout instead of text.
        #[arg(long)]
        json: bool,
        /// Replace scripts gate didn't write, such as ones an earlier Rojo sync left.
        #[arg(long)]
        adopt: bool,
        /// Replace Studio edits instead of merging or refusing. Loses those edits: only with
        /// the person's yes.
        #[arg(long)]
        force: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Write a Rojo-format sourcemap (for luau-lsp).
    Sourcemap {
        #[arg(long, default_value = "default.project.json")]
        project: PathBuf,
        #[arg(long, short, default_value = "sourcemap.json")]
        output: PathBuf,
    },
    /// What a running `gate serve` holds: every place, its Studio, mirror and last push.
    #[command(after_help = EXIT_CODES)]
    Status {
        /// Print one JSON object on stdout instead of text.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// The Gate Studio plugin.
    Plugin {
        #[command(subcommand)]
        cmd: PluginCmd,
    },
}

#[derive(Subcommand)]
enum PluginCmd {
    /// Write the Gate plugin into Studio's local Plugins folder; Studio loads it on next start.
    Install {
        /// Plugins folder to write to instead of Studio's.
        #[arg(long)]
        path: Option<PathBuf>,
    },
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("gate: {msg}");
    std::process::exit(1)
}

/// Ends a command: in JSON mode one object on stdout, else the message on stderr.
fn finish_err(json_mode: bool, code: i32, msg: impl std::fmt::Display) -> ! {
    if json_mode {
        println!("{}", json!({"error": msg.to_string(), "exitCode": code}));
    } else {
        eprintln!("gate: {msg}");
    }
    std::process::exit(code)
}

fn no_serve(port: u16, e: impl std::fmt::Display) -> String {
    format!(
        "no gate serve on 127.0.0.1:{port} ({e}). Start one in the project folder: gate serve --project default.project.json (one serve per computer; give --project once per place)"
    )
}

fn main() {
    match Cli::parse().cmd {
        Cmd::Serve { project, mirror, place, port, quiet, git_push, share_bases } => {
            let mut projects = project;
            if projects.is_empty() {
                let d = PathBuf::from("default.project.json");
                if d.exists() {
                    projects.push(d);
                }
            }
            if projects.len() > 1 && !place.is_empty() {
                fail("--place applies only when one --project is given; with several, put \"servePlaceIds\": [<placeId>] in each project");
            }
            let mut served: Vec<Served> = vec![];
            for p in &projects {
                if let Err(e) = gate::project::load(p) {
                    fail(e);
                }
                let mut places = gate::project::serve_place_ids(p).unwrap_or_else(|e| fail(e));
                if projects.len() == 1 {
                    places.extend(&place);
                }
                places.sort_unstable();
                places.dedup();
                if places.is_empty() {
                    fail(format!(
                        "{} has no servePlaceIds, so a push could land in whatever place is open. Add \"servePlaceIds\": [<placeId>] to it{}",
                        p.display(),
                        if projects.len() == 1 { ", or pass --place <placeId>" } else { "" }
                    ));
                }
                let abs = gate::server::canonical(p).unwrap_or_else(|_| p.clone());
                for other in &served {
                    if let Some(dup) = places.iter().find(|x| other.places.contains(x)) {
                        fail(format!(
                            "place {dup} is in both {} and {}; each place is served by one project",
                            other.project.display(),
                            abs.display()
                        ));
                    }
                }
                served.push(Served { project: abs, places });
            }
            if served.is_empty() && mirror.is_none() {
                fail("nothing to serve: give --project <file> (or run where default.project.json is) and/or --mirror <repo>");
            }
            let mirror = mirror.map(Mirror::new);
            if let Some(m) = &mirror {
                if let Err(e) = m.ensure_repo() {
                    fail(e);
                }
            }
            // Loopback only: nothing outside this computer can reach it, and no firewall prompt.
            let server = tiny_http::Server::http(("127.0.0.1", port)).unwrap_or_else(|e| {
                fail(format!(
                    "can't listen on 127.0.0.1:{port}: {e}. Is another gate serve running? One serve handles every place: stop it and start one with a --project per place (or pass --port)"
                ))
            });
            println!("gate {} on 127.0.0.1:{port}", env!("CARGO_PKG_VERSION"));
            for s in &served {
                println!("  project {} -> places {:?}", s.project.display(), s.places);
                if gate::deliver::Objects::for_project(&s.project, false).repo.is_none() {
                    println!("    note: not in a git repo, so merge bases stay in .gate/objects on this computer only, and only this project file can be pushed");
                }
            }
            if served.is_empty() && !place.is_empty() {
                println!("  places {place:?}");
            }
            if let Some(m) = &mirror {
                println!("  mirror {} (branch studio/<placeId> per place)", m.dir.display());
            }
            let mut g = Gate::new(mirror, served, if projects.is_empty() { place } else { vec![] }, Duration::from_secs(quiet), git_push);
            g.share_bases = share_bases;
            let gate = Arc::new(Mutex::new(g));
            serve(server, gate, Arc::new(AtomicBool::new(false)));
        }
        Cmd::Push { project, place, dry_run, json, adopt, force, port } => {
            push(port, &project, place, dry_run, json, adopt, force)
        }
        Cmd::Sourcemap { project, output } => {
            let d = gate::project::load(&project).unwrap_or_else(|e| fail(e));
            let services = gate::project::services(&project).unwrap_or_else(|e| fail(e));
            let map = gate::project::sourcemap(&d, &services);
            std::fs::write(&output, map.to_string()).unwrap_or_else(|e| fail(format!("write {}: {e}", output.display())));
            println!("wrote {} ({} instances)", output.display(), d.insts.len());
        }
        Cmd::Status { json, port } => match http(port, "GET", "/gate/status", None) {
            Ok((200, body)) => {
                if json {
                    println!("{body}");
                } else {
                    print!("{}", status_text(port, &body));
                }
            }
            Ok((code, body)) => finish_err(json, 1, format!("gate serve answered {code}: {body}")),
            Err(e) => finish_err(json, 1, no_serve(port, e)),
        },
        Cmd::Plugin { cmd: PluginCmd::Install { path } } => {
            let dir = path.map(Ok).unwrap_or_else(gate::plugins_dir).unwrap_or_else(|e| fail(e));
            let (file, what) = gate::install_plugin(&dir).unwrap_or_else(|e| fail(e));
            match what {
                gate::Installed::AlreadyCurrent => println!("{} is already this version of the Gate plugin", file.display()),
                gate::Installed::New => println!(
                    "installed the Gate plugin at {}. Studio loads it on its next start (restart Studio if it's open); it then connects to gate serve by itself",
                    file.display()
                ),
                gate::Installed::Updated => println!(
                    "updated the Gate plugin at {}. Studio loads it on its next start (restart Studio if it's open)",
                    file.display()
                ),
            }
        }
    }
}

/// `gate status` as text: one block per place.
fn status_text(port: u16, s: &Value) -> String {
    let mut out = format!("gate {} on 127.0.0.1:{port}\n", s["gate"].as_str().unwrap_or("?"));
    for p in s["projects"].as_array().into_iter().flatten() {
        out += &format!("project {} -> places {}\n", p["project"].as_str().unwrap_or("?"), p["places"]);
    }
    if let Some(m) = s["mirror"].as_str() {
        out += &format!("mirror {m}\n");
    }
    let places = s["places"].as_array().cloned().unwrap_or_default();
    if places.is_empty() {
        out += "no Studio has connected yet: open the place in Studio (the Gate plugin connects by itself; `gate plugin install` if it isn't installed)\n";
    }
    for p in &places {
        let name = p["placeName"].as_str().filter(|n| !n.is_empty()).map(|n| format!(" {n}")).unwrap_or_default();
        let state = if p["connected"] == true {
            if p["initialDone"] == true {
                // a serve still running gate 0.2.x reports no folders
                match p.get("folders") {
                    Some(f) => format!("connected, {} scripts, {f} folders", p["scripts"]),
                    None => format!("connected, {} scripts", p["scripts"]),
                }
            } else {
                "connected, uploading".to_string()
            }
        } else if p.get("secondsSinceSeen").is_some() {
            format!("not connected (last seen {} s ago)", p["secondsSinceSeen"])
        } else {
            "no Studio connected".to_string()
        };
        out += &format!("place {}{name}: {state}\n", p["placeId"]);
        if let Some(c) = p["lastCommit"].as_str() {
            out += &format!("  mirror: {} commits, last {c}\n", p["commits"]);
        }
        if let Some(e) = p["lastError"].as_str() {
            out += &format!("  mirror error: {e}\n");
        }
        if p["push"].is_object() {
            let j = &p["push"];
            out += &format!(
                "  last push {}: {}, {} applied, {} refused, {} not applied\n",
                j["job"],
                j["state"].as_str().unwrap_or("?"),
                j["applied"],
                j["refused"].as_array().map(Vec::len).unwrap_or(0),
                j["failed"].as_array().map(Vec::len).unwrap_or(0)
            );
        }
    }
    out
}

/// How long `gate push` waits for an earlier push to finish before giving up.
const BUSY_WAIT: Duration = Duration::from_secs(120);
/// Safety cap on waiting for Studio; the serve fails a job itself after 120 s without a report.
const APPLY_WAIT: Duration = Duration::from_secs(600);

/// The exit code a finished push report gets: 1 if the job failed, 2 if anything was refused
/// or not applied, else 0.
fn push_exit(report: &Value) -> i32 {
    if report["error"].is_string() {
        return 1;
    }
    let any = |k: &str| report[k].as_array().is_some_and(|a| !a.is_empty());
    if any("refused") || any("failed") {
        2
    } else {
        0
    }
}

fn push(port: u16, project: &Path, place: Option<u64>, dry_run: bool, json_mode: bool, adopt: bool, force: bool) {
    let started = Instant::now();
    let project = gate::server::canonical(project).unwrap_or_else(|e| {
        finish_err(json_mode, 1, format!("project file {}: {e}. Run in the project folder or pass --project <file>", project.display()))
    });
    let mut body = json!({"project": project.to_string_lossy(), "adopt": adopt, "force": force, "dryRun": dry_run});
    if let Some(p) = place {
        body["place"] = json!(p);
    }
    let mut backoff = Duration::from_millis(250);
    let v = loop {
        let (code, v) = http(port, "POST", "/gate/push", Some(body.clone())).unwrap_or_else(|e| finish_err(json_mode, 1, no_serve(port, e)));
        if code == 200 {
            break v;
        }
        let msg = v.get("error").and_then(Value::as_str).unwrap_or("push refused");
        if code == 409 && v["retry"] == true && started.elapsed() < BUSY_WAIT {
            if backoff == Duration::from_millis(250) {
                eprintln!("waiting: {msg}");
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_secs(4));
            continue;
        }
        finish_err(json_mode, 1, msg);
    };
    let mut report = v;
    if !dry_run {
        let id = report["job"].as_u64().unwrap_or(0);
        let waiting = Instant::now();
        while report["state"] == "queued" || report["state"] == "sent" {
            std::thread::sleep(Duration::from_millis(150));
            if waiting.elapsed() > APPLY_WAIT {
                finish_err(json_mode, 1, "Studio hasn't applied the push. Check `gate status`: is the place connected and the Gate button on?");
            }
            report = match http(port, "GET", &format!("/gate/push?id={id}"), None) {
                Ok((200, r)) => r,
                Ok((_, r)) => finish_err(json_mode, 1, r.get("error").and_then(Value::as_str).unwrap_or("push lost; push again")),
                Err(e) => finish_err(json_mode, 1, no_serve(port, e)),
            };
        }
    }
    let code = push_exit(&report);
    if json_mode {
        report["exitCode"] = json!(code);
        report["ms"] = json!(started.elapsed().as_millis() as u64);
        println!("{report}");
    } else {
        print!("{}", push_text(&report, started.elapsed()));
        if let Some(e) = report["error"].as_str() {
            eprintln!("gate: {e}");
        }
    }
    std::process::exit(code);
}

/// A push report as text.
fn push_text(r: &Value, took: Duration) -> String {
    let project = r["project"].as_str().unwrap_or("?");
    let mut out = String::new();
    let merged = r["merged"].as_array().cloned().unwrap_or_default();
    if r["dryRun"] == true {
        out += &format!(
            "Dry run of {project} into place {}: {} ops, {} unchanged, {} would merge with Studio edits (nothing sent)\n",
            r["placeId"],
            r["ops"],
            r["unchanged"],
            merged.len()
        );
        for op in r["plan"].as_array().into_iter().flatten() {
            let kind = match op["op"].as_str().unwrap_or("?") {
                "swap" => format!("swap {} -> {}", op["from"].as_str().unwrap_or("?"), op["to"].as_str().unwrap_or("?")),
                k => k.to_string(),
            };
            out += &format!("  {kind} {}\n", op["path"].as_str().unwrap_or("?"));
        }
    } else {
        out += &format!(
            "Pushed {project} into place {}: {} applied, {} unchanged, {} merged with Studio edits ({} ms)\n",
            r["placeId"],
            r["applied"],
            r["unchanged"],
            merged.len(),
            took.as_millis()
        );
    }
    if r["late"] == true {
        out += "  note: Studio reported back after gate had given up on it; these are its real results\n";
    }
    for m in &merged {
        out += &format!("  merged {}\n", m.as_str().unwrap_or("?"));
    }
    let refused = r["refused"].as_array().cloned().unwrap_or_default();
    for x in &refused {
        out += &format!("  refused {}: {}\n", x["path"].as_str().unwrap_or("?"), x["reason"].as_str().unwrap_or(""));
    }
    for x in r["failed"].as_array().into_iter().flatten() {
        out += &format!("  not applied {}: {}\n", x["path"].as_str().unwrap_or("?"), x["reason"].as_str().unwrap_or(""));
    }
    if !refused.is_empty() {
        out += "  Refused scripts keep Studio's text. Take Studio's edit into the project (see the mirror, branch studio/<placeId>), build and push again; --force overwrites Studio and needs the person's yes.\n";
    }
    out
}

/// A tiny HTTP/1.1 client for 127.0.0.1, so the CLI needs no client crate.
fn http(port: u16, method: &str, path: &str, body: Option<Value>) -> std::io::Result<(u16, Value)> {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port))?;
    s.set_read_timeout(Some(Duration::from_secs(30)))?;
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )?;
    let mut out = String::new();
    s.read_to_string(&mut out)?;
    let (head, rest) = out.split_once("\r\n\r\n").unwrap_or((&out, ""));
    let code = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    Ok((code, serde_json::from_str(rest).unwrap_or(Value::Null)))
}

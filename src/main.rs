use clap::{Parser, Subcommand};
use gate::mirror::Mirror;
use gate::server::{serve, Gate};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(name = "gate", version, about = "Your Roblox code in git, delivered into a live Team Create place without overwriting anyone")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Serve a project to the Studio that has Gate turned on (and optionally mirror it to git).
    Serve {
        /// Rojo-format project file. Defaults to default.project.json when it exists.
        #[arg(long)]
        project: Option<PathBuf>,
        /// Also commit everything Studio holds to this repo, branch studio/<placeId>.
        #[arg(long)]
        mirror: Option<PathBuf>,
        /// A place this gate may serve (repeatable). Added to the project's `servePlaceIds`.
        /// A serve with a project needs at least one, so a push never lands in the wrong place.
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
    /// Deliver the project into Studio now (after a build).
    Push {
        /// The project file to deliver. It must be the serve's project or one in the same git
        /// repo (another worktree), and list the place in `servePlaceIds`.
        #[arg(long, default_value = "default.project.json")]
        project: PathBuf,
        /// Replace scripts gate didn't write, such as ones an earlier Rojo sync left.
        #[arg(long)]
        adopt: bool,
        /// Replace Studio edits instead of merging or refusing. Loses those edits.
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
    /// What a running `gate serve` holds.
    Status {
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("gate: {msg}");
    std::process::exit(1)
}

fn main() {
    match Cli::parse().cmd {
        Cmd::Serve { project, mirror, place, port, quiet, git_push, share_bases } => {
            let project = project.or_else(|| {
                let d = PathBuf::from("default.project.json");
                d.exists().then_some(d)
            });
            let mut places = place;
            if let Some(p) = &project {
                if let Err(e) = gate::project::load(p) {
                    fail(e);
                }
                places.extend(gate::project::serve_place_ids(p).unwrap_or_else(|e| fail(e)));
                places.sort_unstable();
                places.dedup();
                if places.is_empty() {
                    fail(format!(
                        "{} has no servePlaceIds, so a push could land in whatever place is open. Add \"servePlaceIds\": [<placeId>] to it, or pass --place <placeId>",
                        p.display()
                    ));
                }
            }
            if project.is_none() && mirror.is_none() {
                fail("nothing to serve: give --project (or run where default.project.json is) and/or --mirror");
            }
            let mirror = mirror.map(Mirror::new);
            if let Some(m) = &mirror {
                if let Err(e) = m.ensure_repo() {
                    fail(e);
                }
            }
            // Loopback only: nothing outside this computer can reach it, and no firewall prompt.
            let server = tiny_http::Server::http(("127.0.0.1", port))
                .unwrap_or_else(|e| fail(format!("can't listen on 127.0.0.1:{port}: {e}")));
            println!(
                "gate {} on 127.0.0.1:{port}{}{}{}",
                env!("CARGO_PKG_VERSION"),
                if places.is_empty() { String::new() } else { format!(", places {places:?}") },
                project.as_ref().map(|p| format!(", project {}", p.display())).unwrap_or_default(),
                mirror.as_ref().map(|m| format!(", mirror {}", m.dir.display())).unwrap_or_default(),
            );
            let mut g = Gate::new(mirror, project, places.clone(), Duration::from_secs(quiet), git_push);
            g.share_bases = share_bases;
            if let Some(p) = &g.project {
                if gate::deliver::Objects::for_project(p, false).repo.is_none() {
                    println!("note: the project isn't in a git repo, so merge bases stay in .gate/objects on this computer only, and only this project file can be pushed");
                }
            }
            let gate = Arc::new(Mutex::new(g));
            serve(server, gate, Arc::new(AtomicBool::new(false)));
        }
        Cmd::Push { project, adopt, force, port } => push(port, &project, adopt, force),
        Cmd::Sourcemap { project, output } => {
            let d = gate::project::load(&project).unwrap_or_else(|e| fail(e));
            let services = gate::project::services(&project).unwrap_or_else(|e| fail(e));
            let map = gate::project::sourcemap(&d, &services);
            std::fs::write(&output, map.to_string()).unwrap_or_else(|e| fail(format!("write {}: {e}", output.display())));
            println!("wrote {} ({} instances)", output.display(), d.insts.len());
        }
        Cmd::Status { port } => match http(port, "GET", "/gate/status", None) {
            Ok((_, body)) => println!("{body}"),
            Err(e) => fail(format!("no gate serve on 127.0.0.1:{port} ({e})")),
        },
    }
}

/// How long `gate push` waits for an earlier push to finish before giving up.
const BUSY_WAIT: Duration = Duration::from_secs(120);
/// Safety cap on waiting for Studio; the serve fails a job itself after 120 s without a report.
const APPLY_WAIT: Duration = Duration::from_secs(600);

fn push(port: u16, project: &Path, adopt: bool, force: bool) {
    let started = Instant::now();
    let project = gate::server::canonical(project)
        .unwrap_or_else(|e| fail(format!("project file {}: {e} (pass --project <file>)", project.display())));
    let body = json!({"project": project.to_string_lossy(), "adopt": adopt, "force": force});
    let mut backoff = Duration::from_millis(250);
    let v = loop {
        let (code, v) = http(port, "POST", "/gate/push", Some(body.clone()))
            .unwrap_or_else(|e| fail(format!("no gate serve on 127.0.0.1:{port} ({e})")));
        if code == 200 {
            break v;
        }
        let msg = v.get("error").and_then(Value::as_str).unwrap_or("push refused");
        if code == 409 && v["retry"] == true && started.elapsed() < BUSY_WAIT {
            if backoff == Duration::from_millis(250) {
                println!("waiting: {msg}");
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_secs(4));
            continue;
        }
        fail(msg);
    };
    let id = v["job"].as_u64().unwrap_or(0);
    let mut report = v;
    let waiting = Instant::now();
    while report["state"] == "queued" || report["state"] == "sent" {
        std::thread::sleep(Duration::from_millis(150));
        if waiting.elapsed() > APPLY_WAIT {
            fail("Studio hasn't applied the push; is Gate turned on in the place?");
        }
        report = match http(port, "GET", &format!("/gate/push?id={id}"), None) {
            Ok((200, r)) => r,
            Ok((_, r)) => fail(r.get("error").and_then(Value::as_str).unwrap_or("push lost")),
            Err(e) => fail(e),
        };
    }
    let applied = report["applied"].as_u64().unwrap_or(0);
    let unchanged = report["unchanged"].as_u64().unwrap_or(0);
    let merged = report["merged"].as_array().map(Vec::len).unwrap_or(0);
    println!(
        "Pushed {}: {applied} applied, {unchanged} unchanged, {merged} merged with Studio edits ({} ms)",
        report["project"].as_str().unwrap_or("?"),
        started.elapsed().as_millis()
    );
    if report["late"] == true {
        println!("  note: Studio reported back after gate had given up on it; these are its real results");
    }
    let mut bad = false;
    for r in report["refused"].as_array().into_iter().flatten() {
        bad = true;
        println!("  refused {}: {}", r["path"].as_str().unwrap_or("?"), r["reason"].as_str().unwrap_or(""));
    }
    for r in report["failed"].as_array().into_iter().flatten() {
        bad = true;
        println!("  not applied {}: {}", r["path"].as_str().unwrap_or("?"), r["reason"].as_str().unwrap_or(""));
    }
    if let Some(e) = report["error"].as_str() {
        fail(e);
    }
    if bad {
        std::process::exit(2);
    }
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

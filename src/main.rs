use clap::{Parser, Subcommand};
use gate::mirror::Mirror;
use gate::server::{serve, Gate};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "gate", version, about = "Git for a live Team Create place")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Mirror the scripts of the place open in Studio (with the Gate plugin) into a git repo.
    Serve {
        /// The mirror repository. Created if missing; commits go to branch studio/<placeId>.
        #[arg(long)]
        mirror: PathBuf,
        /// Only accept this place id (refuse any other place the plugin connects from).
        #[arg(long)]
        place: Option<u64>,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
        /// Commit once Studio has been quiet this many seconds.
        #[arg(long, default_value_t = 15)]
        quiet: u64,
        /// Push the branch to `origin` after each commit.
        #[arg(long)]
        push: bool,
    },
    /// Ask a running `gate serve` what it holds.
    Status {
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
}

fn main() {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Serve { mirror, place, port, quiet, push } => {
            let mirror = Mirror::new(mirror);
            if let Err(e) = mirror.ensure_repo() {
                eprintln!("gate: {e}");
                std::process::exit(1);
            }
            // Loopback only: nothing outside this computer can reach it, and no firewall prompt.
            let server = match tiny_http::Server::http(("127.0.0.1", port)) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("gate: can't listen on 127.0.0.1:{port}: {e}");
                    std::process::exit(1);
                }
            };
            println!("gate {} serving 127.0.0.1:{port}, mirror {}", env!("CARGO_PKG_VERSION"), mirror.dir.display());
            let gate = Arc::new(Mutex::new(Gate::new(mirror, place, Duration::from_secs(quiet), push)));
            serve(server, gate, Arc::new(AtomicBool::new(false)));
        }
        Cmd::Status { port } => {
            match http_get(port, "/gate/status") {
                Ok(body) => println!("{body}"),
                Err(e) => {
                    eprintln!("gate: no gate serve on 127.0.0.1:{port} ({e})");
                    std::process::exit(1);
                }
            }
        }
    }
}

/// A tiny GET so the CLI needs no HTTP client crate.
fn http_get(port: u16, path: &str) -> std::io::Result<String> {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")?;
    let mut out = String::new();
    s.read_to_string(&mut out)?;
    Ok(out.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or(out))
}

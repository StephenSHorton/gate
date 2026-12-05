//! The CLI's tiny HTTP/1.1 client for gate serve on 127.0.0.1 (no client crate).
//!
//! Serve answers with tiny_http, which sends a reply of 32 KB or more with
//! `Transfer-Encoding: chunked` unless told otherwise. Serve now sends whole bodies, but a CLI
//! can talk to an older serve, so replies are decoded either way.

use std::io::{Read, Write};
use std::time::Duration;

/// Sends one request with `Connection: close` and returns the status code and the body.
pub fn request(port: u16, method: &str, path: &str, body: &[u8], timeout: Duration) -> std::io::Result<(u16, Vec<u8>)> {
    let t = std::time::Instant::now();
    let r = request_inner(port, method, path, body, timeout);
    crate::trace::took(t, || format!("http {method} {path}"));
    r
}

fn request_inner(port: u16, method: &str, path: &str, body: &[u8], timeout: Duration) -> std::io::Result<(u16, Vec<u8>)> {
    let mut s = connect(port)?;
    s.set_read_timeout(Some(timeout))?;
    let head = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len());
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    let mut out = vec![];
    s.read_to_end(&mut out)?;
    parse_reply(&out).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Connects to 127.0.0.1:`port`. A refusal (no serve there) fails at once; the errors a busy
/// PC gives a live serve (no free local port, a timed-out handshake) are retried for up to
/// `patience(10 s)`.
fn connect(port: u16) -> std::io::Result<std::net::TcpStream> {
    use std::io::ErrorKind::*;
    let started = std::time::Instant::now();
    let mut wait = Duration::from_millis(50);
    loop {
        match std::net::TcpStream::connect(("127.0.0.1", port)) {
            Err(e) if matches!(e.kind(), AddrInUse | AddrNotAvailable | TimedOut | WouldBlock | Interrupted) && started.elapsed() < crate::patience(Duration::from_secs(10)) => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_secs(1));
            }
            r => return r,
        }
    }
}

/// Splits a whole HTTP/1.1 reply into its status code and body, decoding a chunked body.
pub fn parse_reply(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("gate serve sent a reply gate can't read")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let code = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let rest = &raw[split + 4..];
    let chunked = head.lines().skip(1).any(|l| {
        l.split_once(':').is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked"))
    });
    Ok((code, if chunked { dechunk(rest)? } else { rest.to_vec() }))
}

fn dechunk(mut b: &[u8]) -> Result<Vec<u8>, String> {
    let bad = || "gate serve sent a chunked reply that didn't read".to_string();
    let mut out = vec![];
    loop {
        let eol = b.windows(2).position(|w| w == b"\r\n").ok_or_else(bad)?;
        let line = std::str::from_utf8(&b[..eol]).map_err(|_| bad())?;
        let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16).map_err(|_| bad())?;
        b = &b[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        if b.len() < size + 2 || &b[size..size + 2] != b"\r\n" {
            return Err(bad());
        }
        out.extend_from_slice(&b[..size]);
        b = &b[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_chunked_replies_read_the_same() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        assert_eq!(parse_reply(plain).unwrap(), (200, b"hello".to_vec()));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nhel\r\n2;x=y\r\nlo\r\n0\r\n\r\n";
        assert_eq!(parse_reply(chunked).unwrap(), (200, b"hello".to_vec()));
        // the body may hold CRLFs and binary bytes
        let bin = b"HTTP/1.1 404 Not Found\r\ntransfer-encoding: Chunked\r\n\r\n4\r\n\r\n\x00\xff\r\n0\r\n\r\n";
        assert_eq!(parse_reply(bin).unwrap(), (404, b"\r\n\x00\xff".to_vec()));
        assert!(parse_reply(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n").is_err());
    }

    /// A real tiny_http server on 127.0.0.1: a big reply arrives whole whether serve sends it
    /// chunked (gate 0.6.0 and older) or not.
    #[test]
    fn big_replies_from_tiny_http_arrive_whole() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let sent = data.clone();
        let t = std::thread::spawn(move || {
            for threshold in [None, Some(usize::MAX)] {
                let req = server.recv().unwrap();
                let r = tiny_http::Response::from_data(sent.clone());
                let _ = req.respond(match threshold {
                    Some(t) => r.with_chunked_threshold(t),
                    None => r,
                });
            }
        });
        for _ in 0..2 {
            let (code, body) = request(port, "GET", "/x", b"", Duration::from_secs(10)).unwrap();
            assert_eq!(code, 200);
            assert!(body == data, "body of {} bytes differs", body.len());
        }
        t.join().unwrap();
    }
}

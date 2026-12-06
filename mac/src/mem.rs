//! Free RAM, and reading another process's arguments (design sections 6 and 8).

/// The page counts of `host_statistics64` that matter.
#[derive(Debug, Clone, Copy, Default)]
pub struct Pages {
    /// Includes the speculative ones.
    pub free: u64,
    pub speculative: u64,
    pub file_backed: u64,
    pub purgeable: u64,
}

/// What the system can give without compressing or swapping an app. Speculative pages are in both
/// `free` and `file_backed`, so they come out once.
pub fn free_ram(p: Pages, page_size: u64) -> u64 {
    (p.free.saturating_sub(p.speculative) + p.file_backed + p.purgeable) * page_size
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcArgs {
    /// The path it was started by.
    pub exe: String,
    /// `args[0]` is the program name.
    pub args: Vec<String>,
    /// `NAME=value`; empty for a program macOS protects.
    pub env: Vec<String>,
}

impl ProcArgs {
    pub fn env_var(&self, name: &str) -> Option<&str> {
        self.env.iter().find_map(|e| e.strip_prefix(name)?.strip_prefix('='))
    }
}

/// Parses what `sysctl(KERN_PROCARGS2)` gives: the argument count, the path, padding, the
/// arguments, the environment, each ended by a zero. `None` if it stops before the last argument;
/// an environment cut short loses only its end.
pub fn parse_args(buf: &[u8]) -> Option<ProcArgs> {
    fn next(rest: &mut &[u8]) -> Option<String> {
        let end = rest.iter().position(|b| *b == 0)?;
        let s = String::from_utf8_lossy(&rest[..end]).into_owned();
        *rest = &rest[end + 1..];
        Some(s)
    }
    let (count, mut rest) = buf.split_first_chunk::<4>()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    let exe = next(&mut rest)?;
    // The path is padded with zeros to a whole word.
    let pad = rest.iter().position(|b| *b != 0).unwrap_or(rest.len());
    rest = &rest[pad..];
    let mut out = ProcArgs { exe, ..ProcArgs::default() };
    for _ in 0..count {
        out.args.push(next(&mut rest)?);
    }
    while let Some(e) = next(&mut rest).filter(|e| !e.is_empty()) {
        out.env.push(e);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_ram_leaves_out_what_apps_use() {
        let p = Pages { free: 1000, speculative: 200, file_backed: 3000, purgeable: 50 };
        assert_eq!(free_ram(p, 16384), 3850 * 16384);
        assert_eq!(free_ram(p, 4096), 3850 * 4096);
        assert_eq!(free_ram(Pages { speculative: 5, ..Pages::default() }, 4096), 0);
    }

    #[test]
    fn arguments_parse_from_procargs2() {
        let mut buf = 3i32.to_ne_bytes().to_vec();
        buf.extend(b"/Applications/Roblox Studio.app/Contents/MacOS/RobloxStudio\0\0\0\0\0");
        buf.extend(b"RobloxStudio\0/Users/x y/gate-a b.rbxl\0\0"); // the last argument is empty
        let args_end = buf.len();
        buf.extend(b"HOME=/Users/x y\0GATE_STUDIO_KEY=abc=d\0GATE_STUDIO_KEY2=no\0\0executable_path=/x\0");
        let p = parse_args(&buf).unwrap();
        assert_eq!(p.exe, "/Applications/Roblox Studio.app/Contents/MacOS/RobloxStudio");
        assert_eq!(p.args, ["RobloxStudio", "/Users/x y/gate-a b.rbxl", ""]);
        assert_eq!(p.env.len(), 3);
        assert_eq!(p.env_var("GATE_STUDIO_KEY"), Some("abc=d"));
        assert_eq!(p.env_var("GATE_STUDIO"), None);

        // Cut inside the environment, at its start, and anywhere before.
        assert_eq!(parse_args(&buf[..args_end + 20]).unwrap().env, ["HOME=/Users/x y"]);
        assert_eq!(parse_args(&buf[..args_end]).unwrap(), ProcArgs { env: vec![], ..p });
        for n in 0..args_end {
            assert_eq!(parse_args(&buf[..n]), None, "{n} bytes");
        }
        assert_eq!(parse_args(&(-1i32).to_ne_bytes()), None);
    }
}

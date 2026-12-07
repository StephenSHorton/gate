//! `<file>.lock`, which Studio makes beside a place file it has open and leaves behind when it is
//! killed. A copy's Studio doesn't always end under a serve that tidies up after it, so whoever
//! sees it dead (its holder, a sweep or serve) removes the lock, unless something else has the file.

use crate::record::{self, Verdict};
use crate::sys;
use std::path::{Path, PathBuf};

/// Removes the lock of `file`, a copy's place file, unless the file is in use; false when it
/// stays. `key`: the record of the Studio that just ended, which doesn't count as a user.
/// What can't be read counts as in use.
pub fn clear(dir: &Path, key: Option<&str>, file: &Path) -> bool {
    let mut lock = file.as_os_str().to_owned();
    lock.push(".lock");
    let lock = PathBuf::from(lock);
    match std::fs::symlink_metadata(&lock) {
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
        Ok(m) if !m.is_file() => return false,
        Ok(_) => {}
    }
    if recorded(dir, key, file) || named(file) || sys::open_somewhere(&lock) || (file.exists() && sys::open_somewhere(file)) {
        return false;
    }
    std::fs::remove_file(&lock).is_ok()
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Whether another of gate's Studios has the file, or is being started on it.
fn recorded(dir: &Path, key: Option<&str>, file: &Path) -> bool {
    let Ok(keys) = record::keys(dir) else { return true };
    keys.iter().filter(|k| Some(k.as_str()) != key).any(|k| match record::read(dir, k) {
        Err(_) => true,
        Ok(None) => false,
        Ok(Some(r)) => {
            let lives = r.main().into_iter().chain([r.holder]).chain(r.children.iter().copied()).any(|i| sys::prove(i) != Verdict::Gone);
            lives && r.file.as_deref().is_some_and(|f| same_path(f, file))
        }
    })
}

/// Whether a process has the file on its command line.
fn named(file: &Path) -> bool {
    let Some(snap) = sys::snapshot() else { return true };
    let (whole, name) = (file.to_string_lossy(), file.file_name());
    snap.procs.iter().filter_map(|p| sys::args_of(p.id.pid)).any(|a| {
        a.args.iter().any(|arg| {
            let path = Path::new(arg);
            arg.contains(&*whole) || (path.file_name() == name && (path.is_relative() || same_path(path, file)))
        })
    })
}

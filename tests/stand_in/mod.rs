//! Where the stand-in programs (`examples/gate-fake-*.rs`) are: the one lookup for every test,
//! gate's own unit tests included (`src/lib.rs` takes this file in by path).

use std::path::{Path, PathBuf};

/// The built stand-in `name`, like `gate-fake-studio`.
pub fn stand_in(name: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let examples = examples_for(&exe).unwrap_or_else(|| panic!("{} is in no folder Cargo builds tests in", exe.display()));
    let file = examples.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(file.is_file(), "{} is missing: run `cargo build --example {name}` first (plain `cargo test` builds the examples)", file.display());
    file
}

/// Cargo puts examples in `target/<profile>/examples`, and the test program `exe` in
/// `target/<profile>/deps`, or (seen with 1.100) in `target/<profile>/build/<package>/<hash>/out`.
/// The nearest `deps` or `build` above it is the profile's, so a checkout in a folder of that
/// name doesn't matter.
pub fn examples_for(exe: &Path) -> Option<PathBuf> {
    let made_in = exe.ancestors().skip(1).find(|p| p.file_name().is_some_and(|n| n == "deps" || n == "build"))?;
    Some(made_in.parent()?.join("examples"))
}

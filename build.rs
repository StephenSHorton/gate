// gate's own build step: only a linker setting.
//
// On Windows a program's main thread gets a 1 MB stack by default. A debug build of the gate CLI
// (clap's parser for every command, and `main`'s one big match) sits close to that: on the
// branch that added `--sound` it overflowed on `gate --version` (cause not isolated further).
// 8 MB, as Linux and macOS give.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    }
}

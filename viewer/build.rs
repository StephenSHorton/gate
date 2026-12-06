//! Windows: embeds the icon (`assets/gate-view.ico`, resource 1: Explorer's `DefaultIcon`
//! `"<gate-view.exe>",0` and the window's icon) and a `VERSIONINFO` whose `FileDescription`
//! "Gate Viewer" is the name "Open with" shows (design section 2). Needs the Windows SDK's
//! rc.exe; a build without one fails rather than ship an exe Explorer shows as bare
//! `gate-view.exe`. Other OSes: nothing.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/gate-view.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ver = std::env::var("CARGO_PKG_VERSION").expect("cargo sets it");
    let nums: Vec<u16> = ver.split(['.', '-', '+']).take(3).map(|p| p.parse().unwrap_or(0)).collect();
    let (a, b, c) = (nums.first().copied().unwrap_or(0), nums.get(1).copied().unwrap_or(0), nums.get(2).copied().unwrap_or(0));
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    // rc.exe takes forward slashes, which need no escaping in its strings.
    let icon = dir.join("assets").join("gate-view.ico").display().to_string().replace(std::path::MAIN_SEPARATOR, "/");
    let rc = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {a},{b},{c},0
PRODUCTVERSION {a},{b},{c},0
FILEFLAGSMASK 0x3f
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "gate"
            VALUE "FileDescription", "Gate Viewer"
            VALUE "FileVersion", "{ver}"
            VALUE "InternalName", "gate-view"
            VALUE "LegalCopyright", "MIT licence"
            VALUE "OriginalFilename", "gate-view.exe"
            VALUE "ProductName", "gate"
            VALUE "ProductVersion", "{ver}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    );
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets it")).join("gate-view.rc");
    std::fs::write(&out, rc).expect("write the .rc into OUT_DIR");
    embed_resource::compile(&out, embed_resource::NONE).manifest_required().expect("embed gate-view's icon and version resource (needs the Windows SDK's rc.exe)");
}

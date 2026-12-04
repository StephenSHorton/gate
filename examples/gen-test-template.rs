//! Writes `assets/test-template.rbxl`, the blank place `gate test` builds every test place
//! from (built into the binary with `include_bytes!`). Run it again only to change the
//! template: `cargo run --example gen-test-template -- assets/test-template.rbxl`.
//!
//! What it holds, and why:
//! - the services a test project maps into (`ReplicatedStorage`, `ServerScriptService`,
//!   `StarterPlayer` with `StarterPlayerScripts` and `StarterCharacterScripts`, `ReplicatedFirst`,
//!   `StarterGui`, `StarterPack`, `Workspace`, `Lighting`), so the push only adds scripts;
//! - `ServerStorage`, which the copy marker lives on (`rbxl::set_marker` needs it);
//! - `ServerScriptService.LoadStringEnabled = true`: Jest loads every module through
//!   `loadstring`, and gate delivers scripts only, not `$properties`, so the template carries it
//!   (jest-roblox's place.project.json sets the same property).
//!
//! No world: no parts, no terrain, no baseplate. Studio adds whatever else a place needs (the
//! camera, the other services) when it opens the file.

use rbx_dom_weak::{InstanceBuilder, WeakDom};

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "assets/test-template.rbxl".into());
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    for svc in ["Workspace", "Lighting", "ReplicatedFirst", "ReplicatedStorage", "ServerStorage", "StarterGui", "StarterPack"] {
        dom.insert(root, InstanceBuilder::new(svc).with_name(svc));
    }
    dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService").with_property("LoadStringEnabled", true));
    let sp = dom.insert(root, InstanceBuilder::new("StarterPlayer").with_name("StarterPlayer"));
    dom.insert(sp, InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts"));
    dom.insert(sp, InstanceBuilder::new("StarterCharacterScripts").with_name("StarterCharacterScripts"));
    let mut bytes = vec![];
    rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).expect("write the template");
    std::fs::write(&out, &bytes).unwrap_or_else(|e| panic!("write {out}: {e}"));
    println!("wrote {out} ({} bytes)", bytes.len());
}

// scratch: print what world::tree reads from fixtures
fn main() {
    for f in std::env::args().skip(1) {
        let b = std::fs::read(&f).unwrap();
        match gate::world::tree::Tree::read(&b) {
            Ok(t) => {
                println!("{f}: {} nodes, hash {}, opaque {:?}", t.nodes.len(), &t.hash[..16], t.opaque.iter().map(|o| format!("{}.{} 0x{:02x}", o.class, o.prop, o.ty)).collect::<Vec<_>>());
                let n = &t.nodes[1.min(t.nodes.len()-1)];
                println!("  sample {} {} gid {:?} props {:?}", n.class, n.name, n.gid, n.props.keys().collect::<Vec<_>>());
            }
            Err(e) => println!("{f}: ERR {e}"),
        }
    }
}

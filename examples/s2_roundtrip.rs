//! Spike S2 (docs/design/place-copies.md): read a place file with rbx_binary, write it back, and
//! compare the two chunk by chunk and property by property.
//!
//! cargo run --release --example s2_roundtrip -- <in.rbxl> <out.rbxl>

use std::collections::BTreeMap;

struct Chunk {
    name: String,
    compressed: u32,
    data: Vec<u8>,
}

fn read_chunks(b: &[u8]) -> Vec<Chunk> {
    let mut i = 32;
    let mut out = vec![];
    while i < b.len() {
        let name = String::from_utf8_lossy(&b[i..i + 4]).to_string();
        let clen = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap());
        let len = u32::from_le_bytes(b[i + 8..i + 12].try_into().unwrap()) as usize;
        i += 16;
        let data = if clen == 0 {
            let d = b[i..i + len].to_vec();
            i += len;
            d
        } else {
            let c = &b[i..i + clen as usize];
            i += clen as usize;
            if c.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
                zstd::decode_all(c).unwrap()
            } else {
                lz4_flex::block::decompress(c, len).unwrap()
            }
        };
        let end = name.starts_with("END");
        out.push(Chunk { name, compressed: clen, data });
        if end {
            break;
        }
    }
    out
}

fn rstr(d: &[u8], i: &mut usize) -> String {
    let n = u32::from_le_bytes(d[*i..*i + 4].try_into().unwrap()) as usize;
    *i += 4;
    let s = String::from_utf8_lossy(&d[*i..*i + n]).to_string();
    *i += n;
    s
}

struct Summary {
    classes: BTreeMap<u32, (String, u32)>,
    props: BTreeMap<(String, String), (u8, Vec<u8>)>,
    list: Vec<(String, u32, usize)>,
    sstr: Vec<u8>,
    meta: Vec<u8>,
}

fn summarize(path: &str) -> Summary {
    let b = std::fs::read(path).unwrap();
    let mut s = Summary { classes: BTreeMap::new(), props: BTreeMap::new(), list: vec![], sstr: vec![], meta: vec![] };
    for c in read_chunks(&b) {
        s.list.push((c.name.clone(), c.compressed, c.data.len()));
        let d = &c.data;
        match c.name.as_str() {
            "INST" => {
                let mut i = 4;
                let id = u32::from_le_bytes(d[0..4].try_into().unwrap());
                let n = rstr(d, &mut i);
                i += 1;
                let cnt = u32::from_le_bytes(d[i..i + 4].try_into().unwrap());
                s.classes.insert(id, (n, cnt));
            }
            "PROP" => {
                let mut i = 4;
                let id = u32::from_le_bytes(d[0..4].try_into().unwrap());
                let n = rstr(d, &mut i);
                let t = d[i];
                i += 1;
                let cls = s.classes.get(&id).map(|c| c.0.clone()).unwrap_or_default();
                s.props.insert((cls, n), (t, d[i..].to_vec()));
            }
            "SSTR" => s.sstr = d.clone(),
            "META" => s.meta = d.clone(),
            _ => {}
        }
    }
    s
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (src, out) = (&a[1], &a[2]);
    let dom = rbx_binary::from_reader(std::fs::File::open(src).unwrap()).expect("read");
    let kids: Vec<_> = dom.root().children().to_vec();
    let mut w = std::io::BufWriter::new(std::fs::File::create(out).unwrap());
    rbx_binary::to_writer(&mut w, &dom, &kids).expect("write");
    drop(w);
    let a = summarize(src);
    let b = summarize(out);
    let kinds = |l: &Vec<(String, u32, usize)>| {
        let mut m: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
        for (n, c, s) in l {
            let e = m.entry(n.clone()).or_default();
            e.0 += 1;
            if *c > 0 {
                e.1 += 1;
            }
            e.2 += s;
        }
        m
    };
    println!("chunks (count, compressed, raw bytes): orig {:?}", kinds(&a.list));
    println!("                                       new  {:?}", kinds(&b.list));
    let ia: u32 = a.classes.values().map(|c| c.1).sum();
    let ib: u32 = b.classes.values().map(|c| c.1).sum();
    println!("classes {} -> {}, instances {} -> {}", a.classes.len(), b.classes.len(), ia, ib);
    println!("SSTR {} -> {} bytes, equal={}", a.sstr.len(), b.sstr.len(), a.sstr == b.sstr);
    println!("META orig {:?}\nMETA new  {:?}", String::from_utf8_lossy(&a.meta), String::from_utf8_lossy(&b.meta));
    for (n, c) in a.classes.values() {
        match b.classes.values().find(|x| &x.0 == n) {
            None => println!("CLASS LOST {n} ({c})"),
            Some((_, c2)) if c != c2 => println!("CLASS COUNT {n} {c} -> {c2}"),
            _ => {}
        }
    }
    let (mut same, mut diff, mut lost, mut added) = (0, vec![], vec![], vec![]);
    for (k, (t, v)) in &a.props {
        match b.props.get(k) {
            None => lost.push(format!("{}.{} (type {t:#x}, {} bytes)", k.0, k.1, v.len())),
            Some((t2, v2)) if t == t2 && v == v2 => same += 1,
            Some((t2, v2)) => diff.push(format!("{}.{} type {t:#x}->{t2:#x} len {}->{}", k.0, k.1, v.len(), v2.len())),
        }
    }
    for (k, (t, _)) in &b.props {
        if !a.props.contains_key(k) {
            added.push(format!("{}.{} (type {t:#x})", k.0, k.1));
        }
    }
    println!("props: {} orig, {} byte-equal, {} differ, {} lost, {} added", a.props.len(), same, diff.len(), lost.len(), added.len());
    for l in &lost {
        println!("  LOST {l}");
    }
    for l in &added {
        println!("  ADDED {l}");
    }
    for l in &diff {
        println!("  DIFF {l}");
    }
    let ss: Vec<_> = a.props.iter().filter(|(k, _)| k.0 == "ServerStorage").map(|(k, (t, v))| format!("{} {t:#x} {}B", k.1, v.len())).collect();
    println!("ServerStorage props: {ss:?}");
    let raw = std::fs::read(src).unwrap();
    let (mut z, mut l) = (0, 0);
    let mut i = 32;
    while i + 16 <= raw.len() {
        let clen = u32::from_le_bytes(raw[i + 4..i + 8].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(raw[i + 8..i + 12].try_into().unwrap()) as usize;
        if clen > 0 {
            if raw[i + 16..].starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) { z += 1 } else { l += 1 }
        }
        i += 16 + if clen == 0 { len } else { clen };
    }
    println!("orig compression: {z} zstd, {l} lz4");
    println!("file bytes {} -> {}", std::fs::metadata(src).unwrap().len(), std::fs::metadata(out).unwrap().len());

    // gate's way: the marker as a targeted edit, every other chunk verbatim
    let m = gate::rbxl::Marker { id: "s2-spike".into(), source_place: 96587548194166 };
    let started = std::time::Instant::now();
    let marked = gate::rbxl::set_marker(&raw, &m).expect("mark");
    let took = started.elapsed();
    let (ca, cb) = (gate::rbxl::raw_chunks(&raw).unwrap(), gate::rbxl::raw_chunks(&marked).unwrap());
    let changed: Vec<_> = ca.iter().zip(&cb).filter(|(x, y)| x != y).map(|(x, y)| format!("{} {}B -> {}B", x.0, x.1.len(), y.1.len())).collect();
    println!(
        "marker edit: {} -> {} chunks, {} changed {changed:?}, header equal {}, file {} -> {} bytes, {took:?}",
        ca.len(),
        cb.len(),
        changed.len(),
        raw[..32] == marked[..32],
        raw.len(),
        marked.len()
    );
    println!("read back: {:?}", gate::rbxl::read_marker(&marked).unwrap());
    let dom = rbx_binary::from_reader(&marked[..]).expect("rbx_binary reads the marked file");
    let ss = dom.root().children().iter().map(|r| dom.get_by_ref(*r).unwrap()).find(|i| i.class == "ServerStorage").unwrap();
    println!("rbx_binary sees ServerStorage.Attributes = {:?}", ss.properties.get(&"Attributes".into()));
    std::fs::write(format!("{out}.marked.rbxl"), &marked).unwrap();
}

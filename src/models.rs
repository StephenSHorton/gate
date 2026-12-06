//! Model files (`.rbxm`, `.rbxmx`) and localization tables (`.csv`) in a project (design
//! `docs/design/models.md` section 4, protocol 11).
//!
//! A model file under a `$path` becomes its one root instance, delivered **whole**: the file's
//! bytes go to the plugin verbatim and Studio's `DeserializeInstancesAsync` makes the instances
//! (Rust never writes rbxm into a place). Its root carries [`GATE_MODEL`] `{blob, fp}`: the git
//! blob id of the file gate wrote and the [`fingerprint`] of Studio's serialization right after
//! the write. A `.csv` becomes a `LocalizationTable` whose entries ([`csv_entries`]) are set
//! whole with `SetEntries`; it carries [`GATE_TABLE`] `{blob, fp}` (the plugin's FNV of its
//! canonical entries). This module reads the files (checks only, never an encoder), parses the
//! stamps and fingerprints serializations; `deliver` plans with them.

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::WeakDom;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// The attribute on a delivered model's root: `{"blob": <git blob id>, "fp": <fingerprint>}`.
pub const GATE_MODEL: &str = "GateModel";
/// The attribute on a delivered `LocalizationTable`: `{"blob": <git blob id>, "fp": <plugin FNV>}`.
pub const GATE_TABLE: &str = "GateTable";

/// The property Studio gives every script once it is parented (design 4.11); never part of a
/// model's fingerprint.
const SCRIPT_GUID: &str = "ScriptGuid";

/// A parsed `GateModel` or `GateTable` stamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    /// Git blob id of the file gate delivered.
    pub blob: String,
    /// The fingerprint taken after the write (`""`: written, but not fingerprinted).
    pub fp: String,
}

/// Parses a stamp strictly: a JSON object holding a 40-digit hex `blob` and a string `fp`.
/// None means unreadable (a person edited it), which callers count as **edited**, never as no
/// stamp.
pub fn parse_stamp(raw: &str) -> Option<Stamp> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let o = v.as_object()?;
    let blob = o.get("blob")?.as_str()?;
    let fp = o.get("fp")?.as_str()?;
    if blob.len() != 40 || !blob.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Stamp { blob: blob.to_ascii_lowercase(), fp: fp.to_string() })
}

/// A stamp's text: `{"blob":..,"fp":..}`.
pub fn stamp_text(blob: &str, fp: &str) -> String {
    json!({"blob": blob, "fp": fp}).to_string()
}

/// The fingerprint of a model root's serialization (Studio's `SerializeInstancesAsync` bytes):
/// [`crate::world::tree::Tree::read`] (which leaves out `GateId` and `GateModel`), every
/// `ScriptGuid` dropped (decoded or as an opaque `PROP` chunk), then
/// [`crate::world::tree::Tree::fingerprint`].
pub fn fingerprint(bytes: &[u8]) -> Result<String, String> {
    let mut t = crate::world::tree::Tree::read(bytes)?;
    for n in &mut t.nodes {
        n.props.remove(SCRIPT_GUID);
    }
    t.opaque.retain(|o| o.prop != SCRIPT_GUID);
    Ok(t.fingerprint())
}

/// Checks a model file at project load and returns its root's class. `file` names it in errors
/// (relative to the project folder), `name` is the instance name gate delivers it as, `xml`
/// whether it is a `.rbxmx`.
pub fn check_model(file: &str, bytes: &[u8], xml: bool, name: &str) -> Result<String, String> {
    let dom = decode(bytes, xml).map_err(|why| format!("{file}: didn't decode as a {} model ({why}); export it from Studio again", if xml { "XML" } else { "binary" }))?;
    let tops = dom.root().children().to_vec();
    if tops.len() != 1 {
        let holds = if tops.is_empty() { "holds none".to_string() } else { format!("holds {}", tops.len()) };
        return Err(format!(
            "{file}: a model file must hold exactly one instance at the top (gate delivers it as {name}); this one {holds}. Group them under one Model or Folder in Studio and export that"
        ));
    }
    // no instance in the file may carry one of gate's own attributes
    let mut stack: Vec<(Ref, String)> = vec![(tops[0], String::new())];
    while let Some((r, above)) = stack.pop() {
        let inst = dom.get_by_ref(r).ok_or_else(|| format!("{file}: didn't decode as a model (it names an instance it doesn't hold); export it from Studio again"))?;
        let path = if above.is_empty() { inst.name.clone() } else { format!("{above}.{}", inst.name) };
        if let Some(Variant::Attributes(a)) = inst.properties.get(&rbx_dom_weak::ustr("Attributes")) {
            let mut gate: Vec<&String> = a.iter().map(|(k, _)| k).filter(|k| k.starts_with("Gate")).collect();
            gate.sort();
            if let Some(attr) = gate.first() {
                return Err(format!(
                    "{file}: {path} carries {attr}, one of gate's own attributes; remove it in Studio and export the model again (gate would take it for something it delivered)"
                ));
            }
        }
        for c in inst.children().iter().rev() {
            stack.push((*c, path.clone()));
        }
    }
    Ok(dom.get_by_ref(tops[0]).map(|i| i.class.to_string()).unwrap_or_default())
}

fn decode(bytes: &[u8], xml: bool) -> Result<WeakDom, String> {
    if xml {
        rbx_xml::from_reader_default(bytes).map_err(|e| e.to_string())
    } else {
        rbx_binary::from_reader(bytes).map_err(|e| e.to_string())
    }
}

/// A `.csv` read the way Rojo reads a localization table: the `SetEntries` array, one object
/// per kept row in file order, `Key`, `Source`, `Context`, `Example` (strings, `""` when
/// empty) and `Values` (locale -> text, non-empty cells only). `file` names it in errors.
pub fn csv_entries(file: &str, text: &str) -> Result<Value, String> {
    let err = |line: usize, what: String| format!("{file} line {line}: {what}; fix the csv");
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let rows = csv_rows(text).map_err(|line| err(line, "unterminated quote".into()))?;
    let Some((_, header)) = rows.first() else {
        return Err(err(1, "no header row".into()));
    };
    let mut entries = vec![];
    let mut keys: BTreeMap<String, usize> = BTreeMap::new();
    let mut sources: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (line, row) in &rows[1..] {
        if row.len() > header.len() {
            return Err(err(*line, "row longer than the header".into()));
        }
        let (mut key, mut source, mut context, mut example) = (String::new(), String::new(), String::new(), String::new());
        let mut values = Map::new();
        for (h, cell) in header.iter().zip(row) {
            if cell.is_empty() || h.is_empty() {
                continue;
            }
            match h.as_str() {
                "Key" => key = cell.clone(),
                "Source" => source = cell.clone(),
                "Context" => context = cell.clone(),
                "Example" => example = cell.clone(),
                locale => {
                    values.insert(locale.to_string(), json!(cell));
                }
            }
        }
        if key.is_empty() && source.is_empty() {
            continue;
        }
        if !key.is_empty() {
            if let Some(a) = keys.insert(key.clone(), *line) {
                return Err(err(*line, format!("Key {key} is on lines {a} and {line} (keys must be unique)")));
            }
        } else if let Some(a) = sources.insert((source.clone(), context.clone()), *line) {
            return Err(err(*line, format!("Source {source} with Context {context} and no Key is on lines {a} and {line}")));
        }
        entries.push(json!({"Key": key, "Source": source, "Context": context, "Example": example, "Values": values}));
    }
    Ok(Value::Array(entries))
}

/// RFC 4180 records with the line each starts on (from 1): quoted fields, `""`, line breaks
/// inside quotes, CRLF or LF. Err(line) for a quote left open (the line it opened on). A
/// trailing line break makes no extra record; a blank line is a record of one empty field.
fn csv_rows(text: &str) -> Result<Vec<(usize, Vec<String>)>, usize> {
    let mut rows = vec![];
    let mut line = 1;
    let mut chars = text.chars().peekable();
    while chars.peek().is_some() {
        let start = line;
        let mut row = vec![];
        let mut cell = String::new();
        let mut quoted = false;
        let mut quote_line = line;
        loop {
            let Some(c) = chars.next() else {
                if quoted {
                    return Err(quote_line);
                }
                row.push(std::mem::take(&mut cell));
                break;
            };
            if quoted {
                match c {
                    '"' if chars.peek() == Some(&'"') => {
                        chars.next();
                        cell.push('"');
                    }
                    '"' => quoted = false,
                    '\n' => {
                        line += 1;
                        cell.push('\n');
                    }
                    c => cell.push(c),
                }
                continue;
            }
            match c {
                '"' if cell.is_empty() => {
                    quoted = true;
                    quote_line = line;
                }
                ',' => row.push(std::mem::take(&mut cell)),
                '\r' if chars.peek() == Some(&'\n') => {}
                '\n' => {
                    line += 1;
                    row.push(std::mem::take(&mut cell));
                    break;
                }
                c => cell.push(c),
            }
        }
        rows.push((start, row));
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::Attributes;
    use rbx_dom_weak::InstanceBuilder;

    fn rbxm(roots: usize) -> Vec<u8> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let refs: Vec<Ref> = (0..roots).map(|k| dom.insert(top, InstanceBuilder::new("Model").with_name(format!("M{k}")))).collect();
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &refs).unwrap();
        out
    }

    #[test]
    fn csv_columns_follow_rojo() {
        let text = "\u{feff}Key,Source,Context,Example,,es,fr\r\n\
                    hi,Hello,,an example,ignored,Hola,\r\n\
                    ,\"Bye, now\",menu,,,\"Adi\u{f3}s \"\"ya\"\"\",\"Au\nrevoir\"\r\n\
                    ,,ctx,ex,,solo,\n\
                    \n\
                    k2,,,,,,x";
        let e = csv_entries("Loc.csv", text).unwrap();
        let e = e.as_array().unwrap();
        assert_eq!(e.len(), 3, "{e:?}");
        assert_eq!(e[0], json!({"Key": "hi", "Source": "Hello", "Context": "", "Example": "an example", "Values": {"es": "Hola"}}));
        assert_eq!(e[1], json!({"Key": "", "Source": "Bye, now", "Context": "menu", "Example": "", "Values": {"es": "Adi\u{f3}s \"ya\"", "fr": "Au\nrevoir"}}));
        assert_eq!(e[2], json!({"Key": "k2", "Source": "", "Context": "", "Example": "", "Values": {"fr": "x"}}));
        // a header only: no entries
        assert_eq!(csv_entries("L.csv", "Key,Source,en\n").unwrap(), json!([]));
    }

    #[test]
    fn csv_errors_name_the_file_and_line() {
        let e = csv_entries("src/Loc.csv", "Key,en\nhi,Hello,extra").unwrap_err();
        assert_eq!(e, "src/Loc.csv line 2: row longer than the header; fix the csv");
        let e = csv_entries("src/Loc.csv", "Key,en\nhi,\"Hello\nthere").unwrap_err();
        assert_eq!(e, "src/Loc.csv line 2: unterminated quote; fix the csv");
        let e = csv_entries("src/Loc.csv", "").unwrap_err();
        assert_eq!(e, "src/Loc.csv line 1: no header row; fix the csv");
        let e = csv_entries("src/Loc.csv", "Key,Context,en\nhi,a,x\nyo,,y\nhi,b,z").unwrap_err();
        assert_eq!(e, "src/Loc.csv line 4: Key hi is on lines 2 and 4 (keys must be unique); fix the csv");
        let e = csv_entries("src/Loc.csv", "Key,Source,Context\n,Go,menu\n,Go,other\n,Go,menu").unwrap_err();
        assert_eq!(e, "src/Loc.csv line 4: Source Go with Context menu and no Key is on lines 2 and 4; fix the csv");
    }

    #[test]
    fn model_files_need_exactly_one_root() {
        let e = check_model("src/Shelf.rbxm", &rbxm(0), false, "Shelf").unwrap_err();
        assert!(e.starts_with("src/Shelf.rbxm: a model file must hold exactly one instance at the top (gate delivers it as Shelf); this one holds none."), "{e}");
        let e = check_model("src/Shelf.rbxm", &rbxm(2), false, "Shelf").unwrap_err();
        assert!(e.contains("this one holds 2. Group them under one Model or Folder in Studio and export that"), "{e}");
        assert_eq!(check_model("src/Shelf.rbxm", &rbxm(1), false, "Shelf").unwrap(), "Model");
        let e = check_model("src/Shelf.rbxm", b"not a model", false, "Shelf").unwrap_err();
        assert!(e.starts_with("src/Shelf.rbxm: didn't decode as a binary model (") && e.ends_with("); export it from Studio again"), "{e}");
    }

    #[test]
    fn rbxmx_roots_are_counted_too() {
        let item = |class: &str, r: &str| format!(r#"<Item class="{class}" referent="{r}"><Properties><string name="Name">{r}</string></Properties></Item>"#);
        let doc = |items: &str| format!(r#"<roblox xmlns:xmime="http://www.w3.org/2005/05/xmlmime" version="4">{items}</roblox>"#);
        let e = check_model("Sign.rbxmx", doc("").as_bytes(), true, "Sign").unwrap_err();
        assert!(e.contains("this one holds none"), "{e}");
        let two = item("Part", "RBX1") + &item("Part", "RBX2");
        assert!(check_model("Sign.rbxmx", doc(&two).as_bytes(), true, "Sign").unwrap_err().contains("this one holds 2"));
        assert_eq!(check_model("Sign.rbxmx", doc(&item("Part", "RBX1")).as_bytes(), true, "Sign").unwrap(), "Part");
        let e = check_model("Sign.rbxmx", b"<roblox", true, "Sign").unwrap_err();
        assert!(e.starts_with("Sign.rbxmx: didn't decode as a XML model (") || e.starts_with("Sign.rbxmx: didn't decode as an XML model ("), "{e}");
    }

    #[test]
    fn gate_attributes_inside_a_model_file_are_refused() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let m = dom.insert(top, InstanceBuilder::new("Model").with_name("Shelf").with_property("Attributes", Attributes::new().with("Color", "red")));
        let a = dom.insert(m, InstanceBuilder::new("Folder").with_name("Boards"));
        dom.insert(a, InstanceBuilder::new("Script").with_name("Spin").with_property("Attributes", Attributes::new().with("GateHash", "abc")));
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
        let e = check_model("src/Shelf.rbxm", &out, false, "Shelf").unwrap_err();
        assert_eq!(
            e,
            "src/Shelf.rbxm: Shelf.Boards.Spin carries GateHash, one of gate's own attributes; remove it in Studio and export the model again (gate would take it for something it delivered)"
        );
    }

    #[test]
    fn stamps_parse_strictly() {
        let blob = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(parse_stamp(&stamp_text(blob, "ff")), Some(Stamp { blob: blob.into(), fp: "ff".into() }));
        assert_eq!(parse_stamp(&stamp_text(blob, "")).unwrap().fp, "");
        for bad in ["", "garbage", "{}", r#"{"blob":"0123"}"#, r#"{"fp":"x"}"#, r#"{"blob":"short","fp":"x"}"#, r#"{"blob":1,"fp":"x"}"#, "[1]"] {
            assert_eq!(parse_stamp(bad), None, "{bad}");
        }
        assert_eq!(parse_stamp(&format!(r#"{{"blob":"{blob}"}}"#)), None);
    }

    /// A model holding a script, its root with `attrs`, the script with `source` and `guid`.
    fn shelf(attrs: Attributes, source: &str, guid: Option<&str>) -> Vec<u8> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let m = dom.insert(top, InstanceBuilder::new("Model").with_name("Shelf").with_property("Attributes", attrs));
        let mut s = InstanceBuilder::new("Script").with_name("Spin").with_property("Source", source);
        if let Some(g) = guid {
            s = s.with_property("ScriptGuid", g);
        }
        dom.insert(m, s);
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
        out
    }

    #[test]
    fn the_model_stamp_is_not_part_of_the_fingerprint() {
        let plain = fingerprint(&shelf(Attributes::new().with("GateId", "g1"), "print(1)", None)).unwrap();
        let stamped = fingerprint(&shelf(Attributes::new().with("GateId", "g1").with(GATE_MODEL, "{\"blob\":\"x\",\"fp\":\"\"}"), "print(1)", None)).unwrap();
        assert_eq!(plain, stamped);
        let other = fingerprint(&shelf(Attributes::new().with("GateId", "g1").with("Color", "red"), "print(1)", None)).unwrap();
        assert_ne!(plain, other);
        let t = crate::world::tree::Tree::read(&shelf(Attributes::new().with("GateId", "g1").with(GATE_MODEL, "x"), "print(1)", None)).unwrap();
        assert_eq!(t.nodes[0].gid.as_deref(), Some("g1"));
        assert!(t.nodes[0].attrs.is_empty(), "{:?}", t.nodes[0].attrs);
    }

    #[test]
    fn script_guids_are_not_part_of_the_fingerprint() {
        let a = shelf(Attributes::new(), "print(1)", Some("{11111111-1111-1111-1111-111111111111}"));
        let b = shelf(Attributes::new(), "print(1)", Some("{22222222-2222-2222-2222-222222222222}"));
        // the fixture really carries ScriptGuid: a PROP chunk of the script's class
        let props = crate::world::rbxm::read(&a).unwrap().props().unwrap();
        assert!(props.iter().any(|p| p.prop == SCRIPT_GUID), "{props:?}");
        assert_ne!(a, b);
        assert_eq!(fingerprint(&a).unwrap(), fingerprint(&b).unwrap());
        let c = shelf(Attributes::new(), "print(2)", Some("{11111111-1111-1111-1111-111111111111}"));
        assert_ne!(fingerprint(&a).unwrap(), fingerprint(&c).unwrap());
        // whether rbx_binary decodes it or it stays an opaque chunk, it is dropped
        let t = crate::world::tree::Tree::read(&a).unwrap();
        assert!(t.nodes.iter().any(|n| n.props.contains_key(SCRIPT_GUID)) || t.opaque.iter().any(|o| o.prop == SCRIPT_GUID));
    }
}

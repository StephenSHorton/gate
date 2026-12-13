//! Checks the counts in a model file before its decoder sees it. The decoders reserve memory
//! by them as they meet them, and a reserve that fails ends the program: no handler can catch
//! it. So a first pass compares each count with the bytes after it: every chunk of a binary
//! file ([`check`]), and in an XML one ([`check_xml`]) the attributes, its only counts, and how
//! deep it nests, as its decoder calls itself for each level.
//! Values are the decoder's business; what it only skips or refuses passes here.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;

use base64::engine::{general_purpose::GeneralPurposeConfig, DecodePaddingMode, GeneralPurpose};
use base64::Engine;
use xml::reader::{ParserConfig, XmlEvent};

const SHORT: &str = "it names more than it holds";
pub const TOO_MUCH: &str = "it unpacks to more than gate reads";
/// What one instance costs in memory, about. A file may hold `most` / this of them.
const AN_INSTANCE: usize = 1024;
/// What a file of any size may unpack to, and how much more for each of its bytes: far over
/// what real ones do, and no small file can ask for gigabytes.
const ANY_FILE: usize = 64 << 20;
const PER_BYTE: usize = 256;
/// How deep the elements of an XML file may nest. Its decoder takes a stack frame a level
/// (`load.rs` gives it the room).
const DEEPEST: usize = 2000;

struct Walk<'a>(&'a [u8]);

impl<'a> Walk<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(SHORT)?;
        self.0 = rest;
        Ok(head)
    }

    fn int(&mut self) -> Result<usize, &'static str> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")) as usize)
    }

    /// A count and that many things of `size` bytes.
    fn list(&mut self, size: usize) -> Result<usize, &'static str> {
        let n = self.int()?;
        self.take(n.checked_mul(size).ok_or(SHORT)?)?;
        Ok(n)
    }
}

/// Passes when the binary file holds what its counts say and unpacks to at most `most` bytes;
/// gives back how many it does, or about how many its instances take when that is more.
pub fn check(bytes: &[u8], most: usize) -> Result<usize, String> {
    Ok(check_file(bytes, most.min(ANY_FILE + bytes.len().saturating_mul(PER_BYTE)))?)
}

/// Passes when the attributes in the XML file hold what their counts say, and it isn't nested
/// deeper than its decoder can follow. Text that isn't XML is left to the decoder.
pub fn check_xml(bytes: &[u8]) -> Result<(), String> {
    const BASE64: GeneralPurpose =
        GeneralPurpose::new(&base64::alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true).with_decode_padding_mode(DecodePaddingMode::Indifferent));
    let mut depth = 0;
    // The text of the attributes the reader is in.
    let mut text: Option<String> = None;
    for event in ParserConfig::new().ignore_comments(true).create_reader(bytes) {
        match event {
            Ok(XmlEvent::StartElement { attributes, .. }) => {
                depth += 1;
                if depth > DEEPEST {
                    return Err("it is nested deeper than gate reads".into());
                }
                let named = attributes.iter().find(|a| a.name.local_name == "name");
                text = named.filter(|a| holds_attributes(a.value.as_bytes())).map(|_| String::new());
            }
            Ok(XmlEvent::Characters(s) | XmlEvent::CData(s)) => {
                if let Some(t) = &mut text {
                    t.extend(s.chars().filter(|c| !c.is_whitespace()));
                }
            }
            Ok(XmlEvent::EndElement { .. }) => {
                depth -= 1;
                if let Some(t) = text.take() {
                    check_attributes(Walk(&BASE64.decode(t).map_err(|_| "its attributes are damaged")?))?;
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Ok(())
}

fn check_file(bytes: &[u8], most: usize) -> Result<usize, &'static str> {
    let mut file = Walk(bytes);
    file.take(16)?;
    let (types, named) = (file.int()?, file.int()?);
    file.take(8)?;
    let (mut unpacked, mut instances) = (0, 0);
    let mut classes = HashMap::new();
    while !file.0.is_empty() {
        let name = file.take(4)?;
        let (packed, len, unused) = (file.int()?, file.int()?, file.int()?);
        // The decoder stops the program on these two.
        if unused != 0 || (1..4).contains(&packed) {
            return Err("a chunk of it is damaged");
        }
        unpacked += len;
        if unpacked > most {
            return Err(TOO_MUCH);
        }
        let data = match packed {
            0 => Cow::Borrowed(file.take(len)?),
            _ => Cow::Owned(unpack(file.take(packed)?, len)?),
        };
        let mut chunk = Walk(&data);
        match name {
            b"INST" => {
                let id = chunk.int()?;
                chunk.list(1)?;
                chunk.take(1)?;
                let n = chunk.list(4)?;
                instances += n;
                if instances > most / AN_INSTANCE {
                    return Err(TOO_MUCH);
                }
                classes.insert(id, n);
            }
            b"PROP" => check_property(chunk, &classes)?,
            b"META" => {
                let n = chunk.int()?;
                if n > chunk.0.len() / 8 {
                    return Err(SHORT);
                }
                for _ in 0..2 * n {
                    chunk.list(1)?;
                }
            }
            b"SSTR" => {
                chunk.take(4)?;
                for _ in 0..chunk.int()? {
                    chunk.take(16)?;
                    chunk.list(1)?;
                }
            }
            b"PRNT" => {
                chunk.take(1)?;
                chunk.list(8)?;
            }
            b"END\0" => break,
            _ => {}
        }
    }
    // The head's own two counts, which the decoder reserves by before any chunk.
    match types <= classes.len() && named <= instances {
        true => Ok(unpacked.max(instances * AN_INSTANCE)),
        false => Err(SHORT),
    }
}

/// `len` is reserved whole before the first byte is unpacked, so it is held to the most each
/// kind of packing can do.
fn unpack(data: &[u8], len: usize) -> Result<Vec<u8>, &'static str> {
    let zstd = data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]);
    if len / if zstd { 1 << 15 } else { 255 } > data.len() {
        return Err(SHORT);
    }
    let out = if zstd {
        // Grown as it comes: 32768 times the size of `data` is a lot to take on its word.
        let mut out = vec![];
        zstd::Decoder::new(data).and_then(|d| d.take(len as u64 + 1).read_to_end(&mut out)).ok().map(|_| out)
    } else {
        lz4_flex::block::decompress(data, len).ok()
    };
    out.filter(|o| o.len() == len).ok_or("a chunk of it doesn't unpack")
}

fn check_property(mut chunk: Walk, classes: &HashMap<usize, usize>) -> Result<(), &'static str> {
    let id = chunk.int()?;
    let length = chunk.int()?;
    let name = chunk.take(length)?;
    let (Some(&n), Ok(kind)) = (classes.get(&id), chunk.take(1)) else { return Ok(()) };
    match kind[0] {
        // Names are read as strings whatever the kind says.
        _ if name == b"Name" => (0..n).try_for_each(|_| chunk.list(1).map(|_| ())),
        0x01 => (0..n).try_for_each(|_| {
            let length = chunk.int()?;
            let value = Walk(chunk.take(length)?);
            if holds_attributes(name) { check_attributes(value) } else { Ok(()) }
        }),
        0x15 => (0..n).try_for_each(|_| chunk.list(12).map(|_| ())),
        0x16 => (0..n).try_for_each(|_| chunk.list(20).map(|_| ())),
        // Font: its family, weight and style, and the name of a cached file.
        0x20 => (0..n).try_for_each(|_| {
            chunk.list(1)?;
            chunk.take(3)?;
            chunk.list(1).map(|_| ())
        }),
        // Content: a kind each, then the addresses, the objects and the external ones.
        0x22 => {
            chunk.take(4 * n)?;
            for _ in 0..chunk.int()? {
                chunk.list(1)?;
            }
            chunk.list(4)?;
            chunk.list(4).map(|_| ())
        }
        _ => Ok(()),
    }
}

/// The properties the decoders read as attributes: an instance's, and a `StyleRule`'s.
fn holds_attributes(name: &[u8]) -> bool {
    matches!(name, b"AttributesSerialize" | b"Attributes" | b"PropertiesSerialize" | b"Properties")
}

/// The attributes of one instance. A value cut short is left to the decoder, which keeps such
/// attributes as bytes; a count that asks for more than there is is refused.
fn check_attributes(mut b: Walk) -> Result<(), &'static str> {
    let Ok(n) = b.int() else { return Ok(()) };
    for _ in 0..n {
        if b.0.len() < 4 {
            return Ok(());
        }
        b.list(1)?;
        let Ok(kind) = b.take(1) else { return Ok(()) };
        let size = match kind[0] {
            0x03 => 1,
            0x04 | 0x05 | 0x0e => 4,
            0x06 | 0x09 | 0x10 | 0x1b => 8,
            0x0a | 0x1c => 16,
            0x0f | 0x11 => 12,
            0x14 => match b.0.get(12) {
                Some(0) => 49,
                _ => 13,
            },
            0x02 | 0x15 | 0x17 | 0x19 | 0x21 => {
                let before = if kind[0] == 0x21 { 3 } else { 0 };
                if b.take(before).is_err() || b.0.len() < 4 {
                    return Ok(());
                }
                b.list(match kind[0] { 0x17 => 12, 0x19 => 20, _ => 1 })?;
                if kind[0] == 0x21 && b.0.len() >= 4 {
                    b.list(1)?;
                }
                if kind[0] == 0x15 { 4 } else { 0 }
            }
            _ => return Ok(()),
        };
        if b.take(size).is_err() {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{Attributes, BinaryString, Color3, ColorSequence, ColorSequenceKeypoint, Content, NumberSequence, NumberSequenceKeypoint, Variant};
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    const MOST: usize = 1 << 20;

    fn file(types: u32, instances: u32, chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut b = b"<roblox!\x89\xff\x0d\x0a\x1a\x0a\0\0".to_vec();
        b.extend([types, instances, 0, 0].iter().flat_map(|v| v.to_le_bytes()));
        for (name, data) in chunks {
            b.extend_from_slice(*name);
            b.extend([0, data.len() as u32, 0].iter().flat_map(|v| v.to_le_bytes()));
            b.extend_from_slice(data);
        }
        b
    }

    fn bytes(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    const ONE: [u8; 4] = [1, 0, 0, 0];
    const ZERO: [u8; 4] = [0; 4];
    const HUGE: [u8; 4] = [0xff; 4];

    fn inst(class: &[u8]) -> (&'static [u8; 4], Vec<u8>) {
        (b"INST", bytes(&[&ZERO, &(class.len() as u32).to_le_bytes(), class, &[0], &ONE, &ZERO]))
    }

    fn prop(name: &[u8], kind: u8, value: &[&[u8]]) -> (&'static [u8; 4], Vec<u8>) {
        (b"PROP", bytes(&[&ZERO, &(name.len() as u32).to_le_bytes(), name, &[kind], &value.concat()]))
    }

    /// Each would have the decoder reserve gigabytes.
    #[test]
    fn counts_inside_chunks_are_checked() {
        let end = || (b"END\0", b"</roblox>".to_vec());
        let refused = |chunks: &[(&[u8; 4], Vec<u8>)]| {
            let e = check(&file(1, 1, chunks), MOST).unwrap_err();
            assert_eq!(e, SHORT, "{chunks:?}");
        };
        assert!(check(&file(1, 1, &[inst(b"Part"), end()]), MOST).is_ok());
        refused(&[(b"INST", bytes(&[&ZERO, &HUGE]))]);
        refused(&[(b"INST", bytes(&[&ZERO, &ZERO, &[0], &HUGE]))]);
        refused(&[(b"META", HUGE.to_vec())]);
        refused(&[(b"META", bytes(&[&ONE, &HUGE, &ZERO]))]);
        refused(&[(b"SSTR", bytes(&[&ZERO, &ONE, &[0; 16], &HUGE]))]);
        refused(&[(b"PRNT", bytes(&[&[0], &HUGE]))]);
        let blob = |b: &[&[u8]]| bytes(&[&(b.concat().len() as u32).to_le_bytes(), &b.concat()]);
        for p in [
            prop(b"Name", 1, &[&HUGE]),
            prop(b"Name", 2, &[&HUGE]),
            prop(b"Source", 1, &[&HUGE]),
            prop(b"Size", 0x15, &[&HUGE]),
            prop(b"Color", 0x16, &[&HUGE]),
            prop(b"FontFace", 0x20, &[&HUGE]),
            prop(b"FontFace", 0x20, &[&ZERO, &[0; 3], &HUGE]),
            prop(b"PropertiesSerialize", 1, &[&blob(&[&ONE, &HUGE])]),
            prop(b"MeshContent", 0x22, &[&ZERO, &ONE, &HUGE]),
            prop(b"MeshContent", 0x22, &[&ZERO, &ZERO, &HUGE]),
            prop(b"MeshContent", 0x22, &[&ZERO, &ZERO, &ZERO, &HUGE]),
            prop(b"AttributesSerialize", 1, &[&blob(&[&ONE, &HUGE])]),
            prop(b"AttributesSerialize", 1, &[&blob(&[&ONE, &ZERO, &[2], &HUGE])]),
            prop(b"AttributesSerialize", 1, &[&blob(&[&ONE, &ZERO, &[0x17], &HUGE])]),
            prop(b"AttributesSerialize", 1, &[&blob(&[&ONE, &ZERO, &[0x19], &HUGE])]),
            prop(b"AttributesSerialize", 1, &[&blob(&[&ONE, &ZERO, &[0x21, 0, 0, 0], &HUGE])]),
        ] {
            refused(&[inst(b"Part"), p]);
        }
        // A few bytes each in the file, far more in memory.
        assert_eq!(check(&file(1, 1, &[inst(b"Part")]), MOST), Ok(AN_INSTANCE));
        // The head's counts, a chunk that can't hold what it says, and too many instances.
        assert_eq!(check(&file(2, 1, &[inst(b"Part")]), MOST).unwrap_err(), SHORT);
        assert_eq!(check(&file(1, 2, &[inst(b"Part")]), MOST).unwrap_err(), SHORT);
        assert_eq!(check(&file(1, 1, &[inst(b"Part")]), 100).unwrap_err(), TOO_MUCH);
        assert_eq!(unpack(&[0x1f, 0, 1, 0], 1 << 20).unwrap_err(), SHORT);
    }

    /// Every property the decoders read as attributes is one `holds_attributes` knows.
    #[test]
    fn counts_know_every_attribute_property() {
        use rbx_reflection::{DataType, PropertyKind, PropertySerialization};
        let mut n = 0;
        for c in rbx_reflection_database::get().unwrap().classes.values() {
            for p in c.properties.values().filter(|p| matches!(p.data_type, DataType::Value(rbx_dom_weak::types::VariantType::Attributes))) {
                n += 1;
                assert!(holds_attributes(p.name.as_bytes()), "{}.{}", c.name, p.name);
                if let PropertyKind::Canonical { serialization: PropertySerialization::SerializesAs(s) } = &p.kind {
                    assert!(holds_attributes(s.as_bytes()), "{}.{s}", c.name);
                }
            }
        }
        assert!(n > 0);
    }

    /// The same counts in an XML file, however its text is written, and its nesting.
    #[test]
    fn counts_in_an_xml_file_are_checked() {
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let xml = |name: &str, text: &str| {
            format!(r#"<roblox version="4"><Item class="Folder" referent="a"><Properties><BinaryString name="{name}">{text}</BinaryString></Properties></Item></roblox>"#)
        };
        let huge = b64(&bytes(&[&ONE, &HUGE]));
        let split = format!("{}\n <!-- x -->{}<![CDATA[{}]]>", &huge[..3], &huge[3..5], &huge[5..]);
        for name in ["AttributesSerialize", "Attributes", "PropertiesSerialize", "&#65;ttributes"] {
            for text in [&huge, huge.trim_end_matches('='), &split] {
                assert_eq!(check_xml(xml(name, text).as_bytes()), Err(SHORT.into()), "{name} {text}");
                assert!(crate::load::load_bytes(xml(name, text).as_bytes()).is_err());
            }
        }
        let good = b64(&bytes(&[&ONE, &ONE, b"a", &[3, 1]]));
        assert_eq!(check_xml(xml("AttributesSerialize", &good).as_bytes()), Ok(()));
        assert_eq!(check_xml(xml("Other", &huge).as_bytes()), Ok(()), "only attributes have counts");
        let nested = |n: usize| format!(r#"<roblox version="4">{}{}</roblox>"#, r#"<Item class="Folder" referent="a">"#.repeat(n), "</Item>".repeat(n));
        assert!(check_xml(nested(DEEPEST).as_bytes()).unwrap_err().contains("deeper"));
        assert!(crate::load::load_bytes(nested(DEEPEST - 1).as_bytes()).is_ok(), "the deepest one allowed fits the stack");
        (0..60).for_each(|n| drop(check_xml(&xml("Attributes", &good).as_bytes()[..n])));
    }

    /// A small file can't unpack to the most any file may, and one that lies about its size
    /// isn't given it.
    #[test]
    fn counts_bound_what_a_small_file_unpacks_to() {
        let zeros = zstd::bulk::compress(&vec![0; 80 << 20], 0).unwrap();
        assert!(zeros.len() < 8192);
        let file = |len: u32| {
            let mut b = file(0, 0, &[]);
            b.extend_from_slice(b"XXXX");
            b.extend([zeros.len() as u32, len, 0].iter().flat_map(|v| v.to_le_bytes()));
            b.extend_from_slice(&zeros);
            b
        };
        assert_eq!(check(&file(80 << 20), usize::MAX).unwrap_err(), TOO_MUCH);
        assert!(check(&file(40 << 20), usize::MAX).unwrap_err().contains("unpack"));
        assert!(unpack(&zeros, (80 << 20) + 1).unwrap_err().contains("unpack"));
        assert_eq!(unpack(&zeros, 80 << 20).unwrap().len(), 80 << 20);
    }

    /// What the decoder's own writer makes passes, whatever it holds, whole; cut short it never panics.
    #[test]
    fn counts_of_real_files_pass() {
        let mut a = Attributes::new();
        for (k, v) in [
            ("b", Variant::Bool(true)),
            ("s", Variant::BinaryString(BinaryString::from(b"hello".to_vec()))),
            ("n", Variant::Float64(2.0)),
            ("c", Variant::Color3(Color3::new(1.0, 0.0, 0.0))),
            ("f", Variant::CFrame(rbx_dom_weak::types::CFrame::new(rbx_dom_weak::types::Vector3::new(1.0, 2.0, 3.0), rbx_dom_weak::types::Matrix3::identity()))),
            ("e", Variant::Font(Default::default())),
            ("q", Variant::NumberSequence(NumberSequence { keypoints: vec![NumberSequenceKeypoint::new(0.0, 1.0, 0.0); 2] })),
        ] {
            a.insert(k.into(), v);
        }
        let colors = ColorSequence { keypoints: vec![ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 1.0, 1.0)); 3] };
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let refs: Vec<_> = (0..40)
            .map(|i| dom.insert(root, InstanceBuilder::new(["Beam", "MeshPart"][i % 2]).with_property("Attributes", a.clone())))
            .collect();
        dom.get_by_ref_mut(refs[0]).unwrap().properties.insert("Color".into(), colors.into());
        dom.get_by_ref_mut(refs[1]).unwrap().properties.insert("MeshContent".into(), Content::from_uri("rbxassetid://1").into());
        let label = dom.insert(root, InstanceBuilder::new("TextLabel").with_property("FontFace", rbx_dom_weak::types::Font::new("rbxasset://fonts/families/Arial.json", Default::default(), Default::default())));
        let refs: Vec<_> = refs.into_iter().chain([label]).collect();
        for how in [rbx_binary::CompressionType::Lz4, rbx_binary::CompressionType::Zstd, rbx_binary::CompressionType::None] {
            let mut out = vec![];
            rbx_binary::Serializer::new().compression_type(how).serialize(&mut out, &dom, &refs).unwrap();
            assert!(check(&out, MOST).is_ok());
            (0..out.len()).for_each(|n| drop(check(&out[..n], MOST)));
            for at in 0..out.len() {
                let mut b = out.clone();
                b[at] ^= 0xff;
                let _ = check(&b, MOST);
            }
        }
    }
}

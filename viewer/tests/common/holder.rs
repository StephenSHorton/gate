//! Writes a `SolidMeshHolder` (`viewer/src/solid.rs` has the layout), for tests only.

/// One colour a face, flat normals: `faces` are triangles of corner positions and a colour.
pub fn holder(faces: &[([[f32; 3]; 3], [f32; 3])]) -> Vec<u8> {
    // Table entries are shared, so the streams step back as well as forward.
    fn index(table: &mut Vec<[f32; 3]>, v: [f32; 3]) -> i32 {
        let at = table.iter().position(|t| *t == v).unwrap_or(table.len());
        if at == table.len() {
            table.push(v);
        }
        at as i32
    }
    let (mut tables, mut streams): ([Vec<[f32; 3]>; 4], [Vec<i32>; 4]) = Default::default();
    for (p, color) in faces {
        let e = |k: usize| [0, 1, 2].map(|i| p[k][i] - p[0][i]);
        let (u, v) = (e(1), e(2));
        let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        let len = n.iter().map(|x| x * x).sum::<f32>().sqrt();
        for corner in p {
            for (k, value) in [(0, *corner), (1, n.map(|x| x / len)), (3, *color)] {
                let at = index(&mut tables[k], value);
                streams[k].push(at);
            }
        }
    }
    raw(&tables, &streams)
}

/// The tables (positions, normals, uvs, colours; the third must be empty) and their streams.
pub fn raw(tables: &[Vec<[f32; 3]>; 4], streams: &[Vec<i32>; 4]) -> Vec<u8> {
    let mut b = b"SolidMesh".to_vec();
    b.extend(0u32.to_le_bytes());
    for t in tables {
        b.extend((t.len() as u64).to_le_bytes());
        b.extend(t.iter().flatten().flat_map(|x| x.to_le_bytes()));
    }
    for s in streams {
        b.extend((s.len() as u64).to_le_bytes());
        let mut last = 0;
        for i in s {
            match i - last {
                d @ 0..=63 => b.push(d as u8),
                d @ -64..=-1 => b.push((d + 128) as u8),
                d => b.extend([0x80 | (d >> 16) as u8 & 0x7f, (d >> 8) as u8, d as u8]),
            }
            last = *i;
        }
    }
    let len = (b.len() as u32).to_le_bytes();
    [&[3, 1][..], &len, &[0; 4], &len, &b].concat()
}

/// A box from `min` to `max`, one colour.
#[allow(dead_code)]
pub fn cuboid(min: [f32; 3], max: [f32; 3], color: [f32; 3]) -> Vec<([[f32; 3]; 3], [f32; 3])> {
    let mut out = vec![];
    for axis in 0..3 {
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        for high in [false, true] {
            let corner = |a: bool, b: bool| {
                let mut p = [0.0; 3];
                p[axis] = if high { max[axis] } else { min[axis] };
                p[u] = if a { max[u] } else { min[u] };
                p[v] = if b { max[v] } else { min[v] };
                p
            };
            let mut q = [corner(false, false), corner(true, false), corner(true, true), corner(false, true)];
            if !high {
                q.reverse();
            }
            out.extend([([q[0], q[1], q[2]], color), ([q[0], q[2], q[3]], color)]);
        }
    }
    out
}

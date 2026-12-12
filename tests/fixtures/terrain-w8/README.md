# W8 spike fixtures

Real Studio captures from the W8 spike (2026-12-11, Studio 0.750, gate 1.5.0, a hidden copy of
Test Gate), one 32^3 box each, gzipped `.vox` (`src/world/terrain.rs` layout), copied from
`roadmap/w8-spike/fixtures`:

| File | What |
|---|---|
| base, ours, live, merged | no conflicts: 786 voxels written, the three-way's result is `merged` byte for byte |
| live_overlap | with base and ours: 132 written, 654 conflicts, bounds 0,4,9 .. 27,14,25 |
| slots.json | the copy's slot table (slot 40 = Rock tinted red) |

`trap` and `dense` from the same spike are in `../world/terrain`. Used by
`world::terrain_merge::tests`.

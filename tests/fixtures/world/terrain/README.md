# Terrain fixtures

`sample.vox.gz`: one `.vox` (gzip, so it stays small in git), **synthetic**: the box
`world::terrain::tests::sample` builds (a grass floor 2 voxels deep, a rock column at x 3 z 5,
a half-filled voxel at (31, 2, 0), water over (0..4, 2, 30)), packed in the layout of
`src/world/terrain.rs`. It pins that layout and the fingerprint; it is not a Studio capture.

`dense.vox.gz` and `trap.vox.gz`: **real Studio captures** from the W8 spike (Studio
0.750, gate 1.5.0, a hidden copy of Test Gate), pulled by `gate world pull terrain`. `dense`:
random slots 2-22 and 40, every occupancy level, mixed water. `trap`: voxel (3, 30, 3) is slot 8
with solid 1.0 and liquid 1.0, what Studio reads for solid 255/256 in water (`PasteRegion` keeps
it; a write of the read values drops the water). Used by
`world::terrain::tests::studio_captures_decode_and_wrapped_occupancies_refuse`.

Still owed: real `.vox` and region `.rbxm` captures from a hidden Test Gate copy (a tunnel and a
road across two boxes, roadmap W7-capture proof), saved here once that runs live.

# Terrain fixtures

`sample.vox.gz`: one `.vox` (gzip, so it stays small in git), **synthetic**: the box
`world::terrain::tests::sample` builds (a grass floor 2 voxels deep, a rock column at x 3 z 5,
a half-filled voxel at (31, 2, 0), water over (0..4, 2, 30)), packed in the layout of
`src/world/terrain.rs`. It pins that layout and the fingerprint; it is not a Studio capture.

Still owed: real `.vox` and region `.rbxm` captures from a hidden Test Gate copy (a tunnel and a
road across two boxes, roadmap W7-capture proof), saved here once that runs live.

# Disabled replacements

These hand-written mesh shaders shipped in v0.4.6-v0.4.8 and are not built or shipped since v0.4.9.
The layer uses its own translated shader for these hashes instead.

- `a6a6702e5c2a8ba9` ground cover: caused vertex explosions (issue #16)
- `b7a81f5b96f4ca93` PBR meshlet shader (removed with the others in the user test that cleared the bug; not shown to be faulty)

Known bug in a6a6702e: in packed meshlet groups (`packShift != 0`) the number of packed meshlets is read only for
draws with a meshlet list. The prop foliage shaders had the same bug: the other draws take the count from the object
table (see `foliage_mesh_common.hlsli` in `../replace/`). Fix that and compare with the translated shader before moving
the file back.

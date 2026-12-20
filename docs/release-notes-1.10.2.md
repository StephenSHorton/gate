gate 1.10.2: a fix.

**To upgrade:** replace gate and restart serve (`gate serve stop --handover`, then `gate serve`). The plugin and the skill are unchanged from 1.10.1.

**Fixed**

### A `ProceduralModel`'s `Dirty` flag is no one's edit

- A land that wrote units holding `ProceduralModel`s could end `changedDuringLand` (exit 2) because Studio regenerated the models after the write and set each model's `Dirty` from `false` to `true` (seen live: 47 such changes in one land, and nothing else). `Dirty` now joins the engine's own values (`tree::CACHES`, with the model mesh caches and a union's `OffCentered`): the read-back, merges, plans and change lists leave it out, so such a land is stamped as landed.
- Only `ProceduralModel` has a `Dirty` that is saved, and no script or plugin can set it. The land's stamp (`fingerprint`) still includes it, so units stamped by older gates still match.

**Not tested**
- The fix was not run in a live land. It was checked with a unit built with a `ProceduralModel` whose `Dirty` differs: no change, no plan, the same settled content, while a real change next to it still shows.

**Checks:** every test file passed on Windows (all 20, `studios` included, first try). On the Mac `mac_studios` (29/29) and `world::` (138/138) passed, and both Mac zips built.

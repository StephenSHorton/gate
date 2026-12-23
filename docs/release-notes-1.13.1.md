## `gate land --remove-unit` works now

`gate land --remove-unit ID` deletes a unit from the shared place after you've taken it out of `units.json`. In 1.13.0 it never worked. Four things were in the way:

- **Two properties Studio keeps closed.** Before Gate removes a unit, it reads every reference property in the place to see whether something outside still points into the unit. Studio lets no plugin read `StudioDefaultStyleSheet` and `StudioInsertWidgetLayerCollectorAutoLinkStyleSheet` on `StarterGui`, and every place has a `StarterGui`. Those two can only point at a `StyleSheet`, so Gate now leaves them out when the unit has none.
- **Generated parts.** Gate also refused every unit with a `ProceduralModel` that had built its parts. It now removes such a unit together with everything the model generated, including anything you put in the generated folder by hand. The model's generator script can be outside the unit, and the same land can delete it.
- **A forgotten unit.** Gate makes sure that the unit it removes is the one it looked at a moment before. The Studio plugin could forget that in between, and the land stopped with "root identity changed during land" when its code was already in. `--preserve-unit` could stop the same way. The plugin now remembers the unit for as long as it stands in the place.
- **Older Git.** With Git before 2.45, Gate couldn't read a unit's original file at all.

What Studio changes by itself no longer counts as an edit here: the order of siblings, a model's mesh cache, or an attribute that the model's own generator added or dropped, where Gate can tell that from the script in Git.

### What Gate still won't remove

- a unit that was changed in Studio since it landed
- a unit that something outside points at or is joined to, or that points at something outside itself (only a model in the unit may, at its generator script)
- a unit with something in it that Git doesn't have, such as content that isn't uploaded
- a unit with another unit inside it, or with a script that's open in an editor
- a unit with a script in it that a land put there with the code
- a unit with generated parts in a model that has no generator, because nothing would make them again
- a unit with a `StyleSheet` in it, or a `MaterialVariant` in `MaterialService`, because Gate can't tell what uses it
- any unit, while the place has an instance of a class that this Gate doesn't know yet
- a unit whose original file Gate can't read from Git, or whose commit `main` doesn't have
- a unit that another project or another repository landed

Gate says why for each unit and names what is in the way, also in `world.retirements` with `--json`. `gate land --dry-run --remove-unit ID` shows it without writing anything.

Gate sees references, not names. If a script finds the unit by its path, Gate can't tell, so check your code for that first.

Often the reason says what to do so that the same command works. If it doesn't, check in Studio that nothing uses the unit any more, delete it there and land again: Gate sees that it's gone and lets go of it. If it was changed in Studio, look at that change first and ask whose it is. Deleting the unit deletes the change too, and Git only has the version that landed.

To keep a unit, land with `--preserve-unit ID`. That now also works for one that was moved or renamed, or that is joined to something outside. A unit you already let go of with `--preserve-unit` is no longer Gate's: delete it in Studio if it should go.

If `main` has a new unit at the place of the old one, neither flag works until the old one is gone: delete it in Studio, or land once without the new one.

Taking a unit out of `units.json` still never deletes it by itself.

## Upgrade

Every computer that removes units needs the new Gate. The Studio that has the shared place open needs the new plugin before Gate removes any unit there. Until then Gate refuses, says so and writes nothing.

1. Stop an idle serve with `gate serve stop --handover`.
2. Replace gate and gate-view, and Gate Viewer.app on macOS. On macOS, move the new files into place rather than copying over the old ones.
3. Start the serve again with the arguments it had. On macOS, do that within 10 minutes: copies that wait longer are closed.
4. Run `gate plugin install`, save your work and restart Studio. Copies load the new plugin the next time they start.
5. Refresh the agent instructions with `gate skill install` for Claude Code or `gate skill install --codex` for Codex, then start fresh sessions.

Coming from a version before 1.13.0, read the [1.13.0 notes](https://github.com/StephenSHorton/gate/releases/tag/v1.13.0) too.

## How it was checked

**In Studio, on Windows.** A private copy of a place stood in for a shared one, with this Gate and this plugin. 19 units had landed there: 14 from real maps, five made for the check.

- One land removed 16 of them: 5,515 instances, most of them generated. The same land deleted three of their generator scripts. Nothing else in the place was removed or moved, and its 22 other pieces had the same saved bytes as before.
- The other three were refused, each for its own reason: something outside pointed at a generated part, the unit had a `StyleSheet`, or a model with generated parts had no generator. With `--preserve-unit` they stayed. Two units made afterwards were refused too: in one somebody had cleared the generator, and the other had a script in it that a land had put there.
- Before that, seven units were changed by hand: an attribute, a model's generator, an added part, a renamed model, a moved model, a renamed unit, and one that had lost its mark. The land refused, named each change and wrote nothing.
- With the 1.13.0 plugin in that Studio, Gate refused to remove any of them and wrote nothing.

**Automated tests.** The full test suite ran on Windows. On a Mac, the tests that start Studios, the tests of world units and the removal tests ran.

**Not checked:** no unit was removed from a real shared Team Create place yet, and none in Studio on a Mac.

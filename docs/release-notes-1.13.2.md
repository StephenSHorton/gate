## Faster in big places, above all on a Mac

When a private copy starts, and when Gate lands, pulls or removes a unit, it looks up what each instance in the unit points at. Until now it asked every instance for all eight properties that can hold a reference. An instance without the property answers with an error, and on a Mac each of those took about 0.6 ms, roughly a hundred times as long as on Windows.

In a place with 81 units and 106,776 instances that came to about 500 seconds on a Mac. Studio said the plugin wasn't responding, and the copy never came up. A big land could run out of its 120 seconds.

Gate now asks each instance only for the properties its class has. The same search takes 0.17 seconds on that Mac. On a Windows PC it takes 0.12 seconds instead of 4.2. Putting the children of a model with many welds back in order had the same fault and got the same fix.

## A land leaves a unit as Git has it

Four things could be off after a land, without anybody having touched the unit:

- **Child order.** With more than 20 children directly under one parent, a land could end with "its children were added, taken away or reordered meanwhile". The next one then reported success with the children in a wrong order. One case stays as it was: when a land only deletes a child from such a parent, or only moves one out, the last child takes its place in the order, and later lands leave it there.
- **Main parts.** A model that Gate had to replace ended up without a `PrimaryPart`. In a copy, so did a model whose `PrimaryPart` was replaced.
- **Pivots.** When Gate replaced, moved or deleted a model's `PrimaryPart`, or put it back in order, Studio could write a pivot into the model. The next land took it for somebody's edit and refused.
- **Scripts in a unit.** Studio gives a script a new `ScriptGuid` whenever it is put in a place. So after a land had put a script in, the next one refused to change or delete it: "changed since (... ScriptGuid ...)".

What an earlier version left behind stays as it is, except for the scripts: Gate can't tell it from somebody's own change. `gate land --again --replace ID` puts Git's version over the unit. Changes made to that unit in Studio are lost then.

## A land leaves open scripts alone

Before, a land could close a script that somebody had open in an editor: when it replaced or deleted the script, or put the model around it back in order. Anything typed there that wasn't in the script yet was gone.

Now Gate writes nothing of a unit while a script that `main` changed or deleted is open in that Studio. It names the script, and the code and the other units go in. Close the script and land again. A unit with a reference or weld to something the waiting unit brings, moves, renames or replaces waits with it. Landed alone, that reference would have stayed empty or pointed at the old piece.

All other changes go in around open scripts, and their editors stay open. Only a unit that is replaced whole waits while any script in it is open: with `--replace`, `gate copy refresh --paths`, or a push into a copy that needs it.

## On a Mac, another copy's Studio no longer gets in the way

`gate copy rm`, `gate copy refresh` and `gate studio up` could refuse because a Studio had the copy's file open, although none had. That happened when another copy's Studio was starting or closing at just that moment, and running the command again helped. Now Gate looks at such a Studio again, for up to 0.2 seconds, before it decides.

## Upgrade

Update every computer that works on the place, and the plugin in the Studio that has the shared place open, before the next land:

- With an older plugin in that Studio, Gate refuses a unit in which `main` changed, deleted or reordered a script. That plugin would close an open editor without looking.
- With an older Gate on one of the computers, the world mirror can show a unit with a script as changed live, although nobody touched it.

On each computer:

1. Stop an idle serve with `gate serve stop --handover`.
2. Replace gate and gate-view, and Gate Viewer.app on macOS. On macOS, move the new files into place rather than copying over the old ones.
3. Start the serve again with the arguments it had. On macOS, do that within 10 minutes: copies that wait longer are closed.
4. Run `gate plugin install`, save your work and restart Studio. Copies load the new plugin the next time they start.
5. Refresh the agent instructions with `gate skill install` for Claude Code or `gate skill install --codex` for Codex, then start fresh sessions.

Coming from a version before 1.13.1, read the [1.13.1 notes](https://github.com/StephenSHorton/gate/releases/tag/v1.13.1) too.

## How it was checked

**In Studio, on Windows,** in a private copy of a place with 81 units and 106,776 instances:

- The old and the new way of looking for references gave the same result for every unit. So did the whole first look: the same saved bytes, references and joints.
- The copy then stood in for a shared place. A model with 21 children landed with one child replaced, five added and one reference changed, and then landed back. Both times every instance, every reference and the order were exactly the version in Git. The 1.13.1 plugin failed at the same land.
- A unit with nested models, welds and a script landed four times, back and forth between two versions that differ in 20 and 30 steps. Each time every instance, its place in the order, its welds and its main part were exactly the version in Git.
- With that script open, a land that changed it and one that deleted it wrote nothing of the unit and said so. The land after closing it did all of it. A land that only changed the order went in, and the editor stayed open.
- A second unit pointed at a part that the unit with the open script was to get. Both waited. After closing the script, the next land did both, and the reference and the weld were right. The same went for parts and a folder that `main` had made anew under their old names: the references and the weld ended at the new ones.
- A unit that pointed at something outside itself wasn't removed, and the reason named the property. Without that reference it was removed, and nothing else was.

**Automated tests** use a stand-in for Studio. The full suite ran on Windows. On a Mac, the tests of the plugin, of world units, and of starting and stopping Studios ran.

**Not checked:**

- A land into a real shared Team Create place with this version, and what other people in that session see while Gate puts children back in order.
- This version's plugin in a real Studio on a Mac. Only the search for references was tried there. In the 14 units with the most references it found the same ones as before.

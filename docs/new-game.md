# Starting a new game with gate

This guide takes a new Roblox game from nothing to agents building it through gate. Follow it in order, once. After that, the daily work is in the [`roblox-gate` skill](../skill/SKILL.md), and every command, exit code and refusal is in [agents.md](agents.md).

**AI agents:** you can do most of this yourself. Steps marked **(person)** need the person: their browser, their Studio or their Roblox account. Ask them, and wait.

## How a gate game works

- **The shared place** is one Team Create place on Roblox. People open it in Studio and build there. Agents don't work in it.
- **The repo** holds the game's code (roblox-ts or Luau) and, if you want, its models and buildings ("world units"). `main` is what the game should be.
- **`gate serve`** runs on one computer, the one whose Studio has the shared place open. Every Studio's Gate plugin talks to it.
- **Each agent** works in its own git worktree and its own **copy**: a hidden Studio running a local file of the place. It pushes and playtests there, and nobody else sees it.
- **`gate land`** builds `main` and delivers it into the shared place, merged with what people changed live. If both changed the same thing, it refuses and writes nothing.

So code reaches the game only through `main` and `gate land`. Don't edit scripts in Studio, and don't use Rojo alongside gate: gate replaces it.

## 1. Make the place (person)

1. In Roblox Studio: **New**, then **Baseplate**.
2. **File > Publish to Roblox**: publish it as a new experience, owned by you or your group.
3. Turn on **Team Create** with the **Collaborate** button in Studio's top bar. For a group's game, edit access comes from group roles (the group's settings on the Creator Dashboard). Roblox asks for an age check before collaboration tools work.
4. Note the **place id**: the number in the place's URL on roblox.com (`roblox.com/games/<placeId>/...`). It is not the universe (experience) id.

For a game with several places (a lobby and a match, say), add each place to the same experience now and note each place id. Each place gets its own project file (step 4).

## 2. Install gate (person, once per computer)

Download the zip for your computer from the [latest release](https://github.com/StephenSHorton/gate/releases/latest), unzip it, and put `gate` (`gate.exe` and `gate-view.exe` on Windows) in a folder on your `PATH`. Then:

```sh
gate --version
gate login            # Roblox's sign-in opens in the browser: click Allow, for the place's owner (you or the group)
gate whoami
gate plugin install   # then restart Studio; allow it to reach 127.0.0.1 the first time
gate skill install    # the roblox-gate skill, for Claude Code agents
```

gate's built-in sign-in app is limited to 10 people until Roblox reviews it. If `gate login` is refused, make your own OAuth app ("Signing in" in the [README](../README.md#signing-in)), or set a user API key instead.

Hidden Studios run on a Windows PC or a Mac with Studio installed. Each takes about 4-5 GB of RAM, so a 32 GB computer runs about three at once ("Memory budget" in the [README](../README.md#memory-budget)).

## 3. Make the repo

### roblox-ts (recommended)

```sh
npm init roblox-ts game      # answer its questions; it makes the folder and a git repo
cd <the new folder>
git branch -M main           # gate lands only `main`
npm install --save-dev @rbxts/jest @rbxts/jest-globals   # for gate test
```

Use `bun` instead of `npm` if you prefer. `npm run build` must compile the game into `out/`: gate runs the `build` script when it lands.

### Luau

A plain Luau repo works too (`git init -b main`): put the scripts under `src/` and skip the build. `gate push` and `gate land` deliver `.luau` files as Rojo would. `gate test` needs Jest in the project ("Testing" in [agents.md](agents.md)).

## 4. Write the project files

gate reads Rojo-format project files. `default.project.json` is what goes into the place. Replace the template's with this, putting your place id in `servePlaceIds`:

```json
{
  "name": "game",
  "servePlaceIds": [1234567],
  "gate": { "world": "world" },
  "globIgnorePaths": [
    "**/package.json",
    "**/tsconfig*.json",
    "out/**/*.spec.luau",
    "**/node_modules/@rbxts/jest", "**/node_modules/@rbxts/jest/**",
    "**/node_modules/@rbxts/jest-globals", "**/node_modules/@rbxts/jest-globals/**",
    "**/node_modules/@rbxts/jest-matcher-utils", "**/node_modules/@rbxts/jest-matcher-utils/**",
    "**/node_modules/@rbxts/pretty-format", "**/node_modules/@rbxts/pretty-format/**",
    "**/node_modules/@rbxts/emittery", "**/node_modules/@rbxts/emittery/**"
  ],
  "tree": {
    "$className": "DataModel",
    "ReplicatedStorage": {
      "$className": "ReplicatedStorage",
      "rbxts_include": {
        "$path": "include",
        "node_modules": { "$className": "Folder", "@rbxts": { "$path": "node_modules/@rbxts" } }
      },
      "TS": { "$path": "out/shared" }
    },
    "ServerScriptService": { "$className": "ServerScriptService", "TS": { "$path": "out/server" } },
    "StarterPlayer": {
      "$className": "StarterPlayer",
      "StarterPlayerScripts": { "$className": "StarterPlayerScripts", "TS": { "$path": "out/client" } }
    }
  }
}
```

- `"gate": {"world": "world"}` turns on world units (step 7).
- The `globIgnorePaths` keep the tests and the Jest packages out of the game.
- The roblox-ts template also sets `$properties` on Workspace, HttpService and SoundService. gate doesn't deliver properties of services (it lists them as skipped), so leave those out and set them in Studio (HttpEnabled is under **Game Settings > Security**).

`test.project.json` is what `gate test` runs. It is the same tree, but with no `servePlaceIds` or `gate`, only `"globIgnorePaths": ["**/package.json", "**/tsconfig*.json"]`, and Jest's own packages mapped next to `@rbxts`:

```json
"node_modules": {
  "$className": "Folder",
  "@rbxts": { "$path": "node_modules/@rbxts" },
  "@rbxts-js": { "$path": "node_modules/@rbxts-js" }
}
```

Without `@rbxts-js`, Jest can't load. Spec files are `*.spec.ts` (compiled to `*.spec.luau`) next to the code they test.

**Several places:** write one project file per place (`lobby.project.json`, `match.project.json`), each with only its own place id in `servePlaceIds`, and pass `--project <file>` to `gate land` and `gate copy new` (below).

Commit the project files, with the code, on `main`.

## 5. Start gate serve (person's computer)

On the computer that will hold the shared place open, in its own terminal, from the repo:

```sh
gate serve                                                            # serves ./default.project.json
gate serve --project lobby.project.json --project match.project.json  # several places
```

Open the shared place in Studio there. `gate status` should show it connected. Keep serve and that Studio running while agents work. One serve per computer: add a project to a running one with `gate serve add <file>`.

Only one Studio session per place per Roblox account: never open the shared place in a second Studio window or on a second computer with the same account.

## 6. First land

As soon as something works on `main` (a script that prints is enough):

```sh
gate land --init                                    # one place
gate land --init --project lobby.project.json       # several: once per place
gate land --init --project match.project.json
```

`--init` is needed only for a place's first land; from then on it's plain `gate land` (with `--project <file>` for several places). Into a new, empty place `--init` is safe. If the place already has a script gate didn't write where the project puts one, the land refuses and writes nothing. Taking such a script over is `gate push --shared --adopt`, and only with the person's yes.

## 7. Let agents work

Give each agent the `roblox-gate` skill (step 2) and point it at this repo. Every task follows the same loop, which the skill spells out:

```sh
git worktree add ../game-<task> -b <task> main     # its own branch and folder
cd ../game-<task> && npm install && npm run build
gate copy new --id <task>                          # its own copy (add --project <file> for several places)
gate studio up <task> --wait                       # a hidden Studio on that copy
gate push                                          # into the copy
npm run build && gate test                         # Jest specs in a fresh hidden test place
# ...playtest in the copy through Studio MCP, fix, push again...
git merge main                                     # then build, push, test and playtest again
git -C <main worktree> merge --ff-only <task>      # main = the tested branch
gate land                                          # main into the shared place
gate copy rm <task>                                # when the task is done
```

`<task>` is 1-40 lowercase letters, digits and `-`, starting and ending with a letter or digit, and not starting with `test-` (gate keeps those for `gate test`).

**Without Hearth:** the skill was written for teams on a Hearth board. Without one, "your card" is your task id, blockers and questions go straight to the person, and the Hearth steps (card threads, `hand_in`, `take_resource`, the PlayLock) don't apply: finish a task by landing and `gate copy rm`, and don't play the shared place. Coord claims matter only for live edits in a shared place that has `ServerStorage.AgentTools`. The skill's per-game rules (Boxes Inc, and "Extraction Ops (Brennen's rules)") belong to other games: ignore them.

### Building the world in git

Models and buildings can live in git as world units, built in a copy and landed with the code:

```sh
gate world add Workspace.Map.Harbor   # declare a unit and pull it from your copy
gate world pull                       # after more edits in the copy
gate world diff                       # what changed, in words
```

People can still build live in the shared place. gate merges their edits with the unit per property and refuses a real clash.

## Rules that keep the game safe

- **Never save or publish a copy,** or save it over the real place. Never save the shared place from an agent either.
- **Only `main` lands.** Never edit scripts in Studio: the next land overwrites them.
- **Agents use only their own copy's Studio** through Studio MCP, never the shared place's.
- **A refused land wrote nothing.** Read its message, and ask the person before any flag that overrides a guard: `gate land --force`, `--partial`, `--take-ours` or `--replace`, and `gate push --shared --force` or `--adopt`.
- **Never `Player:Kick()`** in a test: it pops a modal on the person's screen.

## Where to read next

- [skill/SKILL.md](../skill/SKILL.md): the whole agent workflow, including playtesting and world edits.
- [agents.md](agents.md): every command, its `--json`, the exit codes and what to do about each refusal.
- [README.md](../README.md): install, sign-in, the mirror, the viewer and memory limits.

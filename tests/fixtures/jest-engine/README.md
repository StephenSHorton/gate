# jest-engine fixture

A small roblox-ts-shaped test project with the real Jest runtime, for
`tests/engine_tier.rs` `real_rengine_runs_real_jest_specs_and_gate_parses_them`: the one test
that runs the real r-engine (when it is installed; it skips otherwise). r-engine itself is GPL
and is never part of this repo.

- `out/server/`: two spec files and a module, written by hand in roblox-ts 3.0.0's compiled
  shape (`TS.import` of `@rbxts/jest-globals`). `sum.spec` passes (2 tests); `wrong.spec` has
  one passing and one failing test (`Expected: 5`, `Received: 4`).
- `include/`: `RuntimeLib.lua` and `Promise.lua` from the `roblox-ts` 3.0.0 npm package
  (`include/`), unchanged. MIT, see `LICENSE-roblox-ts`.
- `vendor/rbxts/` and `vendor/rbxts-js/`: the npm packages `@rbxts/jest@3.16.0-ts.2` and
  `@rbxts/jest-globals@3.16.0-ts.2` with everything they depend on (`@rbxts/emittery`,
  `@rbxts/pretty-format`, `@rbxts/jest-matcher-utils` and 52 `@rbxts-js/*` packages, the
  versions in each `package.json`), as `bun install` put them in roblox-ts-template's
  `node_modules`. Only `.lua`/`.luau` files, `default.project.json` (it names the instances:
  `@rbxts-js/jest` is `Jest`), `package.json` and the licence files are kept; type
  declarations and READMEs are left out. Every package is MIT and keeps its own `LICENSE`
  (Jest Lua: Roblox Corporation and Meta; the `@rbxts` wrappers: littensy).
  `test.project.json` maps them as `rbxts_include.node_modules.@rbxts` and `.@rbxts-js`,
  the way a roblox-ts test project maps `node_modules`.

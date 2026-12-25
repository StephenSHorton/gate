use clap::{Parser, Subcommand};
use gate::auth::TokenStore;
use gate::mirror::Mirror;
use gate::server::{serve, Gate, Served};
use gate::world::terrain_land;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EXIT_CODES: &str = "\
Exit codes:
  0  ok
  1  error: no gate serve, no Studio connected, a bad project, Studio never applied the push,
     not signed in and no API key, a failed sign-in or download, no such copy, a copy still
     open in Studio or in use (copy refresh), no slot or RAM for a hidden Studio, a Studio that failed to start,
     a build declaration (gate.builds, gate-inputs.json) of the landed place that doesn't read
  2  refused: push scripts refused (clash with a Studio edit) or not applied; copy refresh
     --paths items refused (edited in the copy without --force, its references and joints to
     outside included, not in the shared place, over the freeze budget, holding meshes or images that aren't uploaded, inside or above a
     unit, project code) or not exact; place download
     or copy new denied for this sign-in or key (401/403/409); land refused (main moved since
     the last land, the place's record names a commit this clone lacks, another land in this
     repo still running past --wait, another land holds
     the lease, or the place was never landed: gate land --init), a world unit clash or a
     terrain box or slot refused (nothing written unless --partial), or after the code and
     units landed a unit or terrain box or slot refused, not applied or contended, or a shared
     Studio whose plugin or serve can't land terrain (only the terrain is refused), or a built
     unit of the place stale or never built (nothing written unless --allow-stale <unit>)

`--json` prints exactly one JSON object on stdout (errors too: {\"error\", \"exitCode\"}).
Guide for AI agents: docs/agents.md";

const TEST_EXIT_CODES: &str = "\
Exit codes:
  0  every test passed
  1  the tests couldn't run: no gate serve, a bad project (no specs, no Jest, RuntimeLib
     changed), no Studio slot or RAM, Studio didn't start, the push failed, the test Studio
     didn't start the run (`notStarted`, ends at once), the run timed out, or no test ran
  2  a test failed, or a spec file failed to load

With --tier engine|auto (r-engine, no Studio, no serve needed):
  0  every counted test passed (routed files not run leave `complete: false`)
  1  r-engine missing or too old, a bad project or studioOnly glob, the r-engine process failed,
     --then-studio couldn't run the routed files (under --tier auto a refused or not started
     Studio run leaves them not run instead), or no test was counted (every file routed
     and none run in Studio, or -t matched nothing)
  2  a counted test failed, or a counted spec file failed to load (engine or Studio: `tier`).
     A file r-engine failed, crashed or hung on is always routed and Studio's verdict decides;
     with no Studio verdict it still counts as a failure but is `unconfirmed` (most r-engine
     test failures pass in Studio; a crash or hang is more likely real)

`--json` prints exactly one JSON object on stdout (errors too: {\"error\", \"exitCode\"}).
Guide for AI agents: docs/agents.md";

const DOCTOR_EXIT_CODES: &str = "\
Exit codes:
  0  every check is ok or only warns (no gate serve running is a warning, not a failure)
  1  a check failed (each failed check says what to fix), a --fix step failed, or your home
     folder can't be found

`--json` prints exactly one JSON object on stdout: {\"ok\", \"checks\", \"exitCode\"}, and
with --fix also \"fixed\" (what moved where, how to move it back, the Gate plugin written).
Guide for AI agents: docs/agents.md";

#[derive(Parser)]
#[command(
    name = "gate",
    version,
    about = "Your Roblox code in git, delivered into live Team Create places without overwriting anyone",
    after_help = EXIT_CODES
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Serve projects to the Studios that have the Gate plugin (and optionally mirror them to git).
    /// One serve per computer handles every place: give one --project per place's project, or
    /// add them to the running serve (gate serve add). A plain `gate serve` also serves what the
    /// last serve on that port served (~/.gate/serve-<port>.json) and adopts the copy Studios a
    /// `gate serve stop --handover` left running.
    #[command(args_conflicts_with_subcommands = true)]
    Serve {
        #[command(subcommand)]
        cmd: Option<ServeCmd>,
        /// Rojo-format project file (repeatable: one per place, e.g. a lobby and a game place).
        /// Each is bound to the places in its "servePlaceIds". Defaults to default.project.json
        /// when it exists. Added to the projects the last serve saved.
        #[arg(long)]
        project: Vec<PathBuf>,
        /// Also commit everything Studio holds to this repo, branch studio/<placeId> per place
        /// (scripts; landed world units too where the project says "gate": {"worldMirror": true}).
        #[arg(long)]
        mirror: Option<PathBuf>,
        /// A place to serve (repeatable). With one --project it is added to that project's
        /// servePlaceIds; with none it limits a mirror-only serve. Not allowed with several
        /// projects: put servePlaceIds in each.
        #[arg(long)]
        place: Vec<u64>,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
        /// Mirror: commit once Studio has been quiet this many seconds.
        #[arg(long, default_value_t = 15)]
        quiet: u64,
        /// Mirror: push the branch to `origin` after each commit.
        #[arg(long)]
        git_push: bool,
        /// Push `refs/gate/bases` (the texts gate merges against) to the project repo's
        /// origin after each push, so pushes from other machines can merge too. Worktrees of
        /// one repo share them without this.
        #[arg(long)]
        share_bases: bool,
    },
    /// Deliver a project into Studio now (after a build): into this worktree's copy when it has
    /// one (gate copy new), else into its place.
    #[command(after_help = EXIT_CODES)]
    Push {
        /// The project file to deliver. For the shared place it must be a served project or one
        /// in the same git repo (another worktree); either way it must list the place (for a
        /// copy: the place it was made of) in `servePlaceIds`. Default: ./default.project.json,
        /// else the project this worktree's copy was made with (gate copy new --project).
        #[arg(long)]
        project: Option<PathBuf>,
        /// The place to deliver to, when the project could go to several connected places.
        /// Implies --shared.
        #[arg(long)]
        place: Option<u64>,
        /// Push into the shared (real) place even though this worktree has a copy.
        #[arg(long, conflicts_with = "copy")]
        shared: bool,
        /// Push into this copy (default: the copy registered for this worktree, if any).
        #[arg(long)]
        copy: Option<String>,
        /// Show what the push would do (ops, refusals, merges) without changing Studio.
        #[arg(long)]
        dry_run: bool,
        /// Print one JSON object on stdout instead of text.
        #[arg(long)]
        json: bool,
        /// Replace scripts gate didn't write, such as ones an earlier Rojo sync left.
        #[arg(long)]
        adopt: bool,
        /// Replace Studio edits instead of merging or refusing. Loses those edits: only with
        /// the person's yes.
        #[arg(long)]
        force: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Deliver the landing branch's tip into the shared place: build it in .gate/land-<placeId>, push it, and record it
    /// in the place (ServerStorage.GateLanded_<repoId>, cached in refs/gate/landed/<placeId>).
    /// Refused when the branch doesn't contain the last land, whichever PC made it.
    #[command(after_help = EXIT_CODES)]
    Land {
        /// The project file, as a path in this worktree; land uses the same path in the selected branch.
        /// Default: ./default.project.json, else the project this worktree's copy was made with.
        #[arg(long)]
        project: Option<PathBuf>,
        /// The place to land into (default: the one place in the project's servePlaceIds).
        #[arg(long)]
        place: Option<u64>,
        /// Branch to land. Defaults to gate.landBranch, otherwise main. A configured branch cannot be overridden.
        #[arg(long)]
        branch: Option<String>,
        /// Team projects only: confirm you are the designated integration owner and review is complete.
        #[arg(long)]
        integration_owner: bool,
        /// Build command, run in the project's folder in .gate/land-<placeId> ("" for none). Default: the
        /// project file's gate.land.build, else package.json's build script, else none.
        #[arg(long)]
        build: Option<String>,
        /// Check out, build and plan, but push nothing and leave the landed ref.
        #[arg(long)]
        dry_run: bool,
        /// Land even when main doesn't contain the last land. That reverts what the last land
        /// delivered and main lacks: only with the person's yes. Also lands units that hold
        /// meshes or images made in a copy and never uploaded (they show empty; a warning says
        /// so; gate world assets uploads them).
        #[arg(long)]
        force: bool,
        /// Land what isn't refused when some scripts were landed from history main lacks
        /// (another repo, or a land main doesn't contain), or some world units clash with live
        /// edits in the shared place. Without it such a land writes nothing. Only with the
        /// person's yes.
        #[arg(long)]
        partial: bool,
        /// First land of a place: treat what it holds now as landed, then land main.
        #[arg(long)]
        init: bool,
        /// Seconds to wait, in all, for other lands: one in this repo (same place) and one
        /// from any PC holding the place's land lease. Past it nothing is changed (exit 2).
        #[arg(long, default_value_t = 900)]
        wait: u64,
        /// Build and push even when the place's record says main's tip is already landed
        /// (without it such a land pushes nothing and exits 0, state "alreadyLanded").
        #[arg(long)]
        again: bool,
        /// After landing, set the place's ServerStorage.GateMinGate to this version: gates older
        /// than it refuse to push there. Only once everyone who pushes to the place has updated.
        #[arg(long, value_name = "VERSION")]
        min_gate: Option<String>,
        /// World units (comma-separated ids; no value: every unit) to land whole, main's file over
        /// the live unit, instead of merging per property: even though someone changed or deleted
        /// them in Studio since the last land, or even though their file didn't change. Throws
        /// those Studio edits away: only with the person's yes.
        ///
        /// Terrain only when named: `terrain:<range>` (those boxes), `terrain:slots` (the
        /// material slot table), `terrain` (all of it).
        #[arg(long, value_delimiter = ',', num_args = 0.., value_name = "UNITS")]
        replace: Option<Vec<String>>,
        /// Settle one world clash main's way: <unit>/<GateId>.<property> (`.@<attr>` for an
        /// attribute, `.Tags`, `.Name`, `.Parent`), or <unit>/<GateId> for every clash of that
        /// instance, as the refusal names them; terrain:<box> (or a range) puts main's voxels
        /// where main and the shared place changed the same voxel, the place's other paint
        /// kept. Overwrites a person's live edit: only with their yes. Repeat it or separate
        /// with commas.
        #[arg(long, value_delimiter = ',', value_name = "UNIT/GID.PROP")]
        take_ours: Vec<String>,
        /// Leave an omitted landed unit in Studio and stop managing it. Repeat per unit.
        #[arg(long, value_name = "ID", conflicts_with = "code_only")]
        preserve_unit: Vec<String>,
        /// Remove an omitted, unchanged landed unit after verification. Only with explicit consent.
        #[arg(long, value_name = "ID", conflicts_with = "code_only")]
        remove_unit: Vec<String>,
        /// Land only the code: leave every world unit and terrain box as it is (and its stamp).
        #[arg(long)]
        code_only: bool,
        /// Land this built unit although main's inputs changed since it was built, or it was
        /// never built (gate world stale lists them). Without it such a land refuses whole. Only
        /// with the person's yes. Repeat it or separate with commas.
        #[arg(long, value_delimiter = ',', value_name = "UNIT")]
        allow_stale: Vec<String>,
        /// Take over the property keys main names that gate never set in this place, on
        /// instances that already exist: a service (Lighting.ClockTime), Workspace.Terrain (the
        /// water) and instances the place template made (Lighting.Atmosphere, Lighting.Sky):
        /// main's value replaces whatever the place holds. Never scripts, models, tables, a
        /// .txt file's text or attributes (those keep --adopt). Without it a service or Terrain
        /// key is left alone and listed under skipped, and another instance's key fails if Studio
        /// holds neither main's value nor the class default. A key gate already set keeps the
        /// per-key rule. Only with the person's yes, after checking the place's value. Needs a
        /// serve from this gate. Was --take-service-values (services only); that name still works
        /// and now means all of this.
        #[arg(long, alias = "take-service-values")]
        take_values: bool,
        /// Print one JSON object on stdout instead of text.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Run the project's Jest specs in a fresh test place, in a hidden Studio the running gate
    /// serve starts and stops (replaces jest-roblox). Build first. Needs gate serve.
    #[command(after_help = TEST_EXIT_CODES)]
    Test {
        /// Spec files or folders (src/ or out/), or Jest path regexes. Default: every spec (with
        /// paths or -t the tested commit is recorded as partial: only some specs ran).
        paths: Vec<String>,
        /// Only tests whose full name matches this regex (Jest's testNamePattern).
        #[arg(short = 't', long = "test-name-pattern")]
        test_name_pattern: Option<String>,
        /// The test project (default test.project.json, else default.project.json).
        #[arg(long)]
        project: Option<PathBuf>,
        /// Seconds the tests may run (after the place is built). A test Studio that doesn't start
        /// the run ends it sooner (exit 1, notStarted).
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// When there isn't RAM for another hidden Studio, wait (up to 10 minutes) instead of
        /// failing. Test Studios don't take a copy slot (maxStudios).
        #[arg(long)]
        wait: bool,
        /// Run in your own running copy instead of a second Studio (no boot, no extra RAM; --wait
        /// has nothing to wait for). Without an id: this worktree's copy of the same project.
        /// The copy must be up, in edit mode and made with gate copy new --tests; its edit mode
        /// and file stay as they are. Give spec paths before --copy.
        #[arg(long, value_name = "ID", num_args = 0..=1)]
        copy: Option<Option<String>>,
        /// Let the test Studio be heard: start it from Studio's normal folder, not muted
        /// (Windows). Only when the person asks to hear it: without it the test Studio is muted
        /// like a copy, or doesn't start.
        #[arg(long, conflicts_with = "copy")]
        sound: bool,
        /// Start the test Studio even though gate knows Studio is signed out (it fails at once
        /// otherwise, until it sees a sign-in).
        #[arg(long, conflicts_with = "copy")]
        force: bool,
        /// Where the specs run: studio (a hidden test Studio through serve), engine (r-engine,
        /// no Studio, no serve: the inner loop; files it can't be trusted for, and every file it
        /// failed, are reported as routed; its failures with no Studio verdict count as
        /// unconfirmed), auto (engine, then the routed files in Studio when serve answers).
        #[arg(long, value_enum, default_value_t = Tier::Studio)]
        tier: Tier,
        /// r-engine workers (1-16; default: free cores and RAM, at most 4). Engine tier only.
        #[arg(long)]
        workers: Option<u32>,
        /// Real seconds one spec file may take in r-engine (default 120). Engine tier only.
        #[arg(long, value_name = "SECS")]
        file_timeout: Option<u64>,
        /// With --tier engine: run the routed files in one Studio gate test afterwards (through
        /// serve's queue). Serve down is an error then.
        #[arg(long)]
        then_studio: bool,
        /// With --tier engine|auto: exit 1 when routed files weren't run (`complete: false`)
        /// instead of 0.
        #[arg(long)]
        strict: bool,
        /// Print one JSON object on stdout instead of text.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// r-engine, the separately installed engine `gate test --tier engine` runs specs in (GPL;
    /// gate doesn't ship it).
    Engine {
        #[command(subcommand)]
        cmd: EngineCmd,
    },
    /// Write a Rojo-format sourcemap (for luau-lsp).
    Sourcemap {
        /// Default: ./default.project.json, else the project this worktree's copy was made with.
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long, short, default_value = "sourcemap.json")]
        output: PathBuf,
    },
    /// What a running `gate serve` holds: every place, its Studio, mirror and last push.
    #[command(after_help = EXIT_CODES)]
    Status {
        /// Print one JSON object on stdout instead of text.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Sign in with Roblox in the browser (OAuth), so gate can download places as you.
    /// No API key needed. Tokens go to the OS credential store.
    #[command(after_help = EXIT_CODES)]
    Login {
        /// The gate OAuth app's client id (else GATE_OAUTH_CLIENT_ID, ~/.gate/config, built in).
        #[arg(long)]
        client_id: Option<String>,
        /// Port for the sign-in redirect, http://localhost:<port>/callback. The app must have
        /// that exact URL registered.
        #[arg(long, default_value_t = gate::auth::DEFAULT_LOGIN_PORT)]
        port: u16,
        /// Print one JSON object on stdout instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Sign out: revoke the sign-in at Roblox and delete the stored tokens.
    #[command(after_help = EXIT_CODES)]
    Logout {
        #[arg(long)]
        json: bool,
    },
    /// Who gate acts as: the signed-in Roblox user and token expiry, and any API key found.
    #[command(after_help = EXIT_CODES)]
    Whoami {
        #[arg(long)]
        json: bool,
    },
    /// Is this computer ready for gate? Checks Studio, Studio's sign-in (its newest log), the Gate
    /// plugin, gate's sign-in or API key (present or not: no value is read or shown), the
    /// hidden-Studio budget and free RAM, the serve, the other plugins in Studio's Plugins
    /// folder, and auto-recovery files ended copies left. Changes nothing without --fix. Exit 1
    /// when a check failed; warnings don't fail it.
    #[command(after_help = DOCTOR_EXIT_CODES)]
    Doctor {
        /// Print one JSON object on stdout instead of text.
        #[arg(long)]
        json: bool,
        /// First move the plugins in the way (Rojo's, JestRobloxRunner) out of Studio's Plugins
        /// folder into ~/.gate/plugins-moved/<time>/ (never deleted; prints how to move each
        /// back), install the Gate plugin when it is missing or stale (never over a newer
        /// gate's), and move the auto-recovery files ended copies left in Studio's AutoSaves folder
        /// into ~/.gate/recovery-moved/<time>/ (expiry is 14 days from last modification). Then check.
        #[arg(long)]
        fix: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Places on Roblox.
    Place {
        #[command(subcommand)]
        cmd: PlaceCmd,
    },
    /// The Gate Studio plugin.
    Plugin {
        #[command(subcommand)]
        cmd: PluginCmd,
    },
    /// Local copies of a place for agents: marked .rbxl files made from its latest Team
    /// Create save, in ~/.gate/copies.
    Copy {
        #[command(subcommand)]
        cmd: CopyCmd,
    },
    /// A copy's hidden Studio, started and held by the running gate serve (it dies with serve).
    Studio {
        #[command(subcommand)]
        cmd: StudioCmd,
    },
    /// Tell gate serve a copy is in use, so it isn't stopped as idle while others wait. Prints
    /// nothing and always exits 0. `--hook` reads a Claude Code hook's input from stdin (the
    /// hook is documented in docs/agents.md; gate never installs it).
    Touch {
        /// The copy (default: found by serve from the studio id, names or this folder).
        copy: Option<String>,
        /// Studio MCP's id of the Studio.
        #[arg(long)]
        studio_id: Option<String>,
        /// Read Claude Code's hook input (JSON) from stdin.
        #[arg(long)]
        hook: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// View a model or place file (.rbxm, .rbxmx, .rbxl, .rbxlx) in gate-view, read-only: a
    /// window (returns at once unless --wait), or headless for agents (--shot, --shots, --info).
    /// --register makes double-click open models in it. Every flag goes to gate-view unchanged:
    /// `gate view --help` lists them. `--copy <path> [--copy-id <id>] [--port <n>]` instead of a
    /// file: serve reads that subtree of your copy (dotted, Workspace.Foo.Bar) into a temp .rbxm
    /// first, writing nothing to the copy; never the shared place. A warning names meshes and
    /// images made there and never uploaded (the picture shows them empty).
    #[command(disable_help_flag = true, disable_version_flag = true)]
    View {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<std::ffi::OsString>,
    },
    /// Show the project workflow, integration branch, local copies and handoff instructions. Offline.
    Workflow {
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// The roblox-gate skill for Claude Code and Codex.
    Skill {
        #[command(subcommand)]
        cmd: SkillCmd,
    },
    /// The place's world in git: units (parts, models) as world/units/<id>.rbxm and terrain
    /// boxes as world/terrain/<box>.vox + .rbxm, pulled from and pushed into your copy.
    /// `gate land` merges units and terrain boxes (per voxel) into the shared place. Live world
    /// edits there are only for places without a world folder and for hot-fixes the person says
    /// yes to, under Coord claims unless the place retired Coord (`gate world coord`).
    World {
        #[command(subcommand)]
        cmd: WorldCmd,
    },
    /// Stage asset files (images, models, audio, video) for Roblox Studio MCP's open_cloud_invoke
    /// in the one folder the person approved (~/RobloxUploads; --dir or GATE_UPLOAD_DIR move it),
    /// and print the exact call. A file whose sha256 the project's gate-uploads.json already
    /// records prints its asset id and stages nothing (Roblox assets can't be deleted). After the
    /// upload, `gate upload record <file> --asset-id <id>` writes the ledger; commit it.
    #[command(args_conflicts_with_subcommands = true, after_help = UPLOAD_EXIT_CODES)]
    Upload {
        #[command(subcommand)]
        cmd: Option<UploadCmd>,
        /// The files: ase, aseprite, bmp, fbx, flac, glb, gltf, jpeg, jpg, mov, mp3, mp4, ogg,
        /// png, rbxm, rbxmx, tga, wav, each at most 20 MB.
        files: Vec<PathBuf>,
        /// The project file whose folder holds gate-uploads.json. Default: ./default.project.json,
        /// else the project this worktree's copy was made with.
        #[arg(long)]
        project: Option<PathBuf>,
        /// Stage here instead of ~/RobloxUploads (or GATE_UPLOAD_DIR). It must be a folder Studio's
        /// MCP Permissions approve.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Image, Model, Audio or Video: needed for .ase/.aseprite, else it must match the extension.
        #[arg(long)]
        asset_type: Option<String>,
        /// Upload as this group (a group-owned experience). Default: the project's gate.assetCreator.
        #[arg(long, conflicts_with = "user")]
        group: Option<u64>,
        /// Upload as this user. Default: the project's gate.assetCreator.
        #[arg(long)]
        user: Option<u64>,
        #[arg(long)]
        json: bool,
    },
}

const UPLOAD_EXIT_CODES: &str = "\
Exit codes:
  0  ok: every file staged or already uploaded (upload), or recorded (record)
  1  error: no project file, a file that can't be read, a staging folder that can't be written,
     a ledger gate can't read or write
  2  refused: a file Roblox can't upload (its type, over 20 MB, an .ase/.aseprite without
     --asset-type), nothing staged; or record of a file whose sha256 the ledger already
     records with another asset id

`--json` prints exactly one JSON object on stdout (errors too: {\"error\", \"exitCode\"}).
Guide for AI agents: docs/agents.md";

#[derive(Subcommand)]
enum UploadCmd {
    /// Record an uploaded file in the project's gate-uploads.json: its sha256 -> the asset id
    /// Roblox gave it, type, name, date and who uploaded it. Commit the ledger after.
    #[command(after_help = UPLOAD_EXIT_CODES)]
    Record {
        /// The file uploaded (the original or the staged copy: the same bytes).
        file: PathBuf,
        #[arg(long)]
        asset_id: u64,
        /// The moderation state the upload's operation reported (e.g. Approved, Reviewing).
        #[arg(long)]
        moderation: Option<String>,
        /// Image, Model, Audio or Video: needed for .ase/.aseprite.
        #[arg(long)]
        asset_type: Option<String>,
        /// Who uploaded (default: GATE_UPLOADER, else git user.name, else this computer's name).
        #[arg(long)]
        by: Option<String>,
        /// The original file name to record (default: the file's, without a staged `<hash>-`).
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

const WORLD_EXIT_CODES: &str = "\
Exit codes:
  0  ok
  1  error: no gate serve, no copy for this worktree, the copy's Studio isn't up or never
     finished the job, a bad project or unit file
  2  refused or not applied: a unit missing in the copy, duplicate ids, a unit or terrain box
     or slot edited in the copy since its last pull or push (push without --force, merge), a
     terrain range overlapping a declared one, a pull of a slot that slots.json and the copy
     both changed, a box using a slot slots.json doesn't define, the unit id `terrain`, ops
     refused by their compare-and-swap, a push that still serializes or reads back differently
     (drift), or a merge with clashes no side was named for, no merge in progress or the unit
     not in conflict, or gate world adopt <unit>|terrain:<range> --shared with nothing to adopt
     or refused (a range half declared, a branch without the last land, a slot clash), or
     gate world pull --from shared refused (uncommitted world files, another land in this repo
     or one holding the lease past --wait, a unit no land stamped, a GateId held twice live), or a pull or adopt of a
     unit holding meshes or images made in that Studio and not uploaded, or gate world assets with a
     failed upload or swap, or no creator it can tell, or gate world stale with a built unit
     stale or never built, or gate world stamp refused (uncommitted files it reads, a unit
     file not at HEAD, a unit units.json at HEAD doesn't declare, a real build's record or one
     that doesn't read without --force, a newer gate's record; nothing written)

`--json` prints exactly one JSON object on stdout (errors too: {\"error\", \"exitCode\"}).
Guide for AI agents: docs/agents.md";

#[derive(clap::Args)]
struct WorldCommon {
    /// Project file whose "gate": {"world": "<dir>"} names the world folder. Default:
    /// ./default.project.json, else the project this worktree's copy was made with.
    #[arg(long)]
    project: Option<PathBuf>,
    /// Copy to work in (default: this worktree's one copy).
    #[arg(long)]
    copy: Option<String>,
    #[arg(long)]
    json: bool,
    #[arg(long, default_value_t = gate::DEFAULT_PORT)]
    port: u16,
}

#[derive(Subcommand)]
enum WorldCmd {
    /// Declare a unit at a path (e.g. Workspace.Map.Harbor) and, when your copy has it, give its
    /// instances ids and pull it into world/units/<id>.rbxm. `terrain:<x0_y0_z0>..<x1_y1_z1>`
    /// declares terrain boxes (128 studs, corners in box units) and pulls them.
    #[command(after_help = WORLD_EXIT_CODES)]
    Add {
        path: String,
        /// Unit id (default: from the path's last name).
        #[arg(long)]
        id: Option<String>,
        /// Declare only, with this root class, when the copy doesn't have it yet.
        #[arg(long)]
        class: Option<String>,
        /// Owned by the code: gate land merges it into the shared place per property, keeping
        /// live edits that don't clash.
        #[arg(long)]
        owned: bool,
        #[command(flatten)]
        common: WorldCommon,
    },
    /// Serialize units in your copy into the worktree (ids for new instances; bytes as Studio
    /// wrote them), and capture terrain boxes (only changed ones are written).
    #[command(after_help = WORLD_EXIT_CODES)]
    Pull {
        /// Unit ids, `terrain` (every declared box) or `terrain:<range>`; none: everything.
        units: Vec<String>,
        /// `shared`: pull the named units from the shared place (a person's live edits) into
        /// the worktree under the land lease, giving hand-added parts ids there; nothing is
        /// committed or stamped. Default: your copy.
        #[arg(long, value_name = "copy|shared")]
        from: Option<String>,
        /// With --from shared: the place to pull from (default: the project's one servePlaceId).
        #[arg(long)]
        place: Option<u64>,
        /// With --from shared: seconds to wait, in all, for other lands: one in this repo and one
        /// (from any PC) holding the land lease.
        #[arg(long, default_value_t = 900)]
        wait: u64,
        #[command(flatten)]
        common: WorldCommon,
    },
    /// Make your copy's units match the worktree's files: per-instance ops, each a
    /// compare-and-swap, whole units where ops can't; then terrain slots and boxes (pasted,
    /// read back). Copies only.
    #[command(after_help = WORLD_EXIT_CODES)]
    Push {
        /// Unit ids, `terrain` (every declared box) or `terrain:<range>`; none: everything.
        units: Vec<String>,
        /// Show the plan; change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Replace units, terrain boxes and slots edited in the copy since their last pull or push.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        common: WorldCommon,
    },
    /// Take over a unit that is already in the shared place but no land of this repo put there:
    /// marks it there (at the path world/units.json declares), gives its instances ids, writes
    /// what the place holds into world/units/<id>.rbxm, commits that on the current branch and
    /// stamps it in the place's landed record, so the next gate land merges from it. Needs a
    /// landed record (land the code first) and the land lease. `terrain:<range>` takes the
    /// terrain the place holds there into git the same way (a landed box painted live since too).
    /// Only with the person's yes, per unit or range; merge the commit into main before the next
    /// land. A unit holding meshes or images made in that Studio and never uploaded is refused
    /// (they would be empty in the file), before anything is written there.
    #[command(after_help = WORLD_EXIT_CODES)]
    Adopt {
        /// A unit id, `terrain:<range>` (undeclared boxes are declared) or `terrain` (every
        /// declared box).
        #[arg(value_name = "UNIT|terrain[:RANGE]")]
        unit: String,
        /// In the shared place (the only kind there is: in a copy, gate world add adopts).
        #[arg(long)]
        shared: bool,
        /// The place to adopt from (default: the project's one servePlaceId).
        #[arg(long)]
        place: Option<u64>,
        /// Seconds to wait, in all, for other lands: one in this repo and one (from any PC)
        /// holding the place's land lease.
        #[arg(long, default_value_t = 900)]
        wait: u64,
        #[command(flatten)]
        common: WorldCommon,
    },
    /// Upload the meshes and images made in your copy (an EditableMesh or EditableImage in a
    /// MeshContent, TextureContent, ... under the units) as Roblox assets owned by the
    /// experience's owner, swap the asset ids in (a MeshPart stays the same instance), pull the
    /// units and record the uploads in world/assets.json. The owner: --group/--user, else the
    /// project file's "gate": {"assetCreator": {"group": <id>}} (or {"user": <id>}), else the
    /// place's owner as Roblox reports it to your sign-in. Copies only. assets.json is saved
    /// after every job, so a rerun after a failure uploads only the rest. A pull refuses units
    /// that still hold such content (the land can't see an EditableMesh: Studio saves it empty).
    /// An upload can't be undone: --dry-run first lists what would be uploaded and as whom.
    #[command(after_help = WORLD_EXIT_CODES)]
    Assets {
        /// Unit ids; none: every declared unit.
        units: Vec<String>,
        /// List each mesh and image that would be uploaded, its type, and the creator (and where
        /// the creator came from). Uploads and writes nothing.
        #[arg(long)]
        dry_run: bool,
        /// Upload as this group (a group-owned experience: every member's Studio can load them).
        #[arg(long, conflicts_with = "user")]
        group: Option<u64>,
        /// Upload as this user (Studio must be signed in as them).
        #[arg(long)]
        user: Option<u64>,
        #[command(flatten)]
        common: WorldCommon,
    },
    /// Resolve a git conflict on a unit file (`git merge` left world/units/<id>.rbxm unmerged):
    /// takes base, ours and theirs from git, puts ours into your copy, applies what theirs
    /// changed per property (each a compare-and-swap), pulls Studio's bytes and git-adds the
    /// unit's files. A property both branches changed differently refuses until named. Refuses
    /// when the copy holds unpulled edits of the unit. You commit.
    #[command(after_help = WORLD_EXIT_CODES)]
    Merge {
        unit: String,
        /// Every clash keeps ours (the branch you merge into).
        #[arg(long, conflicts_with = "theirs")]
        ours: bool,
        /// Every clash takes theirs (the branch you merge in).
        #[arg(long)]
        theirs: bool,
        /// One clash's side: <GateId>.<property>=ours|theirs (<GateId>=ours|theirs for every clash
        /// of that instance), as the refusal names it under `take`. Beats --ours/--theirs.
        /// Repeatable.
        #[arg(long = "take")]
        take: Vec<String>,
        /// Plan from git only: change neither the copy nor the worktree.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        common: WorldCommon,
    },
    /// Per unit and terrain box: the worktree's file against your copy. --shared: per copy of
    /// the place, its tested commit, how far behind main and landed, base age and Studio version.
    #[command(after_help = WORLD_EXIT_CODES)]
    Status {
        /// Unit ids, `terrain` (every declared box) or `terrain:<range>`; none: everything.
        units: Vec<String>,
        /// Per copy of the project's place instead: the commit gate test last tested there, how
        /// far it is behind main and the landed commit, how old its base is (behindSecs), and
        /// its Studio version against the shared Studio's. Reads only; takes no unit ids.
        #[arg(long)]
        shared: bool,
        #[command(flatten)]
        common: WorldCommon,
    },
    /// Whether this place has retired Coord for world edits: "gate": {"coordRetired": true} in
    /// its project file (beside "world"). Retired: build world as units, terrain boxes or
    /// service values and land them; no Coord claims (Coord stays for a live hot-fix the person
    /// said yes to). Not retired: live world edits in the shared place go under Coord claims.
    /// Reads only the project file.
    #[command(after_help = WORLD_EXIT_CODES)]
    Coord {
        #[command(flatten)]
        common: WorldCommon,
    },
    /// Built units (the project's "gate": {"builds": {...}}) whose recorded inputs
    /// (units/<id>.built.json, written by gate world pull <unit> and gate world add) differ from
    /// the worktree's files, or that were never built. Each says how to fix it: rebuild with its
    /// builder in your copy, then gate world pull <unit>. Git and files only: no copy, serve or
    /// Studio. Exit 0 all fresh, 2 any stale, 1 an error.
    #[command(after_help = WORLD_EXIT_CODES)]
    Stale {
        /// Every place in the repo (each *.project.json that names a world folder), not just
        /// this project's.
        #[arg(long)]
        all_places: bool,
        #[command(flatten)]
        common: WorldCommon,
    },
    /// Record built units as current at HEAD without rebuilding them: writes
    /// units/<id>.built.json from HEAD's blobs (not the worktree's), marked "stamped": true. For
    /// adopting builds once, after the units were audited as current; it vouches for units nobody
    /// rebuilt, so it needs the person's yes. Refuses (exit 2, nothing written) when a file it
    /// reads (inputs, builders, the unit's own files, the project file, units.json,
    /// gate-inputs.json) has uncommitted changes, when a unit file isn't at HEAD, when units.json
    /// at HEAD doesn't declare the unit, over a real build's record or one that doesn't read (at
    /// HEAD or in the worktree) without --force, and over a newer gate's record even with it.
    /// --all and --all-places skip (and list) units not declared or with such a record instead.
    /// Git and files only: no copy, serve or Studio.
    #[command(after_help = WORLD_EXIT_CODES)]
    Stamp {
        /// Built units of this project to stamp.
        units: Vec<String>,
        /// Every built unit of this project (not with --all-places).
        #[arg(long)]
        all: bool,
        /// Every built unit of every place in the repo (each *.project.json at HEAD that names a
        /// world folder and declares builds).
        #[arg(long)]
        all_places: bool,
        /// Replace a real build's record (one a pull wrote), or one that doesn't read, too (never
        /// a newer gate's).
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        common: WorldCommon,
    },
    /// What changed, in words, keyed by GateId: your copy against the files, or two .rbxm files.
    #[command(after_help = WORLD_EXIT_CODES)]
    Diff {
        args: Vec<String>,
        #[command(flatten)]
        common: WorldCommon,
    },
    /// Print a unit file as text (git's textconv for world/**/*.rbxm).
    Textconv { file: PathBuf },
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Tier {
    Studio,
    Engine,
    Auto,
}

#[derive(Subcommand)]
enum EngineCmd {
    /// Download the pinned r-engine release from upstream, check its SHA-256 against the one
    /// compiled into gate, and unpack it (with its licence files) under ~/.gate/engine.
    /// Already there: nothing is downloaded (`state: "alreadyInstalled"`).
    Install {
        /// Download and unpack it again even when it is already there.
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// Which r-engine gate test --tier engine would use, and whether it is new enough.
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum SkillCmd {
    /// Write the roblox-gate skill (SKILL.md and its scripts) into ~/.claude/skills/roblox-gate.
    /// Other files in that folder are kept.
    Install {
        /// Install for Codex under $CODEX_HOME/skills or ~/.codex/skills.
        #[arg(long, conflicts_with = "path")]
        codex: bool,
        /// Skill folder to write to instead of ~/.claude/skills/roblox-gate.
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ServeCmd {
    /// Serve one more project from now on, without a restart (or, already served, re-read its
    /// servePlaceIds). Saved for the next plain `gate serve`.
    #[command(after_help = EXIT_CODES)]
    Add {
        /// The project file; its servePlaceIds name its places.
        project: PathBuf,
        /// Also bind this place to it (repeatable).
        #[arg(long)]
        place: Vec<u64>,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Stop serving a project (its places' Studios are refused from now on).
    #[command(after_help = EXIT_CODES)]
    Remove {
        project: PathBuf,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Stop the running serve and wait until it has exited. Without --handover its copy Studios
    /// die with it (as on Ctrl-C).
    #[command(after_help = EXIT_CODES)]
    Stop {
        /// For an upgrade: leave the copy Studios running for the next `gate serve`, which
        /// adopts them (they reconnect by themselves and keep their state). gate test runs end.
        #[arg(long)]
        handover: bool,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
}

#[derive(Subcommand)]
enum StudioCmd {
    /// Start copy <id>'s Studio hidden (never on your screen) and, on Windows, muted. Studio MCP
    /// lists it as gate-<id>.rbxl (the row's file, and its name once loaded).
    #[command(after_help = EXIT_CODES)]
    Up {
        id: String,
        /// Let the copy be heard: start it from Studio's normal folder, not muted (Windows). Only
        /// when the person asks to hear it: gate never starts a copy with sound by itself.
        #[arg(long)]
        sound: bool,
        /// Start it even though gate knows Studio is signed out (it fails at once otherwise, until
        /// it sees a sign-in).
        #[arg(long)]
        force: bool,
        /// When there's no free slot or not enough free memory, wait (up to --wait-secs) instead
        /// of failing, saying what it waits for (slot or memory) and the numbers. Once started,
        /// wait until Studio has signed in (Windows), so a signed-out Studio is an error here.
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value_t = 600)]
        wait_secs: u64,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Stop copy <id>'s Studio. The copy's file stays.
    #[command(after_help = EXIT_CODES)]
    Down {
        id: String,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
}

#[derive(Subcommand)]
enum CopyCmd {
    /// Make a copy: download the place's latest save (or reuse the cached one), mark it as copy
    /// <id> (ServerStorage attributes GateCopy, GateCopySourcePlace) and register it for this
    /// worktree. Uses the signed-in user (gate login), else an API key.
    #[command(after_help = EXIT_CODES)]
    New {
        /// The copy's id (lowercase letters, digits, '-'). Default: this worktree's folder name,
        /// made unique.
        #[arg(long)]
        id: Option<String>,
        /// The place to copy. Default: the project's servePlaceIds (when it lists one).
        #[arg(long)]
        place: Option<u64>,
        /// Project whose servePlaceIds names the place (default default.project.json).
        #[arg(long)]
        project: Option<PathBuf>,
        /// A saved version of the place instead of the latest save.
        #[arg(long)]
        version: Option<u64>,
        /// Cloud base only, no live snapshot from the shared Studio. Accepted now; every copy
        /// is cloud-base only until the live overlay exists.
        #[arg(long)]
        no_live: bool,
        /// Make it ready for gate test --copy: turn on ServerScriptService.LoadStringEnabled in
        /// the copy's file (Jest needs loadstring, and no script can turn it on).
        #[arg(long)]
        tests: bool,
        #[arg(long)]
        json: bool,
    },
    /// Every registered copy and its state (from the running gate serve; without one every
    /// copy is down), plus the hidden-Studio budget.
    #[command(after_help = EXIT_CODES)]
    List {
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Stop the copy's Studio (through gate serve), delete its files and unregister it.
    /// Refused while a Studio gate didn't start has it open.
    #[command(after_help = EXIT_CODES)]
    Rm {
        id: String,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Rebuild the copy from the place's newest save: download it (or reuse the cached one),
    /// rewrite the copy's file from it (marker kept) and, when its Studio runs, restart it, so
    /// the first push on connect puts this worktree's branch back. World edits made only in the
    /// copy are lost (pull them first). Refused while the copy plays, runs a multiplayer test or
    /// a push into it runs. With --paths: swap only those units or subtrees into the running
    /// copy, read live from the shared place's Studio (no download, no restart).
    #[command(after_help = EXIT_CODES)]
    Refresh {
        id: String,
        /// Unit ids or instance paths (comma-separated, e.g. shelf,Workspace.Map.Dock) to swap
        /// into the running copy from the shared place as its connected Studio holds it now.
        /// The rest of the copy is left as it is. Refused per item: a unit edited in the copy
        /// since its last pull or push (unless --force), one the shared place doesn't hold, one
        /// over the freeze budget, one holding meshes or images that aren't uploaded (made in the
        /// copy: --force replaces them); and for the whole command: a path inside or above a declared
        /// unit, overlapping items, project code, no shared Studio connected.
        #[arg(long, value_delimiter = ',')]
        paths: Vec<String>,
        /// With --paths: replace units edited in the copy too.
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
    /// Remove every stale copy (`stale: true` in gate copy list): down copies whose worktree is
    /// gone, and gate test places whose run has ended (known only while gate serve runs; serve
    /// start removes the ones a dead serve left).
    #[command(after_help = EXIT_CODES)]
    Prune {
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = gate::DEFAULT_PORT)]
        port: u16,
    },
}

#[derive(Subcommand)]
enum PlaceCmd {
    /// Download a place file (.rbxl): the latest Team Create save, or one saved version.
    /// Uses the signed-in user (gate login), else an API key (ROBLOX_API_KEY).
    #[command(after_help = EXIT_CODES)]
    Download {
        /// The place id (the number in the place's URL; not the universe id).
        place_id: u64,
        /// A saved version number instead of the latest.
        #[arg(long)]
        version: Option<u64>,
        /// File to write (default <placeId>.rbxl, or <placeId>-v<N>.rbxl).
        #[arg(long, short)]
        output: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum PluginCmd {
    /// Write the Gate plugin into Studio's local Plugins folder; Studio loads it on next start.
    ///
    /// A plugin it replaces is kept first in ~/.gate/plugin-backup/Gate-<UTC time>.lua (the
    /// 5 most recently modified), and it prints the command that puts it back.
    Install {
        /// Plugins folder to write to instead of Studio's.
        #[arg(long)]
        path: Option<PathBuf>,
    },
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("gate: {msg}");
    std::process::exit(1)
}

/// Ends a command: in JSON mode one object on stdout, else the message on stderr.
fn finish_err(json_mode: bool, code: i32, msg: impl std::fmt::Display) -> ! {
    release_held_lease();
    if json_mode {
        let mut v = json!({"error": msg.to_string(), "exitCode": code});
        if IN_LAND.load(std::sync::atomic::Ordering::Relaxed) {
            // every `gate land --json` answer carries `state` (agents.md)
            v["state"] = json!(land_state(None, code));
        }
        println!("{v}");
    } else {
        eprintln!("gate: {msg}");
    }
    std::process::exit(code)
}

fn no_serve(port: u16, e: impl std::fmt::Display) -> String {
    format!(
        "no gate serve on 127.0.0.1:{port} ({e}). Start one in the project folder: gate serve --project default.project.json (one serve per computer; give --project once per place)"
    )
}

/// The project a command works on: `--project`, else `./default.project.json`, else the project
/// the copy registered for this worktree was made with (`gate copy new --project`, kept in
/// `copies.json`), when it is inside this worktree. Ends the command with an error that says
/// what to do when there is none.
fn project_or_default(given: Option<PathBuf>, json_mode: bool) -> PathBuf {
    if let Some(p) = given {
        return p;
    }
    let default = PathBuf::from("default.project.json");
    if default.exists() {
        return default;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|e| finish_err(json_mode, 1, format!("can't read the current folder: {e}")));
    match copy_project(&cwd) {
        Ok(p) => p,
        Err(why) => finish_err(json_mode, 1, why),
    }
}

/// The project of the copy registered for the git worktree holding `cwd` (see
/// `project_or_default`), or why there is none, as an error that says what to do.
fn copy_project(cwd: &Path) -> Result<PathBuf, String> {
    let none = format!("there's no default.project.json in {}", cwd.display());
    let pass = "pass --project <file> (the project file this worktree builds), or run gate in the folder that holds default.project.json";
    let (Some(top), _) = gate::copies::worktree_of(cwd) else { return Err(format!("{none}, and it isn't in a git worktree with a copy: {pass}")) };
    let reg = gate::copies::Copies::open().and_then(|c| c.load()).map_err(|e| format!("{none}, and the copy registry can't be read ({e}): {pass}"))?;
    let mine: Vec<&gate::copies::CopyEntry> = reg.copies.iter().filter(|c| c.worktree.as_deref().is_some_and(|w| same_dir(w, &top))).collect();
    let inside = |p: &Path| {
        let p = gate::server::canonical(p).unwrap_or_else(|_| p.to_path_buf());
        let t = gate::server::canonical(&top).unwrap_or_else(|_| top.clone());
        let low = |x: &Path| x.to_string_lossy().replace('/', "\\").to_lowercase();
        low(&p).starts_with(&format!("{}\\", low(&t).trim_end_matches('\\')))
    };
    let mut found: Vec<PathBuf> = mine.iter().filter_map(|c| c.project.clone()).filter(|p| p.is_file() && inside(p)).collect();
    found.sort();
    found.dedup();
    match (mine.as_slice(), found.as_slice()) {
        ([], _) => Err(format!("{none}, and no copy is registered for this worktree ({}): {pass}", top.display())),
        (_, [one]) => Ok(one.clone()),
        (_, []) => Err(format!(
            "{none}, and copy {} was made without a project file in this worktree that still exists: {pass}",
            mine.iter().map(|c| c.id.as_str()).collect::<Vec<_>>().join(", ")
        )),
        (_, many) => Err(format!(
            "{none}, and this worktree's copies were made with different projects ({}): {pass}",
            many.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Whether the command line asks for `--json` (read before clap, so even a usage error or a
/// crash prints the one JSON object).
fn json_requested() -> bool {
    std::env::args().skip(1).take_while(|a| a != "--").any(|a| a == "--json")
}

fn main() {
    // A hidden Mac Studio's holder (`gate __hold`, started only by gate serve): before anything
    // else prints or starts a thread. What it needs comes over stdin.
    #[cfg(target_os = "macos")]
    if std::env::args_os().nth(1).is_some_and(|a| a == "__hold") {
        std::process::exit(gate_mac::hold::run(env!("CARGO_PKG_VERSION")));
    }
    // Who opens place files (`gate __handlers <probes>`, run only by gate): asked in a new process,
    // because one that has asked before can go on getting its old answer.
    #[cfg(target_os = "macos")]
    if std::env::args_os().nth(1).is_some_and(|a| a == "__handlers") {
        let probes = std::path::PathBuf::from(std::env::args_os().nth(2).unwrap_or_default());
        match gate_mac::app_copy::handlers_here(&probes).and_then(|h| serde_json::to_string(&h).map_err(|e| e.to_string())) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    // the subcommand only: never flag values (a key or a secret)
    gate::trace::mark(|| format!("cli start {}", std::env::args().skip(1).take_while(|a| !a.starts_with('-')).take(3).collect::<Vec<_>>().join(" ")));
    let json_mode = json_requested();
    if json_mode {
        // A crash still prints one JSON object on stdout (stderr gets Rust's message too).
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            default_hook(info);
            let what = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
            let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
            let mut v = json!({"error": format!("gate crashed{at}: {what}. Run the command again; if it repeats, report it with this message"), "exitCode": 101});
            if IN_LAND.load(std::sync::atomic::Ordering::Relaxed) {
                v["state"] = json!("failed");
            }
            println!("{v}");
        }));
    }
    // tests (debug builds only) reach the crash path on purpose
    if cfg!(debug_assertions) && std::env::var_os("GATE_TEST_PANIC").is_some() {
        panic!("GATE_TEST_PANIC is set");
    }
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        // gate touch never fails, not even on flags it doesn't know (a hook from a newer gate)
        Err(e) if std::env::args().nth(1).as_deref() == Some("touch") && !matches!(e.kind(), clap::error::ErrorKind::DisplayHelp) => std::process::exit(0),
        Err(e) if json_mode && !matches!(e.kind(), clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion) => {
            let msg = e.to_string();
            let first = msg.lines().next().unwrap_or("").trim_start_matches("error: ").to_string();
            println!("{}", json!({"error": format!("{first} (gate <command> -h lists the flags)"), "exitCode": 2}));
            std::process::exit(2)
        }
        Err(e) => e.exit(),
    };
    #[cfg(target_os = "macos")]
    if matches!(cli.cmd, Cmd::Copy { .. } | Cmd::Studio { .. } | Cmd::Test { .. }) {
        sweep_dead_studios();
    }
    match cli.cmd {
        Cmd::Touch { copy, studio_id, hook, port } => {
            gate::touch::run(copy.as_deref(), studio_id.as_deref(), hook, port);
            std::process::exit(0)
        }
        Cmd::Serve { cmd: Some(ServeCmd::Add { project, place, json, port }), .. } => serve_add(&project, &place, json, port),
        Cmd::Serve { cmd: Some(ServeCmd::Remove { project, json, port }), .. } => serve_remove(&project, json, port),
        Cmd::Serve { cmd: Some(ServeCmd::Stop { handover, json, port }), .. } => serve_stop(handover, json, port),
        Cmd::Serve { cmd: None, project, mirror, place, port, quiet, git_push, share_bases } => {
            let mut projects = project;
            // `./default.project.json` without --project: served, but saved only if the saved
            // state already lists it (a serve started in a worktree mustn't stick to it).
            let mut implicit = false;
            if projects.is_empty() {
                let d = PathBuf::from("default.project.json");
                if d.exists() {
                    projects.push(d);
                    implicit = true;
                }
            }
            if projects.len() > 1 && !place.is_empty() {
                fail("--place applies only when one --project is given; with several, put \"servePlaceIds\": [<placeId>] in each project");
            }
            let mut served: Vec<Served> = vec![];
            let mut pins: Vec<(PathBuf, Vec<u64>)> = vec![];
            for p in &projects {
                let own_pins = if projects.len() == 1 { place.clone() } else { vec![] };
                let s = gate::server::served_project(p, &own_pins).unwrap_or_else(|e| fail(e));
                if let Some(e) = gate::server::place_clash(&served, &s) {
                    fail(e);
                }
                if !own_pins.is_empty() {
                    pins.push((s.project.clone(), own_pins));
                }
                served.push(s);
            }
            // What the last serve on this port served (gate serve add/remove keep it), after the
            // command line's: a saved project that's gone, broken or clashes is skipped.
            let state_file = gate::auth::gate_dir().map(|h| gate::server::serve_state_file(&h, port));
            let saved = state_file.as_deref().map(gate::server::load_serve_state).unwrap_or_default();
            let mut restored: Vec<String> = vec![];
            let mut unloaded: Vec<gate::server::SavedProject> = vec![];
            for sp in &saved.projects {
                if let Some(i) = served.iter().position(|s| gate::server::same_file(&s.project, &sp.project)) {
                    // Served from the command line already: keep its saved --place pins unless
                    // the command line gave it its own.
                    let pinned = pins.iter().any(|(p, _)| gate::server::same_file(p, &served[i].project));
                    if !pinned && !sp.places.is_empty() {
                        let mut s = served[i].clone();
                        s.places.extend(sp.places.iter().copied());
                        s.places.sort_unstable();
                        s.places.dedup();
                        let others: Vec<Served> = served.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, o)| o.clone()).collect();
                        match gate::server::place_clash(&others, &s) {
                            Some(e) => restored.push(format!("  saved --place pins {:?} of {} skipped: {e}", sp.places, s.project.display())),
                            None => {
                                pins.push((s.project.clone(), sp.places.clone()));
                                served[i] = s;
                            }
                        }
                    }
                    continue;
                }
                match gate::server::served_project(&sp.project, &sp.places) {
                    Ok(s) => match gate::server::place_clash(&served, &s) {
                        Some(e) => {
                            restored.push(format!("  saved project {} skipped (kept for the next serve; gate serve remove forgets it): {e}", sp.project.display()));
                            unloaded.push(sp.clone());
                        }
                        None => {
                            restored.push(format!("  saved project {} restored", s.project.display()));
                            if !sp.places.is_empty() {
                                pins.push((s.project.clone(), sp.places.clone()));
                            }
                            served.push(s);
                        }
                    },
                    Err(e) => {
                        restored.push(format!("  saved project {} skipped (kept for the next serve; gate serve remove forgets it): {e}", sp.project.display()));
                        unloaded.push(sp.clone());
                    }
                }
            }
            // A saved mirror that's gone is a warning, never a failed start (--mirror still fails).
            let mirror = match (mirror, &saved.mirror) {
                (Some(m), _) => Some(m),
                (None, Some(m)) if Mirror::new(m.clone()).ensure_repo().is_ok() => {
                    restored.push(format!("  saved mirror {} restored (--git-push, --share-bases and --quiet aren't saved: pass them again)", m.display()));
                    Some(m.clone())
                }
                (None, Some(m)) => {
                    restored.push(format!("  saved mirror {} skipped: it isn't a repo gate can use. Pass --mirror to set one", m.display()));
                    None
                }
                (None, None) => None,
            };
            if served.is_empty() && mirror.is_none() {
                fail("nothing to serve: give --project <file> (or run where default.project.json is) and/or --mirror <repo>");
            }
            let mirror = mirror.map(Mirror::new);
            if let Some(m) = &mirror {
                if let Err(e) = m.ensure_repo() {
                    fail(e);
                }
            }
            // Loopback only: nothing outside this computer can reach it, and no firewall prompt.
            let server = tiny_http::Server::http(("127.0.0.1", port)).unwrap_or_else(|e| {
                fail(format!(
                    "can't listen on 127.0.0.1:{port}: {e}. Is another gate serve running? One serve handles every place: add a project to it with gate serve add <project.json> (no restart), or pass --port"
                ))
            });
            println!("gate {} on 127.0.0.1:{port}", env!("CARGO_PKG_VERSION"));
            let (studios, _copies_owner) = start_studios(port);
            for line in &restored {
                println!("{line}");
            }
            for s in &served {
                println!("  project {} -> places {:?}", s.project.display(), s.places);
                if gate::deliver::Objects::for_project(&s.project, false).repo.is_none() {
                    println!("    note: not in a git repo, so merge bases stay in .gate/objects on this computer only, and only this project file can be pushed");
                }
            }
            if served.is_empty() && !place.is_empty() {
                println!("  places {place:?}");
            }
            if let Some(m) = &mirror {
                println!("  mirror {} (branch studio/<placeId> per place)", m.dir.display());
            }
            let mut g = Gate::new(mirror, served, if projects.is_empty() { place } else { vec![] }, Duration::from_secs(quiet), git_push);
            g.share_bases = share_bases;
            g.pins = pins.into_iter().collect();
            g.unloaded = unloaded;
            if implicit {
                g.transient = g.projects.iter().map(|s| s.project.clone()).filter(|p| !saved.projects.iter().any(|sp| gate::server::same_file(&sp.project, p))).collect();
            }
            if !saved.projects.is_empty() {
                g.places_named();
            }
            match studios {
                Ok(st) => {
                    g.studios = Some(st);
                    // The PC's serve (it owns the copies) saves its projects for the next one.
                    g.state_file = state_file;
                    if let Err(e) = g.save_state() {
                        eprintln!("gate: couldn't save the served projects for the next serve: {e}");
                    }
                }
                Err(why) => g.copies_elsewhere = Some(why),
            }
            let gate = Arc::new(Mutex::new(g));
            serve(server, gate, Arc::new(AtomicBool::new(false)));
        }
        Cmd::Push { project, place, shared, copy, dry_run, json, adopt, force, port } => {
            let project = project_or_default(project, json);
            let to = PushTo { place, shared, copy };
            push(port, &project, &to, dry_run, json, adopt, force)
        }
        Cmd::Land { project, place, branch, integration_owner, build, dry_run, force, partial, init, wait, again, min_gate, replace, take_ours, preserve_unit, remove_unit, code_only, allow_stale, take_values, json, port } => {
            let project = project_or_default(project, json);
            IN_LAND.store(true, std::sync::atomic::Ordering::Relaxed);
            let policy = gate::project::DeliveryPolicy::read(&project).unwrap_or_else(|e| finish_err(json, 1, e));
            let branch = branch.or(policy.land_branch.clone()).unwrap_or_else(|| "main".into());
            policy.check_land(&branch, integration_owner).unwrap_or_else(|e| finish_err(json, 2, e));
            land(&LandArgs { project, place, branch, integration_owner, build, dry_run, force, partial, init, wait: Duration::from_secs(wait), again, min_gate, replace, take_ours, preserve_unit, remove_unit, code_only, allow_stale, take_values, json, port })
        }
        Cmd::Test { paths, test_name_pattern, project, timeout, wait, copy, sound, force, tier, workers, file_timeout, then_studio, strict, json, port } => {
            let timeout = Duration::from_secs(timeout.max(1));
            if tier == Tier::Studio {
                if workers.is_some() || file_timeout.is_some() || then_studio || strict {
                    finish_err(json, 1, "--workers, --file-timeout, --then-studio and --strict are for --tier engine (or auto); plain gate test runs in Studio");
                }
                run_tests(&paths, test_name_pattern, project, timeout, wait, copy, (sound, force), json, port, None)
            } else {
                if then_studio && tier == Tier::Auto {
                    finish_err(json, 1, "--tier auto already runs the routed files in Studio when serve answers: drop --then-studio, or use --tier engine --then-studio");
                }
                if copy.is_some() && !then_studio && tier == Tier::Engine {
                    finish_err(json, 1, "--copy has nothing to do with --tier engine alone (r-engine runs no Studio): add --then-studio to run the routed files in your copy, or drop --copy");
                }
                let follow = match (tier, then_studio) {
                    (Tier::Auto, _) => Follow::IfServe,
                    (_, true) => Follow::Required,
                    _ => Follow::No,
                };
                let opts = EngineOpts { workers, file_timeout, follow, strict, timeout, wait, copy, sound, force };
                run_engine_tests(&paths, test_name_pattern, project, opts, json, port)
            }
        }
        Cmd::Engine { cmd: EngineCmd::Install { force, json } } => engine_install(force, json),
        Cmd::Engine { cmd: EngineCmd::Status { json } } => engine_status(json),
        Cmd::Sourcemap { project, output } => {
            let project = project_or_default(project, false);
            let d = gate::project::load(&project).unwrap_or_else(|e| fail(e));
            let services = gate::project::services(&project).unwrap_or_else(|e| fail(e));
            let map = gate::project::sourcemap(&d, &services);
            std::fs::write(&output, map.to_string()).unwrap_or_else(|e| fail(format!("write {}: {e}", output.display())));
            println!("wrote {} ({} instances)", output.display(), d.insts.len());
        }
        Cmd::Status { json, port } => match http(port, "GET", "/gate/status", None) {
            Ok((200, body)) => {
                if json {
                    println!("{body}");
                } else {
                    print!("{}", status_text(port, &body));
                }
            }
            Ok((code, body)) => finish_err(json, 1, format!("gate serve answered {code}: {body}")),
            Err(e) => finish_err(json, 1, no_serve(port, e)),
        },
        Cmd::Login { client_id, port, json } => login(client_id, port, json),
        Cmd::Logout { json } => logout(json),
        Cmd::Whoami { json } => whoami(json),
        Cmd::Doctor { json, port, fix } => {
            let home = gate_home(json);
            let plugins = gate::doctor::doctor_plugins_dir(gate::plugins_dir());
            let autosaves = gate::doctor::AutoSaves::here(&home);
            let (code, out) = gate::doctor::run(&plugins, &autosaves, &home, gate::auth::now(), fix, json, || gate::doctor::gather(&home, port));
            print!("{out}");
            std::process::exit(code);
        }
        Cmd::Place { cmd: PlaceCmd::Download { place_id, version, output, json } } => place_download(place_id, version, output, json),
        Cmd::Copy { cmd: CopyCmd::New { id, place, project, version, no_live: _, tests, json } } => copy_new(id, place, project, version, tests, json),
        Cmd::Copy { cmd: CopyCmd::List { json, port } } => copy_list(json, port),
        Cmd::Copy { cmd: CopyCmd::Rm { id, json, port } } => copy_rm(&id, json, port),
        Cmd::Copy { cmd: CopyCmd::Prune { json, port } } => copy_prune(json, port),
        Cmd::Copy { cmd: CopyCmd::Refresh { id, paths, force, json, port } } => copy_refresh(&id, &paths, force, json, port),
        Cmd::Studio { cmd: StudioCmd::Up { id, sound, force, wait, wait_secs, json, port } } => studio_up(&id, sound, force, wait, Duration::from_secs(wait_secs), json, port),
        Cmd::Studio { cmd: StudioCmd::Down { id, json, port } } => studio_down(&id, json, port),
        Cmd::View { args } => std::process::exit(gate::view::run(args)),
        Cmd::Workflow { project, json } => workflow(&project_or_default(project, json), json),
        Cmd::Skill { cmd: SkillCmd::Install { path, codex, json } } => {
            let path = if codex {
                let base = std::env::var_os("CODEX_HOME").filter(|p| !p.is_empty()).map(PathBuf::from)
                    .or_else(|| home_dir().map(|p| p.join(".codex")))
                    .unwrap_or_else(|| finish_err(json, 1, "set CODEX_HOME or use --path <skill folder>"));
                Some(base.join("skills").join(gate::SKILL_NAME))
            } else {
                path
            };
            skill_install(path, json)
        }
        Cmd::World { cmd } => world(cmd),
        Cmd::Upload { cmd: Some(UploadCmd::Record { file, asset_id, moderation, asset_type, by, name, project, json }), .. } => upload_record(file, asset_id, moderation, asset_type, by, name, project, json),
        Cmd::Upload { cmd: None, files, project, dir, asset_type, group, user, json } => upload(files, project, dir, asset_type, group, user, json),
        Cmd::Plugin { cmd: PluginCmd::Install { path } } => {
            let dir = path.map(Ok).unwrap_or_else(gate::plugins_dir).unwrap_or_else(|e| fail(e));
            let backups = gate::auth::gate_dir().map(|h| h.join(gate::PLUGIN_BACKUP_DIR));
            let i = gate::install_plugin(&dir, backups.as_deref(), gate::auth::now()).unwrap_or_else(|e| fail(e));
            match i.what {
                gate::Installed::AlreadyCurrent => println!("{} is already this version of the Gate plugin", i.file.display()),
                gate::Installed::New => println!(
                    "installed the Gate plugin at {}. Studio loads it on its next start (restart Studio if it's open); it then connects to gate serve by itself",
                    i.file.display()
                ),
                gate::Installed::Updated => println!(
                    "updated the Gate plugin at {}. Studio loads it on its next start (restart Studio if it's open)",
                    i.file.display()
                ),
            }
            if let Some(b) = &i.backup {
                println!(
                    "kept the old plugin at {} (gate keeps the newest {} there). To put it back: {}, then restart Studio",
                    b.display(),
                    gate::PLUGIN_BACKUPS_KEPT,
                    gate::plugin_restore_command(b, &i.file)
                );
            }
        }
    }
}

fn world(cmd: WorldCmd) {
    use gate::world::cli;
    let ctx = |c: &WorldCommon| cli::Ctx {
        port: c.port,
        project: project_or_default(c.project.clone(), c.json),
        copy: c.copy.clone(),
        cwd: std::env::current_dir().unwrap_or_default(),
    };
    let (out, json_mode) = match &cmd {
        WorldCmd::Textconv { file } => match cli::textconv(file) {
            Ok(t) => {
                print!("{t}");
                return;
            }
            Err(e) => fail(e),
        },
        WorldCmd::Add { path, id, class, owned, common } => (cli::add(&ctx(common), path, id.as_deref(), class.as_deref(), *owned), common.json),
        WorldCmd::Pull { units, from, place, wait, common } => match from.as_deref() {
            None | Some("copy") => {
                if place.is_some() {
                    finish_err(common.json, 1, "--place goes with --from shared (a copy pull reads your worktree's copy)");
                }
                (cli::pull(&ctx(common), units), common.json)
            }
            Some("shared") => world_pull_shared(&ctx(common), units, *place, Duration::from_secs(*wait), common.json),
            Some(f) => finish_err(common.json, 1, format!("--from takes \"copy\" or \"shared\" (got {f:?})")),
        },
        WorldCmd::Push { units, dry_run, force, common } => (cli::push(&ctx(common), units, *dry_run, *force), common.json),
        WorldCmd::Assets { units, dry_run, group, user, common } => {
            let creator = group.map(gate::world::assets::Creator::Group).or(user.map(gate::world::assets::Creator::User));
            let lookup = |place: u64| -> Result<gate::world::assets::Creator, String> {
                let (ep, cred) = try_credential()?;
                gate::place::owner(&ep, &cred, place)
            };
            (cli::assets(&ctx(common), units, creator, *dry_run, &lookup), common.json)
        }
        WorldCmd::Adopt { unit, shared, place, wait, common } => {
            if !*shared {
                finish_err(common.json, 1, "gate world adopt takes --shared (it adopts a unit in the shared place); in your copy, gate world add <path> adopts what is there");
            }
            let (ctx, wait) = (ctx(common), Duration::from_secs(*wait));
            match gate::world::terrain::selector(unit).filter(|_| !gate::world::cli::declares(&ctx.project, unit)) {
                Some(Err(e)) => finish_err(common.json, 1, e),
                Some(Ok(range)) => world_adopt_terrain(&ctx, range, *place, wait, common.json),
                None => world_adopt_shared(&ctx, unit, *place, wait, common.json),
            }
        }
        WorldCmd::Merge { unit, ours, theirs, take, dry_run, common } => {
            use gate::world::gitmerge::{merge, Side};
            let all = if *ours {
                Some(Side::Ours)
            } else if *theirs {
                Some(Side::Theirs)
            } else {
                None
            };
            (merge(&ctx(common), unit, all, take, *dry_run), common.json)
        }
        WorldCmd::Status { units, shared: true, common } => {
            if !units.is_empty() {
                finish_err(common.json, 1, "gate world status --shared lists your copies of the place and takes no unit ids; run gate world status <unit> for a unit in your copy");
            }
            (gate::world::copies_status::status_shared(&ctx(common)), common.json)
        }
        WorldCmd::Status { units, shared: false, common } => (cli::status(&ctx(common), units), common.json),
        WorldCmd::Diff { args, common } => (cli::diff(&ctx(common), args), common.json),
        WorldCmd::Coord { common } => (cli::coord(&ctx(common)), common.json),
        WorldCmd::Stale { all_places, common } => {
            // every place in the repo needs no project here (a repo's top often has none)
            let ctx = if *all_places && common.project.is_none() && !Path::new("default.project.json").exists() {
                cli::Ctx { port: common.port, project: PathBuf::from("default.project.json"), copy: None, cwd: std::env::current_dir().unwrap_or_default() }
            } else {
                ctx(common)
            };
            (cli::stale(&ctx, *all_places), common.json)
        }
        WorldCmd::Stamp { units, all, all_places, force, common } => {
            let ctx = if *all_places && common.project.is_none() && !Path::new("default.project.json").exists() {
                cli::Ctx { port: common.port, project: PathBuf::from("default.project.json"), copy: None, cwd: std::env::current_dir().unwrap_or_default() }
            } else {
                ctx(common)
            };
            (cli::stamp(&ctx, units, *all, *all_places, *force), common.json)
        }
    };
    // the copy is free for gate test --copy again (its jobs kept it between them)
    cli::release_holds();
    // a job refused because the copy plays: refused, nothing applied (exit 2)
    let mut out = out;
    if out.code == 1 && cli::play_refused() {
        out.code = 2;
        if out.v.get("exitCode").is_some() {
            out.v["exitCode"] = json!(2);
        }
    }
    if json_mode {
        println!("{}", out.v);
    } else if out.code == 0 {
        print!("{}", out.text);
    } else {
        eprint!("{}", out.text);
        if !out.text.ends_with('\n') {
            eprintln!();
        }
    }
    std::process::exit(out.code);
}

/// What an adopt from the shared place holds: the repo's land lock, the place's land lease and
/// the landed record as read.
struct SharedAdopt {
    repo: gate::land::Repo,
    _lock: gate::land::LandLock,
    /// The project file, relative to the repo's top.
    rel: String,
    /// The commit the worktree is on.
    head: String,
    place: u64,
    landed_name: String,
    lease_name: String,
    land_id: String,
    raw: Option<String>,
    rec: Value,
    min_gate: Option<String>,
}

impl SharedAdopt {
    /// Takes the repo's land lock and the place's land lease (waiting up to `wait` in all for
    /// other lands) and reads the record; ends the command when there is none to stamp in. `verb`
    /// names the command in refusals ("adopt", "pull").
    fn start(ctx: &gate::world::cli::Ctx, place: Option<u64>, wait: Duration, jm: bool, verb: &str) -> SharedAdopt {
        use gate::record;
        let started = Instant::now();
        let project = gate::server::canonical(&ctx.project).unwrap_or_else(|e| finish_err(jm, 1, format!("project file {}: {e}. Run in the project folder or pass --project <file>", ctx.project.display())));
        let repo = gate::land::Repo::find(project.parent().unwrap_or(Path::new("."))).unwrap_or_else(|e| finish_err(jm, 1, e));
        let rel = gate::land::project_rel(&repo.here, &project).unwrap_or_else(|e| finish_err(jm, 1, e));
        let _lock = repo
            .lock(wait, &|| eprintln!("waiting: another gate land in this repo is running (up to {} s, --wait)", wait.as_secs()))
            .unwrap_or_else(|e| finish_err(jm, e.code(), e.text()));
        let tip = gate::land::git(&repo.here, &["rev-parse", "HEAD"]).map(|t| t.trim().to_string()).unwrap_or_else(|e| finish_err(jm, 1, e));
        let place = match place {
            Some(p) => p,
            None => match repo.serve_place_ids_at(&tip, &rel).unwrap_or_else(|e| finish_err(jm, 1, e)).as_slice() {
                [one] => *one,
                [] => finish_err(jm, 1, "the project lists no servePlaceIds; pass --place <id>"),
                ids => finish_err(jm, 1, format!("the project lists several places {ids:?}; pass --place <id>")),
            },
        };
        let (repo_id, _) = record::repo_id(&repo, &tip, &rel).unwrap_or_else(|e| finish_err(jm, 1, e));
        let landed_name = record::landed_attr(&repo_id);
        let lease_name = record::lease_attr(&repo_id);
        let land_id = record::new_land_id();
        let ops = json!([
            {"op": "landRead", "names": [&landed_name, record::MIN_GATE_ATTR]},
            {"op": "landLease", "name": &lease_name, "holder": record::machine(), "landId": &land_id, "ttl": record::LEASE_SECS},
        ]);
        let mut said = false;
        let res = loop {
            let res = record_job(ctx.port, place, &ops).unwrap_or_else(|e| finish_err(jm, 1, e));
            if res[1]["ok"] == true {
                break res;
            }
            let who = lease_words(res[1]["value"].as_str());
            if res[1]["reason"] != "held" {
                finish_err(jm, 2, format!("Studio wouldn't take the land lease {lease_name}: {}", res[1]["reason"].as_str().unwrap_or("?")));
            }
            if !said {
                eprintln!("waiting: a land into place {place} holds the lease: {who}");
                said = true;
            }
            if started.elapsed() > wait {
                finish_err(jm, 2, format!("a land into place {place} holds the lease {lease_name}: {who}. Run the {verb} again once it is done (--wait <seconds> waits longer)"));
            }
            std::thread::sleep(Duration::from_secs(1));
        };
        *HELD_LEASE.lock().unwrap() = Some((ctx.port, place, lease_name.clone(), land_id.clone()));
        let raw = res[0]["values"][&landed_name].as_str().map(String::from);
        let min_gate = res[0]["values"][record::MIN_GATE_ATTR].as_str().map(String::from);
        if let Some(why) = record::min_gate_refusal(min_gate.as_deref(), env!("CARGO_PKG_VERSION")) {
            finish_err(jm, 1, why);
        }
        let Some(rec) = raw.as_deref().and_then(|t| serde_json::from_str::<Value>(t).ok()).filter(Value::is_object) else {
            let why = if verb == "adopt" {
                format!("place {place} has no landed record of this repo ({landed_name}) to stamp the adopt in: land the code first (gate land --init --code-only), then adopt")
            } else {
                format!("place {place} has no landed record of this repo ({landed_name}), so no unit of it was landed there to {verb}: a unit no land put there is taken over with gate world adopt <unit> --shared (with the person's yes)")
            };
            finish_err(jm, 2, why);
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        SharedAdopt { repo, _lock, rel, head: tip, place, landed_name, lease_name, land_id, raw, rec, min_gate }
    }

    /// Keeps the lease ours for another while.
    fn renew(&self, port: u16) -> Result<(), String> {
        let op = json!([{"op": "landLease", "name": self.lease_name, "holder": gate::record::machine(), "landId": self.land_id, "ttl": gate::record::LEASE_SECS}]);
        let res = record_job(port, self.place, &op).map_err(|e| format!("couldn't renew the land lease: {e}"))?;
        if res[0]["ok"] != true {
            HELD_LEASE.lock().unwrap().take();
            return Err(format!("the land lease ran out and a land took it ({}); adopt again once it is done", lease_words(res[0]["value"].as_str())));
        }
        Ok(())
    }

    /// Writes `rec` over the record as read and gives the lease back. `what` was committed as
    /// `sha`.
    fn record(&self, port: u16, rec: &Value, what: &str, sha: &str, jm: bool) {
        let ops = json!([
            {"op": "landRecord", "name": self.landed_name, "expect": self.raw, "value": rec, "lease": self.lease_name, "landId": self.land_id},
            {"op": "landRelease", "name": self.lease_name, "landId": self.land_id},
        ]);
        let res = record_job(port, self.place, &ops).unwrap_or_else(|e| finish_err(jm, 1, format!("adopted {what} and committed it ({}), but couldn't stamp it in the place's record: {e}. Adopt again", short(sha))));
        if res[0]["ok"] != true {
            finish_err(jm, 1, format!("adopted {what} and committed it ({}), but the place's record changed meanwhile ({}); adopt again", short(sha), res[0]["reason"].as_str().unwrap_or("?")));
        }
        if res[1]["ok"] == true {
            HELD_LEASE.lock().unwrap().take();
        }
    }
}

/// `gate world adopt terrain:<range> --shared`: the shared place's terrain boxes into git, as
/// the base of the next land (`gate::world::terrain_adopt`).
fn world_adopt_terrain(ctx: &gate::world::cli::Ctx, range: Option<gate::world::terrain::Range>, place: Option<u64>, wait: Duration, jm: bool) -> (gate::world::cli::Out, bool) {
    use gate::world::cli::Out;
    use gate::world::terrain_adopt;
    let a = SharedAdopt::start(ctx, place, wait, jm, "adopt");
    let world = gate::world::files::World::find(&ctx.project).unwrap_or_else(|e| finish_err(jm, 1, e));
    let name = range.map_or("terrain".to_string(), |r| format!("terrain:{}", r.text()));
    let renew = || a.renew(ctx.port);
    let actx = terrain_adopt::Ctx { port: ctx.port, place: a.place, repo: &a.repo, world: &world, head: &a.head, lease: json!({"name": a.lease_name, "landId": a.land_id}), renew: &renew };
    let attributes = a.repo.here.join(".gitattributes");
    let top = |args: &[&str]| gate::land::git(&a.repo.here, args);
    let clean = top(&["status", "--porcelain", "--", ".gitattributes"]).is_ok_and(|s| s.trim().is_empty());
    let got = terrain_adopt::capture(&actx, range, &terrain_land::stamps_of(Some(&a.rec))).unwrap_or_else(|(code, e)| finish_err(jm, code, e));
    let mut warnings = got.warnings.clone();
    if got.boxes.is_empty() {
        release_held_lease();
        let why = format!("nothing to adopt: {name} holds in place {} what git has or a land brings (under terrain.boxes)", a.place);
        let text = format!("{}{why}\n", gate::world::terrain_cli::text(&got.v));
        return (Out { code: 2, v: json!({"placeId": a.place, "terrain": got.v, "error": why, "warnings": warnings, "exitCode": 2}), text }, jm);
    }
    // commit what the place holds: the world folder, and .gitattributes if gate just changed it
    let dir = world.dir.to_string_lossy().to_string();
    let git = |args: &[&str]| top(args).unwrap_or_else(|e| finish_err(jm, 1, format!("wrote {name} into {dir}, but git failed: {e}. Take the files back with git, or commit the world folder yourself; nothing is stamped, so adopt again after")));
    let mut paths = vec![dir.as_str()];
    if clean && attributes.is_file() {
        paths.push(".gitattributes");
    }
    let with = |args: &[&'static str], paths: &[&str]| git(&args.iter().copied().chain(["--"]).chain(paths.iter().copied()).collect::<Vec<_>>());
    with(&["add", "-A"], &paths);
    if !with(&["status", "--porcelain"], &paths).trim().is_empty() {
        let msg = format!("world: adopt {name} from place {}", a.place);
        git(&["commit", "-q", "-m", &msg, "--"].into_iter().chain(paths.iter().copied()).collect::<Vec<_>>());
    }
    let sha = git(&["rev-parse", "HEAD"]).trim().to_string();
    let changes = terrain_adopt::stamps(&actx, &got, &sha, &a.rel).unwrap_or_else(|e| finish_err(jm, 1, format!("committed {name} ({}), but can't stamp it: {e}. Nothing is stamped; adopt again once that is fixed", short(&sha))));
    let mut rec = a.rec.clone();
    terrain_land::put(&mut rec, &changes);
    a.record(ctx.port, &rec, &name, &sha, jm);
    warnings.push(format!("merge {} into main before the next land: until then a land whose main declares these boxes with another .vox, or needs a slot the adopt brought, is refused whole", short(&sha)));
    warnings.push(format!("{name}'s files are now what the shared place holds: push them into your copy (gate world push {name} --force) before you sculpt on them there"));
    warnings.extend(terrain_land::gate_warning(a.place, Some(&rec), true, a.min_gate.as_deref()));
    let n = got.boxes.len();
    let text = format!(
        "{}adopted {n} terrain box(es) from place {}, committed {} and stamped them: once that commit is in main, gate land starts from them\n{}",
        gate::world::terrain_cli::text(&got.v),
        a.place,
        short(&sha),
        warnings.iter().map(|w| format!("WARNING: {w}\n")).collect::<String>()
    );
    (Out { code: 0, v: json!({"placeId": a.place, "terrain": got.v, "commit": sha, "warnings": warnings, "exitCode": 0}), text }, jm)
}

/// `gate world adopt <unit> --shared`: under the land lease, pull the unit from the shared
/// place, commit it on the current branch and stamp it in the landed record.
fn world_adopt_shared(ctx: &gate::world::cli::Ctx, id: &str, place: Option<u64>, wait: Duration, jm: bool) -> (gate::world::cli::Out, bool) {
    use gate::world::cli::Out;
    let a = SharedAdopt::start(ctx, place, wait, jm, "adopt");
    let (repo, place, mut rec) = (&a.repo, a.place, a.rec.clone());
    if !rec["world"]["units"][id].is_null() {
        finish_err(jm, 2, format!("{id} is already stamped in place {place}'s landed record: a land of this repo put it there, so gate land merges it; nothing to adopt"));
    }
    let (u, mut warnings) = gate::world::cli::adopt_shared(ctx, place, id).unwrap_or_else(|e| finish_err(jm, 1, e));
    if u["state"] != "pulled" && u["state"] != "unchanged" {
        finish_err(jm, 2, format!("{id} wasn't adopted ({}): {}", u["state"].as_str().unwrap_or("?"), u["error"].as_str().unwrap_or("")));
    }
    // commit what the place holds, the world folder only
    let dir = u["dir"].as_str().unwrap_or(".").to_string();
    let git = |args: &[&str]| gate::land::git(&repo.here, args).unwrap_or_else(|e| finish_err(jm, 1, format!("adopted {id} into {dir}, but git failed: {e}. Commit the world folder yourself; the unit isn't stamped, so adopt again after")));
    git(&["add", "-A", "--", &dir]);
    let msg = format!("world: adopt {id} from place {place}");
    if !git(&["status", "--porcelain", "--", &dir]).trim().is_empty() {
        git(&["commit", "-q", "-m", &msg, "--", &dir]);
    }
    let sha = git(&["rev-parse", "HEAD"]).trim().to_string();
    let file = std::path::PathBuf::from(&dir).join("units").join(format!("{id}.rbxm"));
    let blob = git(&["hash-object", "--", &file.to_string_lossy()]).trim().to_string();
    let decl_path = u["unitPath"].as_str().map(String::from).unwrap_or_default();
    let mut refs: Vec<gate::world::files::OutRef> = serde_json::from_value(u["refs"].clone()).unwrap_or_default();
    refs.sort_by(|a, b| (&a.instance, &a.property).cmp(&(&b.instance, &b.property)));
    let text = |k: &str| u[k].as_str().map(String::from);
    let stamp = gate::world::land::Stamp { path: decl_path, blob, fp: text("fp").unwrap_or_default(), sha: sha.clone(), refs: Some(refs), left: None, settled: text("settled"), live: vec![] };
    // patched as read: everything but this stamp passes through (a newer gate's fields too)
    gate::world::land::put_stamp(&mut rec, id, &stamp);
    let terrain_warning = gate::world::land::terrain_gate_warning(place, Some(&rec), a.min_gate.as_deref());
    a.record(ctx.port, &rec, id, &sha, jm);
    warnings.push(format!("{id}'s file is now what the shared place holds; push it into your copy (gate world push {id} --force) before building on it there"));
    warnings.extend(terrain_warning);
    let text = format!("adopted {id} from place {place} ({} instances), committed {} and stamped it: the next gate land merges from it\n{}", u["instances"], short(&sha), warnings.iter().map(|w| format!("WARNING: {w}\n")).collect::<String>());
    (Out { code: 0, v: json!({"placeId": place, "unit": u, "stamp": stamp, "commit": sha, "warnings": warnings, "exitCode": 0}), text }, jm)
}

/// `gate world pull <unit...> --from shared`: under the land lease, the shared place's live
/// units into the worktree (roadmap D15): ids for hand-added parts written there, nothing
/// committed, the landed record left as it is. Only units a land of this repo stamped.
fn world_pull_shared(ctx: &gate::world::cli::Ctx, ids: &[String], place: Option<u64>, wait: Duration, jm: bool) -> (gate::world::cli::Out, bool) {
    use gate::world::cli::{self, Out};
    if let Err((code, why)) = cli::pull_shared_check(ctx, ids) {
        finish_err(jm, code, why);
    }
    let a = SharedAdopt::start(ctx, place, wait, jm, "pull");
    let place = a.place;
    // again: the wait for another land's lease may have been long, and the folder edited meanwhile
    if let Err((code, why)) = cli::pull_shared_check(ctx, ids) {
        finish_err(jm, code, why);
    }
    for id in ids {
        if a.rec["world"]["units"][id].is_null() {
            finish_err(jm, 2, format!("{id} isn't stamped in place {place}'s landed record: no land of this repo put it there, so there is nothing of it to pull. Land it, or (with the person's yes) gate world adopt {id} --shared takes over what the place holds"));
        }
    }
    // a file that isn't what last landed holds unlanded changes the pull will replace with live
    let world = gate::world::files::World::find(&ctx.project).unwrap_or_else(|e| finish_err(jm, 1, e));
    let mut ahead = vec![];
    for id in ids {
        let file = world.unit_file(id);
        let blob = gate::land::git(&a.repo.here, &["hash-object", "--", &file.to_string_lossy()]).map(|b| b.trim().to_string()).unwrap_or_default();
        let stamp = &a.rec["world"]["units"][id];
        let sha = stamp["sha"].as_str().unwrap_or("");
        // the sidecars too: what the branch holds against what landed (none of either is the same)
        let sidecar_moved = || {
            let g = |args: &[&str]| gate::land::git(&world.dir, args).map(|s| s.trim().to_string()).ok();
            let commit = format!("{sha}^{{commit}}");
            !sha.is_empty()
                && g(&["cat-file", "-e", &commit]).is_some()
                && ["refs", "joints"].iter().any(|k| {
                    let at = |c: &str| g(&["rev-parse", "--verify", "--quiet", &format!("{c}:./units/{id}.{k}.json")]);
                    at(sha) != at("HEAD")
                })
        };
        if stamp["blob"].as_str() != Some(blob.as_str()) || sidecar_moved() {
            ahead.push(format!(
                "{id}: the worktree's files for it weren't what last landed (from {}), so their changes since are now replaced by what the shared place holds: if you meant to keep them, restore the files (git checkout -- \"world/units/{id}.*\"; delete a sidecar the pull made) and pull on a branch from {} instead, then merge (gate world merge {id} on a git conflict)",
                short(sha),
                short(sha)
            ));
        }
    }
    let lease = json!({"name": a.lease_name, "landId": a.land_id});
    let (units, mut warnings) = cli::pull_shared(ctx, place, ids, lease).unwrap_or_else(|e| finish_err(jm, 1, e));
    let pulled = |id: &str| units.iter().any(|u| u["id"] == id && u["state"] == "pulled");
    warnings.extend(ahead.into_iter().filter(|w| pulled(w.split(':').next().unwrap_or(""))));
    // the record never moves: give the lease back as it was taken
    release_held_lease();
    drop(a);
    let code = cli::pull_exit(&units);
    if code == 0 && !units.iter().any(|u| u["state"] == "pulled") {
        warnings.push("the worktree's files already hold what the shared place has".into());
    }
    let text = cli::pull_shared_text(&units, &warnings);
    (Out { code, v: json!({"placeId": place, "from": "shared", "units": units, "warnings": warnings, "exitCode": code}), text }, jm)
}

fn workflow(project: &Path, jm: bool) {
    use gate::project::{DeliveryPolicy, Workflow};
    let policy = DeliveryPolicy::read(project).unwrap_or_else(|e| finish_err(jm, 1, e));
    let ids = gate::project::serve_place_ids(project).unwrap_or_else(|e| finish_err(jm, 1, e));
    let cwd = std::env::current_dir().unwrap_or_else(|e| finish_err(jm, 1, e));
    let (worktree, _) = gate::copies::worktree_of(&cwd);
    let branch = std::process::Command::new("git").args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    let registry = gate::copies::Copies::open().and_then(|c| c.load()).unwrap_or_else(|e| finish_err(jm, 1, e));
    let copies: Vec<_> = registry.copies.iter().filter(|c| {
        c.worktree.as_deref().zip(worktree.as_deref()).is_some_and(|(a,b)| same_dir(a,b))
            && (ids.is_empty() || ids.contains(&c.source_place))
            && c.project.as_deref().map_or(!ids.is_empty(), |p| same_dir(p, project))
    }).map(|c| json!({"id":c.id, "sourcePlace":c.source_place})).collect();
    let target = policy.land_branch.as_deref().unwrap_or("main");
    let (mode, owner, handoff) = match policy.workflow {
        Some(Workflow::Solo) => ("solo", "author", "Test in a private copy, integrate the tested branch and run gate land when authorized."),
        Some(Workflow::Team) => ("team", "integrationOwner", "Test in a private copy, submit a pull request to the integration branch and stop. Only the designated integration owner runs gate land --integration-owner after review."),
        None => ("unset", "unspecified", "Follow repository instructions. Confirm who integrates before shared delivery if unspecified."),
    };
    if jm {
        println!("{}", json!({
            "project": project, "workflow": mode, "landBranch": target, "branchPinned": policy.land_branch.is_some(),
            "requireCopy": policy.require_copy, "currentBranch": branch, "worktree": worktree, "registeredCopies": copies,
            "whoLands": owner, "agentCanLand": policy.workflow.map(|w| w == Workflow::Solo),
            "pullRequestRequired": policy.workflow.map(|w| w == Workflow::Team), "handoff": handoff, "exitCode": 0
        }));
    } else {
        println!("Workflow {mode} | integration branch {target} | private copy required {}", policy.require_copy);
        println!("Current branch {} | registered copies (offline) {}", branch.as_deref().unwrap_or("(none)"), json!(copies));
        println!("{handoff}");
    }
}

fn skill_install(path: Option<PathBuf>, json_mode: bool) {
    let dir = path.map(Ok).unwrap_or_else(gate::skill_dir).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let files = gate::install_skill(&dir).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let state = |w: &gate::Installed| match w {
        gate::Installed::New => "new",
        gate::Installed::Updated => "updated",
        gate::Installed::AlreadyCurrent => "current",
    };
    if json_mode {
        let list: Vec<Value> = files.iter().map(|(f, w)| json!({"file": f.display().to_string(), "state": state(w)})).collect();
        let changed = files.iter().any(|(_, w)| *w != gate::Installed::AlreadyCurrent);
        println!("{}", json!({"skill": gate::SKILL_NAME, "dir": dir.display().to_string(), "changed": changed, "files": list, "exitCode": 0}));
    } else if files.iter().all(|(_, w)| *w == gate::Installed::AlreadyCurrent) {
        println!("{} already holds this version of the {} skill", dir.display(), gate::SKILL_NAME);
    } else {
        for (f, w) in &files {
            if *w != gate::Installed::AlreadyCurrent {
                println!("{} {}", state(w), f.display());
            }
        }
        println!("installed the {} skill in {}. Start a new session to use it", gate::SKILL_NAME, dir.display());
    }
}

/// The home folder, as `gate skill install` finds it.
fn home_dir() -> Option<PathBuf> {
    let home = if cfg!(windows) { std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) } else { std::env::var_os("HOME") };
    home.filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// `p` made absolute against the current folder, never canonicalized (the staged path must
/// start with the folder the person approved, as written).
fn absolute(p: &Path) -> PathBuf {
    let full = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().map(|c| c.join(p)).unwrap_or_else(|_| p.to_path_buf()) };
    // lexically: `.` dropped, `..` takes off the name before it (no symlinks followed)
    let mut out = PathBuf::new();
    for part in full.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if matches!(out.components().next_back(), Some(std::path::Component::Normal(_))) => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `gate upload FILE...`: check every file, then stage the ones the ledger doesn't hold and print
/// the `open_cloud_invoke` call for each (`src/upload.rs`).
fn upload(files: Vec<PathBuf>, project: Option<PathBuf>, dir: Option<PathBuf>, asset_type: Option<String>, group: Option<u64>, user: Option<u64>, json_mode: bool) {
    use gate::upload;
    if files.is_empty() {
        finish_err(json_mode, 1, "name the files to upload: gate upload <file>... (then gate upload record <file> --asset-id <id> after the upload)");
    }
    let project = project_or_default(project, json_mode);
    if !project.is_file() {
        finish_err(json_mode, 1, format!("project file {} doesn't exist: pass --project <file>", project.display()));
    }
    let ledger_path = upload::Ledger::path(&project);
    let ledger = upload::Ledger::load(&ledger_path).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let creator = match (group, user) {
        (Some(g), _) => Some(gate::world::assets::Creator::Group(g)),
        (_, Some(u)) => Some(gate::world::assets::Creator::User(u)),
        _ => gate::world::assets::project_creator(&project).unwrap_or_else(|e| finish_err(json_mode, 1, e)),
    };
    let dir = upload::upload_dir(dir.as_deref(), env_var(upload::DIR_ENV).as_deref(), home_dir().as_deref()).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let dir = absolute(&dir);
    // every file first: one refused file stages nothing
    let mut checked = Vec::new();
    let (mut refused, mut errors) = (Vec::new(), Vec::new());
    for f in &files {
        match upload::check(f, asset_type.as_deref()) {
            Ok(c) => checked.push(c),
            Err(upload::Problem::Refused(w)) => refused.push(w),
            Err(upload::Problem::Error(w)) => errors.push(w),
        }
    }
    if !errors.is_empty() {
        finish_err(json_mode, 1, format!("{}. Nothing was staged", errors.join("; ")));
    }
    if !refused.is_empty() {
        finish_err(json_mode, 2, format!("{}. Nothing was staged", refused.join("; ")));
    }
    let mut warnings = Vec::new();
    // only when a call will be printed: files the ledger already has need no creator
    let any_to_stage = checked.iter().any(|c| ledger.find(&c.sha256).is_none());
    if creator.is_none() && any_to_stage {
        warnings.push(format!(
            "the project names no gate.assetCreator, so each call's creationContext.creator says {}: put the signed-in user's id there (or the group's, as {{\"groupId\": \"<id>\"}}, for a group-owned experience), or pass --group/--user, or add \"assetCreator\" under \"gate\" in {}",
            upload::CREATOR_PLACEHOLDER,
            project.display()
        ));
    }
    // always, and absolute: the record line works from whatever folder the agent runs it in,
    // also when the project was found (./default.project.json, the worktree's copy)
    let project_arg = format!(" --project {}", upload::shell_word(&absolute(&project).display().to_string()));
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for c in &checked {
        let mut v = json!({"file": c.file.display().to_string(), "sha256": c.sha256, "bytes": c.bytes, "assetType": c.asset_type});
        if let Some(e) = ledger.find(&c.sha256) {
            v["state"] = json!("uploaded");
            v["assetId"] = json!(e.asset_id);
            v["content"] = json!(format!("rbxassetid://{}", e.asset_id));
            v["recorded"] = serde_json::to_value(e).unwrap();
        } else if !seen.insert(c.sha256.clone()) {
            v["state"] = json!("duplicate");
        } else {
            let (staged, already) = upload::stage(c, &dir).unwrap_or_else(|e| finish_err(json_mode, 1, e));
            let type_arg = if asset_type.is_some() && upload::type_of_ext(&c.file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()).ok().flatten().is_none() { format!(" --asset-type {}", c.asset_type) } else { String::new() };
            v["state"] = json!("staged");
            v["staged"] = json!(staged.display().to_string());
            v["alreadyStaged"] = json!(already);
            v["invoke"] = upload::invoke(c, &staged, creator);
            v["poll"] = json!(upload::POLL);
            // the staged name keeps the original's only when it had nothing to replace
            let name_arg = if upload::staged_name(&c.sha256, &c.name).ends_with(&format!("-{}", c.name)) { String::new() } else { format!(" --name {}", upload::shell_word(&c.name)) };
            v["record"] = json!(format!("gate upload record {} --asset-id <assetId>{type_arg}{name_arg}{project_arg}", upload::shell_word(&staged.display().to_string())));
        }
        out.push(v);
    }
    if json_mode {
        println!(
            "{}",
            json!({"dir": dir.display().to_string(), "ledger": ledger_path.display().to_string(), "creator": creator.map(|c| c.json()), "files": out, "warnings": warnings, "exitCode": 0})
        );
        return;
    }
    for w in &warnings {
        eprintln!("gate: warning: {w}");
    }
    for v in &out {
        let file = v["file"].as_str().unwrap_or("?");
        match v["state"].as_str() {
            Some("uploaded") => println!("{file}: already uploaded as {} ({}); nothing staged", v["content"].as_str().unwrap_or("?"), v["assetType"].as_str().unwrap_or("?")),
            Some("duplicate") => println!("{file}: the same bytes as a file above; nothing more staged"),
            _ => {
                println!("{file}: staged as {}", v["staged"].as_str().unwrap_or("?"));
                println!("  open_cloud_invoke {}", v["invoke"]);
                println!("  then poll {}", upload::POLL);
                println!("  then {}", v["record"].as_str().unwrap_or("?"));
            }
        }
    }
}

/// `gate upload record FILE --asset-id N`: writes the ledger entry.
#[allow(clippy::too_many_arguments)]
fn upload_record(file: PathBuf, asset_id: u64, moderation: Option<String>, asset_type: Option<String>, by: Option<String>, name: Option<String>, project: Option<PathBuf>, json_mode: bool) {
    use gate::upload;
    if asset_id == 0 {
        finish_err(json_mode, 1, "--asset-id must be the id Roblox gave the upload (the operation's response, once done is true)");
    }
    let project = project_or_default(project, json_mode);
    if !project.is_file() {
        finish_err(json_mode, 1, format!("project file {} doesn't exist: pass --project <file>", project.display()));
    }
    let c = match upload::check(&file, asset_type.as_deref()) {
        Ok(c) => c,
        Err(upload::Problem::Refused(w)) => finish_err(json_mode, 2, w),
        Err(upload::Problem::Error(w)) => finish_err(json_mode, 1, w),
    };
    let ledger_path = upload::Ledger::path(&project);
    let mut ledger = upload::Ledger::load(&ledger_path).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let dir = project.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    // the original's name (`check` takes a staged copy's `<hash12>-` off)
    let name = name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| c.name.clone());
    let entry = upload::Entry {
        sha256: c.sha256.clone(),
        asset_id,
        asset_type: c.asset_type.clone(),
        name,
        date: gate::auth::iso(gate::auth::now()),
        uploader: upload::uploader(by.as_deref(), env_var("GATE_UPLOADER").as_deref(), dir),
        moderation,
    };
    let state = match ledger.put(entry) {
        upload::Put::Clash(had) => finish_err(
            json_mode,
            2,
            format!(
                "{} (sha256 {}) is already recorded as asset {had} in {}: use rbxassetid://{had}. If {asset_id} is a second upload of the same bytes, it stays on Roblox unrecorded (assets can't be deleted)",
                file.display(),
                c.sha256,
                ledger_path.display()
            ),
        ),
        upload::Put::Added => "recorded",
        upload::Put::Same => "alreadyRecorded",
    };
    ledger.save(&ledger_path).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let e = ledger.find(&c.sha256).unwrap();
    if json_mode {
        println!("{}", json!({"state": state, "ledger": ledger_path.display().to_string(), "entry": e, "content": format!("rbxassetid://{asset_id}"), "exitCode": 0}));
    } else if state == "recorded" {
        println!("recorded {} as rbxassetid://{asset_id} in {}: commit it", file.display(), ledger_path.display());
    } else {
        println!("{} was already recorded as rbxassetid://{asset_id} in {}", file.display(), ledger_path.display());
    }
}

/// `gate status` as text: one block per place.
fn status_text(port: u16, s: &Value) -> String {
    let mut out = format!("gate {} on 127.0.0.1:{port}\n", s["gate"].as_str().unwrap_or("?"));
    for p in s["projects"].as_array().into_iter().flatten() {
        out += &format!("project {} -> places {}\n", p["project"].as_str().unwrap_or("?"), p["places"]);
    }
    if let Some(m) = s["mirror"].as_str() {
        out += &format!("mirror {m}\n");
    }
    let places = s["places"].as_array().cloned().unwrap_or_default();
    if places.is_empty() {
        out += "no Studio has connected yet: open the place in Studio (the Gate plugin connects by itself; `gate plugin install` if it isn't installed)\n";
    }
    for p in &places {
        let name = p["placeName"].as_str().filter(|n| !n.is_empty()).map(|n| format!(" {n}")).unwrap_or_default();
        let state = if p["connected"] == true {
            if p["initialDone"] == true {
                // a serve still running gate 0.2.x reports no folders
                match p.get("folders") {
                    Some(f) => format!("connected, {} scripts, {f} folders", p["scripts"]),
                    None => format!("connected, {} scripts", p["scripts"]),
                }
            } else {
                "connected, uploading".to_string()
            }
        } else if p.get("secondsSinceSeen").is_some() {
            format!("not connected (last seen {} s ago)", p["secondsSinceSeen"])
        } else {
            "no Studio connected".to_string()
        };
        out += &format!("place {}{name}: {state}\n", p["placeId"]);
        if let Some(c) = p["lastCommit"].as_str() {
            out += &format!("  mirror: {} commits, last {c}\n", p["commits"]);
        }
        if let Some(e) = p["lastError"].as_str() {
            out += &format!("  mirror error: {e}\n");
        }
        for (k, v) in p["gateAttrs"].as_object().into_iter().flatten() {
            let text = v.as_str().unwrap_or("");
            if let Some(id) = k.strip_prefix(gate::record::LANDED_PREFIX) {
                match gate::record::parse_record(Some(text)) {
                    Ok(Some(r)) => out += &format!("  landed (repo {id}): {} {} by {}\n", r.branch, short(&r.sha), r.who()),
                    _ => out += &format!("  landed (repo {id}): unreadable record {text:?}\n"),
                }
            } else if let Some(id) = k.strip_prefix(gate::record::LEASE_PREFIX) {
                out += &format!("  landing now (repo {id}): {}\n", lease_words(Some(text)));
            } else {
                out += &format!("  {k}: {text}\n");
            }
        }
        if p["push"].is_object() {
            let j = &p["push"];
            out += &format!(
                "  last push {}: {}, {} applied, {} refused, {} not applied\n",
                j["job"],
                j["state"].as_str().unwrap_or("?"),
                j["applied"],
                j["refused"].as_array().map(Vec::len).unwrap_or(0),
                j["failed"].as_array().map(Vec::len).unwrap_or(0)
            );
        }
    }
    if s["budget"].is_object() {
        out += &copies_text(s);
    }
    out
}

/// The copies part of `gate status` / `gate copy list`, as text.
fn copies_text(s: &Value) -> String {
    let b = &s["budget"];
    let free = b["freeRamMb"].as_u64().map(|f| format!(", {f} MB RAM free")).unwrap_or_default();
    let tests = b["testStudios"].as_u64().filter(|n| *n > 0).map(|n| format!(", {n} gate test Studios (no slot)")).unwrap_or_default();
    let mut out = format!("copies: {} of {} copy Studios running (the ceiling){tests}{free}\n", b["studios"], b["maxStudios"]);
    // an older serve has no memory fields: the line is left out
    if let (Some(per), Some(fits)) = (b["perStudioMb"].as_u64(), b["fits"].as_u64()) {
        let measured = b["measuredMb"].as_u64().map(|m| format!(", biggest running {m} MB")).unwrap_or_default();
        let reserve = b["reserveMb"].as_u64().filter(|r| *r > 0).map(|r| format!(", {r} MB held for Studios still growing")).unwrap_or_default();
        let keep = b["minFreeAfterLaunchMb"].as_u64().unwrap_or(0);
        out += &format!("  memory: about {per} MB per Studio{measured}{reserve}, {keep} MB kept free: room for {fits} more copy Studios now\n");
    }
    // RAM below the floor with nothing gate may stop: tell the person
    if let Some(m) = b["ramAlarm"]["message"].as_str() {
        out += &format!("  {m}\n");
    }
    out += &signed_out_line(s);
    out += &audible_lines(s);
    out += &queue_lines(s);
    for c in s["copies"].as_array().into_iter().flatten() {
        let state = c["state"].as_str().unwrap_or("?");
        let live = match c["pid"].as_u64() {
            Some(pid) => format!(" pid {pid}, {} MB, idle {} s", c["ramMb"], c["idleSecs"]),
            None => String::new(),
        };
        let version = c["version"].as_u64().map(|v| format!(" v{v}")).unwrap_or_default();
        let worktree = c["worktree"].as_str().unwrap_or("(no worktree)");
        let boot = c["bootMs"].as_u64().map(|b| format!(", booted in {:.1} s", b as f64 / 1000.0)).unwrap_or_default();
        let stale = if c["stale"] == true { " (stale: gate copy prune removes it)" } else { "" };
        out += &format!("  {}  {state}{stale}{live}{boot}  place {}{version}  {worktree}\n", c["id"].as_str().unwrap_or("?"), c["sourcePlace"]);
        if let Some(n) = c["note"].as_str().filter(|n| state == "stuck" || n.starts_with("still booting")) {
            out += &format!("    {n}\n");
        }
        if let Some(line) = sound_line(c) {
            out += &format!("    {line}\n");
        }
        if let Some(by) = serde_json::from_value::<gate::requester::Requester>(c["madeBy"].clone()).ok().filter(|_| c["madeBy"].is_object()) {
            out += &format!("    made by {}\n", by.label());
        }
        match c["firstPush"]["state"].as_str() {
            Some("failed") | Some("skipped") => out += &format!("    first push: {}\n", c["firstPush"]["error"].as_str().unwrap_or("failed")),
            Some("pushed") => out += &format!("    first push: job {}, {} ops\n", c["firstPush"]["job"], c["firstPush"]["ops"]),
            _ => {}
        }
        // said once, above, while it lasts
        let said = |k: &str| s["signedOut"].is_object() && k.starts_with(gate::studios::SIGNED_OUT);
        if let Some(k) = c["lastKill"].as_str().filter(|k| !said(k)) {
            out += &format!("    last stopped: {k}\n");
        }
    }
    out
}

/// Serve's queue (`queue`: copy starts and `gate test` Studios waiting for a slot or memory),
/// one line per waiter, first in line first. Nothing when nobody waits or the serve is older.
fn queue_lines(s: &Value) -> String {
    let q = s["queue"].as_array().filter(|q| !q.is_empty());
    let Some(q) = q else { return String::new() };
    let mut out = format!("  queue: {} waiting\n", q.len());
    for e in q {
        let who = e["requester"]["label"].as_str().map(String::from).or_else(|| serde_json::from_value::<gate::requester::Requester>(e["requester"].clone()).ok().filter(|_| e["requester"].is_object()).map(|r| r.label())).unwrap_or_else(|| gate::requester::OLDER_CLI.to_string());
        let what = e["waitingFor"].as_str().unwrap_or("?");
        let reclaiming = e["reclaiming"].as_str().map(|r| format!(", stopping idle {r} for it")).unwrap_or_default();
        out += &format!("    {}. {} {} for {who}: waiting {} s for {what}{reclaiming}\n", e["position"], e["kind"].as_str().unwrap_or("?"), e["id"].as_str().unwrap_or("?"), e["waitedSecs"]);
    }
    out
}

/// Studio is signed out, so serve starts none (`signedOut`): the line that says so.
fn signed_out_line(s: &Value) -> String {
    s["signedOut"]["message"].as_str().map(|m| format!("  {m}\n")).unwrap_or_default()
}

/// The running copies that can be heard (`--sound`, or not muted), each on its own line, so nobody
/// has to find it under the copy. Read from the copies' `sound`, which an older serve sends too.
fn audible_lines(s: &Value) -> String {
    let mut out = String::new();
    for c in s["copies"].as_array().into_iter().flatten() {
        let how = match c["sound"].as_str() {
            Some("on") => "started with --sound".to_string(),
            Some("notMuted") => c["soundNote"].as_str().unwrap_or("?").to_string(),
            _ => continue,
        };
        let id = c["id"].as_str().unwrap_or("?");
        out += &format!("  NOT MUTED: {id}'s hidden Studio can be heard on this computer ({how}). gate studio down {id} stops it\n");
    }
    out
}

/// How long `gate push` waits for an earlier push to finish before giving up.
const BUSY_WAIT: Duration = Duration::from_secs(120);

/// Whether to ask serve again after its `retry` answer `v`, for a command that began at `started`:
/// for `BUSY_WAIT`, longer while a copy boots (`gate::BusyWait`), or `GATE_BUSY_WAIT_SECS` (tests).
fn busy_again(w: &mut gate::BusyWait, v: &Value, started: Instant) -> bool {
    match std::env::var("GATE_BUSY_WAIT_SECS").ok().and_then(|v| v.parse().ok()) {
        Some(secs) => started.elapsed() < Duration::from_secs(secs),
        None => w.again(v, BUSY_WAIT),
    }
}
/// Safety cap on waiting for Studio; the serve fails a job itself after 120 s without a report.
const APPLY_WAIT: Duration = Duration::from_secs(600);

/// The exit code a finished push report gets: 1 if the job failed, 2 if anything was refused
/// or not applied, else 0.
fn push_exit(report: &Value) -> i32 {
    if report["error"].is_string() {
        return 1;
    }
    let any = |k: &str| report[k].as_array().is_some_and(|a| !a.is_empty());
    if any("refused") || any("failed") {
        2
    } else {
        0
    }
}

/// Where `gate push` was told to deliver.
struct PushTo {
    place: Option<u64>,
    shared: bool,
    copy: Option<String>,
}

/// Same folder, as far as Windows is concerned (case and slashes don't matter).
fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let p = gate::server::canonical(p).unwrap_or_else(|_| p.to_path_buf());
        p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
    };
    norm(a) == norm(b)
}

/// The copies registered for the git worktree holding `cwd`.
fn worktree_copies(cwd: &Path) -> Vec<String> {
    let (Some(top), _) = gate::copies::worktree_of(cwd) else { return vec![] };
    let Ok(copies) = gate::copies::Copies::open() else { return vec![] };
    let Ok(reg) = copies.load() else { return vec![] };
    reg.copies.iter().filter(|c| c.worktree.as_deref().is_some_and(|w| same_dir(w, &top))).map(|c| c.id.clone()).collect()
}

/// The copy a push goes into (None: the shared place), and a warning to print.
fn push_target(to: &PushTo, cwd: &Path) -> Result<(Option<String>, Option<String>), String> {
    if let Some(c) = &to.copy {
        if to.place.is_some() {
            return Err("--copy and --place name different targets; give one (--place is for the shared place)".into());
        }
        return Ok((Some(c.clone()), None));
    }
    let mine = worktree_copies(cwd);
    if to.shared || to.place.is_some() {
        let warning = (!mine.is_empty()).then(|| {
            format!(
                "pushed into the shared place from a worktree with copy {}. Code should reach the shared place through main: once the place is landed with gate land, the next land of a new main (or gate land --again) overwrites whatever main lacks, so get this change into main too",
                mine.join(", ")
            )
        });
        return Ok((None, warning));
    }
    match mine.as_slice() {
        [] => Ok((None, None)),
        [one] => Ok((Some(one.clone()), None)),
        many => Err(format!("this worktree has several copies ({}); pass --copy <id>, or --shared for the shared place", many.join(", "))),
    }
}

fn push(port: u16, project: &Path, to: &PushTo, dry_run: bool, json_mode: bool, adopt: bool, force: bool) {
    let started = Instant::now();
    let cwd = std::env::current_dir().unwrap_or_else(|e| finish_err(json_mode, 1, format!("can't read the current folder: {e}")));
    let (copy, shared_warning) = push_target(to, &cwd).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    if copy.is_none() {
        let policy = gate::project::DeliveryPolicy::read(project).unwrap_or_else(|e| finish_err(json_mode, 1, e));
        policy.check_shared(None).unwrap_or_else(|e| finish_err(json_mode, 2, e));
    }
    let mut report = push_report(port, project, to.place, copy.as_deref(), dry_run, json_mode, adopt, force, None);
    // The push's own warnings (a model written but not fingerprinted), then the real place's: a
    // push into a copy never warns about the place.
    let mut warnings: Vec<String> = report["warnings"].as_array().into_iter().flatten().filter_map(|w| w.as_str().map(String::from)).collect();
    if copy.is_none() {
        // A place landed from main through `gate land`: a direct push still goes in, but the
        // next land overwrites whatever of it main lacks.
        if let (Some(p), Some(file)) = (report["placeId"].as_u64(), report["project"].as_str()) {
            if let Some(last) = last_land(port, Path::new(file), p) {
                warnings.push(format!("{} (place {p}, last land {last})", gate::land::DIRECT_PUSH_WARNING));
            }
        }
        warnings.extend(shared_warning);
    }
    let code = push_exit(&report);
    report["warnings"] = json!(warnings);
    if json_mode {
        report["exitCode"] = json!(code);
        report["ms"] = json!(started.elapsed().as_millis() as u64);
        println!("{report}");
    } else {
        for w in &warnings {
            eprintln!("gate: WARNING: {w}");
        }
        print!("{}", push_text(&report, started.elapsed()));
        if let Some(e) = report["error"].as_str() {
            eprintln!("gate: {e}");
        }
    }
    std::process::exit(code);
}

/// Sends a push to the serve and waits for Studio's report (not for a dry run). `copy` None
/// is the real place (`place`, else the one the project routes to). Errors end the process
/// (exit 1).
#[allow(clippy::too_many_arguments)]
fn push_report(port: u16, project: &Path, place: Option<u64>, copy: Option<&str>, dry_run: bool, json_mode: bool, adopt: bool, force: bool, land: Option<Value>) -> Value {
    let started = Instant::now();
    let project = gate::server::canonical(project).unwrap_or_else(|e| {
        finish_err(json_mode, 1, format!("project file {}: {e}. Run in the project folder or pass --project <file>", project.display()))
    });
    // `gate`: the serve checks it against the place's GateMinGate too.
    let mut body = json!({"project": project.to_string_lossy(), "adopt": adopt, "force": force, "dryRun": dry_run, "gate": env!("CARGO_PKG_VERSION"), "requester": requester()});
    if let Some(p) = place {
        body["place"] = json!(p);
    }
    if let Some(l) = land {
        // `gate land` only: Layer 3 provenance (protocol 9)
        body["land"] = l;
    }
    if let Some(c) = copy {
        // A serve before protocol 5 ignores `copy` and would push into the shared place.
        let (_, hello) = http(port, "GET", "/gate/hello", None).unwrap_or_else(|e| finish_err(json_mode, 1, no_serve(port, e)));
        let theirs = hello["protocol"].as_u64().unwrap_or(0);
        if theirs < 5 {
            finish_err(
                json_mode,
                1,
                format!("the gate serve on 127.0.0.1:{port} speaks protocol {theirs}, too old to push into copy {c} (it would push into the shared place instead); nothing was pushed. Stop it and start gate serve again with this gate"),
            );
        }
        body["copy"] = json!(c);
    }
    let mut backoff = Duration::from_millis(250);
    let mut busy = gate::BusyWait::new();
    let v = loop {
        let (code, v) = http(port, "POST", "/gate/push", Some(body.clone())).unwrap_or_else(|e| finish_err(json_mode, 1, no_serve(port, e)));
        if code == 200 {
            break v;
        }
        let msg = v.get("error").and_then(Value::as_str).unwrap_or("push refused");
        if code == 409 && v["retry"] == true && busy_again(&mut busy, &v, started) {
            if backoff == Duration::from_millis(250) {
                eprintln!("waiting: {msg}");
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_secs(4));
            continue;
        }
        if code == 409 && v["retry"] == true {
            finish_err(
                json_mode,
                if v["playing"] == true { 2 } else { 1 },
                format!("{msg} (gate waited {} s and gave up; nothing was pushed). Push again; `gate copy list` or `gate status` shows whether the Studio is up and busy", started.elapsed().as_secs()),
            );
        }
        // The play guard and delivery policy refuse before applying any change.
        finish_err(json_mode, if v["playing"] == true || v["deliveryPolicy"] == true { 2 } else { 1 }, msg);
    };
    let unreadable = |what: &str| -> ! {
        finish_err(
            json_mode,
            1,
            format!("gate serve on 127.0.0.1:{port} sent {what} gate can't read; whether the push happened is unknown. Check `gate status` (or `gate copy list`), then push again"),
        )
    };
    if !v.is_object() {
        unreadable("a reply to the push");
    }
    let mut report = v;
    if !dry_run {
        let id = report["job"].as_u64().unwrap_or(0);
        let waiting = Instant::now();
        while report["state"] == "queued" || report["state"] == "sent" {
            std::thread::sleep(Duration::from_millis(150));
            if waiting.elapsed() > gate::patience(APPLY_WAIT) {
                finish_err(json_mode, 1, "Studio hasn't applied the push. Check `gate status`: is the place connected and Gate on (the switch in the Gate panel)?");
            }
            report = match http(port, "GET", &format!("/gate/push?id={id}"), None) {
                Ok((200, r)) if r.is_object() => r,
                Ok((200, _)) => unreadable("a push report"),
                Ok((_, r)) => finish_err(json_mode, 1, r.get("error").and_then(Value::as_str).unwrap_or("push lost; push again")),
                Err(e) => finish_err(json_mode, 1, no_serve(port, e)),
            };
        }
    }
    report
}

/// The last land into `place` from the repo holding `project_file`, in words: the place's
/// record when the serve reports one, else the local ref. None: not landed (no warning).
fn last_land(port: u16, project_file: &Path, place: u64) -> Option<String> {
    if let Some(id) = gate::record::repo_id_for_project(project_file) {
        let status = http(port, "GET", "/gate/status", None).ok().map(|(_, v)| v).unwrap_or(Value::Null);
        let attrs = status["places"].as_array().into_iter().flatten().find(|x| x["placeId"] == place).map(|x| x["gateAttrs"].clone());
        let raw = attrs.as_ref().and_then(|a| a[gate::record::landed_attr(&id)].as_str().map(String::from));
        if let Ok(Some(rec)) = gate::record::parse_record(raw.as_deref()) {
            return Some(format!("{} by {}", short(&rec.sha), rec.who()));
        }
    }
    gate::land::landed_for_project(project_file, place).map(|c| short(&c))
}

struct LandArgs {
    project: PathBuf,
    place: Option<u64>,
    branch: String,
    integration_owner: bool,
    build: Option<String>,
    dry_run: bool,
    force: bool,
    partial: bool,
    init: bool,
    wait: Duration,
    again: bool,
    min_gate: Option<String>,
    /// `--replace`: None not given, Some(empty) every unit, else these unit ids.
    replace: Option<Vec<String>>,
    take_ours: Vec<String>,
    code_only: bool,
    preserve_unit: Vec<String>,
    remove_unit: Vec<String>,
    /// `--allow-stale`: built units of this place that land although stale or never built.
    allow_stale: Vec<String>,
    take_values: bool,
    json: bool,
    port: u16,
}

/// The lease a land renews right before its push: it covers the push's wait for Studio.
const PUSH_LEASE_SECS: f64 = 900.0;

fn short(c: &str) -> String {
    c.chars().take(7).collect()
}

/// The land lease this process holds: (port, place, lease attribute, landId). Every exit path
/// of `gate land` (`land_end`, `finish_err`) gives it back.
static HELD_LEASE: Mutex<Option<(u16, u64, String, String)>> = Mutex::new(None);

/// Set while `gate land` runs, so `finish_err` gives its JSON a `state` too.
static IN_LAND: AtomicBool = AtomicBool::new(false);

/// A recorded land's share of its landed ref, run last by `land_end` (`share_ref`).
struct PendingShare {
    repo: gate::land::Repo,
    place: u64,
    /// The commit the land recorded.
    record: String,
    /// The commit the record replaced.
    replaced: Option<String>,
}

static PENDING_SHARE: Mutex<Option<PendingShare>> = Mutex::new(None);

/// The serve port of the running `gate land`, for `land_end`'s regen step (0: none).
static LAND_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

/// A land's `state` when no push report set one: `out` is the land's JSON so far (None from
/// `finish_err`). `done` once the land went through (a units-only land, `codeAlreadyLanded`),
/// `planned` for a dry run, `refused` (exit 2: guard, lease or record race) or `failed`.
fn land_state(out: Option<&Value>, code: i32) -> &'static str {
    let dry = out.is_some_and(|o| o["dryRun"] == true);
    let landed = out.is_some_and(|o| o["landed"].is_string());
    match code {
        _ if landed && !dry => "done",
        0 if dry => "planned",
        0 => "done",
        2 if dry && out.is_some_and(|o| o["codeAlreadyLanded"] == true) => "planned",
        2 => "refused",
        _ => "failed",
    }
}

fn release_held_lease() {
    let held = HELD_LEASE.lock().ok().and_then(|mut h| h.take());
    if let Some((port, place, name, land_id)) = held {
        let ops = json!([{"op": "landRelease", "name": name, "landId": land_id}]);
        if let Err(e) = record_job(port, place, &ops) {
            eprintln!("gate: WARNING: couldn't give back the land lease {name} ({e}); it expires by itself");
        }
    }
}

/// Runs a record job (`POST /gate/record`) in `place`'s Studio and waits for its answers, one
/// per op (`{ok, value?, values?, now, reason?}`).
fn record_job(port: u16, place: u64, ops: &Value) -> Result<Vec<Value>, String> {
    let started = Instant::now();
    let body = json!({"place": place, "ops": ops, "gate": env!("CARGO_PKG_VERSION")});
    let mut backoff = Duration::from_millis(100);
    let mut said = false;
    let mut busy = gate::BusyWait::new();
    let mut report = loop {
        let (code, v) = http(port, "POST", "/gate/record", Some(body.clone())).map_err(|e| no_serve(port, e))?;
        if code == 200 {
            break v;
        }
        if code == 404 && v["error"].as_str().is_some_and(|e| e.starts_with("no route")) {
            return Err(format!("the gate serve on 127.0.0.1:{port} is older than this gate and can't read the place's landed record. Stop it and start gate serve again with this gate (and run gate plugin install, then restart Studio)"));
        }
        let msg = v.get("error").and_then(Value::as_str).unwrap_or("record request refused").to_string();
        if code == 409 && v["retry"] == true && busy_again(&mut busy, &v, started) {
            if !said {
                eprintln!("waiting: {msg}");
                said = true;
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_secs(2));
            continue;
        }
        return Err(msg);
    };
    let id = report["job"].as_u64().unwrap_or(0);
    while report["state"] == "queued" || report["state"] == "sent" {
        std::thread::sleep(Duration::from_millis(80));
        if started.elapsed() > gate::patience(APPLY_WAIT) {
            return Err("Studio hasn't answered gate's read of the landed record. Check `gate status`: is the place connected and Gate on (the switch in the Gate panel)?".into());
        }
        report = match http(port, "GET", &format!("/gate/push?id={id}"), None) {
            Ok((200, r)) => r,
            Ok((_, r)) => return Err(r.get("error").and_then(Value::as_str).unwrap_or("record job lost; land again").to_string()),
            Err(e) => return Err(no_serve(port, e)),
        };
    }
    if let Some(e) = report["error"].as_str() {
        return Err(e.to_string());
    }
    let results = report["results"].as_array().cloned().unwrap_or_default();
    if results.len() != ops.as_array().map(Vec::len).unwrap_or(0) {
        return Err(format!("Studio answered {} of gate's record ops: the Gate plugin is too old. Run gate plugin install and restart Studio", results.len()));
    }
    Ok(results)
}

/// How long a land waits after writing before it looks for doubled ProceduralModels, and how
/// long the plugin then waits for the ones it re-points to regenerate:
/// `GATE_LAND_REGEN_WAIT_MS` (tests set 0), default 5 s.
fn regen_wait_ms() -> u64 {
    std::env::var("GATE_LAND_REGEN_WAIT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(5000)
}

/// Whether a land wrote into the place: code ops applied, or world units written.
fn land_wrote(merged: &Value) -> bool {
    let written = |u: &Value| {
        matches!(u["state"].as_str(), Some("inserted" | "replaced" | "merged" | "unstamped" | "unfinished" | "changedDuringLand" | "contended" | "unknown")) || u["applied"].as_u64().unwrap_or(0) > 0
    };
    merged["applied"].as_u64().unwrap_or(0) > 0 || merged["world"]["units"].as_array().into_iter().flatten().any(written)
}

/// A land's world units and terrain that were refused or didn't land cleanly.
struct WorldCount {
    units: usize,
    boxes: usize,
    slots: bool,
}

impl WorldCount {
    fn any(&self) -> bool {
        self.units > 0 || self.boxes > 0 || self.slots
    }

    /// Those there are, of (units, boxes, slots) in words.
    fn join(&self, units: String, boxes: String, slots: &str) -> String {
        let l = [(self.units > 0, units), (self.boxes > 0, boxes), (self.slots, slots.to_string())];
        l.into_iter().filter(|(some, _)| *some).map(|(_, w)| w).collect::<Vec<_>>().join(" and ")
    }

    fn counted(&self) -> String {
        self.join(format!("{} world unit(s)", self.units), format!("{} terrain box(es)", self.boxes), "material slots")
    }

    fn what(&self) -> String {
        self.join("world units".into(), "terrain boxes".into(), "material slots")
    }

    /// Where a land's JSON lists them.
    fn listed(&self) -> &'static str {
        match (self.units > 0, self.boxes > 0 || self.slots) {
            (_, false) => "under world.units",
            (false, true) => "under world.terrain",
            _ => "under world.units and world.terrain",
        }
    }
}

/// Puts the terrain part's report (`{boxes, slots}`) into a land's `world.terrain`, beside what is
/// declared and pending.
fn put_terrain(out: &mut Value, t: Value) {
    for (k, v) in t.as_object().into_iter().flatten() {
        out["world"]["terrain"][k] = v.clone();
    }
}

/// After a land wrote: waits `regen_wait_ms`, then has the landing Studio repair every
/// ProceduralModel whose generated parts Team Create doubled (`POST /gate/regen`), and reports
/// it under `regenerated`. Anything that goes wrong is a warning: the land already went in.
fn regen_after_land(port: u16, place: u64, jm: bool, merged: &mut Value) {
    let wait = regen_wait_ms();
    std::thread::sleep(Duration::from_millis(wait));
    let mut warnings = vec![];
    match regen_job(port, place, wait as f64 / 1000.0) {
        Ok(r) => {
            let list = |k: &str| r[k].as_array().cloned().unwrap_or_default();
            let (repaired, still, skipped, empty) = (list("repaired"), list("stillDoubled"), list("skipped"), list("empty"));
            let words = |l: &[Value]| l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
            if !still.is_empty() {
                warnings.push(format!(
                    "{} ProceduralModel(s) still hold every generated part twice after gate re-pointed their Generator: {}. In Studio set each one's Generator to none and back to its module (or land again)",
                    still.len(),
                    words(&still)
                ));
            }
            if !skipped.is_empty() {
                warnings.push(format!("{} doubled ProceduralModel(s) gate didn't re-point: {}. Check them in Studio; the next land that writes looks again", skipped.len(), words(&skipped)));
            }
            if !empty.is_empty() {
                warnings.push(format!(
                    "{} ProceduralModel(s) gate re-pointed because they were doubled hold no generated parts after the wait: {}. Check them in Studio (their generator may have failed)",
                    empty.len(),
                    words(&empty)
                ));
            }
            if let Some(e) = r["error"].as_str() {
                warnings.push(format!("gate couldn't finish repairing doubled ProceduralModels: {e}"));
            }
            if !jm && !repaired.is_empty() {
                eprintln!("regenerated {} ProceduralModel(s) Team Create had generated twice", repaired.len());
            }
            merged["regenerated"] = json!({"doubled": r["doubled"].as_u64().unwrap_or(0), "repaired": repaired, "stillDoubled": still, "skipped": skipped, "empty": empty});
        }
        Err(e) => warnings.push(format!("gate couldn't check the place for doubled ProceduralModels (Team Create Studios that both regenerated what the land changed): {e}")),
    }
    for w in warnings {
        if !jm {
            eprintln!("gate: WARNING: {w}");
        }
        if let Some(l) = merged["warnings"].as_array_mut() {
            l.push(json!(w));
        } else {
            merged["warnings"] = json!([w]);
        }
    }
}

/// Runs a regen job (`POST /gate/regen`) in `place`'s Studio and waits for its one result
/// (`{doubled, repaired, stillDoubled, skipped, empty, error?}`).
fn regen_job(port: u16, place: u64, settle: f64) -> Result<Value, String> {
    let started = Instant::now();
    let body = json!({"place": place, "settle": settle, "gate": env!("CARGO_PKG_VERSION")});
    let mut backoff = Duration::from_millis(100);
    let mut busy = gate::BusyWait::new();
    let mut report = loop {
        let (code, v) = http(port, "POST", "/gate/regen", Some(body.clone())).map_err(|e| no_serve(port, e))?;
        if code == 200 {
            break v;
        }
        if code == 404 && v["error"].as_str().is_some_and(|e| e.starts_with("no route")) {
            return Err(format!("the gate serve on 127.0.0.1:{port} is older than this gate. Stop it and start gate serve again with this gate (and run gate plugin install, then restart Studio)"));
        }
        let msg = v.get("error").and_then(Value::as_str).unwrap_or("regen request refused").to_string();
        if code == 409 && v["retry"] == true && busy_again(&mut busy, &v, started) {
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_secs(2));
            continue;
        }
        return Err(msg);
    };
    let id = report["job"].as_u64().unwrap_or(0);
    while report["state"] == "queued" || report["state"] == "sent" {
        std::thread::sleep(Duration::from_millis(80));
        if started.elapsed() > gate::patience(APPLY_WAIT) {
            return Err("Studio hasn't answered. Check `gate status`: is the place connected and Gate on?".into());
        }
        report = match http(port, "GET", &format!("/gate/push?id={id}"), None) {
            Ok((200, r)) => r,
            Ok((_, r)) => return Err(r.get("error").and_then(Value::as_str).unwrap_or("regen job lost").to_string()),
            Err(e) => return Err(no_serve(port, e)),
        };
    }
    if let Some(e) = report["error"].as_str() {
        return Err(e.to_string());
    }
    report["results"].get(0).cloned().filter(Value::is_object).ok_or_else(|| "the Gate plugin didn't answer the regen job; run gate plugin install and restart Studio".to_string())
}

/// What a lease attribute's text says, for messages.
fn lease_words(raw: Option<&str>) -> String {
    match gate::record::parse_lease(raw) {
        Some(l) => format!("{} (until server time {})", if l.holder.is_empty() { "someone" } else { &l.holder }, gate::record::server_time_words(l.until)),
        None => "someone".into(),
    }
}

/// `gate land`: see `gate::land` and `gate::record`.
fn land(a: &LandArgs) {
    use gate::land::{Previous, PreviousFrom, Verdict};
    use gate::record;
    let started = Instant::now();
    let jm = a.json;
    LAND_PORT.store(a.port, std::sync::atomic::Ordering::Relaxed);
    let project = gate::server::canonical(&a.project).unwrap_or_else(|e| {
        finish_err(jm, 1, format!("project file {}: {e}. Run in the project folder or pass --project <file>", a.project.display()))
    });
    let folder = project.parent().unwrap_or(Path::new(".")).to_path_buf();
    let repo = gate::land::Repo::find(&folder).unwrap_or_else(|e| finish_err(jm, 1, e));
    let rel = gate::land::project_rel(&repo.here, &project).unwrap_or_else(|e| finish_err(jm, 1, e));
    if let Some(m) = &a.min_gate {
        if record::parse_version(m).is_none() {
            finish_err(jm, 1, format!("--min-gate {m:?} isn't a version (like 0.4.0)"));
        }
        if let Some(why) = record::min_gate_refusal(Some(m), env!("CARGO_PKG_VERSION")) {
            finish_err(jm, 1, format!("--min-gate {m} is newer than this gate, so it would lock this gate out too: {why}"));
        }
    }
    // a.wait is one budget: the lease's wait below counts from `started` too
    let waiting = || eprintln!("waiting: another gate land in this repo is running (up to {} s, --wait)", a.wait.as_secs());
    let _repo_lock = repo.shared_lock(a.wait, &waiting).unwrap_or_else(|e| finish_err(jm, e.code(), e.text()));
    // Resolve the default place from the exact commit we build. If queued behind another
    // land, re-read the branch under the lock and retry if its default place changed.
    let resolve = || {
        let main = repo.tip(&a.branch).unwrap_or_else(|e| finish_err(jm, 1, e));
        let (ids, policy) = repo.delivery_at(&main, &rel).unwrap_or_else(|e| finish_err(jm, 1, format!("{} {e}", a.branch)));
        policy.check_land(&a.branch, a.integration_owner).unwrap_or_else(|e| finish_err(jm, 2, e));
        let place = match a.place {
            Some(p) => p,
            None => match ids.as_slice() {
                [one] => *one,
                [] => finish_err(jm, 1, format!("{}'s project lists no servePlaceIds; add the shared place's id to it, or pass --place <id>", a.branch)),
                _ => finish_err(jm, 1, format!("the project lists several places {ids:?}; pass --place <id> to pick the one to land into")),
            },
        };
        (main, place)
    };
    let (mut main, mut place) = resolve();
    let _place_lock = loop {
        let lock = repo.place_lock(place, a.wait.saturating_sub(started.elapsed()), &waiting)
            .unwrap_or_else(|e| finish_err(jm, e.code(), e.text()));
        if lock.waited {
            let locked = place;
            (main, place) = resolve();
            if place != locked {
                continue;
            }
        }
        break lock;
    };
    let dir = repo.land_dir(place);
    let in_land = dir.join(&rel);
    let (repo_id, repo_id_from) = record::repo_id(&repo, &main, &rel).unwrap_or_else(|e| finish_err(jm, 1, e));
    let landed_name = record::landed_attr(&repo_id);
    let lease_name = record::lease_attr(&repo_id);
    let land_id = record::new_land_id();
    let machine = record::machine();
    let mut out = json!({
        "dryRun": a.dry_run, "placeId": place, "branch": a.branch, "main": main, "previous": null, "previousFrom": null,
        "landed": null, "ancestry": null, "worktree": dir, "project": in_land, "warnings": [],
        "repoId": repo_id, "repoIdFrom": repo_id_from, "record": null, "minGate": null, "regenerated": null, "refPush": null,
    });
    let mut warnings: Vec<String> = vec![];

    // 0. --take-values means more than it did under the same wire field: an older serve would
    // take only services' keys and fail the rest with no word why, after the code applied
    if a.take_values {
        let (_, hello) = http(a.port, "GET", "/gate/hello", None).unwrap_or_else(|e| finish_err(jm, 1, no_serve(a.port, e)));
        if !serve_takes_values(&hello) {
            finish_err(jm, 1, format!("{}; nothing was landed", old_serve_for("gate land --take-values (it would take over only services' values)")));
        }
    }

    // 1. Read the place's record, taking the lease in the same step (a dry run only reads).
    let read = json!({"op": "landRead", "names": [&landed_name, &lease_name, record::MIN_GATE_ATTR]});
    let lease_op = |ttl: f64| json!({"op": "landLease", "name": &lease_name, "holder": &machine, "landId": &land_id, "ttl": ttl});
    let ops = if a.dry_run { json!([read]) } else { json!([read, lease_op(record::LEASE_SECS)]) };
    let mut said = false;
    let mut landed_names: Value;
    let values = loop {
        let res = record_job(a.port, place, &ops).unwrap_or_else(|e| finish_err(jm, 1, e));
        let values = res[0]["values"].clone();
        landed_names = res[0]["landed"].clone();
        if a.dry_run || res[1]["ok"] == true {
            if !a.dry_run {
                *HELD_LEASE.lock().unwrap() = Some((a.port, place, lease_name.clone(), land_id.clone()));
            }
            break values;
        }
        if res[1]["reason"] != "held" {
            let why = format!("Studio wouldn't take the land lease {lease_name}: {}", res[1]["reason"].as_str().unwrap_or("?"));
            land_end(jm, out, 1, Some(&why), started);
        }
        let who = lease_words(res[1]["value"].as_str());
        if !said {
            eprintln!("waiting: another land into place {place} holds the lease: {who}");
            said = true;
        }
        if started.elapsed() > a.wait {
            let why = format!(
                "another land into place {place} holds the lease {lease_name}: {who}. Wait for it to finish and land again (a lease from a land that died expires by itself; --wait <seconds> waits longer)"
            );
            land_end(jm, out, 2, Some(&why), started);
        }
        std::thread::sleep(Duration::from_secs(1));
    };
    let attr = |name: &str| values[name].as_str().map(String::from);
    let raw_record = attr(&landed_name);
    let min_gate = attr(record::MIN_GATE_ATTR);
    out["minGate"] = json!(min_gate);
    if let Some(why) = record::min_gate_refusal(min_gate.as_deref(), env!("CARGO_PKG_VERSION")) {
        land_end(jm, out, 1, Some(&why), started);
    }
    if min_gate.is_none() && a.min_gate.is_none() {
        warnings.push(format!(
            "place {place} has no ServerStorage.{}, so a gate older than the landed record (before 0.4.0) can still push over landed code without looking. Once everyone who pushes to it has updated gate, land once with --min-gate {}",
            record::MIN_GATE_ATTR,
            env!("CARGO_PKG_VERSION")
        ));
    }

    gate::trace::took(started, || "land: record read + lease".into());
    // 2. Layer 2's settle wait: Team Create may carry another PC's lease over ours a moment late.
    if !a.dry_run {
        let settle = std::env::var("GATE_LAND_SETTLE_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2000u64);
        std::thread::sleep(Duration::from_millis(settle));
        let res = record_job(a.port, place, &json!([{"op": "landRead", "names": [&lease_name]}])).unwrap_or_else(|e| finish_err(jm, 1, e));
        let now = res[0]["values"][&lease_name].as_str().map(String::from);
        if record::parse_lease(now.as_deref()).map(|l| l.land_id) != Some(land_id.clone()) {
            HELD_LEASE.lock().unwrap().take(); // not ours to give back
            let why = format!("another land into place {place} took the lease at the same moment ({}); nothing was pushed. Land again", lease_words(now.as_deref()));
            land_end(jm, out, 2, Some(&why), started);
        }
    }

    gate::trace::took(started, || "land: settle checked".into());
    // 2b. Another repo's code is landed here and this repo has no record: a land (even --init)
    // would put this repo's code over it. Refused by name (plugins before 0.6.0 don't list).
    let others: Vec<String> = landed_names
        .as_array()
        .map(|l| l.iter().filter_map(Value::as_str).filter(|n| *n != landed_name).map(String::from).collect())
        .unwrap_or_default();
    if raw_record.is_none() && !others.is_empty() {
        let ids: Vec<&str> = others.iter().map(|n| n.trim_start_matches("GateLanded_")).collect();
        let why = format!(
            "place {place} is landed from another repo ({}), not from this one ({repo_id}); landing would put this repo's code over it. Land from a clone of that repo instead. If this repo really replaces it, the person removes ServerStorage.{} in Studio first",
            ids.join(", "),
            others.join(", ServerStorage.")
        );
        land_end(jm, out, 2, Some(&why), started);
    }

    // 3. What the land goes on top of: the place's record, else (no record yet) the local ref.
    let local = repo.landed(place).unwrap_or_else(|e| finish_err(jm, 1, e));
    let previous = match record::parse_record(raw_record.as_deref()) {
        Ok(Some(rec)) if gate::land::is_sha(&rec.sha) => Some(Previous { sha: rec.sha.to_lowercase(), from: PreviousFrom::Place, who: Some(rec.who()) }),
        Ok(Some(_)) | Err(_) if !a.force => {
            let why = format!(
                "the place's ServerStorage.{landed_name} isn't a landed record gate can read ({:?}). Remove that attribute in Studio and land again with --init, or (with the person's yes) --force",
                raw_record.as_deref().unwrap_or("")
            );
            land_end(jm, out, 1, Some(&why), started);
        }
        Ok(Some(_)) | Err(_) => None,
        Ok(None) => local.clone().map(|sha| Previous { sha, from: PreviousFrom::LocalRef, who: None }),
    };
    out["previous"] = json!(previous.as_ref().map(|p| &p.sha));
    out["previousFrom"] = json!(previous.as_ref().map(|p| p.from.word()));
    // A landed commit this clone lacks: fetch the remotes once before deciding (Layer 1).
    let mut fetched = false;
    if let Some(p) = previous.as_ref().filter(|p| !repo.has_commit(&p.sha)) {
        match gate::land::fetch_remotes(&repo.here) {
            Ok(f) => fetched = f,
            Err(e) => warnings.push(format!("the place's record names {}, which this clone lacks, and fetching the remotes failed: {e}", short(&p.sha))),
        }
        out["fetched"] = json!(fetched);
    }
    let verdict = gate::land::guard(&repo, place, &a.branch, &main, previous.as_ref(), a.init, a.force, fetched).unwrap_or_else(|e| finish_err(jm, 1, e));
    out["ancestry"] = json!(verdict.word());
    if let Verdict::Refused(why) = &verdict {
        out["warnings"] = json!(warnings);
        land_end(jm, out, 2, Some(why), started);
    }
    // Already landed: the place's own record names main's tip, so the place holds it (or someone
    // changed it since by hand, which a re-land wouldn't merge either). Nothing to build or push.
    let rel_s = rel.to_string_lossy().replace('\\', "/");
    let record_project = record::parse_record(raw_record.as_deref()).ok().flatten().and_then(|r| r.project);
    // World units (W4): what main declares, what the record stamps, which need a land.
    let units = if a.code_only {
        vec![]
    } else {
        gate::world::land::units_at(&repo, &main, &rel_s).unwrap_or_else(|e| finish_err(jm, 1, format!("{} {}: {e}", a.branch, short(&main))))
    };
    // Terrain boxes (W7-land): what main declares, what the record stamps, which need a land.
    let tip = if a.code_only { None } else { terrain_land::tip_at(&repo, &main, &rel_s).unwrap_or_else(|e| finish_err(jm, 1, e)) };
    let mut replace = match terrain_land::split_replace(a.replace.as_deref(), &units, tip.as_ref()) {
        Ok(r) => r,
        Err(e) => land_end(jm, out, 1, Some(&e), started),
    };
    // `--take-ours terrain:<range>`: main's voxels where both sides changed the same one (W8)
    let take_units = match terrain_land::split_take(&a.take_ours, &units, tip.as_ref()) {
        Ok((rest, boxes)) => {
            replace.take = boxes;
            rest
        }
        Err(e) => land_end(jm, out, 1, Some(&e), started),
    };
    if let Err(e) = gate::world::land::check_replace(&units, replace.units.as_deref()) {
        land_end(jm, out, 1, Some(&e), started);
    }
    let take = match gate::world::land::parse_take(&take_units, &units) {
        Ok(t) => t,
        Err(e) => land_end(jm, out, 1, Some(&e), started),
    };
    let stamps = gate::world::land::stamps_of(raw_record.as_deref());
    let pending = gate::world::land::pending(&units, &stamps, replace.units.as_deref(), Some(&repo));
    let read_rec = raw_record.as_deref().and_then(|t| serde_json::from_str::<Value>(t).ok());
    let terrain_stamps = terrain_land::stamps_of(read_rec.as_ref());
    let terrain_pending = terrain_land::pending(tip.as_ref(), &terrain_stamps, &replace);
    let inventory = read_rec.as_ref().and_then(|r| r.pointer("/world/units"));
    if inventory.is_some_and(|v| v.as_object().is_none_or(|o| o.len() != stamps.len())) {
        let why = format!("the place's landed record (ServerStorage's attribute {landed_name}) has entries under world.units this gate can't read; nothing was written. {}", gate::world::retire::RECORD_FIX);
        land_end(jm, out, 2, Some(&why), started);
    }
    let retirement_place = gate::world::retire::Place {
        port: a.port,
        place,
        repo: &repo,
        project: &rel_s,
        record: &landed_name,
        // the last land's code, and this one's once it is pushed
        code: previous.iter().map(|p| p.sha.as_str()).chain([main.as_str()]).collect(),
    };
    let mut retirements = if a.code_only { vec![] } else {
        retirement_place.plan(&stamps, &units, &a.preserve_unit, &a.remove_unit)
            .unwrap_or_else(|e| land_end(jm, out.clone(), 2, Some(&e), started))
    };
    // gate deletes only what this project landed, from a commit main still has. One main lacks may
    // be an adopt on a branch that isn't merged yet, and another project may still have the unit:
    // then main never dropped it, whatever the flags say
    for row in retirements.iter_mut().filter(|r| r.decision != Some("preserve") && r.status != "missing") {
        let from = &stamps[&row.unit].sha;
        let by_hand = format!("gate won't delete it: delete it by hand in the shared Studio (with the person's yes) and land again, or keep it with --preserve-unit {}", row.unit);
        let why = if gate::land::is_sha(from) && !repo.descends(from, &main).unwrap_or(false) {
            let own = row.reason.take().filter(|w| !w.starts_with("choose "));
            format!("it was landed or adopted from {}, which {} doesn't contain. If that is on a branch that isn't merged yet, merge it and land again. Otherwise {}", short(from), a.branch, own.unwrap_or(by_hand))
        } else if let Some(list) = gate::world::land::declared_elsewhere(&repo, &main, &rel_s, &row.unit, &stamps[&row.unit]) {
            format!("it belongs to another project of this repo: {list} in {} still has it. If it should go, take it out there first. --preserve-unit {} leaves it in the place, but then that project's lands don't know it any more either", a.branch, row.unit)
        } else if row.outcome == "planned" && record_project.as_deref() != Some(&rel_s) {
            format!("the last land here came from another project file ({}), so {by_hand}", record_project.as_deref().unwrap_or("not recorded"))
        } else {
            continue;
        };
        row.outcome = "unresolved";
        row.reason = Some(why);
    }
    let nothing_waits = retirements.is_empty() && pending.is_empty() && terrain_pending.is_empty();
    if !pending.is_empty() && a.min_gate.is_none() {
        if let Some(w) = gate::world::land::min_gate_warning(place, min_gate.as_deref()) {
            warnings.push(w);
        }
    }
    // warned on every land (code-only and already-landed included, though an already-landed run
    // writes no record): the risk is the place's, as the next land of a gate older than
    // TERRAIN_GATE rebuilds the record and drops its terrain stamps
    {
        let min = a.min_gate.as_deref().or(min_gate.as_deref());
        if let Some(w) = terrain_land::gate_warning(place, read_rec.as_ref(), !terrain_pending.is_empty(), min) {
            warnings.push(w);
        }
    }
    out["world"] = json!({
        "declared": units.iter().map(|o| &o.decl.id).collect::<Vec<_>>(),
        "owned": units.iter().filter(|o| o.decl.owned).map(|o| &o.decl.id).collect::<Vec<_>>(),
        "pending": pending.iter().map(|o| &o.decl.id).collect::<Vec<_>>(),
        "codeOnly": a.code_only,
        "retirements": retirements,
        "units": [],
    });
    if let Some(t) = &tip {
        out["world"]["terrain"] = json!({
            "declared": t.boxes.iter().map(|b| b.name()).collect::<Vec<_>>(),
            "pending": terrain_pending.boxes.iter().map(|b| b.name()).collect::<Vec<_>>(),
            "slotsPending": terrain_pending.slots,
            "boxes": [],
        });
    }
    if retirements.iter().any(|r| r.outcome == "unresolved") {
        out["state"] = json!("refused");
        land_end(jm, out, 2, Some("unresolved world retirements; nothing written. world.retirements says why for each. With the person's yes for each unit, --remove-unit <id> deletes it from the place and --preserve-unit <id> keeps it there. Delete one by hand only where its reason leaves no other way (and look at what was changed in it first: Git only has the version that landed), then land again. Meanwhile gate land --code-only lands just the code"), started);
    }
    let code_landed = previous.as_ref().is_some_and(|p| already_landed(p, &main, &verdict, record_project.as_deref(), &rel_s, a));
    // main's code is in the place already, but units or terrain wait: land just those.
    let world_only = code_landed && !nothing_waits;
    out["codeAlreadyLanded"] = json!(world_only);
    if let Some(p) = previous.as_ref().filter(|_| code_landed && nothing_waits) {
        // the local ref caches the record: bring it along when another clone landed this main
        // read at step 3; only a land moves it, and this one holds the repo's land lock
        let cache = local.clone();
        if !a.dry_run && cache.as_deref() != Some(main.as_str()) {
            if let Err(e) = repo.set_landed(place, &main, cache.as_deref()) {
                warnings.push(format!("already landed, but couldn't update the local cache {} ({e}); the place's record is what counts", gate::land::landed_ref(place)));
            }
        }
        // the remote's copy of the ref: caught up when this clone last saw it behind the record
        // (a land skipped it, or its push failed); no network call when it's known in step
        if !a.dry_run {
            // the lease first: other PCs' lands needn't wait on this remote
            release_held_lease();
            // the record's `prev`: after a `--force` land whose share was skipped, the remote
            // still holds the commit it replaced (no ancestor of the record); it's behind too
            let rec = raw_record.as_deref().and_then(|t| serde_json::from_str::<Value>(t).ok());
            let replaced = rec.as_ref().and_then(|r| r["prev"].as_str()).map(str::to_string);
            out["refPush"] = share_ref(&repo, place, &main, replaced.as_deref(), true, jm, &mut warnings);
        }
        if !jm {
            for w in &warnings {
                eprintln!("gate: WARNING: {w}");
            }
        }
        out["warnings"] = json!(warnings);
        out["state"] = json!("alreadyLanded");
        out["record"] = raw_record.as_deref().and_then(|t| serde_json::from_str::<Value>(t).ok()).unwrap_or(Value::Null);
        out["landed"] = json!(p.sha);
        land_end(jm, out, 0, None, started);
    }
    // 3a. Built units (design built-units.md D11-D15): main's tree at the tip, before anything is
    // planned or written. A stale or never-built unit of this place refuses the whole land
    // unless --allow-stale names it; other places' only warn (Stephen's decision).
    let built = match gate::world::built::stale_at(&repo.here, &main, &rel_s) {
        Ok(b) => b,
        Err(e) => {
            let why = format!("checking the built units at {} {}: {e}. Nothing was written; fix it and land again", a.branch, short(&main));
            land_end(jm, out, 1, Some(&why), started);
        }
    };
    // the check's own warnings (orphan records, ignored declarations) go out on every exit below
    warnings.extend(built.warnings.iter().cloned());
    let dry = if a.dry_run { "dry run: " } else { "" };
    let this_error = built.this.as_ref().filter(|p| !p.errors.is_empty()).map(|p| (p.project_rel.clone(), p.errors.join("; ")));
    if let Some((project, err)) = &this_error {
        if a.code_only {
            // no unit lands, so what can't be checked only warns (D14)
            warnings.push(format!("--code-only: the built units of {project} in {} {} can't be checked ({err}); no unit lands now, but fix gate.builds or gate-inputs.json before the next land", a.branch, short(&main)));
        } else {
            out["built"] = json!({"stale": [], "allowedStale": a.allow_stale, "otherPlaces": [], "error": err});
            out["warnings"] = json!(warnings);
            let why = format!("{dry}the built units of {project} in {} {} can't be checked: {err}. Nothing was written (code included): fix gate.builds or gate-inputs.json, merge it to {} and land again", a.branch, short(&main), a.branch);
            land_end(jm, out, 1, Some(&why), started);
        }
    }
    let this_builds: Vec<String> = built.this.as_ref().map(|p| p.units.iter().map(|u| u.id.clone()).collect()).unwrap_or_default();
    if let Some(bad) = a.allow_stale.iter().find(|n| !this_builds.contains(n)).filter(|_| this_error.is_none()) {
        let have = if this_builds.is_empty() { "none".to_string() } else { this_builds.join(", ") };
        out["warnings"] = json!(warnings);
        let why = format!("{dry}--allow-stale {bad}: {bad} isn't a built unit of this place in {} (its builds: {have}); nothing was written", a.branch);
        land_end(jm, out, 1, Some(&why), started);
    }
    let mut other_places = vec![];
    for p in &built.others {
        for e in &p.errors {
            warnings.push(format!("{} in {}: its built units can't be checked ({e}); it isn't the place being landed, so this land goes on", p.project_rel, a.branch));
        }
        let ns: Vec<&gate::world::built::UnitStale> = p.not_fresh().collect();
        if !ns.is_empty() {
            let ids: Vec<&str> = ns.iter().map(|u| u.id.as_str()).collect();
            warnings.push(format!(
                "{} has {} built unit(s) stale or never built in {} ({}): not landed here, but rebuild them before that place lands (gate world stale --all-places lists what changed)",
                p.project_rel,
                ns.len(),
                a.branch,
                ids.join(", ")
            ));
        }
        if !ns.is_empty() || !p.errors.is_empty() {
            let mut o = json!({"project": p.project_rel, "units": ns.iter().map(|u| u.json()).collect::<Vec<_>>()});
            if !p.errors.is_empty() {
                o["error"] = json!(p.errors.join("; "));
            }
            other_places.push(o);
        }
    }
    let stale_here: Vec<&gate::world::built::UnitStale> = built.this.as_ref().map(|p| p.not_fresh().collect()).unwrap_or_default();
    out["built"] = if built.any {
        // units of this place whose record gate world stamp wrote (any state): never rebuilt
        let stamped_units: Vec<&gate::world::built::UnitStale> = built.this.as_ref().map(|p| p.units.iter().filter(|u| u.stamped).collect()).unwrap_or_default();
        let stamped: Vec<&str> = stamped_units.iter().map(|u| u.id.as_str()).collect();
        let fresh: Vec<&str> = stamped_units.iter().filter(|u| u.state == gate::world::built::State::Fresh).map(|u| u.id.as_str()).collect();
        let not_fresh: Vec<String> = stamped_units.iter().filter(|u| u.state != gate::world::built::State::Fresh).map(|u| format!("{} {}", u.id, u.state.word())).collect();
        if !fresh.is_empty() {
            warnings.push(format!(
                "{} built unit(s) of this place stand on a record gate world stamp wrote, not on a build ({}): they count as fresh, but nobody rebuilt them; a rebuild in a copy and gate world pull <unit> replaces each stamp",
                fresh.len(),
                fresh.join(", ")
            ));
        }
        if !not_fresh.is_empty() {
            warnings.push(format!(
                "{} built unit(s) of this place have a record gate world stamp wrote and are no longer fresh against it ({}): listed under built.stale like any other; rebuild in a copy and gate world pull <unit>",
                not_fresh.len(),
                not_fresh.join(", ")
            ));
        }
        let mut b = json!({"stale": stale_here.iter().map(|u| u.json()).collect::<Vec<_>>(), "allowedStale": a.allow_stale, "otherPlaces": other_places, "stamped": stamped});
        if let Some((_, err)) = &this_error {
            b["error"] = json!(err);
        }
        b
    } else {
        Value::Null
    };
    let blocking: Vec<&&gate::world::built::UnitStale> = stale_here.iter().filter(|u| !a.allow_stale.contains(&u.id)).collect();
    for u in stale_here.iter().filter(|u| a.allow_stale.contains(&u.id)) {
        warnings.push(format!("--allow-stale: {} lands as built, though it is {} against {} (listed under built.stale)", u.id, u.state.word(), a.branch));
    }
    if !blocking.is_empty() {
        let ids: Vec<&str> = blocking.iter().map(|u| u.id.as_str()).collect();
        if a.code_only {
            warnings.push(format!("--code-only: built unit(s) {} are stale or never built in {}; no unit lands now, but rebuild them before the next land", ids.join(", "), a.branch));
        } else {
            out["warnings"] = json!(warnings);
            if !jm {
                let project = built.this.as_ref().map(|p| p.project_rel.clone()).unwrap_or_default();
                for u in &blocking {
                    eprint!("{}", u.text(&project));
                }
            }
            let n = blocking.len();
            let why = if a.dry_run {
                format!("dry run: a land would refuse: {n} built unit(s) ({}) are stale or never built (listed under built.stale with what changed): rebuild each in your copy with its builder, gate world pull <unit>, commit, merge to {} and land again; --allow-stale <unit> lands one as it is", ids.join(", "), a.branch)
            } else {
                format!("not landed, and nothing written (code included): {n} built unit(s) ({}) are stale (built from inputs {} has changed since) or never built, listed under built.stale with what changed: rebuild each in your copy with its builder, gate world pull <unit>, commit, merge to {} and land again; --allow-stale <unit> lands one as it is", ids.join(", "), a.branch, a.branch)
            };
            land_end(jm, out, 2, Some(&why), started);
        }
    }
    if verdict == Verdict::Forced {
        let w = format!(
            "--force: landing {} {} without checking that it contains the last land ({}); whatever that land delivered and {} lacks is reverted",
            a.branch,
            short(&main),
            previous.as_ref().map(|p| short(&p.sha)).unwrap_or_else(|| "none".into()),
            a.branch
        );
        warnings.push(w);
    }
    // With --json the warnings are in the JSON only (stdout's one object), not stderr too.
    if !jm {
        for w in &warnings {
            eprintln!("gate: WARNING: {w}");
        }
    }
    out["warnings"] = json!(warnings);
    if !jm {
        let what = match (&verdict, &previous) {
            (Verdict::Init, _) => "first land, --init".to_string(),
            (Verdict::Forced, _) => "forced".to_string(),
            (_, Some(p)) if p.sha == main => format!("already landed at {}", short(&p.sha)),
            (_, Some(p)) => match &p.who {
                Some(w) => format!("on top of {}, landed by {w}", short(&p.sha)),
                None => format!("on top of {}", short(&p.sha)),
            },
            _ => String::new(),
        };
        eprintln!("landing {} {} into place {place} ({what})", a.branch, short(&main));
    }

    // 3b. World units: read and plan every one before anything is written (Stephen's 12-04
    // decision): a planned clash refuses the whole land, code included, unless --partial.
    let settle_ms = std::env::var("GATE_LAND_SETTLE_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2000u64);
    let wctx = gate::world::land::LandCtx { port: a.port, place, repo: &repo, tip: &main, landed: previous.as_ref().map(|p| p.sha.as_str()), dry_run: a.dry_run, replace: replace.units.as_deref(), take: &take, settle: settle_ms as f64 / 1000.0, force: a.force };
    let plan = if pending.is_empty() {
        None
    } else {
        match gate::world::land::plan_world(&wctx, &pending, &stamps) {
            Ok(p) => Some(p),
            Err(e) => land_end(jm, out, 1, Some(&format!("reading the world units in the shared place: {e}. Nothing was written (code included); land again once that is fixed, or --code-only to land just the code")), started),
        }
    };
    // keeps the lease ours between terrain jobs
    let renew = || -> Result<(), String> {
        if a.dry_run {
            return Ok(());
        }
        let res = record_job(a.port, place, &json!([lease_op(PUSH_LEASE_SECS)])).map_err(|e| format!("couldn't renew the land lease: {e}"))?;
        if res[0]["ok"] != true {
            HELD_LEASE.lock().unwrap().take();
            return Err(format!("the land lease ran out and another land took it ({})", lease_words(res[0]["value"].as_str())));
        }
        Ok(())
    };
    let tctx = tip.as_ref().map(|tip| terrain_land::Ctx {
        port: a.port,
        place,
        repo: &repo,
        tip,
        landed: previous.as_ref().map(|p| p.sha.as_str()),
        replace: &replace,
        settle: settle_ms as f64 / 1000.0,
        lease: if a.dry_run { Value::Null } else { json!({"name": &lease_name, "landId": &land_id}) },
        renew: &renew,
    });
    // terrain is decided with the units, before the code: a clash refuses the whole land too
    let terrain_plan = match tctx.as_ref().filter(|_| !terrain_pending.is_empty()) {
        None => None,
        Some(t) => match terrain_land::plan(t, &terrain_pending, &terrain_stamps) {
            Ok(p) => Some(p),
            Err(e) => land_end(jm, out, 1, Some(&format!("reading the terrain in the shared place: {e}. Nothing was written (code included); land again once that is fixed, or --code-only to land just the code")), started),
        },
    };
    let refused = WorldCount {
        units: plan.as_ref().map_or(0, |p| p.refused()),
        boxes: terrain_plan.as_ref().map_or(0, |p| p.refused()),
        slots: terrain_plan.as_ref().is_some_and(|p| p.slots_refused()),
    };
    let terrain_unavailable = terrain_plan.as_ref().is_some_and(|p| p.unavailable.is_some());
    if let Some(p) = &terrain_plan {
        put_terrain(&mut out, p.json());
        for w in p.warnings() {
            if !jm {
                eprintln!("gate: WARNING: terrain: {w}");
            }
            out["warnings"].as_array_mut().unwrap().push(json!(format!("terrain: {w}")));
        }
        if let Some(why) = &p.unavailable {
            if !jm {
                eprintln!("gate: WARNING: terrain: {why}");
            }
            out["warnings"].as_array_mut().unwrap().push(json!(format!("terrain: {why}")));
            // nothing else waits: say it and leave the record as it is
            if world_only && pending.is_empty() && !a.dry_run {
                land_end(jm, out, 2, Some(&format!("nothing landed: main's code is in the place already and only terrain waits, but {why}")), started);
            }
        }
    }
    if let Some(p) = &plan {
        out["world"]["units"] = json!(p.units_json());
        // said before anything is written, so a dry run shows them too
        for w in &p.warnings {
            if !jm {
                eprintln!("gate: WARNING: {w}");
            }
            out["warnings"].as_array_mut().unwrap().push(json!(w));
        }
    }
    if refused.any() && !a.partial && !a.dry_run {
        let why = format!(
            "not landed, and nothing written (code included): {} refused ({}, each with what clashes and what to do). Resolve them and land again; --partial lands the rest without them (with the person's yes)",
            refused.counted(),
            refused.listed(),
        );
        land_end(jm, out, 2, Some(&why), started);
    }


    // What the previous land delivered at the top (its record's `roots`), and this land's.
    let prev_rec = raw_record.as_deref().and_then(|t| serde_json::from_str::<Value>(t).ok());
    let prev_roots = prev_rec.as_ref().map(|r| r["roots"].clone()).unwrap_or(Value::Null);
    let prev_root_mounts = prev_rec.as_ref().map(|r| r["rootMounts"].clone()).unwrap_or(Value::Null);
    let mut roots = Value::Null;
    let mut root_mounts = Value::Null;

    gate::trace::took(started, || "land: guard + plan".into());
    // 4. Build (not when only owned units wait: main's code is in the place already).
    if !world_only {
        if let Err(e) = repo.prepare_worktree(place, &main, a.wait.saturating_sub(started.elapsed())) {
            land_end(jm, out, e.code(), Some(&e.text()), started);
        }
        if !in_land.exists() {
            let why = format!("{} {} has no {}: commit the project file to {} (or pass --project with one it has)", a.branch, short(&main), rel.display(), a.branch);
            land_end(jm, out, 1, Some(&why), started);
        }
        let build = gate::land::build_command(&in_land, a.build.as_deref(), &dir).unwrap_or_else(|e| finish_err(jm, 1, e));
        out["build"] = json!(build.command);
        out["buildFrom"] = json!(build.source);
        if let Some(cmd) = &build.command {
            let b = Instant::now();
            eprintln!("building: {cmd}");
            if let Err(e) = gate::land::run_build(cmd, build.dir.as_deref().unwrap_or(in_land.parent().unwrap_or(&dir))) {
                land_end(jm, out, 1, Some(&e), started);
            }
            out["buildMs"] = json!(b.elapsed().as_millis() as u64);
        }
        // a project with properties or data files while older gates may still push here
        if let Ok(d) = gate::project::load(&in_land) {
            roots = json!(gate::deliver::roots(&d));
            root_mounts = json!(gate::deliver::root_mounts(&d));
            let min = a.min_gate.as_deref().or(min_gate.as_deref());
            // and model files or tables while older gates (which skip them) may land here
            for w in [gate::project::props_gate_warning(&d, min), gate::project::models_gate_warning(&d, min)].into_iter().flatten() {
                if !jm {
                    eprintln!("gate: WARNING: {w}");
                }
                out["warnings"].as_array_mut().unwrap().push(json!(w));
            }
        }
    }

    gate::trace::took(started, || "land: worktree + build".into());
    // 5. Renew the lease to cover the push, and check nobody's record went in meanwhile (a
    // long build can outlive the lease).
    if !a.dry_run {
        let ops = json!([lease_op(PUSH_LEASE_SECS), {"op": "landRead", "names": [&landed_name]}]);
        let res = record_job(a.port, place, &ops).unwrap_or_else(|e| finish_err(jm, 1, e));
        if res[0]["ok"] != true {
            HELD_LEASE.lock().unwrap().take();
            let why = format!("the land lease ran out during the build and another land took it ({}); nothing was pushed. Land again", lease_words(res[0]["value"].as_str()));
            land_end(jm, out, 2, Some(&why), started);
        }
        if res[1]["values"][&landed_name].as_str() != raw_record.as_deref() {
            let why = format!("another land recorded itself in place {place} during this land's build; nothing was pushed. Land again (it re-checks against that land)");
            land_end(jm, out, 2, Some(&why), started);
        }
    }

    // 6. Push. Always the real place, never a copy: no `copy`, whatever copies the repo has.
    let (mut merged, code) = if world_only {
        (out.clone(), 0)
    } else {
        let land = json!({"repoId": repo_id, "sha": main, "branch": a.branch, "integrationOwner": a.integration_owner, "check": verdict != Verdict::Forced, "partial": a.partial, "prevRoots": prev_roots, "prevRootMounts": prev_root_mounts, "takeValues": a.take_values, "takeServiceValues": a.take_values});
        let report = push_report(a.port, &in_land, Some(place), None, a.dry_run, jm, false, false, Some(land));
        let code = push_exit(&report);
        // the push's own warnings (a model written but not fingerprinted) join the land's
        let pushed: Vec<Value> = report["warnings"].as_array().cloned().unwrap_or_default();
        let mut merged = report;
        for (k, v) in out.as_object().unwrap() {
            merged[k] = v.clone();
        }
        if let Some(l) = merged["warnings"].as_array_mut() {
            for w in pushed {
                if !jm {
                    if let Some(t) = w.as_str() {
                        eprintln!("gate: WARNING: {t}");
                    }
                }
                l.push(w);
            }
        }
        (merged, code)
    };

    // 7. World units, after the code and under the same lease (gate::world::land).
    let mut new_stamps = stamps.clone();
    let mut world_code = 0;
    let mut world_err: Option<String> = None;
    let mut terrain_changes = if a.code_only { Default::default() } else { terrain_land::forgotten(&repo, &main, tip.as_ref(), &terrain_stamps) };
    let writes = code == 0 && !a.dry_run;
    if writes && !world_only && (plan.is_some() || terrain_plan.is_some()) {
        // the push may have waited long: the lease must still be ours
        let res = match record_job(a.port, place, &json!([lease_op(PUSH_LEASE_SECS)])) {
            Ok(r) => r,
            Err(e) => land_end(jm, merged, 1, Some(&format!("pushed the code, but couldn't renew the land lease: {e}. Land again")), started),
        };
        if res[0]["ok"] != true {
            HELD_LEASE.lock().unwrap().take();
            let why = format!("pushed the code, but the land lease ran out meanwhile and another land took it ({}); no world unit or terrain landed and the record didn't move. Land again", lease_words(res[0]["value"].as_str()));
            land_end(jm, merged, 2, Some(&why), started);
        }
    }
    // Terrain about to be written is marked in the record first: if this land never gets to report
    // on it (killed, a lost job or lease), the next one knows to look. A first land has no record
    // to mark, but its boxes have no stamp either, so they wait anyway.
    let ahead = match (&tctx, &terrain_plan) {
        (Some(t), Some(p)) if writes => p.ahead(t, &terrain_stamps),
        _ => Default::default(),
    };
    // what the place's record holds from here on
    let (mut raw_record, mut prev_rec) = (raw_record, prev_rec);
    if let (false, Some(mut rec)) = (ahead.is_empty(), prev_rec.clone()) {
        terrain_land::put(&mut rec, &ahead);
        let ops = json!([lease_op(PUSH_LEASE_SECS), {"op": "landRecord", "name": &landed_name, "expect": raw_record, "value": rec, "lease": &lease_name, "landId": &land_id}]);
        let before = if world_only { "nothing landed" } else { "pushed the code, but no world unit or terrain landed and the record didn't move" };
        let res = record_job(a.port, place, &ops)
            .unwrap_or_else(|e| land_end(jm, merged.clone(), 1, Some(&format!("{before}: couldn't note in the place's record which terrain is about to be written: {e}. Land again")), started));
        if let Some(no) = [&res[0], &res[1]].into_iter().find(|r| r["ok"] != true) {
            HELD_LEASE.lock().unwrap().take();
            let why = format!("{before}: another land got in meanwhile ({}). Land again: it re-checks against that land", no["reason"].as_str().unwrap_or("the land lease ran out"));
            land_end(jm, merged, 2, Some(&why), started);
        }
        raw_record = res[1]["value"].as_str().map(String::from);
        prev_rec = raw_record.as_deref().and_then(|t| serde_json::from_str::<Value>(t).ok());
    }
    if let Some(plan) = plan.filter(|_| writes) {
        let o = gate::world::land::write_world(&wctx, plan, &units, &stamps);
        merged["world"]["units"] = json!(o.units);
        for w in o.warnings {
            if !jm {
                eprintln!("gate: WARNING: {w}");
            }
            merged["warnings"].as_array_mut().unwrap().push(json!(w));
        }
        new_stamps = o.stamps;
        world_code = o.code;
        if let Some(e) = o.error {
            // not the code push's "done", whatever the record step below says
            merged["state"] = json!("failed");
            world_err = Some(format!("{e} (under world.units: `unknown` units may have been written or not)"));
        }
    }
    // Terrain last, so a unit that stands on it never waits for a box. One lost job is enough:
    // after the units' no box is tried.
    if let (Some(t), Some(plan)) = (&tctx, terrain_plan.filter(|_| writes)) {
        let blocked = world_err.as_ref().map(|e| format!("not tried: the world units failed before it ({e}). Nothing of this box was written; land again"));
        let o = terrain_land::write(t, plan, &terrain_stamps, blocked);
        put_terrain(&mut merged, o.v);
        for w in o.warnings {
            if !jm {
                eprintln!("gate: WARNING: {w}");
            }
            merged["warnings"].as_array_mut().unwrap().push(json!(w));
        }
        terrain_changes.extend(o.changes);
        world_code = world_code.max(o.code);
        if let Some(e) = o.error {
            merged["state"] = json!("failed");
            world_err.get_or_insert(format!("{e} (under world.terrain: `unknown` boxes may have been written or not)"));
        }
    }

    if a.dry_run && merged["wholeRefused"] == true {
        land_end(jm, merged, 2, Some("dry run: a land would refuse whole and write nothing because of what is listed under refused (see agents.md \"What to do about a refusal\" and \"Provenance\"); --partial would land the rest"), started);
    }
    if a.dry_run && code == 0 && refused.any() {
        let (what, at) = (refused.what(), refused.listed());
        let why = if a.partial {
            format!("dry run: the {what} marked refused ({at}) wouldn't land; with --partial the rest would")
        } else {
            format!("dry run: a land would refuse whole and write nothing: the {what} marked refused ({at}) clash with the shared place; --partial would land the rest")
        };
        land_end(jm, merged, 2, Some(&why), started);
    }
    if a.dry_run && code == 0 && terrain_unavailable {
        land_end(jm, merged, 2, Some("dry run: code and units would land, the terrain wouldn't (under world.terrain, with why)"), started);
    }
    if a.dry_run || code != 0 {
        let whole = merged["wholeRefused"] == true;
        let provenance = merged["provenanceRefused"].as_u64().unwrap_or(0);
        let why = (code == 2 && !a.dry_run).then(|| if whole && provenance == 0 {
            format!(
                "not landed, and nothing written (code included): {n} item(s) listed under refused clash with Studio or can't be written. See agents.md \"What to do about a refusal\", resolve them and land again; --partial lands the rest without them (with the person's yes)",
                n = merged["refused"].as_array().map_or(0, Vec::len),
            )
        } else if whole {
            format!(
                "not landed, and nothing written: {n} script(s) listed under refused were landed from history {branch} {} lacks (another repo, a commit this clone doesn't have, or a land {branch} doesn't contain); landing would revert them. Merge that land into {branch} and land again; --partial lands the rest without them (with the person's yes)",
                short(&main),
                n = merged["refused"].as_array().map_or(0, Vec::len),
                branch = a.branch
            )
        } else {
            format!(
                "not landed: Studio kept some scripts (refused or not applied, listed above), so the place's record stays at {}. See agents.md \"What to do about a refusal\", then land again",
                previous.as_ref().map(|p| short(&p.sha)).unwrap_or_else(|| "nothing".into())
            )
        });
        land_end(jm, merged, code, why.as_deref(), started);
    }

    // The dropped units, last: nothing is deleted in a land that couldn't write the rest, or after
    // one that couldn't be settled.
    let mut stop = (world_code != 0 || world_err.is_some()).then(|| "another world unit or terrain box of this land didn't land (see world.units and world.terrain)".to_string());
    let lease = json!({"name":lease_name,"landId":land_id,"record":raw_record});
    for row in &mut retirements {
        let settled = match &stop {
            Some(why) => Err(format!("not tried: {why}")),
            None => renew().and_then(|_| retirement_place.finish(row, &stamps[&row.unit], &lease)),
        };
        match settled {
            Ok(()) => {
                new_stamps.remove(&row.unit);
            }
            Err(e) => {
                row.outcome = "unresolved";
                row.reason = Some(e);
                stop.get_or_insert_with(|| format!("{} before it couldn't be settled", row.unit));
            }
        }
    }
    merged["world"]["retirements"] = json!(retirements);
    let waiting: Vec<_> = retirements.iter().filter(|r| r.outcome == "unresolved").collect();
    // (only their flags again: one for a unit that is settled refuses the land)
    let not_settled = (!waiting.is_empty()).then(|| {
        let flags: String = waiting.iter().filter_map(|r| Some(format!(" --{}-unit {}", r.decision?, r.unit))).collect();
        let names = waiting.iter().map(|r| r.unit.as_str()).collect::<Vec<_>>().join(", ");
        format!("not settled yet: {names} (world.retirements says why). Land again{}{flags}", if flags.is_empty() { "" } else { " with" })
    });
    if not_settled.is_some() && merged["state"] != "failed" {
        merged["state"] = json!("incomplete");
    }

    // 8. Record the land in the place (only while the lease is ours and the record is what we
    // read), give the lease back, then the local cache. A land of owned units only keeps the
    // record's `prev` (the code didn't move).
    let prev = if world_only {
        raw_record.as_deref().and_then(|t| serde_json::from_str::<Value>(t).ok()).map(|r| r["prev"].clone()).unwrap_or(Value::Null)
    } else {
        json!(previous.as_ref().map(|p| &p.sha))
    };
    // the keys this land owns; the record as read gives the rest (a newer gate's fields pass
    // through: gate::world::land::next_record)
    let mut owned = json!({
        "sha": main, "prev": prev, "branch": a.branch,
        "by": {"machine": machine}, "gate": env!("CARGO_PKG_VERSION"), "landId": land_id, "project": rel_s,
    });
    let (mut roots, mut root_mounts) = if roots.is_null() { (prev_roots.clone(), prev_root_mounts.clone()) } else { (roots, root_mounts) };
    // previous roots the project dropped that still have something in the place (serve's
    // pendingRoots) stay roots, so a later land finishes deleting them
    for r in merged["pendingRoots"].as_array().into_iter().flatten() {
        match roots.as_array_mut() {
            Some(l) if !l.contains(r) => l.push(r.clone()),
            Some(_) => {}
            None => roots = json!([r]),
        }
        // a pending former $path stays one, so it is still reported next time
        if prev_root_mounts.as_array().is_some_and(|m| m.contains(r)) {
            match root_mounts.as_array_mut() {
                Some(l) if !l.contains(r) => l.push(r.clone()),
                Some(_) => {}
                None => root_mounts = json!([r]),
            }
        }
    }
    if !roots.is_null() {
        owned["roots"] = roots;
    }
    if !root_mounts.is_null() {
        owned["rootMounts"] = root_mounts;
    }
    let mut value = gate::world::land::next_record(prev_rec.as_ref(), &owned, &new_stamps);
    terrain_land::put(&mut value, &terrain_changes);
    let ops = json!([
        {"op": "landRecord", "name": &landed_name, "expect": raw_record, "value": value, "lease": &lease_name, "landId": &land_id},
        {"op": "landRelease", "name": &lease_name, "landId": &land_id},
    ]);
    let also = world_err.as_ref().map(|e| format!(". Before that the world units failed: {e}")).unwrap_or_default();
    let res = match record_job(a.port, place, &ops) {
        Ok(r) => r,
        Err(e) => land_end(jm, merged, 1, Some(&format!("pushed, but couldn't record the land in the place: {e}. Run gate land again{also}")), started),
    };
    if res[0]["ok"] != true {
        let why = format!(
            "pushed, but couldn't record the land in the place ({}: now {}); another land got in. Run gate land again: it re-checks against that land{also}",
            res[0]["reason"].as_str().unwrap_or("?"),
            res[0]["value"].as_str().unwrap_or("nothing")
        );
        land_end(jm, merged, 1, Some(&why), started);
    }
    if res[1]["ok"] == true {
        HELD_LEASE.lock().unwrap().take();
    }
    merged["record"] = res[0]["value"].as_str().and_then(|t| serde_json::from_str::<Value>(t).ok()).unwrap_or(Value::Null);
    merged["landed"] = json!(main);
    // The local ref is a cache of the record: move it from whatever it holds.
    let cache = local.clone();
    if let Err(e) = repo.set_landed(place, &main, cache.as_deref()) {
        let w = format!("landed, but couldn't update the local cache {} ({e}); the place's record is what counts", gate::land::landed_ref(place));
        if !jm {
            eprintln!("gate: WARNING: {w}");
        }
        merged["warnings"].as_array_mut().unwrap().push(json!(w));
    }
    // The shared remote's copy of the ref (a `git log` of lands): only once the landed commit is
    // on the remote, never over a later land; a warning at worst, the record is what counts.
    // land_end shares it last: after the lease is given back, GateMinGate is set and the
    // ProceduralModels are repaired, so a slow remote delays none of them.
    *PENDING_SHARE.lock().unwrap() = Some(PendingShare { repo: repo.clone(), place, record: main.clone(), replaced: previous.as_ref().map(|p| p.sha.clone()) });
    if let Some(m) = &a.min_gate {
        let ops = json!([{"op": "landMinGate", "expect": min_gate, "value": m}]);
        match record_job(a.port, place, &ops) {
            Ok(r) if r[0]["ok"] == true => merged["minGate"] = json!(m),
            Ok(r) => {
                let why = format!("landed, but GateMinGate changed meanwhile (now {}); left as is. Check it in Studio", r[0]["value"].as_str().unwrap_or("nothing"));
                land_end(jm, merged, 1, Some(&why), started);
            }
            Err(e) => land_end(jm, merged, 1, Some(&format!("landed, but couldn't set GateMinGate: {e}")), started),
        }
    }
    // 9. land_end repairs the ProceduralModels Team Create doubled (`regen_after_land`).
    if let Some(e) = world_err {
        let also = not_settled.map(|s| format!(". Dropped units {s}")).unwrap_or_default();
        let why = format!("landed and recorded the code, but not every world unit or terrain box: {e}. Land again: it reads and merges them again{also}");
        land_end(jm, merged, 1, Some(&why), started);
    }
    if world_code != 0 {
        let count = |states: &[&str]| merged["world"]["units"].as_array().into_iter().flatten().filter(|u| u["state"].as_str().is_some_and(|s| states.contains(&s))).count();
        let unfinished = count(&["unfinished"]);
        let n = unfinished + count(&["refused", "notApplied", "unstamped", "changedDuringLand", "contended"]);
        let t = &merged["world"]["terrain"];
        let boxes = t["boxes"].as_array().into_iter().flatten().filter(|b| terrain_land::unclean(b["state"].as_str())).count();
        let left = WorldCount { units: n, boxes, slots: terrain_land::unclean(t["slots"]["state"].as_str()) };
        let next = match (n - unfinished, unfinished) {
            (0, 0) => "tries the ones not stamped again",
            (_, 0) => "merges the ones not stamped again",
            (0, _) if left.boxes == 0 && !left.slots => "finishes the unfinished",
            (0, _) => "tries the ones not stamped again and finishes the unfinished",
            (_, _) => "merges the ones not stamped again and finishes the unfinished",
        };
        let why = format!(
            "landed {} {}, but {} didn't land cleanly (listed above, {}, each with what to do); the next land {next}{}",
            a.branch,
            short(&main),
            left.counted(),
            left.listed(),
            not_settled.map(|s| format!(". Dropped units {s}")).unwrap_or_default(),
        );
        land_end(jm, merged, 2, Some(&why), started);
    }
    if let Some(s) = not_settled {
        land_end(jm, merged, 1, Some(&format!("landed {} {}, but {s}", a.branch, short(&main))), started);
    }
    land_end(jm, merged, 0, None, started);
}

/// Shares `refs/gate/landed/<place>` with the repo's remote (`origin`, or the only one) after a
/// land recorded `record` (or found it already landed: `already`), through `land::share_landed`.
/// Returns the land JSON's `refPush` (null without a remote); a skip prints a one-line note,
/// anything that went wrong becomes a warning in `warnings`. Never changes the exit code.
fn share_ref(repo: &gate::land::Repo, place: u64, record: &str, replaced: Option<&str>, already: bool, jm: bool, warnings: &mut Vec<String>) -> Value {
    use gate::land::RefPush;
    let r = gate::land::landed_ref(place);
    let remote = match gate::land::ref_remote(repo) {
        Ok(Some(remote)) => remote,
        Ok(None) => return Value::Null,
        Err(e) => {
            warnings.push(format!("couldn't list the repo's remotes ({e}), so {r} wasn't shared; the place's record is what counts"));
            return Value::Null;
        }
    };
    let s = gate::land::share_landed(repo, &remote, place, record, replaced, already);
    let mut v = json!({"remote": remote, "before": s.before, "state": s.state.word()});
    if s.retried {
        v["retried"] = json!(true);
    }
    let note = match &s.state {
        RefPush::InStep | RefPush::Pushed => None,
        RefPush::NotOnRemote if s.moved => Some(format!("{r} not shared: {remote}'s branches that held {} moved since this clone last fetched; fetch (push the branch if it isn't there), and the next land shares it", short(record))),
        RefPush::NotOnRemote => Some(format!("{r} not shared: {} isn't on {remote} yet; push the branch and the next land shares it", short(record))),
        RefPush::LeftAsIs(now) => Some(format!("{r} on {remote} left at {}: it isn't behind {} (a later land, or a commit this clone lacks)", short(now), short(record))),
        RefPush::Refused(_) => {
            warnings.push(format!("{r} on {remote} kept changing while gate pushed it, so gate left it as it is; the place's record is what counts, and the next land tries again"));
            None
        }
        RefPush::Failed(e) => {
            warnings.push(format!("couldn't share {r} with {remote} ({e}); the place's record is what counts, and the next land tries again"));
            None
        }
    };
    if let Some(n) = note {
        if !jm {
            eprintln!("gate: note: {n}");
        }
        v["note"] = json!(n);
    }
    v
}

/// Whether a land can stop at once because the place's record already names `main`: only a
/// record read from the place itself (a local ref alone means the place has no record yet, which
/// this land writes) that names this land's project file (a record without one, from an older
/// gate, doesn't count), a plain fast-forward, and nothing asked that needs the land to run
/// (`--again`, `--min-gate`).
fn already_landed(prev: &gate::land::Previous, main: &str, verdict: &gate::land::Verdict, record_project: Option<&str>, project: &str, a: &LandArgs) -> bool {
    prev.from == gate::land::PreviousFrom::Place
        && prev.sha == main
        && record_project == Some(project)
        && *verdict == gate::land::Verdict::FastForward
        && !a.again
        && a.min_gate.is_none()
}

/// Ends `gate land`: one JSON object, or the push text plus a line.
fn land_end(jm: bool, mut out: Value, code: i32, err: Option<&str>, started: Instant) -> ! {
    release_held_lease();
    // Team Create: every Studio may regenerate the ProceduralModels whose Generator module the
    // land changed, doubling their parts. Whatever the land's outcome, once it wrote, repair them
    // (lease given back first; never changes the exit code).
    let port = LAND_PORT.load(std::sync::atomic::Ordering::Relaxed);
    if let Some(place) = out["placeId"].as_u64().filter(|_| port != 0 && out["dryRun"] != true && land_wrote(&out)) {
        regen_after_land(port, place, jm, &mut out);
    }
    // the recorded land's landed ref, last: the lease is back and the place repaired by now
    let share = PENDING_SHARE.lock().ok().and_then(|mut s| s.take());
    if let Some(s) = share {
        let mut ws = vec![];
        out["refPush"] = share_ref(&s.repo, s.place, &s.record, s.replaced.as_deref(), false, jm, &mut ws);
        for w in ws {
            if !jm {
                eprintln!("gate: WARNING: {w}");
            }
            if !out["warnings"].is_array() {
                out["warnings"] = json!([]);
            }
            out["warnings"].as_array_mut().unwrap().push(json!(w));
        }
    }
    // a push report brings its own `state`; a land that pushed no code gets one here
    let pushed = out.get("job").is_some();
    if out.get("state").is_none() {
        out["state"] = json!(land_state(Some(&out), code));
    }
    out["exitCode"] = json!(code);
    out["ms"] = json!(started.elapsed().as_millis() as u64);
    gate::trace::took(started, || format!("land end {code}"));
    if let Some(e) = err {
        out["error"] = json!(e);
    }
    if jm {
        println!("{out}");
    } else if out["state"] == "alreadyLanded" {
        println!(
            "Already landed: {} {} is what place {} records (ServerStorage.GateLanded_{}); nothing pushed. gate land --again pushes it anyway",
            out["branch"].as_str().unwrap_or("main"),
            out["main"].as_str().map(short).unwrap_or_default(),
            out["placeId"].as_u64().unwrap_or(0),
            out["repoId"].as_str().unwrap_or("?")
        );
    } else {
        if pushed {
            print!("{}", push_text(&out, started.elapsed()));
        }
        for r in out["world"]["retirements"].as_array().into_iter().flatten() {
            println!("Retirement {} at {}: {}, {} [{}] {}", r["unit"].as_str().unwrap_or("?"), r["path"].as_str().unwrap_or("?"),
                r["status"].as_str().unwrap_or("?"), r["decision"].as_str().unwrap_or("no decision"),
                r["outcome"].as_str().unwrap_or("?"), r["reason"].as_str().unwrap_or(""));
        }
        if let Some(units) = out["world"]["units"].as_array().filter(|u| !u.is_empty()) {
            println!("World units:");
            print!("{}", gate::world::land::text(units));
        }
        // the slots alone can be what a land changed or refused
        let t = &out["world"]["terrain"];
        let slots = t["slots"]["state"].as_str().is_some_and(|s| s != "unchanged") || t["slots"]["kept"].as_array().is_some_and(|k| !k.is_empty());
        if slots || t["boxes"].as_array().is_some_and(|b| !b.is_empty()) {
            println!("Terrain:");
            print!("{}", gate::world::terrain_cli::text(&out["world"]["terrain"]));
        }
        let branch = out["branch"].as_str().unwrap_or("main").to_string();
        let place = out["placeId"].as_u64().unwrap_or(0);
        let main = out["main"].as_str().map(short).unwrap_or_default();
        if let Some(e) = out["error"].as_str() {
            eprintln!("gate: {e}");
        } else if out["dryRun"] == true {
            println!("Dry run: would land {branch} {main} into place {place} ({}); the landed record not moved", out["ancestry"].as_str().unwrap_or("?"));
        } else if code == 0 {
            println!(
                "Landed {branch} {main} into place {place}; ServerStorage.GateLanded_{} and {} -> {main}",
                out["repoId"].as_str().unwrap_or("?"),
                gate::land::landed_ref(place)
            );
        }
    }
    std::process::exit(code)
}

/// "copy boxes-7" or "place 123", from a push report.
fn target_words(r: &Value) -> String {
    match r["copy"].as_str() {
        Some(c) => format!("copy {c}"),
        None => format!("place {}", r["placeId"]),
    }
}

/// A push report as text.
fn push_text(r: &Value, took: Duration) -> String {
    let project = r["project"].as_str().unwrap_or("?");
    let target = target_words(r);
    let mut out = String::new();
    let merged = r["merged"].as_array().cloned().unwrap_or_default();
    if r["dryRun"] == true {
        out += &format!(
            "Dry run of {project} into {target}: {} ops, {} unchanged, {} would merge with Studio edits (nothing sent)\n",
            r["ops"],
            r["unchanged"],
            merged.len()
        );
        for op in r["plan"].as_array().into_iter().flatten() {
            let kind = match op["op"].as_str().unwrap_or("?") {
                "swap" => format!("swap {} -> {}", op["from"].as_str().unwrap_or("?"), op["to"].as_str().unwrap_or("?")),
                k => k.to_string(),
            };
            let keys: Vec<&str> = op["keys"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let keys = if keys.is_empty() { String::new() } else { format!(" ({})", keys.join(", ")) };
            let file = op["file"].as_str().map(|f| format!(" from {f}")).unwrap_or_default();
            out += &format!("  {kind} {}{keys}{file}\n", op["path"].as_str().unwrap_or("?"));
        }
    } else {
        out += &format!(
            "Pushed {project} into {target}: {} applied, {} unchanged, {} merged with Studio edits ({} ms)\n",
            r["applied"],
            r["unchanged"],
            merged.len(),
            took.as_millis()
        );
    }
    if r["late"] == true {
        out += "  note: Studio reported back after gate had given up on it; these are its real results\n";
    }
    for m in &merged {
        out += &format!("  merged {}\n", m.as_str().unwrap_or("?"));
    }
    let refused = r["refused"].as_array().cloned().unwrap_or_default();
    for x in &refused {
        out += &format!("  refused {}: {}\n", x["path"].as_str().unwrap_or("?"), x["reason"].as_str().unwrap_or(""));
        out += &conflicts_text(x);
    }
    for x in r["kept"].as_array().into_iter().flatten() {
        out += &format!("  kept {}: {}\n", x["path"].as_str().unwrap_or("?"), x["reason"].as_str().unwrap_or(""));
    }
    for x in r["failed"].as_array().into_iter().flatten() {
        out += &format!("  not applied {}: {}\n", x["path"].as_str().unwrap_or("?"), x["reason"].as_str().unwrap_or(""));
    }
    let skipped: Vec<&str> = r["skipped"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if !skipped.is_empty() {
        out += &format!("  not delivered: {}\n", skipped.join(", "));
    }
    let dry = r["dryRun"] == true;
    // a props op that wasn't applied took nothing over (its keys are under not applied)
    let failed: Vec<&str> = r["failed"].as_array().into_iter().flatten().filter_map(|x| x["path"].as_str()).collect();
    for t in r["taken"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if failed.contains(&t.split(" ($properties").next().unwrap_or(t)) {
            continue;
        }
        out += &format!("  {} {t}\n", if dry { "would take over" } else { "took over" });
    }
    if !refused.is_empty() {
        out += "  Refused scripts keep Studio's text, refused instances Studio's values. Take Studio's edit into the project (see the mirror, branch studio/<placeId>), build and push again; --force overwrites Studio and needs the person's yes.\n";
    }
    out
}

/// A refused script's clashes (`conflicts`, from a three-way merge) as text: where each starts
/// in Studio and what base, Studio and git hold there.
fn conflicts_text(x: &Value) -> String {
    let mut out = String::new();
    for c in x["conflicts"].as_array().into_iter().flatten() {
        out += &format!("    clash at Studio line {}:\n", c["line"]);
        for (label, key) in [("base  ", "base"), ("studio", "studio"), ("git   ", "git")] {
            let text = c[key].as_str().unwrap_or("");
            if text.is_empty() {
                out += &format!("      {label} | (nothing)\n");
            }
            for (i, line) in text.lines().enumerate() {
                out += &format!("      {} | {line}\n", if i == 0 { label } else { "      " });
            }
        }
        if c["trimmed"] == true {
            out += "      (trimmed: long sides and lines are cut)\n";
        }
    }
    if let Some(n) = x["moreConflicts"].as_u64().filter(|n| *n > 0) {
        out += &format!("    and {n} more clash{}\n", if n == 1 { "" } else { "es" });
    }
    out
}

/// A tiny HTTP/1.1 client for 127.0.0.1, so the CLI needs no client crate.
/// Who this CLI is, for serve (`requester`: worktree, session, agent, card; design
/// shared-studios.md part 1).
fn requester() -> Value {
    json!(gate::requester::Requester::from_env(std::env::current_dir().ok().as_deref()))
}

fn http(port: u16, method: &str, path: &str, body: Option<Value>) -> std::io::Result<(u16, Value)> {
    // a studio down can wait 15 s for Studio to sign in, then up to 10 s for the kill
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let (code, rest) = gate::http1::request(port, method, path, body.as_bytes(), gate::patience(Duration::from_secs(60)))?;
    Ok((code, serde_json::from_slice(&rest).unwrap_or(Value::Null)))
}

// ---------------------------------------------------------------------------------------------
// Signing in and downloads

fn env_var(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

/// `~/.gate`, or an error that says what to do.
fn gate_home(json_mode: bool) -> PathBuf {
    gate::auth::gate_dir().unwrap_or_else(|| finish_err(json_mode, 1, "can't find your home folder (USERPROFILE/HOME isn't set)"))
}

fn login(client_id: Option<String>, port: u16, json_mode: bool) {
    let dir = gate_home(json_mode);
    let config = gate::auth::config_text(&dir);
    let Some((id, _)) = gate::auth::client_id(client_id.as_deref(), &env_var, config.as_deref()) else {
        finish_err(json_mode, 1, gate::auth::no_client_id_message(port))
    };
    let opts = gate::auth::LoginOptions {
        client: gate::auth::Client { id, secret: gate::auth::stored_secret(&dir, &env_var) },
        port,
        timeout: gate::auth::LOGIN_TIMEOUT,
        scope: gate::auth::SCOPES.into(),
    };
    let store = gate::auth::SystemStore::new(&dir);
    let open = |url: &str| webbrowser::open(url).map_err(|e| e.to_string());
    let say = |m: &str| eprintln!("{m}");
    let t = gate::auth::login(&gate::auth::Endpoints::default(), &opts, &store, &open, &say).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let location = store.location();
    if json_mode {
        println!(
            "{}",
            json!({"signedIn": true, "userId": t.user_id, "name": t.user_name, "displayName": t.display_name, "scope": t.scope,
                   "expiresAt": gate::auth::iso(t.expires_at), "store": location, "exitCode": 0})
        );
    } else {
        println!(
            "Signed in to Roblox{}. Tokens are in {location}; gate renews them by itself (sign in again after 90 days unused).",
            t.user_name.as_deref().map(|n| format!(" as {n}")).unwrap_or_default()
        );
    }
}

fn logout(json_mode: bool) {
    let dir = gate_home(json_mode);
    let store = gate::auth::SystemStore::new(&dir);
    let auth = gate::auth::Auth::stored(gate::auth::Endpoints::default(), &store, &dir, &env_var);
    let (was, revoked) = auth.logout().unwrap_or_else(|e| finish_err(json_mode, 1, format!("couldn't delete the stored sign-in: {e}")));
    if json_mode {
        println!(
            "{}",
            json!({"signedOut": was, "revoked": revoked.as_ref().map(|r| r.is_ok()),
                   "revokeError": revoked.as_ref().and_then(|r| r.as_ref().err()), "exitCode": 0})
        );
    } else if !was {
        println!("gate wasn't signed in.");
    } else {
        match revoked {
            Some(Err(e)) => println!("Signed out: deleted the stored sign-in. Roblox didn't confirm the revoke ({e}); it lapses by itself, or remove gate under Roblox Settings > Security if you want it gone now."),
            _ => println!("Signed out: revoked at Roblox and deleted the stored sign-in."),
        }
    }
}

fn key_lookup<'a>(dir: &Path, env: &'a dyn Fn(&str) -> Option<String>, cred: &'a dyn Fn() -> Option<String>) -> gate::auth::KeyLookup<'a> {
    gate::auth::KeyLookup { env, dotenv: Some(dir.join(".env")), credential: cred }
}

fn whoami(json_mode: bool) {
    let dir = gate_home(json_mode);
    let store = gate::auth::SystemStore::new(&dir);
    let tokens = store.load().unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let cred = gate::auth::read_key_credential;
    let key = gate::auth::find_api_key(&key_lookup(&dir, &env_var, &cred)).map(|(_, source)| source);
    let uses = if tokens.is_some() { Some("oauth") } else if key.is_some() { Some("apiKey") } else { None };
    let code = if uses.is_some() { 0 } else { 1 };
    if json_mode {
        let mut v = json!({
            "signedIn": tokens.is_some(),
            "uses": uses,
            "apiKey": key.as_ref().map(|s| match s {
                gate::auth::KeySource::DotEnv(p) => json!({"source": s.tag(), "path": p.display().to_string()}),
                _ => json!({"source": s.tag()}),
            }),
            "exitCode": code,
        });
        if let Some(t) = &tokens {
            v["userId"] = json!(t.user_id);
            v["name"] = json!(t.user_name);
            v["displayName"] = json!(t.display_name);
            v["scope"] = json!(t.scope);
            v["clientId"] = json!(t.client_id);
            v["accessTokenExpiresAt"] = json!(gate::auth::iso(t.expires_at));
            v["refreshTokenExpiresAt"] = json!(t.refresh_token.as_ref().map(|_| gate::auth::iso(t.refreshed_at + gate::auth::REFRESH_LIFETIME)));
            v["store"] = json!(store.location());
        }
        if code != 0 {
            v["error"] = json!(gate::auth::NO_CREDENTIAL);
        }
        println!("{v}");
    } else {
        match &tokens {
            Some(t) => {
                let now = gate::auth::now();
                let access = if t.expires_at > now {
                    format!("access token good for {} more minutes", (t.expires_at - now) / 60)
                } else {
                    "access token expired (renewed on next use)".to_string()
                };
                println!(
                    "Signed in to Roblox as {} (user {}); {access}; sign-in lasts until {} unless used. Stored in {}.",
                    t.user_name.as_deref().unwrap_or("?"),
                    t.user_id.as_deref().unwrap_or("?"),
                    gate::auth::iso(t.refreshed_at + gate::auth::REFRESH_LIFETIME),
                    store.location()
                );
            }
            None => println!("Not signed in to Roblox (gate login signs in)."),
        }
        match &key {
            Some(s) if tokens.is_some() => println!("API key: {} (used only when the sign-in can't be renewed).", s.describe()),
            Some(s) => println!("API key: {} (downloads use it).", s.describe()),
            None => println!("API key: none."),
        }
        if code != 0 {
            eprintln!("gate: {}", gate::auth::NO_CREDENTIAL);
        }
    }
    std::process::exit(code);
}

/// [`credential`] without exiting: the error says how to get one.
fn try_credential() -> Result<(gate::auth::Endpoints, gate::auth::Credential), String> {
    let dir = gate::auth::gate_dir().ok_or("can't find your home folder (USERPROFILE/HOME isn't set)")?;
    let store = gate::auth::SystemStore::new(&dir);
    let ep = gate::auth::Endpoints::default();
    let auth = gate::auth::Auth::stored(ep.clone(), &store, &dir, &env_var);
    let cred_reader = gate::auth::read_key_credential;
    let warn = |m: &str| eprintln!("gate: {m}");
    let cred = gate::auth::resolve(&auth, &key_lookup(&dir, &env_var, &cred_reader), &warn)?;
    Ok((ep, cred))
}

/// The credential downloads use (sign-in, else API key), or exit 1 saying how to get one.
fn credential(json_mode: bool) -> (gate::auth::Endpoints, gate::auth::Credential) {
    let dir = gate_home(json_mode);
    let store = gate::auth::SystemStore::new(&dir);
    let ep = gate::auth::Endpoints::default();
    let auth = gate::auth::Auth::stored(ep.clone(), &store, &dir, &env_var);
    let cred_reader = gate::auth::read_key_credential;
    let warn = |m: &str| eprintln!("gate: {m}");
    let cred = gate::auth::resolve(&auth, &key_lookup(&dir, &env_var, &cred_reader), &warn).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    (ep, cred)
}

fn place_download(place: u64, version: Option<u64>, output: Option<PathBuf>, json_mode: bool) {
    let started = Instant::now();
    let (ep, cred) = credential(json_mode);
    let out = output.unwrap_or_else(|| gate::place::default_file(place, version));
    match gate::place::download(&ep, &cred, place, version, &out) {
        Ok(d) => {
            let file = std::fs::canonicalize(&d.file).unwrap_or(d.file.clone());
            let file = file.to_string_lossy().trim_start_matches(r"\\?\").to_string();
            if json_mode {
                println!(
                    "{}",
                    json!({"placeId": place, "version": version, "file": file, "bytes": d.bytes, "format": d.format,
                           "auth": cred.kind(), "as": cred.describe(),
                           "latest": d.latest.as_ref().map(|l| json!({"version": l.version, "createTime": l.create_time})),
                           "exitCode": 0, "ms": started.elapsed().as_millis() as u64})
                );
            } else {
                let which = match version {
                    Some(n) => format!("version {n}"),
                    None => "the latest save".to_string(),
                };
                println!("Downloaded place {place} ({which}) to {file}: {} KB, {} ({}).", d.bytes.div_ceil(1024), d.format, cred.describe());
                if let Some(l) = &d.latest {
                    println!("  newest saved version: {}{}", l.version, l.create_time.as_deref().map(|t| format!(", saved {t}")).unwrap_or_default());
                }
            }
        }
        Err(e) => finish_err(json_mode, e.exit_code(), e),
    }
}

// ---------------------------------------------------------------------------------------------
// Copies

/// The place a copy is made of: `--place`, else the project's one `servePlaceIds` entry.
fn copy_place(place: Option<u64>, project: Option<&Path>) -> Result<u64, String> {
    if let Some(p) = place {
        return Ok(p);
    }
    let project = match project {
        Some(p) if !p.exists() => return Err(format!("project file {} doesn't exist. Pass --project <file>, or --place <placeId>", p.display())),
        Some(p) => p.to_path_buf(),
        None => {
            let d = PathBuf::from("default.project.json");
            if !d.exists() {
                return Err("which place? There's no default.project.json here: pass --place <placeId> (the number in the place's URL), or --project <file> whose servePlaceIds lists it".into());
            }
            d
        }
    };
    match gate::project::serve_place_ids(&project)?.as_slice() {
        [] => Err(format!("{} has no servePlaceIds: pass --place <placeId>, or add \"servePlaceIds\": [<placeId>] to it", project.display())),
        [one] => Ok(*one),
        many => Err(format!("{} lists several places {many:?}: pass --place <one of them>", project.display())),
    }
}

use gate::copies::{copy_json, display_path};

/// [`gate::copies::Copies::ensure_base`] against Roblox, with the base's save time (`saved`, for
/// `behindSecs`) when it is the newest version Roblox listed. An older `--version` has none.
fn base_for(
    copies: &gate::copies::Copies,
    ep: &gate::auth::Endpoints,
    cred: &gate::auth::Credential,
    place: u64,
    want: Option<u64>,
) -> Result<gate::copies::Base, gate::place::DownloadError> {
    let seen: std::cell::RefCell<Option<gate::place::VersionInfo>> = Default::default();
    let latest = || {
        let v = gate::place::latest_version(ep, cred, place);
        seen.replace(v.clone());
        v.map(|v| v.version)
    };
    let download = |want: Option<u64>, tmp: &Path| {
        gate::place::download(ep, cred, place, want, tmp).map(|d| {
            if d.latest.is_some() {
                seen.replace(d.latest.clone());
            }
            d.latest.map(|l| l.version)
        })
    };
    let mut base = copies.ensure_base(place, want, &latest, &download)?;
    base.saved = seen.into_inner().filter(|i| Some(i.version) == base.version).and_then(|i| i.create_time);
    Ok(base)
}

fn copy_new(id: Option<String>, place: Option<u64>, project: Option<PathBuf>, version: Option<u64>, tests: bool, json_mode: bool) {
    let started = Instant::now();
    let copies = gate::copies::Copies::open().unwrap_or_else(|e| finish_err(json_mode, 1, e));
    // a bad or taken --id fails before any download
    if let Some(id) = &id {
        gate::copies::check_user_id(id).unwrap_or_else(|e| finish_err(json_mode, 1, e));
        if copies.get(id).unwrap_or_else(|e| finish_err(json_mode, 1, e)).is_some() || copies.dir(id).exists() {
            finish_err(json_mode, 1, format!("a copy named {id} already exists. Use it, remove it first (gate copy rm {id}), or pick another --id"));
        }
    }
    let place = copy_place(place, project.as_deref()).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let cwd = std::env::current_dir().unwrap_or_else(|e| finish_err(json_mode, 1, format!("can't read the current folder: {e}")));
    let (worktree, commit) = gate::copies::worktree_of(&cwd);
    let folder = worktree.as_deref().unwrap_or(&cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();

    let (ep, cred) = credential(json_mode);
    let base = base_for(&copies, &ep, &cred, place, version).unwrap_or_else(|e| finish_err(json_mode, e.exit_code(), e));
    // The project serve pushes into the copy when its Studio first connects.
    let first_project = project.clone().or_else(|| Some(PathBuf::from("default.project.json"))).filter(|p| p.is_file()).and_then(|p| gate::server::canonical(&p).ok());
    let req = gate::copies::NewCopy { id, default_id: gate::copies::sanitize_id(&folder), place, worktree, commit, project: first_project, made_by: Some(gate::requester::Requester::from_env(std::env::current_dir().ok().as_deref())) };
    let c = copies.create_with(&req, &base, tests).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    if json_mode {
        let mut v = copy_json(&c);
        v["baseFile"] = json!(display_path(&base.file));
        v["cached"] = json!(base.cached);
        v["live"] = json!(false);
        v["fidelity"] = json!("full");
        v["auth"] = json!(cred.kind());
        v["exitCode"] = json!(0);
        v["ms"] = json!(started.elapsed().as_millis() as u64);
        println!("{v}");
    } else {
        let which = match (base.version, version) {
            (Some(n), Some(_)) => format!("version {n}"),
            (Some(n), None) => format!("latest save, version {n}"),
            (None, _) => "latest save".to_string(),
        };
        println!(
            "Made copy {} of place {place} ({which}, {}): {}",
            c.id,
            if base.cached { "cached" } else { "downloaded" },
            display_path(&c.file)
        );
        println!("  Studio shows it as {}. Remove it with gate copy rm {} when done.", c.studio_name(), c.id);
    }
}

/// The copy list: from the running serve, else from the registry (no serve: every copy is
/// down; test places are never stale there, since only a serve knows whether its run is live).
fn copies_now(json_mode: bool, port: u16) -> Value {
    match http(port, "GET", "/gate/copies", None) {
        Ok((200, v)) => v,
        Ok((code, v)) if !old_serve(code, &v) => finish_err(json_mode, 1, v.get("error").and_then(Value::as_str).map(String::from).unwrap_or(format!("gate serve answered {code}"))),
        // No serve (or one older than copies): no copy Studio runs, so every copy is down (or orphan).
        _ => {
            let copies = gate::copies::Copies::open().unwrap_or_else(|e| finish_err(json_mode, 1, e));
            let reg = copies.load().unwrap_or_else(|e| finish_err(json_mode, 1, e));
            let budget = gate::studios::Config::load(&copies.home).map(|c| c.budget).unwrap_or_default();
            let list: Vec<Value> = reg
                .copies
                .iter()
                .map(|c| {
                    let mut v = copy_json(c);
                    v["state"] = json!(gate::studios::resting_state(c).as_str());
                    v["pid"] = Value::Null;
                    v["ramMb"] = Value::Null;
                    v["idleSecs"] = Value::Null;
                    // a test place counts as live here: a serve on another port may be running
                    // it, and serve start removes the ones a dead serve left
                    v["stale"] = json!(gate::studios::is_stale(c, true));
                    v
                })
                .collect();
            let room = gate::runner::free_ram_mb().ok().map(|f| gate::runner::room(&budget, f, &[]));
            json!({"copies": list, "budget": gate::studios::budget_json(&budget, 0, 0, room), "serve": false})
        }
    }
}

fn copy_list(json_mode: bool, port: u16) {
    let mut v = copies_now(json_mode, port);
    if json_mode {
        v["exitCode"] = json!(0);
        println!("{v}");
        return;
    }
    if v["copies"].as_array().is_none_or(Vec::is_empty) {
        println!("No copies. gate copy new makes one (from a worktree whose project lists the place, or with --place).");
        print!("{}", signed_out_line(&v));
        return;
    }
    print!("{}", copies_text(&v));
    if v["serve"] == false {
        println!("(no gate serve on 127.0.0.1:{port}, so no copy Studio is running; gate studio up needs one)");
    }
}

/// Where a stopped or removed copy's auto-recovery files are now.
fn recovery_line(to: &str) -> String {
    format!("Studio's auto-recovery files of it are in {to} (gate deletes them after {} days without changes).", gate::recovery::KEEP_DAYS)
}

fn copy_rm(id: &str, json_mode: bool, port: u16) {
    // A Studio gate started holds the file: stop it through serve first. No serve means none runs.
    let (mut stopped, mut recovery) = (false, None);
    match http(port, "POST", "/gate/studio/down", Some(json!({"id": id, "requester": requester()}))) {
        Ok((200, v)) => {
            stopped = v["stopped"] == true;
            recovery = v["recoveryMoved"].as_str().map(String::from);
        }
        Ok((code, v)) if !old_serve(code, &v) => finish_err(
            json_mode,
            1,
            format!("gate serve couldn't stop copy {id}'s Studio ({code}: {}). Try gate studio down {id}", v.get("error").and_then(Value::as_str).unwrap_or("?")),
        ),
        _ => {}
    }
    let copies = gate::copies::Copies::open().unwrap_or_else(|e| finish_err(json_mode, 1, e));
    match copies.remove_saying(id) {
        Ok((c, cleared)) => {
            let recovery = cleared.to.as_deref().map(display_path).or(recovery);
            if json_mode {
                println!("{}", json!({"id": c.id, "removed": true, "stoppedStudio": stopped, "file": display_path(&c.file), "recoveryMoved": recovery, "recoveryKept": cleared.kept, "exitCode": 0}));
            } else {
                let how = if stopped { "Stopped its Studio and removed" } else { "Removed" };
                println!("{how} copy {} ({}).", c.id, display_path(&copies.dir(&c.id)));
                if let Some(to) = recovery {
                    println!("  {}", recovery_line(&to));
                }
                if let Some(kept) = cleared.kept {
                    println!("  Its auto-recovery files stay in {kept}");
                }
            }
        }
        Err(e) => finish_err(json_mode, 1, e),
    }
}

/// `gate copy refresh <id> --paths ...` (`gate::world::refresh`): no download, no restart;
/// the source is the live shared place (roadmap D18). Exits.
fn copy_refresh_paths(entry: &gate::copies::CopyEntry, paths: &[String], force: bool, json_mode: bool, port: u16) -> ! {
    // the project whose world declares the units: the copy's own, else its worktree's default
    let project = entry
        .project
        .clone()
        .filter(|p| p.is_file())
        .or_else(|| entry.worktree.as_ref().map(|w| w.join("default.project.json")).filter(|p| p.is_file()))
        .or_else(|| Some(PathBuf::from("default.project.json")).filter(|p| p.is_file()));
    let ask = gate::world::refresh::Ask { port, copy: &entry.id, place: entry.source_place, project, items: paths, force };
    let out = gate::world::refresh::refresh_paths(&ask);
    gate::world::cli::release_holds();
    if json_mode {
        println!("{}", out.v);
    } else if out.code == 0 {
        print!("{}", out.text);
    } else {
        eprint!("{}", out.text);
        if !out.text.ends_with('\n') {
            eprintln!();
        }
    }
    std::process::exit(out.code);
}

fn copy_refresh(id: &str, paths: &[String], force: bool, json_mode: bool, port: u16) {
    let started = Instant::now();
    if force && paths.is_empty() {
        finish_err(json_mode, 1, "--force goes with --paths (it replaces units edited in the copy); a plain gate copy refresh rebuilds the whole copy anyway");
    }
    let copies = gate::copies::Copies::open().unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let entry = match copies.get(id) {
        Ok(Some(e)) => e,
        Ok(None) => finish_err(json_mode, 1, format!("no copy {id}. gate copy list shows the copies there are; gate copy new makes one")),
        Err(e) => finish_err(json_mode, 1, e),
    };
    if gate::testrun::is_test(&entry) {
        finish_err(json_mode, 1, format!("{id} is a gate test place, made and removed by its run: there is nothing to refresh"));
    }
    if !paths.is_empty() {
        copy_refresh_paths(&entry, paths, force, json_mode, port);
    }
    let place = entry.source_place;
    // The download first: one that fails leaves the copy and its Studio as they were.
    let (ep, cred) = credential(json_mode);
    let base = base_for(&copies, &ep, &cred, place, None).unwrap_or_else(|e| finish_err(json_mode, e.exit_code(), e));
    let ver = |v: &Value| v.as_u64().map(|n| n.to_string()).unwrap_or_else(|| "?".into());
    let body = json!({"id": id, "sha256": base.sha256, "version": base.version, "saved": base.saved, "requester": requester()});
    // A held Studio is stopped (up to about 10 s) and the place, tens of MB, written: more time
    // than other calls get.
    let sent = gate::http1::request(port, "POST", "/gate/copy/refresh", body.to_string().as_bytes(), gate::patience(Duration::from_secs(180)))
        .map(|(code, rest)| (code, serde_json::from_slice(&rest).unwrap_or(Value::Null)));
    let mut v = match sent {
        Ok((200, v)) => v,
        Ok((code, v)) if old_serve(code, &v) => finish_err(json_mode, 1, old_serve_for("gate copy refresh")),
        Ok((code, v)) => {
            let e = v.get("error").and_then(Value::as_str).map(String::from).unwrap_or(format!("gate serve answered {code}"));
            if json_mode && v["inUse"] == true {
                println!("{}", json!({"error": e, "inUse": true, "exitCode": 1}));
                std::process::exit(1);
            }
            finish_err(json_mode, 1, e)
        }
        // Serve was there but didn't answer (a timeout, a dropped connection): it may have
        // refreshed the copy, so the file isn't touched here.
        Err(e) if !no_serve_there(&e) => finish_err(
            json_mode,
            1,
            format!("gate serve on 127.0.0.1:{port} didn't answer the refresh of copy {id} ({e}). It may still have refreshed it: gate copy list shows the copy's version and Studio; running gate copy refresh {id} again changes nothing once it has the newest save"),
        ),
        // No serve: no copy Studio of gate's runs, so the file is rewritten here (refused
        // while another Studio has it open).
        Err(_) => {
            let old = json!({"sha256": entry.base, "version": entry.version});
            if base.sha256 == entry.base {
                if let Some(at) = &base.saved {
                    let _ = copies.note_base_saved(id, &base.sha256, at);
                }
                json!({"id": id, "changed": false, "stopped": false, "restarted": false, "up": false, "base": old, "previousBase": old, "studioName": entry.studio_name(), "serve": false})
            } else {
                let marked = gate::copies::Copies::marked_base(id, place, &base, gate::copies::for_tests(&entry)).unwrap_or_else(|e| finish_err(json_mode, 1, e));
                let (_, now) = copies.refresh(id, &base, place, &marked).unwrap_or_else(|e| finish_err(json_mode, 1, e));
                json!({"id": id, "changed": true, "stopped": false, "restarted": false, "up": false,
                       "base": {"sha256": now.base, "version": now.version}, "previousBase": old,
                       "file": display_path(&now.file), "studioName": now.studio_name(), "refreshed": now.refreshed, "serve": false})
            }
        }
    };
    v["cached"] = json!(base.cached);
    v["auth"] = json!(cred.kind());
    if json_mode {
        v["exitCode"] = json!(0);
        v["ms"] = json!(started.elapsed().as_millis() as u64);
        println!("{v}");
        return;
    }
    if v["changed"] != true {
        println!(
            "Copy {id} already has place {place}'s newest save (version {}). A change in the shared place reaches it after the next autosave (about every 4 minutes): run this again then.",
            ver(&v["base"]["version"])
        );
        return;
    }
    println!("Refreshed copy {id} from place {place}'s newest save: version {} -> {}.", ver(&v["previousBase"]["version"]), ver(&v["base"]["version"]));
    if v["restarted"] == true {
        println!("  Its Studio restarted (pid {}); the first push on connect puts your branch back. gate copy list shows firstPush.", v["pid"]);
        for w in v["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            eprintln!("gate: WARNING: {w}");
        }
    } else if let Some(n) = v["note"].as_str() {
        println!("  {n}");
    } else {
        println!("  Its Studio wasn't running: gate studio up {id} starts it, and the first push on connect puts your branch in.");
    }
}

/// Whether a failed call to serve means no serve listens (the connection was refused), not one
/// that took the request and didn't answer: only then may a command do serve's work itself.
fn no_serve_there(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::ConnectionRefused
}

fn copy_prune(json_mode: bool, port: u16) {
    let list = copies_now(json_mode, port);
    let copies = gate::copies::Copies::open().unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let mut removed: Vec<String> = vec![];
    let mut kept: Vec<Value> = vec![];
    for c in list["copies"].as_array().into_iter().flatten().filter(|c| c["stale"] == true) {
        let id = c["id"].as_str().unwrap_or_default().to_string();
        let r = if c["kind"] == gate::testrun::KIND {
            gate::testrun::remove_test_copy(&copies, &id, 4)
        } else {
            copies.remove(&id).map(|_| ()).map_err(|e| e.to_string())
        };
        match r {
            Ok(()) => removed.push(id),
            Err(e) => kept.push(json!({"id": id, "error": e})),
        }
    }
    let code = if kept.is_empty() { 0 } else { 1 };
    if json_mode {
        println!("{}", json!({"removed": removed, "kept": kept, "exitCode": code}));
    } else {
        if removed.is_empty() && kept.is_empty() {
            println!("No stale copies.");
        }
        for id in &removed {
            println!("Removed stale copy {id}.");
        }
        for k in &kept {
            eprintln!("gate: couldn't remove stale copy {}: {}", k["id"].as_str().unwrap_or("?"), k["error"].as_str().unwrap_or("?"));
        }
    }
    std::process::exit(code);
}

/// A gate serve from before copies answers their routes with 404 "no route".
fn old_serve(code: u16, v: &Value) -> bool {
    code == 404 && v["error"].as_str().is_some_and(|e| e.starts_with("no route"))
}

/// Serve start: the copy supervisor, with the registry reset and orphans swept, plus the lock
/// that makes this serve the one that runs copies. Only one serve per home may: a second one
/// (another `--port`) would reset the registry and sweep the first one's Studios as orphans.
/// So a serve that can't take the lock runs without copies, and the error says where they are.
fn start_studios(port: u16) -> (Result<Arc<gate::studios::Studios>, String>, Option<std::fs::File>) {
    let copies = gate::copies::Copies::open().unwrap_or_else(|e| fail(e));
    let cfg = gate::studios::Config::load(&copies.home).unwrap_or_else(|e| fail(e));
    let owner = match gate::studios::own_copies(&copies.home, port) {
        Ok(f) => f,
        Err(why) => {
            println!("  copies: {why}");
            return (Err(why), None);
        }
    };
    let st = gate::studios::Studios::new(copies, cfg);
    // The queue's and reclaim's facts, one JSON line each (design shared-studios.md part 6).
    st.events.log_to(&st.copies.home);
    // First the Studios a `gate serve stop --handover` left: held, they aren't reset or swept.
    for a in st.adopt_handover() {
        match (a["adopted"] == true, a["id"].as_str()) {
            (true, Some(id)) => println!("  adopted copy {id}'s Studio (pid {}) from the previous serve", a["pid"]),
            (false, Some(id)) => println!("  couldn't adopt copy {id}'s Studio (pid {}): {}", a["pid"], a["error"].as_str().unwrap_or("?")),
            _ => println!("  handover: {}", a["error"].as_str().unwrap_or("?")),
        }
    }
    if let Err(e) = st.reset_registry() {
        eprintln!("gate: copies: {e}");
    }
    match st.sweep() {
        Ok(found) => {
            for o in &found {
                let what = if let Some(note) = o["note"].as_str() {
                    note
                } else if o["killed"] == true {
                    "stopped it (an earlier gate serve's copy)"
                } else if o["onScreen"] == true {
                    "left it alone: it's open on your screen"
                } else if o["gateCopy"] == true {
                    "couldn't stop it; close it by hand"
                } else {
                    "left it alone: its file isn't under ~/.gate/copies"
                };
                println!("  orphan Studio pid {} on {}: {what}", o["pid"], o["file"].as_str().unwrap_or("?"));
            }
        }
        Err(e) if e == gate::runner::NEEDS_WINDOWS => {}
        Err(e) => eprintln!("gate: orphan sweep: {e}"),
    }
    // Locks the Studios of a serve that died hard left (no clean exit, so Studio never deleted them).
    for l in st.clear_stale_locks() {
        if l["cleared"] == true {
            println!("  removed copy {}'s stale lock {}", l["id"].as_str().unwrap_or("?"), l["lock"].as_str().unwrap_or("?"));
        } else {
            println!("  kept copy {}'s lock: {}", l["id"].as_str().unwrap_or("?"), l["why"].as_str().unwrap_or("?"));
        }
    }
    // Test places of a serve that died (the sweep above stopped their Studios).
    for id in gate::testrun::remove_stale(&st.copies) {
        println!("  removed test place {id} an earlier gate serve left");
    }
    st.prune_recovery();
    (Ok(Arc::new(st)), Some(owner))
}

/// macOS, at the start of a copy command: ends the Studios whose holder and serve both died (a
/// live holder's are left alone), so none runs on unseen until the next gate serve.
#[cfg(target_os = "macos")]
fn sweep_dead_studios() {
    let Some(home) = gate::auth::gate_dir() else { return };
    let found = gate_mac::sweep::sweep(&gate::runner::record_dir(&home), gate_mac::record::Sweeper::Cli, &[]);
    if json_requested() {
        return;
    }
    for s in found.unwrap_or_default() {
        let pid = s.pid.map(|p| format!(" pid {p}")).unwrap_or_default();
        let what = s.note.unwrap_or_else(|| "stopped it (its gate serve is gone)".into());
        eprintln!("gate: orphan Studio{pid}: {what}");
    }
}

/// How long `gate studio up --wait` follows a started Studio until it has signed in: as long as
/// its first start and one retry may take (`Config::boot_max` each).
const SIGN_IN_LOOK: Duration = Duration::from_secs(360);

/// After `--wait` started copy `id`: follows it until serve has read in Studio's log how its
/// sign-in went (`signIn`; null where serve reads none). A Studio stopped meanwhile is the error.
fn follow_sign_in(id: &str, v: &mut Value, json_mode: bool, port: u16) {
    let started = Instant::now();
    while v["signIn"] == "checking" && started.elapsed() < SIGN_IN_LOOK {
        std::thread::sleep(Duration::from_secs(1));
        let Ok((200, list)) = http(port, "GET", "/gate/copies", None) else { return };
        let Some(c) = list["copies"].as_array().into_iter().flatten().find(|c| c["id"] == id) else { return };
        if c["pid"].is_null() {
            let why = c["lastKill"].as_str().unwrap_or("its Studio was stopped");
            finish_err(json_mode, 1, if why.starts_with(gate::studios::SIGNED_OUT) { why.to_string() } else { format!("copy {id}'s Studio stopped while it started: {why}") });
        }
        for k in ["pid", "state", "bootMs", "note", "sound", "soundNote", "signIn"] {
            v[k] = c[k].clone();
        }
        if let Some(a) = list["audible"].as_array() {
            v["warnings"] = a.iter().filter(|a| a["id"] == id).map(|a| a["message"].clone()).collect();
        }
    }
}

fn studio_up(id: &str, sound: bool, force: bool, wait: bool, wait_for: Duration, json_mode: bool, port: u16) {
    let started = Instant::now();
    // what it last said it waits for, and when
    let mut said: Option<(String, Instant)> = None;
    let mut said_line = String::new();
    // the last answer said serve is stopping or handing over: until the next serve listens, a
    // failed connection is a wait too
    let mut serve_gone = false;
    // (another Studio's sign-in takes seconds, so that is waited for without --wait too)
    let most = |v: &Value| match v["waitingFor"].as_str() {
        _ if wait => wait_for,
        Some(gate::runner::SIGN_IN) => gate::runner::SIGN_IN_WAIT,
        _ => Duration::ZERO,
    };
    let mut v = loop {
        let mut body = json!({"id": id, "requester": requester()});
        for (k, on) in [("sound", sound), ("force", force), ("wait", wait)] {
            if on {
                body[k] = json!(true);
            }
        }
        if wait {
            // serve holds the request no longer than this (it waits in its queue meanwhile)
            body["holdMs"] = json!(wait_for.saturating_sub(started.elapsed()).as_millis() as u64);
        }
        match http(port, "POST", "/gate/studio/up", Some(body)) {
            Ok((200, v)) => break v,
            Ok((409, v)) if v["retry"] == true && started.elapsed() < most(&v) => {
                serve_gone = v["waitingFor"] == "serve";
                // Say what it waits for (a slot, memory, a serve restarting) whenever that
                // changes, and the numbers again every 30 s while it waits for memory.
                let what = v["waitingFor"].as_str().unwrap_or("a slot or memory").to_string();
                let again = |(w, t): &(String, Instant)| *w != what || (what == "memory" && t.elapsed() >= Duration::from_secs(30));
                if said.as_ref().is_none_or(again) {
                    eprintln!("waiting for {what}: {}", v["error"].as_str().unwrap_or("no slot"));
                    said = Some((what, Instant::now()));
                }
                // serve's queue (this gate's serve): its place, whenever it or the line ahead changes
                let q = &v["queue"];
                if q.is_object() {
                    let line = queue_line(q);
                    if !q["ahead"].as_array().is_none_or(Vec::is_empty) && line != said_line {
                        eprintln!("{line}");
                    }
                    said_line = line;
                }
                // serve held the request while it waited: ask again at once (an older serve
                // answers at once, so the CLI waits 2 s between tries as before)
                if !q.is_object() || q["position"].is_null() {
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
            Ok((code, v)) if old_serve(code, &v) => finish_err(json_mode, 1, OLD_SERVE),
            Ok((code, v)) => finish_err(json_mode, 1, v.get("error").and_then(Value::as_str).map(String::from).unwrap_or(format!("gate serve answered {code}"))),
            // a handover: the next serve isn't listening yet; ask it again (its queue is new)
            Err(_) if wait && serve_gone && started.elapsed() < wait_for => std::thread::sleep(Duration::from_secs(1)),
            Err(e) => finish_err(json_mode, 1, no_serve(port, e)),
        }
    };
    if wait {
        follow_sign_in(id, &mut v, json_mode, port);
    }
    if json_mode {
        v["exitCode"] = json!(0);
        v["ms"] = json!(started.elapsed().as_millis() as u64);
        println!("{v}");
    } else {
        let verb = if v["alreadyUp"] == true { "is already running" } else { "started" };
        println!("Copy {id}'s Studio {verb} hidden (pid {}). In Studio MCP (list_roblox_studios) pick the row whose file or name is {}.", v["pid"], v["studioName"].as_str().unwrap_or("?"));
        if let Some(n) = v["note"].as_str() {
            println!("  {n}");
        }
        if let Some(line) = sound_line(&v) {
            println!("  {line}");
        }
        for w in v["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            eprintln!("gate: WARNING: {w}");
        }
    }
}

/// A waiter's place in serve's queue as one line: `waiting in line: 2 of 3, for a slot (since
/// 10:01:03); ahead: copy gym (card horton#1412)`.
fn queue_line(q: &Value) -> String {
    let what = match q["waitingFor"].as_str().unwrap_or("?") {
        "slot" => "a slot".to_string(),
        w => w.to_string(),
    };
    let since = q["since"].as_str().and_then(|s| s.split('T').nth(1)).map(|t| t.trim_end_matches('Z').to_string()).unwrap_or_default();
    let ahead: Vec<String> = q["ahead"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| format!("{} {} ({})", a["kind"].as_str().unwrap_or("?"), a["id"].as_str().unwrap_or("?"), a["label"].as_str().unwrap_or("?")))
        .collect();
    let ahead = if ahead.is_empty() { String::new() } else { format!("; ahead: {}", ahead.join(", ")) };
    format!("waiting in line: {} of {}, for {what} (since {since} UTC){ahead}", q["position"], q["of"])
}

/// A copy's sound as one line of text, from its `sound` and `soundNote`.
fn sound_line(c: &Value) -> Option<String> {
    let note = c["soundNote"].as_str();
    match c["sound"].as_str()? {
        "muted" => Some("sound: muted".into()),
        "on" => Some("sound: NOT muted: started with --sound".into()),
        "pending" => Some("sound: muted once Studio opens its audio".into()),
        "notMuted" => Some(format!("sound: NOT muted: {}", note.unwrap_or("?"))),
        other => Some(format!("sound: {other}")),
    }
}

fn studio_down(id: &str, json_mode: bool, port: u16) {
    match http(port, "POST", "/gate/studio/down", Some(json!({"id": id, "requester": requester()}))) {
        Ok((200, mut v)) => {
            if json_mode {
                v["exitCode"] = json!(0);
                println!("{v}");
            } else if v["stopped"] == true {
                println!("Stopped copy {id}'s Studio. The copy stays (gate studio up {id} starts it again).");
                if let Some(to) = v["recoveryMoved"].as_str() {
                    println!("  {}", recovery_line(to));
                }
            } else {
                println!("Copy {id} has no Studio running.");
            }
        }
        Ok((code, v)) if old_serve(code, &v) => finish_err(json_mode, 1, OLD_SERVE),
        Ok((code, v)) => finish_err(json_mode, 1, v.get("error").and_then(Value::as_str).map(String::from).unwrap_or(format!("gate serve answered {code}"))),
        Err(e) => finish_err(json_mode, 1, no_serve(port, e)),
    }
}

const OLD_SERVE: &str = "the running gate serve is older than copy Studios. Stop it and start gate serve again with this gate";

/// A serve too old for `gate serve add/remove/stop`.
fn old_serve_for(what: &str) -> String {
    format!("the running gate serve is older than {what}. Restart it once with this gate (its copy Studios die with that restart; later upgrades can hand them over: gate serve stop --handover)")
}

/// Whether the serve that said `hello` takes over template instances' values under `takeValues`
/// (hello's `features` has `takeValues`); an older one takes only services' (`takeServiceValues`).
fn serve_takes_values(hello: &Value) -> bool {
    hello["features"].as_array().is_some_and(|f| f.iter().any(|x| x == "takeValues"))
}

/// A project path as serve should read it: absolute (serve's folder may be another).
fn abs_path(p: &Path) -> PathBuf {
    gate::server::canonical(p).unwrap_or_else(|_| gate::server::lexical_abs(p, &std::env::current_dir().unwrap_or_default()))
}

fn serve_add(project: &Path, places: &[u64], json_mode: bool, port: u16) {
    let abs = abs_path(project);
    let body = json!({"add": abs, "places": places});
    match http(port, "POST", "/gate/projects", Some(body)) {
        Ok((200, mut v)) => {
            let warnings: Vec<String> = v["warnings"].as_array().into_iter().flatten().filter_map(|w| w.as_str().map(String::from)).collect();
            if json_mode {
                v["exitCode"] = json!(0);
                println!("{v}");
                return;
            }
            let places = &v["added"]["places"];
            if v["again"] == true {
                println!("Already served: {} now goes to places {places}.", abs.display());
            } else {
                println!("Serving {} -> places {places}. Studios on those places connect by themselves.", abs.display());
            }
            for w in warnings {
                eprintln!("warning: {w}");
            }
        }
        Ok((code, v)) if old_serve(code, &v) => finish_err(json_mode, 1, old_serve_for("gate serve add")),
        Ok((code, v)) => finish_err(json_mode, 1, v.get("error").and_then(Value::as_str).map(String::from).unwrap_or(format!("gate serve answered {code}"))),
        Err(e) => finish_err(json_mode, 1, no_serve(port, e)),
    }
}

fn serve_remove(project: &Path, json_mode: bool, port: u16) {
    let abs = abs_path(project);
    match http(port, "POST", "/gate/projects", Some(json!({"remove": abs}))) {
        Ok((200, mut v)) => {
            if json_mode {
                v["exitCode"] = json!(0);
                println!("{v}");
                return;
            }
            println!("No longer serving {} (places {}).", abs.display(), v["removed"]["places"]);
            for w in v["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                eprintln!("warning: {w}");
            }
        }
        Ok((code, v)) if old_serve(code, &v) => finish_err(json_mode, 1, old_serve_for("gate serve remove")),
        Ok((code, v)) => finish_err(json_mode, 1, v.get("error").and_then(Value::as_str).map(String::from).unwrap_or(format!("gate serve answered {code}"))),
        Err(e) => finish_err(json_mode, 1, no_serve(port, e)),
    }
}

/// `gate serve stop [--handover]`: asks serve to stop, then waits until its process is gone
/// (so its exe can be replaced) and the port is free.
fn serve_stop(handover: bool, json_mode: bool, port: u16) {
    let started = Instant::now();
    let mut v = match http(port, "POST", "/gate/serve/stop", Some(json!({"handover": handover}))) {
        Ok((200, v)) => v,
        Ok((code, v)) if old_serve(code, &v) => finish_err(json_mode, 1, old_serve_for("gate serve stop")),
        Ok((code, v)) => finish_err(json_mode, 1, v.get("error").and_then(Value::as_str).map(String::from).unwrap_or(format!("gate serve answered {code}"))),
        Err(e) => finish_err(json_mode, 1, no_serve(port, e)),
    };
    // (a Studio that signs in is stopped only after that, `Config::sign_in_cap`)
    let limit = gate::patience(Duration::from_secs(45));
    let pid = v["pid"].as_u64().unwrap_or(0) as u32;
    let exited = pid == 0 || gate::runner::wait_exit(pid, limit);
    while started.elapsed() < limit && std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(200)).is_ok() {
        std::thread::sleep(Duration::from_millis(100));
    }
    if !exited {
        finish_err(json_mode, 1, format!("gate serve (pid {pid}) said it was stopping but is still running after {} s. Look at its window; stop it there if it hangs", limit.as_secs()));
    }
    let ids = |k: &str| -> Vec<String> { v[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect() };
    let (handed, tests) = (ids("handedOver"), ids("killedTests"));
    if json_mode {
        v["exitCode"] = json!(0);
        v["ms"] = json!(started.elapsed().as_millis() as u64);
        println!("{v}");
        return;
    }
    if handover {
        println!(
            "gate serve stopped. {} copy Studio(s) left running for the next gate serve, which adopts them{}.",
            handed.len(),
            if handed.is_empty() { String::new() } else { format!(" ({})", handed.join(", ")) }
        );
        if !tests.is_empty() {
            println!("gate test runs ended (their test places can't move): {}", tests.join(", "));
        }
        for f in v["failed"].as_array().into_iter().flatten() {
            println!("copy {} couldn't be handed over and was stopped: {}", f["id"].as_str().unwrap_or("?"), f["error"].as_str().unwrap_or("?"));
        }
        if let Some(n) = v["note"].as_str() {
            println!("{n}");
        }
    } else {
        println!("gate serve stopped (its copy Studios with it).");
    }
}

// ---------------------------------------------------------------------------------------------
// gate test

/// The copy `gate test --copy` without an id means: this worktree's one copy made from a
/// project in the test project's folder.
fn test_copy(project: &Path) -> Result<String, String> {
    let reg = gate::copies::Copies::open().and_then(|c| c.load())?;
    let folder = display_path(project.parent().unwrap_or(project));
    match gate::copytest::candidates(&reg.copies, project, gate::copytest::worktree(project).as_deref()).as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(format!(
            "this worktree has no copy made from a project in {folder}. Make one there (gate copy new --tests) and start it (gate studio up <id> --wait), or run gate test without --copy"
        )),
        many => Err(format!("this worktree has several copies of the project in {folder} ({}); pass --copy <id>", many.join(", "))),
    }
}

/// The test project: `--project`, else `test.project.json`, else `default.project.json`.
fn test_project(project: Option<PathBuf>, json_mode: bool) -> PathBuf {
    let project = project.unwrap_or_else(|| {
        let t = PathBuf::from("test.project.json");
        if t.is_file() {
            t
        } else {
            PathBuf::from("default.project.json")
        }
    });
    gate::server::canonical(&project).unwrap_or_else(|e| {
        finish_err(json_mode, 1, format!("project file {}: {e}. Run in the project folder or pass --project <file>", project.display()))
    })
}

/// `gate test`: checks the project here, asks serve to run it, waits, reports. `copy`: `--copy`,
/// with the id when one was given. `note`: a warning to carry (`--tier auto` without r-engine).
#[allow(clippy::too_many_arguments)]
fn run_tests(paths: &[String], name: Option<String>, project: Option<PathBuf>, timeout: Duration, wait: bool, copy: Option<Option<String>>, (sound, force): (bool, bool), json_mode: bool, port: u16, note: Option<String>) -> ! {
    let started = Instant::now();
    if let (Some(n), false) = (&note, json_mode) {
        eprintln!("gate: WARNING: {n}");
    }
    let project = test_project(project, json_mode);
    let cwd = std::env::current_dir().unwrap_or_else(|e| finish_err(json_mode, 1, format!("can't read the current folder: {e}")));
    // Everything that can be checked here is, before a Studio starts.
    let mut d = gate::project::load(&project).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let filter = gate::testrun::filter(&d, &cwd, paths).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let jest = gate::testrun::jest_path(&d).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    gate::testrun::prepare(&mut d).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let copy = copy.map(|id| id.map_or_else(|| test_copy(&project), Ok).unwrap_or_else(|e| finish_err(json_mode, 1, e)));
    // the commit this run tests, recorded on the worktree's copies when specs ran
    let head = gate::testrun::head_of(&project);
    let partial = !paths.is_empty() || name.is_some();
    let body = test_body(&project, filter.roots.iter().map(|r| r.join("/")).collect(), &jest, filter.patterns, name, timeout, wait, (sound, force));
    let run = studio_run(port, body, copy.as_deref(), &project, json_mode, started, timeout).unwrap_or_else(|e| finish_err(json_mode, 1, e.to_string()));
    let code = gate::testrun::exit_code(&run);
    let tested = gate::copies::Copies::open().ok().and_then(|c| gate::testrun::record_tested(&c, &project, copy.as_deref(), head, partial, &run));
    if let Some(e) = tested.as_ref().and_then(|t| t["error"].as_str()) {
        eprintln!("gate: WARNING: {e}");
    }
    if json_mode {
        let mut run = run;
        if let Some(n) = note {
            run["tier"] = json!("studio");
            let mut w = run["warnings"].as_array().cloned().unwrap_or_default();
            w.push(json!(n));
            run["warnings"] = json!(w);
        }
        run["tested"] = tested.unwrap_or(Value::Null);
        run["exitCode"] = json!(code);
        run["ms"] = json!(started.elapsed().as_millis() as u64);
        println!("{run}");
    } else {
        print!("{}", test_text(&run, code));
    }
    std::process::exit(code);
}

/// What `POST /gate/test` gets.
#[allow(clippy::too_many_arguments)]
fn test_body(project: &Path, roots: Vec<String>, jest: &str, patterns: Vec<String>, name: Option<String>, timeout: Duration, wait: bool, (sound, force): (bool, bool)) -> Value {
    json!({
        "project": project.to_string_lossy(),
        "roots": roots,
        "jestPath": jest,
        "testPathPattern": patterns,
        "testNamePattern": name,
        "timeoutSecs": timeout.as_secs(),
        "wait": wait,
        "sound": sound,
        "force": force,
        "requester": requester(),
    })
}

/// Why a Studio test run gave no results.
enum StudioErr {
    /// Serve didn't start it: down, refused (memory, busy, another project) or too old; or its
    /// test Studio never started the run (`notStarted`).
    NotStarted(String),
    /// It started and then failed, or serve stopped answering.
    Failed(String),
}

impl std::fmt::Display for StudioErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StudioErr::NotStarted(e) | StudioErr::Failed(e) => f.write_str(e),
        }
    }
}

/// One Studio test run through serve: starts it (in `copy` when given), waits for it, and gives
/// back the run as serve reports it. Err: it couldn't start, or serve stopped answering.
fn studio_run(port: u16, body: Value, copy: Option<&str>, project: &Path, json_mode: bool, started: Instant, timeout: Duration) -> Result<Value, StudioErr> {
    let id = studio_start(port, body, copy, project, json_mode, started).map_err(StudioErr::NotStarted)?;
    studio_wait(port, &id, json_mode, timeout).map_err(StudioErr::Failed)
}

/// Starts a Studio test run: its id.
fn studio_start(port: u16, mut body: Value, copy: Option<&str>, project: &Path, json_mode: bool, started: Instant) -> Result<String, String> {
    let need_serve = |e: &dyn std::fmt::Display| {
        format!(
            "gate test needs a running gate serve on 127.0.0.1:{port} ({e}): serve starts the hidden test Studio and stops it. Start one (gate serve --project default.project.json) and run gate test again"
        )
    };
    // its own route: a serve that doesn't know it must not start a one-shot run instead
    let route = match copy {
        Some(c) => {
            body["copy"] = json!(c);
            "/gate/test/copy"
        }
        None => "/gate/test",
    };
    let mut said_busy = false;
    let mut busy = gate::BusyWait::new();
    let v = loop {
        match http(port, "POST", route, Some(body.clone())) {
            Ok((200, v)) => break v,
            Ok((code, v)) if old_serve(code, &v) && copy.is_some() => return Err(format!("{}; or run gate test without --copy", old_serve_for("gate test --copy"))),
            Ok((code, v)) if old_serve(code, &v) => {
                return Err(format!("the gate serve on 127.0.0.1:{port} is older than gate test. Stop it and start gate serve again with this gate"))
            }
            // a push or world job is still going into the copy, or it is booting: as gate push
            Ok((409, v)) if copy.is_some() && v["retry"] == true && busy_again(&mut busy, &v, started) => {
                if !said_busy {
                    eprintln!("waiting: {}", v["error"].as_str().unwrap_or("the copy is busy"));
                    said_busy = true;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            Ok((code, v)) => return Err(v.get("error").and_then(Value::as_str).map(String::from).unwrap_or(format!("gate serve answered {code}"))),
            Err(e) => return Err(need_serve(&e)),
        }
    };
    let id = v["id"].as_str().unwrap_or_default().to_string();
    if !json_mode {
        let what = if copy.is_some() { "testing in your copy" } else { "test place" };
        eprintln!("gate: {what} {} ({})", v["studioName"].as_str().unwrap_or("?"), display_path(project));
    }
    Ok(id)
}

/// Waits for Studio test run `id` to end: the run as serve reports it.
fn studio_wait(port: u16, id: &str, json_mode: bool, timeout: Duration) -> Result<Value, String> {
    let started = Instant::now();
    let need_serve = |e: &dyn std::fmt::Display| {
        format!("gate serve on 127.0.0.1:{port} stopped answering during the test run ({e}); check gate copy list and run gate test again")
    };
    // Serve ends every run itself (boot timeout, push wait, --timeout); this only guards
    // against a serve that stopped answering. Its longest without that: 600 s for a slot (--wait),
    // 480 s for two slow starts, 120 + 300 s for the push, half a minute to stop the Studio.
    let limit = timeout + Duration::from_secs(1800);
    let mut said = String::new();
    // warnings as soon as serve has them (a test Studio that can be heard), each once
    let mut warned: Vec<String> = vec![];
    let mut warn = |v: &Value| {
        for w in v["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !json_mode && !warned.iter().any(|s| s == w) {
                eprintln!("gate: WARNING: {w}");
                warned.push(w.to_string());
            }
        }
    };
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let v = match http(port, "GET", &format!("/gate/test?id={id}"), None) {
            Ok((200, v)) => v,
            Ok((_, v)) => return Err(v.get("error").and_then(Value::as_str).unwrap_or("the test run was lost; run gate test again").to_string()),
            Err(e) => return Err(need_serve(&e)),
        };
        warn(&v);
        let state = v["state"].as_str().unwrap_or("").to_string();
        if state == "done" {
            return Ok(v);
        }
        // `waiting` carries what for ("waiting for memory: <numbers>"): said once per state
        // and per thing waited for, not each time the numbers move
        let line = v["waiting"].as_str().filter(|_| state == "waiting").map(String::from).unwrap_or(state);
        let key = line.split(':').next().unwrap_or_default().to_string();
        if !json_mode && key != said {
            eprintln!("gate: {line}");
            said = key;
        }
        if started.elapsed() > limit {
            return Err("gate serve hasn't finished the test run; check gate copy list".into());
        }
    }
}

/// Whether routed files go to Studio after an engine run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Follow {
    No,
    /// `--then-studio`: serve down is an error.
    Required,
    /// `--tier auto`: only when serve answers.
    IfServe,
}

struct EngineOpts {
    workers: Option<u32>,
    file_timeout: Option<u64>,
    follow: Follow,
    strict: bool,
    timeout: Duration,
    wait: bool,
    copy: Option<Option<String>>,
    sound: bool,
    force: bool,
}

/// `gate test --tier engine|auto`: the selected specs in r-engine, one job per file, then the
/// routed files in Studio when asked. Never calls serve's port unless a follow-up is asked for.
fn run_engine_tests(paths: &[String], name: Option<String>, project: Option<PathBuf>, o: EngineOpts, json_mode: bool, port: u16) {
    use gate::engine;
    let started = Instant::now();
    let project = test_project(project, json_mode);
    let cwd = std::env::current_dir().unwrap_or_else(|e| finish_err(json_mode, 1, format!("can't read the current folder: {e}")));
    let mut d = gate::project::load(&project).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let project_json: Value = std::fs::read(&project)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| finish_err(json_mode, 1, format!("{} isn't JSON", display_path(&project))));
    let cfg = engine::test_config(&project_json, &display_path(&project)).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let specs = gate::testrun::spec_files(&d, &cwd, paths).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let jest = gate::testrun::jest_path(&d).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    // checks the RuntimeLib patch applies before r-engine starts (the runner patches in r-engine)
    gate::testrun::prepare(&mut d).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let (pre, unmatched) = engine::pre_route(&specs, &cfg.studio_only).unwrap_or_else(|e| finish_err(json_mode, 1, format!("{}: {e}", display_path(&project))));
    let mut warnings: Vec<String> = vec![];
    if !cfg.trust_roots.is_empty() {
        warnings.push(engine::TRUST_ROOTS_IGNORED.to_string());
    }
    if paths.is_empty() {
        for g in unmatched {
            warnings.push(format!("studioOnlyUnmatched: gate.test.studioOnly glob {g:?} matches no spec file (renamed?)"));
        }
    }
    let home = gate_home(json_mode);
    let tier = if o.follow == Follow::IfServe { "auto" } else { "engine" };
    let found = engine::find(std::env::var_os(engine::ENV), &home, std::env::var_os("PATH")).and_then(|(exe, source)| {
        let vtext = engine::run::version_text(&exe, &home)?;
        let (version, newer) = engine::check_version(&exe, &vtext)?;
        Ok((exe, source, version, newer))
    });
    let (exe, source, version, newer) = match found {
        Ok(f) => f,
        // --tier auto on a PC without a usable r-engine: plain gate test, in Studio
        Err(e) if o.follow == Follow::IfServe => {
            let note = format!("noEngine: --tier auto ran every file in Studio: {e}");
            run_tests(paths, name, Some(project), o.timeout, o.wait, o.copy, (o.sound, o.force), json_mode, port, Some(note))
        }
        Err(e) => finish_err(json_mode, 1, e),
    };
    warnings.extend(newer);
    if !json_mode {
        for w in &warnings {
            eprintln!("gate: WARNING: {w}");
        }
    }
    let copy = o.copy.clone().map(|id| id.map_or_else(|| test_copy(&project), Ok).unwrap_or_else(|e| finish_err(json_mode, 1, e)));
    let head = gate::testrun::head_of(&project);
    let to_run: Vec<usize> = (0..specs.len()).filter(|i| pre[*i].is_none()).collect();
    let file_timeout = o.file_timeout.or(cfg.file_timeout_secs).unwrap_or(engine::DEFAULT_FILE_TIMEOUT_SECS).max(1);
    let requested = o.workers.or(cfg.workers).or_else(|| std::env::var(engine::WORKERS_ENV).ok().and_then(|w| w.trim().parse().ok()));
    let mut cpu_busy: Option<f64> = None;
    let mut workers = if to_run.is_empty() {
        engine::workers(requested, None, None, None, 0, 0)
    } else {
        let floor = gate::studios::Config::load(&home).map(|c| c.budget.watchdog_floor_mb).unwrap_or(gate::runner::default_budget().watchdog_floor_mb);
        let mut free = gate::runner::free_ram_mb().ok();
        // tests pin it (debug builds only)
        if cfg!(debug_assertions) {
            if let Some(f) = std::env::var("GATE_ENGINE_FREE_RAM_MB").ok().and_then(|f| f.parse().ok()) {
                free = Some(f);
            }
        }
        if requested.is_some() {
            // a requested count skips the CPU limit, never the RAM one
            engine::workers(requested, None, None, free, floor, to_run.len())
        } else {
            let cores = std::thread::available_parallelism().ok().map(|n| n.get() as u32);
            // Windows only: elsewhere there is no reading and the CPU limit is skipped
            let meter = gate::runner::cpu_meter();
            meter();
            std::thread::sleep(Duration::from_millis(250));
            cpu_busy = meter().map(|p| p / 100.0);
            engine::workers(None, cores, cpu_busy, free, floor, to_run.len())
        }
    };
    // machine-wide slots: several runs at once share them (held until gate ends)
    let slots = if to_run.is_empty() {
        None
    } else {
        let total = std::env::var(engine::SLOTS_ENV).ok().and_then(|n| n.trim().parse::<u32>().ok()).filter(|n| (1..=64).contains(n)).unwrap_or(engine::MACHINE_SLOTS);
        let mut wait = engine::SLOT_WAIT_SECS;
        if cfg!(debug_assertions) {
            if let Some(w) = std::env::var("GATE_ENGINE_SLOT_WAIT_SECS").ok().and_then(|w| w.parse().ok()) {
                wait = w;
            }
        }
        let waiting = || {
            if !json_mode {
                eprintln!("gate: waiting for an r-engine worker slot (all {total} on this PC are in use by other gate test --tier engine runs)");
            }
        };
        let s = engine::run::take_slots(&home.join("engine").join("slots"), total, workers.0, Duration::from_secs(wait), waiting).unwrap_or_else(|e| finish_err(json_mode, 1, e));
        if s.taken() < workers.0 {
            workers = (s.taken(), "slots");
        }
        Some(s)
    };
    let nonce = engine::nonce();
    let mut outcomes: Vec<Option<engine::Outcome>> = vec![None; specs.len()];
    let engine_started = Instant::now();
    if !to_run.is_empty() {
        let jobs: Vec<(String, Vec<String>)> = to_run
            .iter()
            .map(|&i| {
                let s = &specs[i];
                let c = engine::JobContext { root: &s.root, pattern: &s.pattern, name_pattern: name.as_deref(), jest_path: &jest, nonce: &nonce };
                (i.to_string(), engine::job_args(&project, &c, file_timeout))
            })
            .collect();
        let batch = engine::batch_json(workers.0, jobs);
        let mut backstop = engine::backstop_secs(to_run.len(), workers.0, file_timeout);
        // tests shrink it (debug builds only)
        if cfg!(debug_assertions) {
            if let Some(b) = std::env::var("GATE_ENGINE_BACKSTOP_SECS").ok().and_then(|b| b.parse().ok()) {
                backstop = b;
            }
        }
        if !json_mode {
            eprintln!("gate: r-engine {version}: {} spec files on {} workers ({} routed before running)", to_run.len(), workers.0, specs.len() - to_run.len());
        }
        let total = to_run.len();
        let mut last = Instant::now();
        let progress = |done: usize| {
            if !json_mode && (last.elapsed() >= Duration::from_secs(2) || done == total) {
                eprintln!("gate: engine {done}/{total} files");
                last = Instant::now();
            }
        };
        match engine::run::batch(&exe, &batch, &home.join("engine").join("state"), Duration::from_secs(backstop), progress) {
            Ok(b) => {
                for job in b.results["results"].as_array().into_iter().flatten() {
                    if let Some(i) = job["id"].as_str().and_then(|i| i.parse::<usize>().ok()).filter(|i| *i < specs.len()) {
                        outcomes[i] = Some(engine::read_job(job, &nonce, name.is_some(), cfg.frames_threshold()));
                    }
                }
            }
            Err(f) => {
                let msg = format!("{}{}", f.error, if f.stderr_tail.is_empty() { String::new() } else { format!(" (r-engine's last lines: {})", f.stderr_tail.join(" | ")) });
                if json_mode {
                    let mut eng = engine::engine_block(&exe, &version, source, workers, file_timeout, engine_started.elapsed().as_millis() as u64, specs.len(), 0);
                    eng["stderrTail"] = json!(f.stderr_tail);
                    println!("{}", json!({"tier": tier, "error": msg, "exitCode": 1, "engine": eng, "warnings": warnings}));
                    std::process::exit(1);
                }
                finish_err(false, 1, msg);
            }
        }
    }
    let engine_ms = engine_started.elapsed().as_millis() as u64;
    drop(slots);
    let frameless = outcomes.iter().flatten().filter(|o| o.engine["framesMissing"] == true).count();
    if frameless > 0 {
        let w = format!("framesMissing: r-engine {version} gave no frame count for {frameless} spec files, so they were routed (virtualTime); gate.test.engine.maxFrames false turns the rule off");
        if !json_mode {
            eprintln!("gate: WARNING: {w}");
        }
        warnings.push(w);
    }
    let ran = outcomes.iter().filter(|o| o.is_some()).count();
    // the follow-up: routed files in Studio, one run unless two roots share a Jest path
    let routed: Vec<usize> = (0..specs.len()).filter(|&i| pre[i].is_some() || !outcomes[i].as_ref().is_some_and(engine::Outcome::trusted)).collect();
    let mut studio = engine::Studio::NotAsked;
    let mut studio_runs: Vec<Value> = vec![];
    // solo reruns that started and failed: (file, error)
    let mut alone_failed: Vec<(String, String)> = vec![];
    if !routed.is_empty() && o.follow != Follow::No {
        let up = o.follow == Follow::Required || matches!(http(port, "GET", "/gate/status", None), Ok((200, _)));
        if !up {
            studio = engine::Studio::Skipped(format!("serve not running on 127.0.0.1:{port}"));
            if !json_mode {
                eprintln!("gate: no gate serve on 127.0.0.1:{port}: the {} routed files weren't run in Studio (start serve, or run plain gate test)", routed.len());
            }
        } else {
            let groups = engine::studio_groups(&specs, &routed);
            let many = groups.len() > 1;
            let mut runs = vec![];
            // solo reruns made so far, across every group: ALONE_CAP is per follow-up
            let mut alone_runs = 0usize;
            for (roots, patterns) in groups {
                if !json_mode {
                    let n = routed.iter().filter(|&&i| roots.contains(&specs[i].root)).count();
                    if many {
                        eprintln!("gate: running the {n} routed files of {} in Studio (roots sharing Jest paths run apart)", roots.join(", "));
                    } else {
                        eprintln!("gate: running the {n} routed files in Studio");
                    }
                }
                let body = test_body(&project, roots.clone(), &jest, patterns, name.clone(), o.timeout, o.wait, (o.sound, o.force));
                // serve answers the POST before it judges the start: a refusal (no slot, no memory,
                // others in line) comes back as a done run marked `refused`, a test Studio that
                // never started the run as one marked `notStarted`
                let started = studio_run(port, body, copy.as_deref(), &project, json_mode, Instant::now(), o.timeout).and_then(|v| match v["refused"] == true || v["notStarted"] == true {
                    true => Err(StudioErr::NotStarted(v["error"].as_str().unwrap_or("serve didn't start the test Studio").to_string())),
                    false => Ok(v),
                });
                let mut value = match started {
                    Ok(v) => v,
                    // auto: serve answered but didn't start it (memory, busy, another project)
                    // counts as serve down: the engine results stand
                    Err(StudioErr::NotStarted(e)) if o.follow == Follow::IfServe => {
                        if !json_mode {
                            eprintln!("gate: serve didn't start the Studio run ({e}): the routed files weren't run in Studio");
                        }
                        json!({"ran": false, "reason": e})
                    }
                    Err(e) => json!({"error": e.to_string()}),
                };
                let mut stop = value["error"].is_string() || value["ran"] == false;
                // a load error from sharing one DataModel (Blink): those files again, each alone
                let in_run: Vec<usize> = routed.iter().copied().filter(|&i| roots.contains(&specs[i].root)).collect();
                if !stop && in_run.len() > 1 {
                    let clashed = engine::clashed(&value);
                    for file in &clashed {
                        let Some(&i) = in_run.iter().find(|&&i| specs[i].file == *file) else { continue };
                        // past the cap, or after a solo run failed: left as Studio reported it
                        let skip = if alone_runs >= engine::ALONE_CAP {
                            Some(format!("{} at most are run again alone", engine::ALONE_CAP))
                        } else {
                            alone_failed.last().map(|(f, _)| format!("running {f} alone failed first"))
                        };
                        if let Some(why) = skip {
                            let w = format!("sharedDataModel: {file} failed to load beside other spec files ({why}); run it alone: gate test {file}");
                            if !json_mode {
                                eprintln!("gate: WARNING: {w}");
                            }
                            warnings.push(w);
                            continue;
                        }
                        alone_runs += 1;
                        if !json_mode {
                            eprintln!("gate: {file} failed to load beside other spec files (shared DataModel): running it alone in Studio");
                        }
                        let (r, p) = engine::studio_groups(&specs, &[i]).remove(0);
                        let body = test_body(&project, r, &jest, p, name.clone(), o.timeout, o.wait, (o.sound, o.force));
                        let alone = studio_run(port, body, copy.as_deref(), &project, json_mode, Instant::now(), o.timeout).and_then(|v| match v["refused"] == true || v["notStarted"] == true {
                            true => Err(StudioErr::NotStarted(v["error"].as_str().unwrap_or("serve didn't start the test Studio").to_string())),
                            false => Ok(v),
                        });
                        let alone = match alone {
                            Ok(v) => v,
                            Err(StudioErr::NotStarted(e)) if o.follow == Follow::IfServe => json!({"ran": false, "reason": e}),
                            Err(e) => json!({"error": e.to_string()}),
                        };
                        // only this file loses its verdict (notRun, so an r-engine fail of it counts
                        // unconfirmed); the group's other verdicts stand
                        value = engine::rerun_merged(&value, file, &alone);
                        if let Some(e) = alone["error"].as_str() {
                            if !json_mode {
                                eprintln!("gate: running {file} alone in Studio failed: {e}");
                            }
                            alone_failed.push((file.clone(), e.to_string()));
                        }
                    }
                }
                stop = stop || value["error"].is_string();
                if !stop {
                    studio_runs.push(value.clone());
                }
                runs.push(engine::StudioRun { roots, value });
                if stop {
                    break;
                }
            }
            studio = engine::Studio::Ran(runs);
        }
    }
    let mut v = engine::assemble(&specs, &pre, &outcomes, &studio);
    // a solo rerun that started and failed never leaves the run green
    if let Some((file, e)) = alone_failed.first() {
        if gate::testrun::exit_code(&v) == 0 {
            v["error"] = json!(format!("the Studio run of {file} alone failed: {e}"));
        }
    }
    // --strict: routed files not run fail an otherwise green run
    if o.strict && v["complete"] == false && gate::testrun::exit_code(&v) == 0 {
        let n = v["files"].as_array().into_iter().flatten().filter(|f| f["tier"] == "none").count();
        v["error"] = json!(format!("--strict: {n} routed spec files weren't run in Studio (see files[].routed); add --then-studio or run plain gate test"));
    }
    let code = gate::testrun::exit_code(&v);
    // engine results are never recorded as tested; a Studio follow-up records as partial
    // one record for the whole follow-up: a failing root's run is never overwritten by a pass
    let mut tested = Value::Null;
    if !studio_runs.is_empty() {
        let run = engine::combined(&studio_runs);
        if gate::testrun::exit_code(&run) != 1 {
            tested = gate::copies::Copies::open().ok().and_then(|c| gate::testrun::record_tested(&c, &project, copy.as_deref(), head, true, &run)).unwrap_or(Value::Null);
            if let Some(e) = tested["error"].as_str() {
                eprintln!("gate: WARNING: {e}");
            }
        }
    }
    let mut out = serde_json::Map::new();
    out.insert("tier".into(), json!(tier));
    for (k, x) in v.as_object_mut().unwrap().iter_mut() {
        out.insert(k.clone(), x.take());
    }
    let mut eng = engine::engine_block(&exe, &version, source, workers, file_timeout, engine_ms, specs.len(), ran);
    eng["cpuBusy"] = json!(cpu_busy);
    out.insert("engine".into(), eng);
    out.insert("tested".into(), tested);
    out.insert("testedNote".into(), json!(engine::TESTED_NOTE));
    out.insert("warnings".into(), json!(warnings));
    out.insert("exitCode".into(), json!(code));
    out.insert("ms".into(), json!(started.elapsed().as_millis() as u64));
    let out = Value::Object(out);
    if json_mode {
        println!("{out}");
    } else {
        print!("{}", engine::text(&out, code));
    }
    std::process::exit(code);
}

/// `gate engine status`: what the lookup finds, and whether it is new enough.
fn engine_status(json_mode: bool) {
    use gate::engine;
    let home = gate_home(json_mode);
    let mut v = json!({"pinned": engine::PINNED, "path": null, "source": null, "version": null, "ok": false});
    let code = match engine::find(std::env::var_os(engine::ENV), &home, std::env::var_os("PATH")) {
        Err(e) => {
            v["error"] = json!(e);
            1
        }
        Ok((exe, source)) => {
            v["path"] = json!(exe.to_string_lossy());
            v["source"] = json!(source);
            match engine::run::version_text(&exe, &home).and_then(|t| engine::check_version(&exe, &t)) {
                Ok((version, warn)) => {
                    v["version"] = json!(version);
                    v["ok"] = json!(true);
                    if let Some(w) = warn {
                        v["warning"] = json!(w);
                    }
                    0
                }
                Err(e) => {
                    v["error"] = json!(e);
                    1
                }
            }
        }
    };
    v["exitCode"] = json!(code);
    if json_mode {
        println!("{v}");
    } else if code == 0 {
        println!("r-engine {} at {} ({}; pinned {})", v["version"].as_str().unwrap_or("?"), v["path"].as_str().unwrap_or("?"), v["source"].as_str().unwrap_or("?"), engine::PINNED);
        if let Some(w) = v["warning"].as_str() {
            eprintln!("gate: WARNING: {w}");
        }
    } else {
        eprintln!("gate: {}", v["error"].as_str().unwrap_or("r-engine can't be used"));
    }
    std::process::exit(code);
}

/// `gate engine install`: the pinned release from upstream, checked against the SHA-256
/// compiled into gate before anything is unpacked.
fn engine_install(force: bool, json_mode: bool) {
    use gate::engine;
    use std::io::Read;
    let home = gate_home(json_mode);
    let dest = engine::install_dir(&home);
    if !force && engine::installed(&dest) {
        let exe = dest.join(engine::exe_name());
        let version = engine::run::version_text(&exe, &home).ok().and_then(|t| engine::check_version(&exe, &t).ok()).map(|v| v.0);
        let v = json!({"state": "alreadyInstalled", "path": exe.to_string_lossy(), "dir": dest.to_string_lossy(), "version": version, "pinned": engine::PINNED, "exitCode": 0});
        if json_mode {
            println!("{v}");
        } else {
            println!("r-engine {} is already installed at {} (gate engine install --force installs it again)", version.as_deref().unwrap_or("?"), exe.display());
        }
        std::process::exit(0);
    }
    let Some((target, file, pin)) = engine::pin_for(std::env::consts::OS, std::env::consts::ARCH) else {
        finish_err(json_mode, 1, format!("gate has no pinned r-engine for {}-{}. {}", std::env::consts::OS, std::env::consts::ARCH, engine::not_installed()))
    };
    let mut pin = pin.to_string();
    // tests only (debug builds): a release never takes a pin from the environment
    if cfg!(debug_assertions) {
        if let Ok(p) = std::env::var("GATE_RENGINE_TEST_PIN") {
            pin = p;
        }
    }
    let base = std::env::var(engine::URL_ENV).ok().filter(|u| !u.is_empty()).unwrap_or(engine::RELEASE_URL.to_string());
    let url = format!("{}/{file}", base.trim_end_matches('/'));
    if !json_mode {
        eprintln!("gate: downloading {url}");
    }
    let bytes = (|| -> Result<Vec<u8>, String> {
        let resp = ureq::get(&url).timeout(Duration::from_secs(600)).call().map_err(|e| format!("download {url}: {e}"))?;
        let mut b = vec![];
        resp.into_reader().take(512 * 1024 * 1024).read_to_end(&mut b).map_err(|e| format!("download {url}: {e}"))?;
        Ok(b)
    })()
    .unwrap_or_else(|e| finish_err(json_mode, 1, format!("{e}. Check the network and try again, or install by hand: {}", engine::not_installed())));
    let files = engine::verify_and_unzip(&bytes, &pin, &dest).unwrap_or_else(|e| finish_err(json_mode, 1, e));
    let exe = dest.join(engine::exe_name());
    let version = engine::run::version_text(&exe, &home).ok().and_then(|t| engine::check_version(&exe, &t).ok()).map(|v| v.0);
    let v = json!({
        "path": exe.to_string_lossy(), "dir": dest.to_string_lossy(), "target": target, "file": file, "sha256": pin,
        "state": "installed", "version": version, "pinned": engine::PINNED, "files": files,
        "licence": "r-engine is GPL (see LICENSE, NOTICE and SOURCE.md beside it); gate runs it as a separate program and doesn't ship it",
        "source": "https://github.com/Anime-Vanguards/r-engine (SOURCE.md names the commit)",
        "exitCode": 0,
    });
    if json_mode {
        println!("{v}");
    } else {
        println!("installed r-engine {} at {}", version.as_deref().unwrap_or(engine::PINNED), exe.display());
        println!("r-engine is GPL and separately installed: its LICENSE, NOTICE and SOURCE.md are beside it ({}).", dest.display());
    }
    std::process::exit(0);
}

fn test_text(r: &Value, code: i32) -> String {
    let mut out = String::new();
    for t in r["tests"].as_array().into_iter().flatten() {
        let mark = match t["status"].as_str() {
            Some("passed") => "PASS",
            Some("failed") => "FAIL",
            _ => "SKIP",
        };
        out += &format!("{mark}  {}  {}\n", t["file"].as_str().unwrap_or(""), t["name"].as_str().unwrap_or(""));
    }
    for f in r["failures"].as_array().into_iter().flatten() {
        out += &format!("\n--- {} > {}\n{}\n", f["file"].as_str().unwrap_or(""), f["test"].as_str().unwrap_or(""), f["message"].as_str().unwrap_or(""));
    }
    for f in r["suiteErrors"].as_array().into_iter().flatten() {
        out += &format!("\n--- {} failed to run\n{}\n", f["file"].as_str().unwrap_or(""), f["message"].as_str().unwrap_or(""));
    }
    if r["numTotal"].is_u64() {
        let n = |k: &str| r[k].as_u64().unwrap_or(0);
        out += &format!(
            "\nTests: {} failed, {} passed, {} skipped, {} total (spec files: {} failed of {})\n",
            n("numFailed"),
            n("numPassed"),
            n("numSkipped"),
            n("numTotal"),
            n("numFailedSuites"),
            n("numSuites")
        );
    }
    let ms = |k: &str| r[k].as_u64().map(|x| format!("{:.1} s", x as f64 / 1000.0)).unwrap_or("-".into());
    out += &format!("Studio boot {}, push {}, run {}\n", ms("bootMs"), ms("pushMs"), ms("runMs"));
    if let Some(e) = r["error"].as_str() {
        out += &format!("gate: {e}\n");
    } else if code == 1 {
        out += "gate: no test ran (check the paths and -t)\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `gate land --take-values` lands only through a serve whose hello says `takeValues`: an
    /// older one (no `features`, or without it) takes only services' values.
    #[test]
    fn take_values_needs_a_serve_that_says_so() {
        assert!(serve_takes_values(&json!({"gate": "1.10.0", "protocol": 12, "places": [], "features": gate::server::SERVE_FEATURES})));
        assert!(!serve_takes_values(&json!({"gate": "1.9.0", "protocol": 12, "places": []})));
        assert!(!serve_takes_values(&json!({"features": []})));
    }

    /// Who can be heard is said above the copies, from what an older serve sends too.
    #[test]
    fn the_copy_list_says_which_studios_can_be_heard() {
        let s = json!({"budget": {"studios": 3, "maxStudios": 3}, "copies": [
            {"id": "quiet", "state": "up", "pid": 1, "sound": "muted", "soundNote": null, "sourcePlace": 1},
            {"id": "loud", "state": "up", "pid": 2, "sound": "notMuted", "soundNote": "it runs from elsewhere", "sourcePlace": 1},
            {"id": "asked", "state": "up", "pid": 3, "sound": "on", "soundNote": "started with --sound", "sourcePlace": 1},
            {"id": "down", "state": "down", "pid": null, "sound": null, "sourcePlace": 1},
        ]});
        let t = copies_text(&s);
        let said: Vec<&str> = t.lines().take_while(|l| !l.contains("quiet  up")).filter(|l| l.starts_with("  NOT MUTED: ")).collect();
        assert_eq!(said.len(), 2, "{t}");
        assert!(said[0].contains("loud's hidden Studio can be heard") && said[0].contains("it runs from elsewhere") && said[0].contains("gate studio down loud"), "{t}");
        assert!(said[1].contains("asked's") && said[1].contains("--sound"), "{t}");
        assert!(t.contains("    sound: muted\n"), "{t}");
    }

    /// `gate copy refresh` rewrites the file itself only when no serve listens: a serve that
    /// took the request and didn't answer in time may have refreshed the copy already.
    #[test]
    fn only_a_refused_connection_counts_as_no_serve() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let refused = gate::http1::request(port, "POST", "/gate/copy/refresh", b"{}", Duration::from_secs(5)).unwrap_err();
        assert!(no_serve_there(&refused), "{refused:?}");
        // a serve that takes the request and stays quiet
        let quiet = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = quiet.local_addr().unwrap().port();
        let held = std::thread::spawn(move || {
            let (s, _) = quiet.accept().unwrap();
            std::thread::sleep(Duration::from_millis(1500));
            drop(s);
        });
        let late = gate::http1::request(port, "POST", "/gate/copy/refresh", b"{}", Duration::from_millis(300)).unwrap_err();
        assert!(!no_serve_there(&late), "{late:?}");
        held.join().unwrap();
    }
}

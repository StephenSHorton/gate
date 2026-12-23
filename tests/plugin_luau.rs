//! Runs the real plugin (`plugin/Gate.server.luau`) under `luau.exe` against stand-in instances
//! (`tests/plugin/prelude.luau`), then a test body that calls its locals (`start`, `applyOp`,
//! ...). Not Studio: what Studio does beyond the prelude's fakes is still untested here.
//!
//! luau.exe: `GATE_LUAU`, else `~/tools/luau/luau.exe` (where the checks in CLAUDE.md expect
//! luau-compile). On Windows a missing luau fails the test; elsewhere it is skipped.

use std::path::PathBuf;
use std::process::Command;

fn luau() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("GATE_LUAU") {
        return Some(PathBuf::from(p));
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let exe = if cfg!(windows) { "luau.exe" } else { "luau" };
    let p = PathBuf::from(home).join("tools").join("luau").join(exe);
    p.exists().then_some(p)
}

fn run(body: &str, name: &str) {
    let Some(luau) = luau() else {
        if cfg!(windows) {
            panic!("luau.exe not found: put it in ~/tools/luau or set GATE_LUAU");
        }
        eprintln!("skipped: no luau (set GATE_LUAU)");
        return;
    };
    let root = env!("CARGO_MANIFEST_DIR");
    let prelude = std::fs::read_to_string(format!("{root}/tests/plugin/prelude.luau")).unwrap();
    let chunk = format!("{prelude}\n{}\n{body}\n", gate::PLUGIN_SOURCE);
    let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("plugin-{name}-{}.luau", std::process::id()));
    std::fs::write(&file, chunk).unwrap();
    let out = Command::new(&luau).arg(&file).output().unwrap_or_else(|e| panic!("run {}: {e}", luau.display()));
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let _ = std::fs::remove_file(&file);
    assert!(out.status.success() && !text.contains("FAIL") && text.contains("all plugin checks passed"), "{text}");
}

#[test]
fn plugin_scan_swap_and_del_keep_studio_edits() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/ops.luau")).unwrap();
    run(&body, "ops");
}

#[test]
fn plugin_assets_find_upload_and_swap_copy_made_content() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/assets.luau")).unwrap();
    run(&body, "assets");
}

#[test]
fn plugin_regen_repairs_only_doubled_procedural_models() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/regen.luau")).unwrap();
    run(&body, "regen");
}

#[test]
fn plugin_models_and_tables_apply_whole_and_stay_opaque() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/models.luau")).unwrap();
    run(&body, "models");
}

#[test]
fn plugin_model_replace_and_delete_refuse_open_scripts() {
    let plugin = include_str!("../plugin/Gate.server.luau");
    assert!(
        plugin.lines().any(|l| l.trim_start().starts_with("body.features = {") && l.contains(r#""modelOpen""#)),
        "the plugin says modelOpen in begin's features"
    );
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/model_open.luau")).unwrap();
    run(&body, "model_open");
}

#[test]
fn plugin_copy_read_serializes_a_copy_subtree_and_writes_nothing() {
    let plugin = include_str!("../plugin/Gate.server.luau");
    assert!(
        plugin.lines().any(|l| l.trim_start().starts_with("body.features = {") && l.contains(r#""copyRead""#)),
        "the plugin says copyRead in begin's features"
    );
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/copy_read.luau")).unwrap();
    run(&body, "copy_read");
}

#[test]
fn plugin_many_replaces_look_through_the_place_once() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/world.luau")).unwrap();
    run(&body, "world");
}

#[test]
fn plugin_inbound_scan_leaves_out_studios_own_ui() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/ref_scope.luau")).unwrap();
    run(&body, "ref_scope");
}

/// A failed property read is slow (0.6 ms on a Mac): a look at a unit and the end of an apply ask
/// an instance only for the reference properties its class has, not for all eight.
#[test]
fn plugin_asks_each_class_once_which_references_it_has() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/ref_reads.luau")).unwrap();
    run(&body, "ref_reads");
}

#[test]
fn plugin_world_order_op_restores_mains_order() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/world_order.luau")).unwrap();
    run(&body, "world-order");
}

#[test]
fn plugin_ops_keep_primary_parts_pivots_and_open_scripts() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/ops_keep.luau")).unwrap();
    run(&body, "ops-keep");
}

/// A unit half in would read as a person's edit at the next land, and an editor that closes takes
/// what was typed in it along.
#[test]
fn plugin_leaves_a_unit_whole_while_a_script_it_would_close_is_open() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/open_scripts.luau")).unwrap();
    run(&body, "open-scripts");
}

/// A land that points a reference elsewhere, or clears it, checks it still names what the plan read.
/// The same land may have renamed, moved, replaced or deleted that by then: nobody's edit.
#[test]
fn plugin_points_references_whose_old_target_the_same_land_changed() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/moved_targets.luau")).unwrap();
    run(&body, "moved-targets");
}

#[test]
fn plugin_moves_a_procedural_model_with_what_it_generated() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/pivot.luau")).unwrap();
    run(&body, "pivot");
}

#[test]
fn plugin_engine_side_effects_are_not_clashes() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/coupled.luau")).unwrap();
    run(&body, "coupled");
}

#[test]
fn plugin_settled_assembly_cframe_passes_expect_a_real_move_doesnt() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/settle.luau")).unwrap();
    run(&body, "settle");
}

#[test]
fn plugin_unit_right_under_a_service_inserts_and_resolves_through_it() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/lighting.luau")).unwrap();
    run(&body, "lighting");
}

/// `tests/plugin/joints.luau` with `CASE` set to one of its cases.
fn joints(case: &str) {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/joints.luau")).unwrap();
    run(&format!("CASE = \"{case}\"\n{body}"), &format!("joints-{case}"));
}

#[test]
fn plugin_replace_with_rigid_constraint_keeps_partner_expect() {
    joints("rigid");
}

#[test]
fn plugin_outside_weld_joining_unit_parts_is_off_during_replace() {
    joints("outside");
}

#[test]
fn plugin_set_enabled_on_joint_checks_original_value() {
    joints("enabled");
}

#[test]
fn plugin_inserted_joint_is_off_until_the_end() {
    joints("inserted");
}

#[test]
fn plugin_joint_main_points_elsewhere_takes_it_as_its_part_is_replaced() {
    joints("repointed");
}

#[test]
fn plugin_land_without_drag_risk_toggles_no_joints() {
    joints("untouched");
}

/// `tests/plugin/generator_switch.luau` with `CASE` set to one of its cases.
fn generator_switch(case: &str) {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/generator_switch.luau")).unwrap();
    run(&format!("CASE = \"{case}\"\n{body}"), &format!("generator-{case}"));
}

#[test]
fn plugin_removes_an_old_generators_attribute_after_the_generator_moves() {
    generator_switch("switch");
}

#[test]
fn plugin_waits_the_settle_again_before_reading_back_late_removals() {
    generator_switch("settle");
}

#[test]
fn plugin_service_props_set_owned_keys_and_report_the_service() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/services.luau")).unwrap();
    run(&body, "services");
}

/// A delivered Color3 (Terrain.WaterColor set in Studio's 0-255 fields, n/255) holds the project's
/// decimals when every channel rounds to the same 0-255 step: a `new` key passes, a value within
/// the same steps isn't an edit. World ops' sameAs stays exact.
#[test]
fn plugin_color3_in_the_same_0_255_steps_holds_the_projects_value() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/color8.luau")).unwrap();
    run(&body, "color8");
}

/// The plugin's terrain boxes in a copy: the `.vox` pack order (the sample's fingerprint is
/// `world::terrain::tests::SAMPLE_FP`, the same voxels packed by Rust), pull, read, slots set
/// before boxes, compare-and-swaps, refusals outside copies.
#[test]
fn plugin_terrain_packs_in_rusts_order_and_sets_slots_before_boxes() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/terrain.luau")).unwrap();
    run(&format!("SAMPLE_FP = \"220d93c3-294912\"\n{body}"), "terrain");
}

/// Terrain landed into the real place (W7-land): lease, checks, paste and read-back of a box in
/// one step that never yields, one settle per job, nothing stamped there; a merged box (W8) writes
/// only its runs in such a step and is put back whole when a write throws or the read-back differs.
#[test]
fn plugin_terrain_land_checks_and_pastes_in_one_step() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/terrain_land.luau")).unwrap();
    run(&body, "terrain_land");
}

/// The live read and `gate world pull --from shared` in the real place (R6): a read writes
/// nothing and keeps the budget; a shared pull never marks, sets ids only under the lease.
#[test]
fn plugin_live_read_and_shared_pull_write_only_ids_under_the_lease() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/live_read.luau")).unwrap();
    run(&body, "live_read");
}

/// `gate copy refresh --paths` in a copy (feature refreshPaths): units replaced whole or by
/// path, subtrees inserted, only units stamped, a copy edit since the read refused.
#[test]
fn plugin_refresh_paths_swaps_whole_and_stamps_only_units() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/refresh_paths.luau")).unwrap();
    run(&body, "refresh_paths");
}

/// `gate test --copy`: who may run tests, what run mode holds, the edit DataModel unchanged.
#[test]
fn plugin_world_mirror_tracks_dirty_units_only_when_on_and_never_serializes_before_asked() {
    let plugin = include_str!("../plugin/Gate.server.luau");
    assert!(
        plugin.lines().any(|l| l.trim_start().starts_with("body.features = {") && l.contains(r#""worldMirror""#)),
        "the plugin says worldMirror in begin's features"
    );
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/world_mirror.luau")).unwrap();
    run(&body, "world_mirror");
}

#[test]
fn plugin_copy_test_fills_only_run_mode_and_only_for_its_own_copy() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/copy_test.luau")).unwrap();
    run(&body, "copy-test");
}

/// W5-stale-copy: the plugin says `studioVersion` in begin's features and sends Studio's
/// `version()` (guarded, so a host without it still begins); serve records it per copy.
#[test]
fn plugin_reports_studio_version_in_begin() {
    let plugin = include_str!("../plugin/Gate.server.luau");
    assert!(
        plugin.lines().any(|l| l.trim_start().starts_with("body.features = {") && l.contains(r#""studioVersion""#)),
        "the plugin says studioVersion in begin's features"
    );
    let begin = &plugin[plugin.find("local function begin()").unwrap()..];
    let begin = &begin[..begin.find("request(\"POST\", \"begin\"").unwrap()];
    assert!(begin.contains("pcall(function()") && begin.contains("local v = version()") && begin.contains("body.studioVersion = v"), "{begin}");
}

/// Reclaim's world check (features worldCheck, stampAfter): the baseline once per Studio launch,
/// before the first sweep; check reads that upload, mark and stamp nothing and see outside
/// references; a pull's stamp only after the CLI wrote the files.
#[test]
fn plugin_world_check_reads_against_a_baseline_and_stamps_pulls_after_the_write() {
    let plugin = include_str!("../plugin/Gate.server.luau");
    assert!(
        plugin.lines().any(|l| l.trim_start().starts_with("body.features = {") && l.contains(r#""worldCheck""#) && l.contains(r#""stampAfter""#)),
        "the plugin says worldCheck and stampAfter in begin's features"
    );
    let begin = &plugin[plugin.find("local function begin()").unwrap()..];
    let begin = &begin[..begin.find("\nend").unwrap()];
    assert!(begin.contains("IS_COPY and not WorldMirror.check.begun"), "begin takes the baseline once, in copies: {begin}");
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/world_check.luau")).unwrap();
    run(&body, "world_check");
}

/// Studio refuses plugin requests to raw IP addresses ("Request to private/reserved IP addresses
/// is not allowed", rolled out 2026-12-16): every request goes to `localhost`.
#[test]
fn plugin_calls_serve_by_name_never_by_ip() {
    let plugin = include_str!("../plugin/Gate.server.luau");
    assert!(!plugin.contains("http://127.") && !plugin.contains("http://[::1]"), "a request to a raw IP address");
    assert_eq!(plugin.matches("\"http://localhost:\"").count(), 5, "BASE, the activity report, the test files, the test result and the test started post");
}

/// A copy that can't reach serve says why, though it never connected: the boot timeout quotes
/// Studio's log. A real place without a serve stays quiet (that is its normal state).
#[test]
fn plugin_copy_names_a_failed_first_connection() {
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/no_serve.luau")).unwrap();
    run(&body, "no-serve");
}

#[test]
fn plugin_copy_jobs_refuse_while_playing() {
    let plugin = include_str!("../plugin/Gate.server.luau");
    assert!(
        plugin.lines().any(|l| l.trim_start().starts_with("body.features = {") && l.contains(r#""playGuard""#)),
        "the plugin says playGuard in begin's features"
    );
    let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plugin/play_guard.luau")).unwrap();
    run(&body, "play_guard");
}

fn retirement_fixture(body: &str, name: &str) {
    let mut fixture = String::from("local referenceProperties = {\n");
    for (class, props) in gate::world::retire::reference_properties(false) {
        fixture.push_str(&format!("[{class:?}] = {{"));
        for prop in props {
            fixture.push_str(&format!("{prop:?},"));
        }
        fixture.push_str("},\n");
    }
    // (a class whose reflected properties the stand-in lacks refuses every removal by itself)
    fixture.push_str("}\nCLASS_PROPS.Terrain.AssemblyRootPart = NONE\nCLASS_PROPS.Part.AssemblyRootPart = NONE\n");
    fixture.push_str(body);
    run(&fixture, name);
}

#[test]
fn plugin_retirement_rechecks_identity_edits_references_and_lease() {
    retirement_fixture(include_str!("plugin/retire.luau"), "retire");
}

#[test]
fn plugin_retirement_protects_sound_group_and_refuses_failed_reads() {
    retirement_fixture(include_str!("plugin/retire_sound.luau"), "retire-sound");
}

#[test]
fn plugin_retirement_takes_what_a_model_built_and_its_generator_reference() {
    retirement_fixture(include_str!("plugin/retire_generated.luau"), "retire-generated");
}

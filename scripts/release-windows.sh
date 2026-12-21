#!/usr/bin/env bash
# Build gate's Windows zip: gate.exe, gate-view.exe, LICENSE, README.md and
# THIRD-PARTY-LICENSES as dist/gate-<ver>-windows-x86_64.zip.
#
#   scripts/release-windows.sh <tag-or-commit> [--upload] [--force]
#
# Builds from the ref itself (a detached git worktree of it, never the current
# checkout): `cargo build --release --locked -p gate -p gate-view`, then
# THIRD-PARTY-LICENSES with cargo-about (installed if missing) under the
# licence policy in about.toml, which this script only reads: a crate under a
# licence not listed there fails the build until someone adds it on purpose.
#
# Without --upload (the default) it only builds into dist/, from any ref.
# --upload needs a tag v<ver> whose crate version is <ver> and an existing
# GitHub release, and attaches the zip; a zip the release already has is left
# alone unless --force. Other assets (the macOS zips) are never touched.
#
# GATE_RELEASE_TARGET_DIR: cargo's target folder (default
# ~/.cache/gate-release/target, shared across runs so builds are incremental).
#
# Needs: Windows (Git Bash), the MSVC toolchain and Windows SDK (rc.exe embeds
# gate-view's icon), and for --upload gh signed in with write access.
set -euo pipefail

usage() { echo "usage: scripts/release-windows.sh <tag-or-commit> [--upload] [--force]" >&2; exit 1; }

# egui's default fonts (crate epaint_default_fonts) ship notices cargo-about can't see: it
# emits only the licence ids of the crate's SPDX expression, so Hack's Bitstream Vera
# licence and copyright lines (fonts/Hack-Regular.txt), the emoji icon font's MIT notice
# and the fonts' own copyright lines never reach THIRD-PARTY-LICENSES. Append every
# fonts/*.txt of the crate verbatim. $1 = source checkout, $2 = THIRD-PARTY-LICENSES.
append_font_notices() {
  local manifest dir f
  manifest="$(cd "$1" && cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc \
    | { grep -o '"manifest_path":"[^"]*epaint_default_fonts-[^"]*Cargo.toml"' || true; } | head -n1 \
    | sed -e 's/^"manifest_path":"//' -e 's/"$//' -e 's/\\\\/\//g')"
  [[ -n "$manifest" ]] || { echo "error: epaint_default_fonts isn't in the build graph; check egui's default_fonts and this script's font notices" >&2; exit 1; }
  dir="$(dirname "$(cygpath -u "$manifest")")/fonts"
  {
    printf '\n%s\n' "--------------------------------------------------------------------------------"
    echo "Font notices bundled with $(basename "$(dirname "$dir")") (egui's default fonts, embedded in gate-view)"
    for f in "$dir"/*.txt; do
      printf '\n==> fonts/%s <==\n\n' "$(basename "$f")"
      cat "$f"
    done
  } >>"$2"
}

# Luau (crate luau0-src, built into gate-view for --run) is MIT, but cargo-about emits only
# the licence id: its copyright lines (Roblox Corporation, Lua.org, PUC-Rio, the crate's
# author) never reach THIRD-PARTY-LICENSES. Append the crate's LICENSE verbatim.
# $1 = source checkout, $2 = THIRD-PARTY-LICENSES.
append_luau_notice() {
  local manifest dir
  manifest="$(cd "$1" && cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc \
    | { grep -o '"manifest_path":"[^"]*luau0-src-[^"]*Cargo.toml"' || true; } | head -n1 \
    | sed -e 's/^"manifest_path":"//' -e 's/"$//' -e 's/\\\\/\//g')"
  [[ -n "$manifest" ]] || { echo "error: luau0-src isn't in the build graph; check gate-view's mlua and this script's Luau notice" >&2; exit 1; }
  dir="$(dirname "$(cygpath -u "$manifest")")"
  {
    printf '\n%s\n' "--------------------------------------------------------------------------------"
    echo "Luau's notice, from $(basename "$dir") (Luau, built into gate-view to run a model's code)"
    printf '\n'
    cat "$dir/LICENSE"
  } >>"$2"
}

# The Luau notice every gate-view release must carry. $1 = THIRD-PARTY-LICENSES.
check_luau_notice() {
  local want
  for want in "Roblox Corporation" "Lua.org, PUC-Rio" "luau-src crate"; do
    grep -q "$want" "$1" || { echo "error: THIRD-PARTY-LICENSES lacks \"$want\" (Luau's notice); check luau0-src's LICENSE and append_luau_notice" >&2; exit 1; }
  done
}

# The font licences every gate-view release must carry. $1 = THIRD-PARTY-LICENSES.
check_font_notices() {
  local want
  for want in "OFL-1.1" "UBUNTU FONT LICENCE" "BITSTREAM VERA LICENSE" "Source Foundry Authors" "John Slegers"; do
    grep -q "$want" "$1" || { echo "error: THIRD-PARTY-LICENSES lacks \"$want\" (egui's font notices); check egui's default_fonts and append_font_notices" >&2; exit 1; }
  done
}

# Stops when the checkout changed a file's line endings from what the commit holds. $1 = source checkout.
check_line_endings() {
  local changed
  changed="$(git -C "$1" ls-files --eol | awk '$1 == "i/lf" && $2 != "w/lf"')"
  [[ -z "$changed" ]] || { printf 'error: the checkout changed line endings; the zip would not hold the bytes of the commit:\n%s\n' "$(head -n 10 <<<"$changed")" >&2; exit 1; }
}

ref=""
upload=0
force=0
for arg in "$@"; do
  case "$arg" in
    --upload) upload=1 ;;
    --force) force=1 ;;
    -h|--help) usage ;;
    -*) echo "unknown option $arg" >&2; usage ;;
    *) [[ -z "$ref" ]] || usage; ref="$arg" ;;
  esac
done
[[ -n "$ref" ]] || usage

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) ;;
  *) echo "error: run this on Windows (Git Bash): it builds the Windows zip" >&2; exit 1 ;;
esac

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"

if (( upload )); then
  git rev-parse -q --verify "refs/tags/$ref" >/dev/null || git fetch --quiet origin "refs/tags/$ref:refs/tags/$ref" \
    || { echo "error: --upload needs a tag; no tag $ref here or on origin (push the tag first)" >&2; exit 1; }
fi
commit="$(git rev-parse -q --verify "$ref^{commit}")" || { echo "error: $ref is no tag or commit here" >&2; exit 1; }

existing=""
if (( upload )); then
  existing="$(gh release view "$ref" --json assets -q '.assets[].name')" \
    || { echo "error: no GitHub release for $ref; create it first (gh release create $ref)" >&2; exit 1; }
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/gate-release-windows.XXXXXX")"
wt="$work/src"
cleanup() { git -C "$repo_root" worktree remove --force "$wt" >/dev/null 2>&1 || true; rm -rf "$work"; }
trap cleanup EXIT

# The commit's exact bytes: gate.exe embeds the skill and the Studio plugin, and Git for
# Windows' default core.autocrlf=true would check them out (and so ship them) with CRLF.
git -c core.autocrlf=false -c core.eol=lf worktree add --quiet --detach "$wt" "$commit"
check_line_endings "$wt"

[[ -f "$wt/viewer/Cargo.toml" ]] || { echo "error: $ref has no viewer/ (gate-view); this script builds releases from viewer phase 1 on" >&2; exit 1; }
[[ -f "$wt/about.toml" && -f "$wt/about.hbs" ]] || { echo "error: $ref has no about.toml/about.hbs (cargo-about's licence policy and template)" >&2; exit 1; }

crate_ver="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$wt/Cargo.toml" | head -n1)"
view_ver="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$wt/viewer/Cargo.toml" | head -n1)"
[[ "$crate_ver" == "$view_ver" ]] || { echo "error: $ref holds gate $crate_ver but gate-view $view_ver; give them one version" >&2; exit 1; }
if (( upload )); then
  [[ "$ref" == "v$crate_ver" ]] || { echo "error: tag $ref holds crate version $crate_ver; --upload wants tag v$crate_ver" >&2; exit 1; }
fi
ver="$crate_ver"
name="gate-$ver-windows-x86_64.zip"
dist="$repo_root/dist"
mkdir -p "$dist"

if (( upload && !force )) && grep -qx "$name" <<<"$existing"; then
  echo "$ref: $name already attached; left unchanged (--force to replace)"
  exit 0
fi

target_dir="${GATE_RELEASE_TARGET_DIR:-$HOME/.cache/gate-release/target}"
echo "$ref ($commit): building gate and gate-view $ver"
(cd "$wt" && cargo build --release --locked -p gate -p gate-view --target-dir "$target_dir")

if ! cargo about --version >/dev/null 2>&1; then
  echo "$ref: installing cargo-about (THIRD-PARTY-LICENSES)"
  cargo install cargo-about --locked --features cli
fi
stage="$work/stage"
mkdir -p "$stage"
echo "$ref: THIRD-PARTY-LICENSES (cargo-about $(cargo about --version | awk '{print $2}'), policy $wt/about.toml)"
(cd "$wt" && cargo about generate --workspace --locked --fail --target x86_64-pc-windows-msvc \
  -c about.toml about.hbs -o "$stage/THIRD-PARTY-LICENSES")
append_font_notices "$wt" "$stage/THIRD-PARTY-LICENSES"
check_font_notices "$stage/THIRD-PARTY-LICENSES"
append_luau_notice "$wt" "$stage/THIRD-PARTY-LICENSES"
check_luau_notice "$stage/THIRD-PARTY-LICENSES"

cp "$target_dir/release/gate.exe" "$target_dir/release/gate-view.exe" "$wt/LICENSE" "$wt/README.md" "$stage/"
rm -f "$dist/$name"
# Windows' own bsdtar writes zips (-a by the .zip name); Git Bash's tar can't.
/c/Windows/System32/tar.exe -a -c -f "$(cygpath -w "$dist/$name")" -C "$(cygpath -w "$stage")" \
  gate.exe gate-view.exe LICENSE README.md THIRD-PARTY-LICENSES
echo "$ref: $dist/$name $(sha256sum "$dist/$name" | cut -d' ' -f1)"
/c/Windows/System32/tar.exe -t -v -f "$(cygpath -w "$dist/$name")"

if (( upload )); then
  gh release upload "$ref" "$dist/$name" --clobber
  echo "$ref: attached $name"
fi

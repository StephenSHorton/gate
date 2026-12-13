#!/usr/bin/env bash
# Build gate's macOS zips for a release tag and attach them to its GitHub release.
#
#   scripts/release-mac.sh <tag> [--force]
#   scripts/release-mac.sh <tag-or-commit> --no-upload
#
# Builds aarch64-apple-darwin and x86_64-apple-darwin from the ref itself (a
# detached git worktree of it, never the current checkout):
# `cargo build --release --locked -p gate -p gate-view`. Each zip,
# gate-<ver>-macos-<arch>.zip, holds `gate`, `gate-view` (the model viewer, what
# `gate view` runs), `Gate Viewer.app` (the same gate-view as an app, only for
# `gate view --register`: macOS opens files only in apps), `LICENSE`,
# `README.md` and `THIRD-PARTY-LICENSES` (cargo-about, installed if missing, under the licence
# policy in about.toml, plus egui's font notices). The app is signed ad hoc.
# A zip the release already has is left alone (so a re-run changes nothing)
# unless --force, which rebuilds and replaces it. Other assets (the Windows
# zip) are never touched. --no-upload only builds, into dist/, from any ref.
#
# Nothing here runs the app: running it registers that copy with macOS.
#
# Needs: macOS, rustup targets aarch64-apple-darwin and x86_64-apple-darwin,
# and gh signed in with write access to the repo.
set -euo pipefail

app="Gate Viewer.app"

usage() { echo "usage: scripts/release-mac.sh <tag> [--force] | <tag-or-commit> --no-upload" >&2; exit 1; }

# egui's default fonts (crate epaint_default_fonts) ship notices cargo-about can't see; as in
# release-windows.sh, append every fonts/*.txt of the crate verbatim.
# $1 = source checkout, $2 = THIRD-PARTY-LICENSES, $3 = rust target.
append_font_notices() {
  local manifest dir f
  manifest="$(cd "$1" && cargo metadata --format-version 1 --locked --filter-platform "$3" \
    | { grep -o '"manifest_path":"[^"]*epaint_default_fonts-[^"]*Cargo.toml"' || true; } | head -n1 \
    | sed -e 's/^"manifest_path":"//' -e 's/"$//')"
  [[ -n "$manifest" ]] || { echo "error: epaint_default_fonts isn't in the build graph; check egui's default_fonts and this script's font notices" >&2; exit 1; }
  dir="$(dirname "$manifest")/fonts"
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
# $1 = source checkout, $2 = THIRD-PARTY-LICENSES, $3 = rust target.
append_luau_notice() {
  local manifest dir
  manifest="$(cd "$1" && cargo metadata --format-version 1 --locked --filter-platform "$3" \
    | { grep -o '"manifest_path":"[^"]*luau0-src-[^"]*Cargo.toml"' || true; } | head -n1 \
    | sed -e 's/^"manifest_path":"//' -e 's/"$//')"
  [[ -n "$manifest" ]] || { echo "error: luau0-src isn't in the build graph; check gate-view's mlua and this script's Luau notice" >&2; exit 1; }
  dir="$(dirname "$manifest")"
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

# $1 = the folder to make the app in, $2 = source checkout, $3 = the built gate-view, $4 = version.
make_app() {
  local c="$1/$app/Contents"
  mkdir -p "$c/MacOS" "$c/Resources"
  sed "s/@VERSION@/$4/g" "$2/viewer/macos/Info.plist" >"$c/Info.plist"
  plutil -lint -s "$c/Info.plist"
  cp "$3" "$c/MacOS/gate-view"
  cp "$2/viewer/assets/gate.icns" "$c/Resources/gate.icns"
  # No Apple developer certificate: an ad hoc signature, enough for Apple silicon to run it.
  codesign --force --deep -s - "$1/$app"
  codesign --verify --deep --strict "$1/$app"
}

tag=""
force=0
upload=1
for arg in "$@"; do
  case "$arg" in
    --force) force=1 ;;
    --no-upload) upload=0 ;;
    -h|--help) usage ;;
    -*) echo "unknown option $arg" >&2; usage ;;
    *) [[ -z "$tag" ]] || usage; tag="$arg" ;;
  esac
done
[[ -n "$tag" ]] || usage

[[ "$(uname -s)" == "Darwin" ]] || { echo "error: run this on a Mac (it builds the macOS zips)" >&2; exit 1; }

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"

if (( upload )); then
  git rev-parse -q --verify "refs/tags/$tag" >/dev/null || git fetch --quiet origin "refs/tags/$tag:refs/tags/$tag" \
    || { echo "error: no tag $tag here or on origin; push the tag first" >&2; exit 1; }
fi
commit="$(git rev-parse -q --verify "$tag^{commit}")" || { echo "error: $tag is no tag or commit here" >&2; exit 1; }

targets=(aarch64-apple-darwin x86_64-apple-darwin)

installed="$(rustup target list --installed)"
for t in "${targets[@]}"; do
  grep -qx "$t" <<<"$installed" || { echo "error: rust target $t missing; run: rustup target add $t" >&2; exit 1; }
done

existing=""
if (( upload )); then
  existing="$(gh release view "$tag" --json assets -q '.assets[].name')" \
    || { echo "error: no GitHub release for $tag; create it first (gh release create $tag)" >&2; exit 1; }
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/gate-release-mac.XXXXXX")"
wt="$work/src"
cleanup() { git -C "$repo_root" worktree remove --force "$wt" >/dev/null 2>&1 || true; rm -rf "$work"; }
trap cleanup EXIT

git worktree add --quiet --detach "$wt" "$commit"

[[ -f "$wt/viewer/macos/Info.plist" ]] || { echo "error: $tag has no viewer/macos/ (the Mac viewer); build it with that tag's own scripts/release-mac.sh" >&2; exit 1; }

# The ref's own version, not the tag name's: refuse a mismatch.
ver="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$wt/Cargo.toml" | head -n1)"
view_ver="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$wt/viewer/Cargo.toml" | head -n1)"
[[ "$ver" == "$view_ver" ]] || { echo "error: $tag holds gate $ver but gate-view $view_ver; give them one version" >&2; exit 1; }
if (( upload )); then
  [[ "$tag" == "v$ver" ]] || { echo "error: tag $tag holds crate version $ver; uploading wants tag v$ver" >&2; exit 1; }
fi

# Shared across runs so a second tag builds incrementally; outside the repo.
target_dir="${GATE_RELEASE_TARGET_DIR:-$HOME/.cache/gate-release/target}"
dist="$repo_root/dist"
mkdir -p "$dist"

for t in "${targets[@]}"; do
  arch="${t%%-*}"
  name="gate-$ver-macos-$arch.zip"
  if (( upload && !force )) && grep -qx "$name" <<<"$existing"; then
    echo "$tag: $name already attached; left unchanged (--force to replace)"
    continue
  fi
  echo "$tag: building $t"
  (cd "$wt" && cargo build --release --locked -p gate -p gate-view --target "$t" --target-dir "$target_dir")
  if ! cargo about --version >/dev/null 2>&1; then
    echo "$tag: installing cargo-about (THIRD-PARTY-LICENSES)"
    cargo install cargo-about --locked --features cli
  fi
  stage="$work/stage-$arch"
  mkdir -p "$stage"
  (cd "$wt" && cargo about generate --workspace --locked --fail --target "$t" \
    -c about.toml about.hbs -o "$stage/THIRD-PARTY-LICENSES")
  append_font_notices "$wt" "$stage/THIRD-PARTY-LICENSES" "$t"
  check_font_notices "$stage/THIRD-PARTY-LICENSES"
  append_luau_notice "$wt" "$stage/THIRD-PARTY-LICENSES" "$t"
  check_luau_notice "$stage/THIRD-PARTY-LICENSES"
  cp "$target_dir/$t/release/gate" "$target_dir/$t/release/gate-view" "$wt/LICENSE" "$wt/README.md" "$stage/"
  make_app "$stage" "$wt" "$target_dir/$t/release/gate-view" "$ver"
  rm -f "$dist/$name"
  # -y: links stay links, as an app's signature expects.
  (cd "$stage" && zip -q -r -y -X "$dist/$name" gate gate-view "$app" LICENSE README.md THIRD-PARTY-LICENSES)
  echo "$tag: $name $(shasum -a 256 "$dist/$name" | cut -d' ' -f1)"
  if (( upload )); then
    gh release upload "$tag" "$dist/$name" --clobber
    echo "$tag: attached $name"
  fi
done

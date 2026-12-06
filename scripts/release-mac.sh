#!/usr/bin/env bash
# Build gate's macOS zips for a release tag and attach them to its GitHub release.
#
#   scripts/release-mac.sh <tag> [--force] [--no-upload]
#
# Builds aarch64-apple-darwin and x86_64-apple-darwin from the tag itself (a
# detached git worktree of the tag, never the current checkout), and zips
# `gate`, `LICENSE` and `README.md` flat as gate-<ver>-macos-<arch>.zip.
# A zip the release already has is left alone (so a re-run changes nothing)
# unless --force, which rebuilds and replaces it. Other assets (the Windows
# zip) are never touched. --no-upload only builds, into dist/.
#
# gate-view (the viewer) isn't in the Mac zips yet: Gate Viewer.app, its
# THIRD-PARTY-LICENSES (cargo-about, about.toml) and `-p gate-view` come with
# viewer phase 2 (docs/design/viewer.md); scripts/release-windows.sh shows the
# Windows half. A plain `cargo build` here still builds only gate.
#
# Needs: macOS, rustup targets aarch64-apple-darwin and x86_64-apple-darwin,
# and gh signed in with write access to the repo.
set -euo pipefail

usage() { echo "usage: scripts/release-mac.sh <tag> [--force] [--no-upload]" >&2; exit 1; }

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

git rev-parse -q --verify "refs/tags/$tag" >/dev/null || git fetch --quiet origin "refs/tags/$tag:refs/tags/$tag" \
  || { echo "error: no tag $tag here or on origin; push the tag first" >&2; exit 1; }

ver="${tag#v}"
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

git worktree add --quiet --detach "$wt" "$tag"

# The tag's own version, not the tag name's: refuse a mismatch.
crate_ver="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$wt/Cargo.toml" | head -n1)"
[[ "$crate_ver" == "$ver" ]] || { echo "error: tag $tag holds crate version $crate_ver, not $ver" >&2; exit 1; }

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
  (cd "$wt" && cargo build --release --locked --target "$t" --target-dir "$target_dir")
  stage="$work/stage-$arch"
  mkdir -p "$stage"
  cp "$target_dir/$t/release/gate" "$wt/LICENSE" "$wt/README.md" "$stage/"
  rm -f "$dist/$name"
  (cd "$stage" && zip -q -X "$dist/$name" gate LICENSE README.md)
  echo "$tag: $name $(shasum -a 256 "$dist/$name" | cut -d' ' -f1)"
  if (( upload )); then
    gh release upload "$tag" "$dist/$name" --clobber
    echo "$tag: attached $name"
  fi
done

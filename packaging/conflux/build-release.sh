#!/usr/bin/env bash
# Builds the files of a Conflux release from the last commit, in a clean Ubuntu 26.04 container:
#
#   dist/conflux/conflux-<version>-linux-x86_64.tar.zst             bin/ and share/, for any distribution
#   dist/conflux/conflux-teams_<version>_ubuntu26.04_amd64.deb      Ubuntu 26.04 LTS and newer
#   dist/conflux/SHA256SUMS
#
#   packaging/conflux/build-release.sh          build them
#   packaging/conflux/build-release.sh --check  only check that the version is the same everywhere
#
# Needs docker. The container keeps the compiler flags of this computer (-march=native) out of the
# program and has no CUDA: see "NVIDIA hardware video codecs" in THIRD_PARTY_NOTICES.md.
# JOBS limits the parallel compilers (default: half of the processors).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' crates/gnome/Cargo.toml | head -n1)"

# The version is in Cargo.toml. Cargo.lock, the newest release in the metainfo and the tag follow it.
fail() { echo "error: $*" >&2; exit 1; }
locked="$(sed -n '/^name = "conflux"$/{n;s/^version = "\(.*\)"/\1/p}' Cargo.lock)"
noted="$(sed -n 's/.*<release version="\([^"]*\)".*/\1/p' crates/gnome/data/io.github.wolfanger.Conflux.metainfo.xml | head -n1)"
[[ "$locked" == "$version" ]] || fail "Cargo.lock has conflux $locked, crates/gnome/Cargo.toml has $version"
[[ "$noted" == "$version" ]] || fail "the newest release in the metainfo is $noted, crates/gnome/Cargo.toml has $version"
grep -q "releases/tag/v$version<" crates/gnome/data/io.github.wolfanger.Conflux.metainfo.xml ||
  fail "the metainfo does not link to the release v$version"
# Rusty Teams' tags look the same: a v0.2.0 fetched from there is not ours.
if tagged="$(git rev-parse -q --verify "refs/tags/v$version^{commit}")" && [[ "$tagged" != "$(git rev-parse HEAD)" ]]; then
  echo "warning: the local tag v$version is another commit ($(git log -1 --format='%h, %an: %s' "$tagged"))." >&2
  echo "Do not push it: see Releasing in crates/gnome/README.md." >&2
fi
echo "Conflux $version"
if [[ "${1:-}" == "--check" ]]; then exit 0; fi

[[ -z "$(git status --porcelain --untracked-files=no)" ]] || fail "commit your changes first: the last commit is built"
work="$ROOT/target/conflux-release"
dist="$ROOT/dist/conflux"
rm -rf "$work/src" "$dist"
mkdir -p "$work/src" "$work/home" "$dist"
git archive HEAD | tar -x -C "$work/src"

docker build -q -t conflux-release - < packaging/conflux/Dockerfile
docker run --rm --init --user "$(id -u):$(id -g)" \
  -v "$work:/work" -v "$dist:/dist" -w /work/src \
  -e HOME=/work/home -e CARGO_TARGET_DIR=/work/target -e CARGO_INCREMENTAL=0 \
  -e CARGO_BUILD_JOBS="${JOBS:-$((($(nproc) + 1) / 2))}" \
  -e VERSION="$version" -e SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)" \
  conflux-release packaging/conflux/package.sh
(cd "$dist" && sha256sum -- * > SHA256SUMS && cat SHA256SUMS)

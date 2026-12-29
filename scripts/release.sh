#!/usr/bin/env bash
# Prepares a release: writes the version, turns the [Unreleased] section of CHANGELOG.md into its
# notes, commits and tags. It pushes nothing.
#
#   scripts/release.sh VERSION
#
# See docs/releasing.md.
set -euo pipefail

die() {
    echo "release: $*" >&2
    exit 1
}

[ $# -eq 1 ] || die "usage: scripts/release.sh VERSION"
cd "$(dirname "$0")/.."

branch=$(git branch --show-current)
[ "$branch" = main ] || die "releases are made from main, not from '$branch'"
changes=$(git status --porcelain)
[ -z "$changes" ] || die "the working tree is not clean"
git fetch --quiet --tags origin main
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || die "main differs from origin/main"
# The workflow refuses such a tag, and a tag cannot be deleted: the version would be lost.
git ls-files --error-unmatch THIRD-PARTY-LICENSES.md >/dev/null 2>&1 || die "THIRD-PARTY-LICENSES.md is not on main"

version=${1#v}
number='(0|[1-9][0-9]*)'
[[ $version =~ ^$number\.$number\.$number(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$ ]] ||
    die "'$version' is not a version like 1.2.3 or 1.2.3-rc.1"
tag=v$version
if git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null; then
    die "the tag $tag exists already"
fi

# The entries, without headings and blank lines.
awk '/^## / { open = ($0 == "## [Unreleased]") } open && !/^#/ && NF { found = 1 } END { exit !found }' CHANGELOG.md ||
    die "CHANGELOG.md has nothing under [Unreleased]"

# The tree was clean, so a failure from here on can restore it, the release commit included.
start=$(git rev-parse HEAD)
trap 'git reset --quiet --hard "$start"; rm -f Cargo.toml.bak CHANGELOG.new' EXIT
sed -i.bak "/^\[workspace\.package\]/,/^\[/ s/^version = \"[^\"]*\"/version = \"$version\"/" Cargo.toml
rm Cargo.toml.bak
cargo update --quiet --workspace
# A pre-release leaves the section open: its notes are what the next release has so far.
if [[ $version != *-* ]]; then
    awk -v heading="## [$version] - $(date +%F)" \
        '{ print } $0 == "## [Unreleased]" { print "\n" heading }' CHANGELOG.md >CHANGELOG.new
    mv CHANGELOG.new CHANGELOG.md
fi
git commit --quiet -m "chore: release $tag" -- Cargo.toml Cargo.lock CHANGELOG.md
git tag --annotate "$tag" -m "GateKeeper $version"
trap - EXIT

echo "Committed and tagged $tag. Check the notes in CHANGELOG.md, then publish:"
echo
echo "  git push --atomic origin main $tag"

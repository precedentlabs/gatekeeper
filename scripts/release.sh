#!/usr/bin/env bash
# Prepares a release: writes the version and the notes, commits and tags. It pushes nothing.
#
#   scripts/release.sh [VERSION]
#
# Without VERSION, git-cliff derives it from the commits since the last tag. See docs/releasing.md.
set -euo pipefail

die() {
    echo "release: $*" >&2
    exit 1
}

[ $# -le 1 ] || die "usage: scripts/release.sh [VERSION]"
cd "$(dirname "$0")/.."
command -v git-cliff >/dev/null || die "git-cliff is missing: cargo install --locked git-cliff"

branch=$(git branch --show-current)
[ "$branch" = main ] || die "releases are made from main, not from '$branch'"
changes=$(git status --porcelain)
[ -z "$changes" ] || die "the working tree is not clean"
git fetch --quiet --tags origin main
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || die "main differs from origin/main"
# The workflow refuses such a tag, and a tag cannot be deleted: the version would be lost.
git ls-files --error-unmatch THIRD-PARTY-LICENSES.md >/dev/null 2>&1 || die "THIRD-PARTY-LICENSES.md is not on main"

if [ $# -eq 1 ]; then
    version=${1#v}
else
    version=$(git-cliff --bumped-version)
    version=${version#v}
fi
number='(0|[1-9][0-9]*)'
[[ $version =~ ^$number\.$number\.$number(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$ ]] ||
    die "'$version' is not a version like 1.2.3 or 1.2.3-rc.1"
tag=v$version
if git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null; then
    die "the tag $tag exists already$([ $# -eq 1 ] || echo ': nothing to release')"
fi

# A pre-release lists what is new since the last tag, a release without a suffix everything since
# the last release without one.
if [[ $version == *-* ]]; then
    range=--unreleased
elif last=$(git describe --tags --abbrev=0 --match 'v[0-9]*' --exclude '*-*' 2>/dev/null); then
    range=$last..HEAD
else
    range=
fi

# The tree was clean, so a failure from here on can restore it, the release commit included.
start=$(git rev-parse HEAD)
trap 'git reset --quiet --hard "$start"; rm -f Cargo.toml.bak CHANGELOG.new' EXIT
sed -i.bak "/^\[workspace\.package\]/,/^\[/ s/^version = \"[^\"]*\"/version = \"$version\"/" Cargo.toml
rm Cargo.toml.bak
cargo update --quiet --workspace
# The new notes go above the earlier ones, under the header (`--prepend` takes no range).
git-cliff ${range:+"$range"} --tag "$tag" >CHANGELOG.new
# A release of `ci:`, `docs:` or `chore:` commits alone lists nothing: say so.
grep -q '^### ' CHANGELOG.new || printf '\nNo changes to the programs.\n' >>CHANGELOG.new
tail -n +2 CHANGELOG.md >>CHANGELOG.new
mv CHANGELOG.new CHANGELOG.md
git commit --quiet -m "chore: release $tag" -- Cargo.toml Cargo.lock CHANGELOG.md
git tag --annotate "$tag" -m "GateKeeper $version"
trap - EXIT

echo "Committed and tagged $tag. Check the notes in CHANGELOG.md, then publish:"
echo
echo "  git push --atomic origin main $tag"

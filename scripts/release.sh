#!/bin/sh
# Check, build and package a release on this Mac.
#   sh scripts/release.sh <notes.md>            everything except publishing; files land in dist/
#   sh scripts/release.sh <notes.md> --publish  also push main and the tag, and create the release
# Needs the tools named in scripts/build-linux-host.sh. The version is the one in Cargo.toml: raise and commit it first.
set -eu

cd "$(dirname "$0")/.."
NOTES=${1:-}
[ -f "$NOTES" ] || { echo "usage: sh scripts/release.sh <notes.md> [--publish]" >&2; exit 2; }
case "${2:-}" in
  '') PUBLISH=0 ;;
  --publish) PUBLISH=1 ;;
  *) echo "unknown option: $2" >&2; exit 2 ;;
esac

VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -n 1)
TAG="v$VERSION"
HEAD=$(git rev-parse HEAD)

# What cannot work should fail before the long part.
if [ "$PUBLISH" = 1 ]; then
  [ -z "$(git status --porcelain)" ] || { echo "commit your changes first" >&2; exit 1; }
  [ "$(git branch --show-current)" = main ] || { echo "releases are made from main" >&2; exit 1; }
  gh auth status >/dev/null 2>&1 || { echo "sign in to GitHub first: gh auth login" >&2; exit 1; }
  if gh release view "$TAG" >/dev/null 2>&1; then echo "$TAG is already released" >&2; exit 1; fi
  if git rev-parse -q --verify "refs/tags/$TAG" >/dev/null && [ "$(git rev-parse "$TAG^{commit}")" != "$HEAD" ]; then
    echo "the tag $TAG is on another commit" >&2
    exit 1
  fi
fi

cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p runwick --no-default-features --all-targets --locked -- -D warnings
# The tests must not touch the real data.
TEST_HOME=$(mktemp -d "${TMPDIR:-/tmp}/runwick-release.XXXXXX")
trap 'rm -rf "$TEST_HOME"' EXIT
RUNWICK_HOME="$TEST_HOME" SHELL=/bin/sh HISTFILE=/dev/null cargo test --workspace --locked --no-fail-fast

sh scripts/bundle-macos.sh
ZIP="Runwick-$TAG-macos-arm64.zip"
(
  cd dist
  rm -f "$ZIP" "$ZIP.sha256"
  ditto -c -k --keepParent Runwick.app "$ZIP"
  shasum -a 256 "$ZIP" >"$ZIP.sha256"
)
cat "$NOTES" - >"$TEST_HOME/notes.md" <<'N'

## Installing
For macOS 11 or later on Apple Silicon (arm64). The app is ad-hoc signed with the hardened runtime and is not notarized.

Unzip the download, move Runwick.app to /Applications, then right-click it → 열기, or run this before opening it:

```sh
xattr -dr com.apple.quarantine /Applications/Runwick.app
```

The accompanying .sha256 file contains the archive's SHA-256 checksum.
N
echo "packaged dist/$ZIP"
[ "$PUBLISH" = 1 ] || { echo "not published (add --publish)"; exit 0; }

[ "$(git rev-parse HEAD)" = "$HEAD" ] && [ -z "$(git status --porcelain)" ] || { echo "the sources changed meanwhile" >&2; exit 1; }
git rev-parse -q --verify "refs/tags/$TAG" >/dev/null || git tag "$TAG"
git push origin main "refs/tags/$TAG"
gh release create "$TAG" "dist/$ZIP" "dist/$ZIP.sha256" --verify-tag --title "Runwick $TAG" --notes-file "$TEST_HOME/notes.md"

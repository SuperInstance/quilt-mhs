#!/bin/sh
# Build the release bundle of one branch relative to `main`, in dist/:
#
#   dist/quilt-mhs-<branch>.bundle    the branch's commits (git bundle)
#   dist/patches/*.patch              one mbox patch per commit (git format-patch)
#   dist/quilt-mhs-<branch>.patch     the same changes as one patch (git diff)
#   dist/SHA256SUMS                   checksums of everything above
#
# Only committed history is bundled. Run it from any directory; the
# branch and the base can be overridden: BASE=main BRANCH=runnable-lab.
#
# Usage: scripts/make-bundle.sh

set -eu

BASE="${BASE:-main}"
BRANCH="${BRANCH:-runnable-lab}"

# The repository root, wherever this was started from.
cd "$(dirname "$0")/.."
ROOT=$(pwd)
DIST="$ROOT/dist"
NAME="quilt-mhs-$(printf '%s' "$BRANCH" | tr '/' '-')"
BUNDLE="$DIST/$NAME.bundle"
PATCH="$DIST/$NAME.patch"

fail() {
    printf 'make-bundle: %s\n' "$*" >&2
    exit 1
}

for ref in "$BASE" "$BRANCH"; do
    git rev-parse --verify --quiet "$ref^{commit}" >/dev/null \
        || fail "no such commit-ish: $ref"
done
[ "$(git rev-list --count "$BASE..$BRANCH")" -gt 0 ] \
    || fail "$BRANCH has no commits that $BASE does not have; nothing to bundle"

# A dirty tree is not an error, but the bundle cannot carry it: say so.
if [ -n "$(git status --porcelain)" ]; then
    DIRTY=yes
else
    DIRTY=no
fi

umask 022
mkdir -p "$DIST"
rm -rf "$DIST/patches"
rm -f "$BUNDLE" "$PATCH" "$DIST/SHA256SUMS"

# 1. The bundle: the commits of BRANCH that BASE does not have. The
#    commits at the boundary are prerequisites; `git bundle verify` in
#    the receiving repository checks they are present there.
git bundle create "$BUNDLE" "$BASE..$BRANCH"

# 2. One mbox patch per commit, in order.
git format-patch "$BASE..$BRANCH" -o "$DIST/patches" --quiet

# 3. The same changes as a single patch. Three dots: the diff is taken
#    from the merge base, so the patch applies on top of BASE even after
#    BASE has moved on. While BASE is the merge base this is exactly
#    `git diff BASE..BRANCH`.
git diff "$BASE...$BRANCH" >"$PATCH"

# 4. Checksums, relative to dist/ so `sha256sum -c SHA256SUMS` works there.
(
    cd "$DIST"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$NAME.bundle" "$NAME.patch" patches/*.patch >SHA256SUMS
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$NAME.bundle" "$NAME.patch" patches/*.patch >SHA256SUMS
    else
        fail "need sha256sum or shasum to write SHA256SUMS"
    fi
)

# The listing.
TIP=$(git rev-parse --short "$BRANCH")
COUNT=$(git rev-list --count "$BASE..$BRANCH")
printf '\n%s: %s commit(s) %s..%s, tip %s, tree %s\n' \
    "$NAME" "$COUNT" "$BASE" "$BRANCH" "$TIP" \
    "$( [ "$DIRTY" = yes ] && echo 'DIRTY (uncommitted changes are NOT in the bundle)' || echo clean )"
printf '\n'
(cd "$DIST" && ls -l "$NAME.bundle" "$NAME.patch" SHA256SUMS patches)
printf '\n%s\n' "--- dist/SHA256SUMS ---"
cat "$DIST/SHA256SUMS"

if [ "$DIRTY" = yes ]; then
    printf '\nWARNING: the working tree has uncommitted changes. They are not in\n' >&2
    printf 'the bundle or the patches. Commit them and run this again.\n' >&2
fi

cat <<EOF

To take the branch elsewhere, in a clone that has $BASE:

  # 1. Check the bundle against your clone (it needs the commits the branch
  #    starts from):
  git bundle verify $NAME.bundle

  # 2. Either fetch the branch from the bundle:
  git pull $NAME.bundle $BRANCH

  #    or replay the commits one by one (each patch is one commit, with its
  #    message and author). This advances the branch it is run on, so run
  #    it on a branch of your own:
  git checkout -b my-$BRANCH $BASE
  git am patches/*.patch

  #    or apply all the changes at once, as one uncommitted change
  #    (add --index to stage them too):
  git checkout $BASE
  git apply $NAME.patch

  # 3. Check the files against the checksums (run inside this dist directory):
  sha256sum -c SHA256SUMS

Written under $DIST
EOF

#!/bin/sh
# Embedded in the Ubuntu client. Never merge upstream or push on an app update.
set -eu
cd "$(dirname "$0")/.." # standalone
export GIT_TERMINAL_PROMPT=0
repo=https://github.com/tsblai/spool.git
ref=refs/heads/linux
fail() { echo "$1" >&2; exit 1; }
[ "$(git remote get-url origin)" = "$repo" ] || fail "Expected tsblai/spool as origin."
[ "$(git branch --show-current)" = linux ] || fail "Switch to the linux branch first."
[ -z "$(git status --porcelain)" ] || fail "Save or commit local changes first."
remote=$(timeout 45 git -c http.followRedirects=false ls-remote --exit-code --refs "$repo" "$ref") || fail "Could not check tsblai/spool."
tip=$(printf '%s\n' "$remote" | cut -f1)
[ "${#tip}" = 40 ] || fail "Invalid revision."
case "$tip" in *[!0-9a-f]*) fail "Invalid revision.";; esac
case "${1:-}" in
    --check) echo "$tip"; exit 0 ;;
    --install) [ "$tip" = "${2:-}" ] || fail "Branch changed. Check again." ;;
    "") ;;
    *) fail "Expected --check or --install REVISION." ;;
esac
timeout 180 git -c http.followRedirects=false fetch --no-tags "$repo" "$ref"
[ "$(git rev-parse FETCH_HEAD)" = "$tip" ] || fail "Branch changed. Check again."
git merge-base --is-ancestor HEAD "$tip" || fail "Local branch diverged. Review it before updating."
git merge --ff-only "$tip"
[ "$(git rev-parse HEAD)" = "$tip" ] && [ -z "$(git status --porcelain)" ] || fail "Checkout changed."
exec ./scripts/linux-install.sh

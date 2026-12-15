#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
if [ "$(git branch --show-current)" != linux ] || [ -n "$(git status --porcelain)" ]; then
    echo "Switch to linux with a clean checkout first." >&2
    exit 1
fi
git fetch origin
git fetch upstream
git merge --ff-only origin/linux
git merge --no-edit upstream/master
./scripts/linux-install.sh
git push --atomic origin refs/remotes/upstream/master:refs/heads/master linux:linux

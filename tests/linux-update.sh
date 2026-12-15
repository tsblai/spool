#!/bin/sh
# Exercise the standalone and embedded updater against an offline Git fixture.
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=Fixture GIT_AUTHOR_EMAIL=test@example.invalid
export GIT_COMMITTER_NAME=Fixture GIT_COMMITTER_EMAIL=test@example.invalid
git init -qb linux "$tmp/fork"
mkdir "$tmp/fork/scripts"
grep -Fx 'repo=https://github.com/tsblai/spool.git' scripts/linux-update.sh
sed "s|^repo=https://github.com/tsblai/spool.git$|repo=$tmp/fork|" scripts/linux-update.sh > "$tmp/fork/scripts/linux-update.sh"
printf '#!/bin/sh\ntouch ../installed\n' > "$tmp/fork/scripts/linux-install.sh"
cd "$tmp"
chmod +x fork/scripts/*.sh
git -C fork add .
git -C fork commit -qm initial
git clone -q fork client
git -C fork commit -qm update --allow-empty
tip=$(git -C fork rev-parse HEAD)
script="$tmp/client/scripts/linux-update.sh"
[ "$(sh -c "$(cat "$script")" "$script" --check)" = "$tip" ]
reject() {
 if "$script" "$@"; then echo "Unexpected success" >&2; exit 1; fi
 test ! -e installed
}
reject --install "$(git -C client rev-parse HEAD)"
touch client/dirty
reject --check
mv client/dirty .
git -C client remote set-url origin "$tmp/elsewhere"
reject --check
git -C client remote set-url origin "$tmp/fork"
git -C client switch -qc other
reject --check
git -C client switch -q linux
"$script" --install "$tip"
test -f installed
test "$(git -C client rev-parse HEAD)" = "$tip"

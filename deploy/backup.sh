#!/bin/sh
# Run on the server with a fresh destination on a protected backup volume.
set -eu
umask 077
dst=${1:?supply a new absolute backup directory}
case "$dst" in /*) ;; *) exit 2 ;; esac
mkdir -m 700 "$dst"
cd /opt/mcbrowser
exec 9>/run/lock/mcbrowser-deploy.lock
flock -x 9
dc() { docker compose --env-file /etc/mcbrowser/prod.env -f deploy/compose.yml "$@"; }
dc stop accounts sync
trap 'dc start accounts sync' EXIT
dc exec -T db pg_dump -Fc -U mcbrowser mcbrowser > "$dst/accounts.dump"
# With sync stopped the store has no application writers.
dc exec -T storage tar -C /objects -cf - . > "$dst/objects.tar"
tar -C /etc -cf "$dst/keys-and-env.tar" mcbrowser
git rev-parse HEAD > "$dst/REVISION"
(cd "$dst" && sha256sum accounts.dump objects.tar keys-and-env.tar REVISION > SHA256SUMS)

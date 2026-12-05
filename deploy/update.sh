#!/bin/sh
set -eu
cd /opt/mcbrowser
exec 9>/run/lock/mcbrowser-deploy.lock
flock -n 9 || exit 0
git fetch --quiet origin refs/heads/main:refs/remotes/origin/main
candidate=$(git rev-parse refs/remotes/origin/main)
state=/var/lib/mcbrowser
mkdir -p "$state"
previous=$(cat "$state/deployed" 2>/dev/null || true)
if [ "$previous" = "$candidate" ]; then exit 0; fi
dc() {
    config=$1
    shift
    docker compose --env-file /etc/mcbrowser/prod.env -f "$config" "$@"
}
compose=deploy/compose.yml
ready() {
    curl -fsS --max-time 5 http://127.0.0.1:18461/readyz >/dev/null &&
        curl -fsS --max-time 5 http://127.0.0.1:18462/readyz >/dev/null
}
deployed() {
    printf '%s\n' "$candidate" > "$state/deployed.new"
    mv "$state/deployed.new" "$state/deployed"
}
# The public update feed is a static file in this checkout. A new desktop
# release can publish it without recreating healthy account and mail services.
if [ -n "$previous" ] &&
    git diff --quiet "$previous" "$candidate" -- account-api mcbrowser-sync deploy/mail "$compose" &&
    ready; then
    git merge --ff-only "$candidate"
    deployed
    exit 0
fi
rollback=$(mktemp /run/mcbrowser-rollback.XXXXXX)
trap 'rm -f "$rollback"' EXIT
recoverable=false
if [ -n "$previous" ] && git show "$previous:deploy/compose.yml" > "$rollback"; then
    # Keep the identities of the running images before Compose replaces their tags.
    recoverable=true
    for service in accounts sync; do
        container=$(dc "$compose" ps -q "$service")
        if [ -z "$container" ]; then recoverable=false; break; fi
        old_image=$(docker inspect -f '{{.Image}}' "$container")
        docker tag "$old_image" "mcbrowser-$service:previous"
    done
fi
git merge --ff-only "$candidate"
dc "$compose" build
if dc "$compose" up -d --wait --wait-timeout 120 && ready; then
    deployed
    exit 0
fi
if [ "$recoverable" = true ]; then
    for service in accounts sync; do
        docker tag "mcbrowser-$service:previous" "mcbrowser-$service:latest"
    done
    # Absolute --project-directory preserves relative build contexts in the saved config.
    docker compose --project-directory /opt/mcbrowser/deploy --env-file /etc/mcbrowser/prod.env -f "$rollback" up -d --no-deps --no-build accounts sync
fi
exit 1

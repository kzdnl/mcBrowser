#!/bin/bash
# Run on a disposable macOS CI host with passwordless sudo and a GUI session.
set -euo pipefail
group="mcqa${GITHUB_RUN_ID:?}"
anchor="com.apple/$group"
token=""
cleanup() {
  sudo -n pfctl -a "$anchor" -F rules >/dev/null 2>&1 || true
  if [[ -n "$token" ]]; then sudo -n pfctl -X "$token" >/dev/null 2>&1 || true; fi
  sudo -n dseditgroup -o delete "$group"
}
sudo -n dseditgroup -o create "$group"
trap cleanup EXIT
gid=$(dscl . -read "/Groups/$group" PrimaryGroupID | awk '{print $2}')
[[ "$gid" =~ ^[0-9]+$ ]]
sudo -n pfctl -s Anchors | grep -q 'com.apple'
token=$(sudo -n pfctl -E 2>&1 | awk '/Token/ {print $NF}')
[[ -n "$token" ]]
echo "block return out quick on ! lo0 proto { tcp udp } all group $gid" | sudo -n pfctl -a "$anchor" -f -

# Use the logged-in GUI user with a group used only by these test processes.
# A numeric endpoint also checks the filter independently of DNS.
# The hosted runner permits sudo to root. Drop privileges before opening any sockets.
as_test() {
  sudo -n /usr/bin/python3 -c '
import os, pwd, sys
uid, gid = map(int, sys.argv[1:3])
user = pwd.getpwuid(uid)
os.initgroups(user.pw_name, gid)
os.setgid(gid)
os.setuid(uid)
os.environ.update(HOME=user.pw_dir, USER=user.pw_name, LOGNAME=user.pw_name)
os.execv(sys.argv[3], sys.argv[3:])
' "$(id -u)" "$gid" "$@"
}
[[ "$(as_test /usr/bin/id -g)" == "$gid" ]]
probe=(/usr/bin/curl --noproxy '*' -sS -o /dev/null --connect-timeout 4 https://1.1.1.1/)
"${probe[@]}"
if as_test "${probe[@]}"; then
  echo "The isolated test user group still has internet access" >&2
  exit 1
fi
as_test /usr/bin/env PATH="$PATH" TMPDIR="${TMPDIR:-/tmp}" \
  MCBROWSER_UPDATE_PUBLIC_KEY="${MCBROWSER_UPDATE_PUBLIC_KEY:-}" \
  MCBROWSER_VERIFY_OFFLINE=1 "$(command -v python3)" scripts/verify-installer.py "$1"

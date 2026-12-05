#!/bin/sh
set -eu
umask 077
root=${1:-/etc/mcbrowser}
# Refuse to replace any existing key or account database credential.
mkdir -p "$root"
mkdir "$root/keys"
test ! -e "$root/prod.env"
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:3072 -out "$root/keys/private.pem"
openssl pkey -in "$root/keys/private.pem" -pubout -out "$root/keys/public.pem"
openssl rand -out "$root/keys/otp" 32
{
  printf 'KEY_DIR=%s\n' "$root/keys"
  printf 'MAIL_FROM=login@browser.mcdev.su\n'
  printf 'DB_PASSWORD=%s\n' "$(openssl rand -hex 32)"
  printf 'S3_SECRET=%s\n' "$(openssl rand -hex 32)"
  printf 'STORE_KEY=k1:%s\n' "$(openssl rand -base64 32)"
  # Single quotes preserve literal backslash-n through Compose env-file parsing.
  printf "JWT_PUBLIC_PEM='%s'\n" "$(awk '{printf "%s\\n", $0}' "$root/keys/public.pem")"
} > "$root/prod.env"
chown -R 65532:65532 "$root/keys"
chmod 0500 "$root/keys"
chmod 0400 "$root/keys/"*

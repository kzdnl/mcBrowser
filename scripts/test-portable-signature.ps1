# Exercise the recovery updater's verification with a disposable signing key.
. (Join-Path $PSScriptRoot 'update-portable.ps1')
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
New-Item -ItemType Directory -Path $root | Out-Null
try {
  $key = Join-Path $root 'key.pem'
  $pub = Join-Path $root 'public.der'
  $manifest = Join-Path $root 'SHA256SUMS.txt'
  $sig = Join-Path $root 'SHA256SUMS.txt.sig'
  & openssl genpkey -algorithm ED25519 -out $key
  if ($LASTEXITCODE -ne 0) { throw 'Could not generate test key' }
  & openssl pkey -in $key -pubout -outform DER -out $pub
  if ($LASTEXITCODE -ne 0) { throw 'Could not read test public key' }
  $der = [IO.File]::ReadAllBytes($pub)
  $public = [Convert]::ToBase64String($der, $der.Length - 32, 32)
  [IO.File]::WriteAllText($manifest, 'original')
  & openssl pkeyutl -sign -rawin -inkey $key -in $manifest -out $sig
  if ($LASTEXITCODE -ne 0) { throw 'Could not sign test manifest' }
  Assert-ReleaseSignature $manifest $sig $public
  [IO.File]::AppendAllText($manifest, 'changed')
  $rejected = $false
  try { Assert-ReleaseSignature $manifest $sig $public } catch { $rejected = $true }
  if (-not $rejected) { throw 'Changed manifest was accepted' }
  Write-Output 'Verified genuine manifest and rejected modified bytes.'
} finally {
  Remove-Item -LiteralPath $root -Recurse -Force
}
exit 0

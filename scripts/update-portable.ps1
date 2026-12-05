<#
.SYNOPSIS
Updates a portable mcBrowser folder to the newest release.

.DESCRIPTION
Finds the version in the folder, downloads the newest portable ZIP of the same
channel, checks it against the release's SHA256SUMS.txt and replaces the
program files. The data, cache and logs folders (profiles, logins, settings)
do not change. When a file cannot be replaced, the old files are put back.

.PARAMETER Path
The portable folder: the one with McBrowser.exe and the .portable file, or the
folder that holds McBrowser-Portable. Without it, the script uses its own folder
when that is a portable folder, else it asks.

.PARAMETER Channel
stable or nightly. By default, the channel of the installed version.

.PARAMETER UpdatePublicKey
Trusted Base64-encoded 32-byte Ed25519 public key from the operator. Defaults
to MCBROWSER_UPDATE_PUBLIC_KEY. The recovery script requires OpenSSL 3 in PATH.

.PARAMETER Force
Installs the newest release also when the folder already has it.

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File update-portable.ps1 -Path "D:\McBrowser-Portable"
#>
[CmdletBinding()]
param(
  [string]$Path,
  [ValidateSet('stable', 'nightly')]
  [string]$Channel,
  [switch]$Force,
  [string]$UpdatePublicKey = $env:MCBROWSER_UPDATE_PUBLIC_KEY
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$Releases = @('https://browser.mcdev.su/api/app-releases', 'https://api.github.com/repos/kzdnl/mcBrowser/releases?per_page=20')
$Sidecars = @('mcbrowser-proxy.exe', 'xray.exe', 'mcbrowser-daemon.exe')
$Kept = @('data', 'cache', 'logs', '.update')

# What the run did, for the end of the script.
$State = @{ Asked = $false; KeepWork = $false }

# Ends the run with a message. `exit` would also close the window of a person
# who ran the script from a pasted command.
function Fail([string]$Message) {
  throw $Message
}

function Find-PortableFolder([string]$Candidate) {
  if (-not $Candidate) { return $null }
  $Candidate = $Candidate.Trim().Trim('"')
  foreach ($dir in @($Candidate, (Join-Path $Candidate 'McBrowser-Portable'))) {
    if (Test-Path -LiteralPath (Join-Path $dir '.portable') -PathType Leaf) {
      return (Resolve-Path -LiteralPath $dir).ProviderPath
    }
  }
  return $null
}

function Read-Folder {
  try {
    Add-Type -AssemblyName System.Windows.Forms
    $dialog = New-Object System.Windows.Forms.FolderBrowserDialog
    $dialog.Description = 'Select the portable mcBrowser folder (the one with McBrowser.exe)'
    if ($dialog.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { return $dialog.SelectedPath }
    return $null
  } catch {
    return Read-Host 'Portable mcBrowser folder'
  }
}

# The newest "McBrowser started version=..." line of the app's own log.
function Get-LoggedVersion([string]$Folder) {
  $logs = Get-ChildItem -LiteralPath (Join-Path $Folder 'logs') -Filter 'McBrowser*.log' -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTime -Descending
  foreach ($log in $logs) {
    $found = Select-String -LiteralPath $log.FullName -Pattern 'McBrowser started version=(\S+)' | Select-Object -Last 1
    if ($found) { return $found.Matches[0].Groups[1].Value }
  }
  return $null
}

function Get-Releases {
  foreach ($url in $Releases) {
    try {
      $list = Invoke-RestMethod -Uri $url -UseBasicParsing -TimeoutSec 30 -Headers @{ 'User-Agent' = 'mcbrowser-portable-update' }
      if ($list) { return @($list) }
    } catch {
      Write-Host "Could not read $url : $($_.Exception.Message)"
    }
  }
  return @()
}

function ConvertTo-Version([string]$Tag) {
  $parsed = $null
  if ([version]::TryParse(($Tag -replace '^v', '' -replace '[-+].*$', ''), [ref]$parsed)) { return $parsed }
  return $null
}

function Move-WithRetry([string]$From, [string]$To) {
  for ($attempt = 1; ; $attempt++) {
    try {
      Move-Item -LiteralPath $From -Destination $To -Force
      return
    } catch {
      if ($attempt -ge 20) { throw }
      Start-Sleep -Milliseconds 250
    }
  }
}

function Assert-ReleaseSignature([string]$Sums, [string]$Signature, [string]$PublicKey) {
  if (-not $PublicKey) { Fail 'The operator update public key is required.' }
  $raw = [Convert]::FromBase64String($PublicKey)
  if ($raw.Length -ne 32 -or (Get-Item -LiteralPath $Signature).Length -ne 64) {
    Fail 'Invalid Ed25519 public key or manifest signature.'
  }
  $openssl = (Get-Command openssl -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
  $header = [byte[]](0x30,0x2a,0x30,0x05,0x06,0x03,0x2b,0x65,0x70,0x03,0x21,0x00)
  $der = Join-Path (Split-Path -Parent $Sums) 'release-public.der'
  [IO.File]::WriteAllBytes($der, [byte[]]($header + $raw))
  try {
    & $openssl pkeyutl -verify -rawin -pubin -keyform DER -inkey $der -in $Sums -sigfile $Signature | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail 'The release checksum signature is invalid.' }
  } finally {
    Remove-Item -LiteralPath $der -Force
  }
}

function Update-PortableFolder {
  # --- the folder -------------------------------------------------------------

  $folder = Find-PortableFolder $Path
  if (-not $folder -and -not $Path -and $PSScriptRoot) { $folder = Find-PortableFolder $PSScriptRoot }
  if (-not $folder -and -not $Path) {
    $State.Asked = $true
    $Path = Read-Folder
    $folder = Find-PortableFolder $Path
  }
  if (-not $folder) { Fail "No portable mcBrowser folder at '$Path'. Select the folder with McBrowser.exe and the .portable file." }

  $exe = Join-Path $folder 'McBrowser.exe'
  if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    $others = @(Get-ChildItem -LiteralPath $folder -Filter '*.exe' | Where-Object { $Sidecars -notcontains $_.Name.ToLower() })
    if ($others.Count -ne 1) { Fail "McBrowser.exe is not in '$folder'." }
    $exe = $others[0].FullName
  }

  $running = @(Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith($folder + '\', [StringComparison]::OrdinalIgnoreCase) })
  if ($running.Count -gt 0) {
    $names = ($running | Select-Object -ExpandProperty ProcessName -Unique) -join ', '
    Fail "Programs from this folder are running ($names). Stop all profiles and quit mcBrowser, then run this script again."
  }

  # --- the versions -----------------------------------------------------------

  $installed = Get-LoggedVersion $folder
  if (-not $installed) {
    $productVersion = (Get-Item -LiteralPath $exe).VersionInfo.ProductVersion
    if ($productVersion) { $installed = 'v' + $productVersion.Trim() }
  }
  if (-not $Channel) {
    if ($installed -like 'nightly-*') { $Channel = 'nightly' } else { $Channel = 'stable' }
  }
  $display = $installed
  if (-not $display) { $display = 'unknown' }
  Write-Host "Folder:    $folder"
  Write-Host "Installed: $display ($Channel)"

  $pattern = '^v\d'
  if ($Channel -eq 'nightly') { $pattern = '^nightly-\d' }
  $release = Get-Releases |
    Where-Object { $_.tag_name -match $pattern -and ($_.assets | Where-Object { $_.name -like '*_x64-portable.zip' }) } |
    Sort-Object { if ($_.published_at) { [datetime]$_.published_at } else { [datetime]::MinValue } } -Descending |
    Select-Object -First 1
  if (-not $release) { Fail "No $Channel release with a portable ZIP was found. Try again later." }
  $latest = $release.tag_name
  Write-Host "Newest:    $latest"

  if (-not $Force -and $installed) {
    if ($Channel -eq 'stable') {
      $current = ConvertTo-Version $installed
      $newest = ConvertTo-Version $latest
      $upToDate = $current -and $newest -and $current -ge $newest
    } else {
      $upToDate = $installed -eq $latest
    }
    if ($upToDate) {
      Write-Host 'This folder has the newest version. Nothing to do.' -ForegroundColor Green
      return
    }
  }

  $zipAsset = $release.assets | Where-Object { $_.name -like '*_x64-portable.zip' } | Select-Object -First 1
  $sumsAsset = $release.assets | Where-Object { $_.name -eq 'SHA256SUMS.txt' } | Select-Object -First 1
  $sigAsset = $release.assets | Where-Object { $_.name -ceq 'SHA256SUMS.txt.sig' } | Select-Object -First 1
  if (-not $sumsAsset -or -not $sigAsset) { Fail "$latest has no signed checksum manifest." }
  if ($zipAsset.name -cnotmatch '^[A-Za-z0-9._+-]+_x64-portable\.zip$') { Fail 'Invalid portable asset name.' }

  # --- download and check -----------------------------------------------------

  $work = Join-Path $folder '.update'
  if (Test-Path -LiteralPath (Join-Path $work 'old')) {
    Fail "Previous update files still exist in '$work'. Restore or move that backup first."
  }
  if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
  New-Item -ItemType Directory -Path $work | Out-Null

  try {
    $zip = Join-Path $work 'package.zip'
    $manifest = Join-Path $work 'SHA256SUMS.txt'
    $signature = Join-Path $work 'SHA256SUMS.txt.sig'
    Invoke-WebRequest -Uri $sumsAsset.browser_download_url -OutFile $manifest -UseBasicParsing -TimeoutSec 30
    Invoke-WebRequest -Uri $sigAsset.browser_download_url -OutFile $signature -UseBasicParsing -TimeoutSec 30
    Assert-ReleaseSignature $manifest $signature $UpdatePublicKey
    $sums = [IO.File]::ReadAllText($manifest)

    $expected = $null
    foreach ($line in ($sums -split "`r?`n")) {
      $parts = $line.Trim() -split '\s+\*?', 2
      if ($parts.Count -eq 2 -and $parts[1] -ceq $zipAsset.name) {
        if ($expected -or $parts[0] -notmatch '^[a-fA-F0-9]{64}$') { Fail 'Invalid or duplicate release checksum.' }
        $expected = $parts[0].ToLowerInvariant()
      }
    }
    if (-not $expected) { Fail "SHA256SUMS.txt of $latest does not list $($zipAsset.name)." }
    Write-Host "Downloading $($zipAsset.name)..."
    Invoke-WebRequest -Uri $zipAsset.browser_download_url -OutFile $zip -UseBasicParsing
    $actual = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLower()
    if ($actual -ne $expected) { Fail "The download does not match SHA256SUMS.txt (expected $expected, got $actual). Nothing was changed." }

    $staged = Join-Path $work 'staged'
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::ExtractToDirectory($zip, $staged)
    $package = $staged
    if (-not (Test-Path -LiteralPath (Join-Path $package 'McBrowser.exe'))) { $package = Join-Path $staged 'McBrowser-Portable' }
    if (-not (Test-Path -LiteralPath (Join-Path $package 'McBrowser.exe'))) { Fail "$($zipAsset.name) has no McBrowser.exe. Nothing was changed." }

    # --- replace the program files --------------------------------------------

    $old = Join-Path $work 'old'
    $done = New-Object System.Collections.ArrayList
    $files = Get-ChildItem -LiteralPath $package -Recurse -File -Force |
      ForEach-Object { $_.FullName.Substring($package.Length + 1) } |
      Where-Object { $Kept -notcontains ($_ -split '\\')[0] } |
      Sort-Object
    try {
      foreach ($relative in $files) {
        $targetRelative = $relative
        if ($relative -eq 'McBrowser.exe') { $targetRelative = Split-Path -Leaf $exe }
        $target = Join-Path $folder $targetRelative
        $aside = $null
        if (Test-Path -LiteralPath $target) {
          $aside = Join-Path $old $targetRelative
          New-Item -ItemType Directory -Path (Split-Path -Parent $aside) -Force | Out-Null
          Move-WithRetry $target $aside
        }
        [void]$done.Add(@($target, $aside))
        New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
        Move-WithRetry (Join-Path $package $relative) $target
      }
    } catch {
      $reason = $_.Exception.Message.TrimEnd(".")
      for ($i = $done.Count - 1; $i -ge 0; $i--) {
        $target, $aside = $done[$i]
        try {
          if ($aside) { Move-WithRetry $aside $target }
          elseif (Test-Path -LiteralPath $target) { Remove-Item -LiteralPath $target -Force }
        } catch {
          $State.KeepWork = $true
          Write-Host "Could not put back $target : $($_.Exception.Message)" -ForegroundColor Red
        }
      }
      if ($State.KeepWork) { Fail "Could not replace the program files: $reason. Some old files are still in $old; move them back by hand." }
      Fail "Could not replace the program files: $reason. The old version was put back."
    }
  } finally {
    if (-not $State.KeepWork -and (Test-Path -LiteralPath $work)) { Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue }
  }

  Write-Host "mcBrowser updated from $display to $latest. The data, cache and logs folders did not change." -ForegroundColor Green
  Write-Host "Start it with $exe"
}

if ($MyInvocation.InvocationName -eq '.') { return }

$failed = $false
try {
  Update-PortableFolder
} catch {
  Write-Host $_.Exception.Message -ForegroundColor Red
  $failed = $true
}
if ($State.Asked) { Read-Host 'Press Enter to close' | Out-Null }
if ($failed -and $PSCommandPath) { exit 1 }

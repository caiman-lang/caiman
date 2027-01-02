# Caiman SDK bootstrap installer for Windows. Mirror of tools/packaging/install/install.sh.
#
# Online (default): downloads the release zip and the release SHA256SUMS over HTTPS, verifies the
# digest with Get-FileHash BEFORE anything is extracted, installs the relocatable SDK into
# ${CAIMAN_INSTALL_DIR} (default $HOME\.caiman), appends <prefix>\bin to the user PATH and runs
# `caiman --version`.
#
# Offline: -Zip <file> -Sha256sums <file> uses only local files (no network at all).
#
# A digest mismatch aborts before the install directory is created, so nothing is extracted or installed.

[CmdletBinding()]
param(
    [string]$Zip,
    [string]$Sha256sums,
    [string]$Version = 'v0.1.0-alpha.1',
    [string]$InstallDir
)

$ErrorActionPreference = 'Stop'

# Platform tier standing, printed before anything is downloaded or installed (spec section 1.2).
Write-Host 'Caiman SDK for Windows (x86_64-windows): Tier 2, built and installed but not a validated runtime platform.'

$ReleaseBase = 'https://github.com/caiman-lang/caiman/releases/download'
$Target = 'x86_64-windows'

function Fail([string]$Message) {
    [Console]::Error.WriteLine("install.ps1: $Message")
    exit 1
}

if (-not $InstallDir) {
    if ($env:CAIMAN_INSTALL_DIR) {
        $InstallDir = $env:CAIMAN_INSTALL_DIR
    }
    else {
        $InstallDir = Join-Path $HOME '.caiman'
    }
}

$offline = $false
if ($Zip -or $Sha256sums) {
    if (-not $Zip) { Fail '-Sha256sums needs -Zip as well' }
    if (-not $Sha256sums) { Fail '-Zip needs -Sha256sums as well (the digest is verified before extraction)' }
    $offline = $true
}

$temp = Join-Path ([System.IO.Path]::GetTempPath()) ("caiman-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $temp -Force | Out-Null

try {
    if ($offline) {
        if (-not (Test-Path -LiteralPath $Zip)) { Fail "zip '$Zip' does not exist" }
        $zipPath = (Resolve-Path -LiteralPath $Zip).Path
        $sumsPath = $Sha256sums
        Write-Host "offline install from $zipPath"
    }
    else {
        $archive = "caiman-$Version-$Target.zip"
        $zipPath = Join-Path $temp $archive
        $sumsPath = Join-Path $temp 'SHA256SUMS'
        Write-Host "downloading caiman $Version for $Target"
        Invoke-WebRequest -Uri "$ReleaseBase/$Version/$archive" -OutFile $zipPath -UseBasicParsing
        Invoke-WebRequest -Uri "$ReleaseBase/$Version/SHA256SUMS" -OutFile $sumsPath -UseBasicParsing
    }

    $archiveName = Split-Path -Leaf $zipPath
    $expected = $null
    foreach ($line in Get-Content -LiteralPath $sumsPath) {
        if (-not $line) { continue }
        $parts = $line -split '\s+', 2
        if ($parts.Count -lt 2) { continue }
        $name = $parts[1].TrimStart('*')
        $name = ($name -split '[\\/]')[-1]
        if ($name -eq $archiveName) {
            $expected = $parts[0].ToLowerInvariant()
            break
        }
    }
    if (-not $expected) { Fail "no SHA256SUMS entry for '$archiveName' in '$sumsPath'" }
    if ($expected -notmatch '^[0-9a-f]{64}$') { Fail "malformed digest for '$archiveName' (expected 64 hex digits)" }

    $actual = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        Fail "checksum mismatch for ${archiveName}: expected $expected, got $actual (nothing was extracted or installed)"
    }
    Write-Host "verified $archiveName ($actual)"

    $extractDir = Join-Path $temp 'extract'
    Expand-Archive -LiteralPath $zipPath -DestinationPath $extractDir -Force

    $inners = @(Get-ChildItem -LiteralPath $extractDir -Directory)
    if ($inners.Count -ne 1) { Fail "archive '$archiveName' must contain exactly one top-level directory" }
    $inner = $inners[0].FullName

    if (-not (Test-Path -LiteralPath (Join-Path $inner 'bin\caiman.exe'))) { Fail "archive '$archiveName' does not contain bin\caiman.exe" }
    if (-not (Test-Path -LiteralPath (Join-Path $inner 'share\caiman\std'))) { Fail "archive '$archiveName' does not contain share\caiman\std" }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    Copy-Item -Path (Join-Path $inner '*') -Destination $InstallDir -Recurse -Force

    $binDir = Join-Path $InstallDir 'bin'
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not $userPath) { $userPath = '' }
    $entries = $userPath -split ';' | Where-Object { $_ }
    if ($entries -notcontains $binDir) {
        $newPath = ($entries + $binDir) -join ';'
        [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
        Write-Host "added $binDir to the user PATH"
    }

    Write-Host ''
    Write-Host "installed caiman into $InstallDir"
    Write-Host "open a new shell (or run `$env:Path += ';$binDir'`) to use it"
    Write-Host 'create a project with: caiman new my-app'
    & (Join-Path $binDir 'caiman.exe') --version
    if ($LASTEXITCODE -ne 0) { Fail 'the installed caiman.exe did not run' }
}
finally {
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}

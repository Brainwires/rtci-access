# ReachMyDevice / RTCI Access Windows installer. Re-runnable: upgrades when a
# newer version is available.
#
#   irm https://reachmy.dev/install.ps1 | iex
#
# Installs `rmdd.exe` (and `rtci-accessd.exe`) into %LOCALAPPDATA%\ReachMyDevice\bin
# (no Administrator / UAC required), verifies SHA-256 against the release's
# SHA256SUMS-windows-x86_64 manifest, and adds the bin directory to your user PATH.
#
# Env overrides:
#   $env:RMD_VERSION   = "v0.11.1"            # pin a specific release
#   $env:RMD_GH_REPO   = "rtci-dev/rtci-access"
#   $env:RMD_PREFIX    = "$env:LOCALAPPDATA\ReachMyDevice"
#   $env:RMD_UNINSTALL = "1"                  # remove binaries and user PATH entry

$ErrorActionPreference = "Stop"

$GhRepo = if ($env:RMD_GH_REPO) { $env:RMD_GH_REPO } else { "rtci-dev/rtci-access" }
$Prefix = if ($env:RMD_PREFIX) { $env:RMD_PREFIX } else { Join-Path $env:LOCALAPPDATA "ReachMyDevice" }
$BinDir = Join-Path $Prefix "bin"

function Say([string]$msg)  { Write-Host "==> $msg" -ForegroundColor Green }
function Warn([string]$msg) { Write-Host "!!  $msg" -ForegroundColor Yellow }
function Die([string]$msg)  { Write-Host "xx  $msg" -ForegroundColor Red; throw $msg }

# Ensure TLS 1.2+ on older Windows PowerShell 5.1 hosts.
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {}

if ($env:RMD_UNINSTALL -eq "1") {
    Say "Uninstalling ReachMyDevice from $Prefix"
    foreach ($exe in @("rmdd.exe", "rtci-accessd.exe")) {
        $p = Join-Path $BinDir $exe
        if (Test-Path $p) { Remove-Item -Force $p }
    }
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($userPath) {
        $parts = $userPath.Split(";") | Where-Object { $_ -and ($_ -ne $BinDir) }
        [Environment]::SetEnvironmentVariable("Path", ($parts -join ";"), "User")
    }
    Say "Uninstalled. Open a new terminal for PATH changes to take effect."
    return
}

$arch = $env:PROCESSOR_ARCHITECTURE
if ($arch -ne "AMD64" -and $env:PROCESSOR_ARCHITEW6432 -ne "AMD64") {
    Die "Unsupported Windows architecture '$arch'. Prebuilt Windows binaries currently target x86_64 (AMD64)."
}

# Resolve release tag.
$tag = $env:RMD_VERSION
if (-not $tag) {
    Say "Checking latest release on github.com/$GhRepo"
    $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/$GhRepo/releases/latest" -Headers @{ "User-Agent" = "reachmydevice-installer" }
    $tag = $rel.tag_name
}
if (-not $tag) { Die "Could not determine latest release tag." }
$ver = $tag.TrimStart("v")

$baseUrl = "https://github.com/$GhRepo/releases/download/$tag"
$zipName = "rmd-$ver-windows-x86_64.zip"
$sumsName = "SHA256SUMS-windows-x86_64"

$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("rmd-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null

try {
    $zipPath = Join-Path $tmpDir $zipName
    $sumsPath = Join-Path $tmpDir $sumsName

    Say "Downloading $zipName ($tag)"
    Invoke-WebRequest -Uri "$baseUrl/$zipName" -OutFile $zipPath -UseBasicParsing
    Invoke-WebRequest -Uri "$baseUrl/$sumsName" -OutFile $sumsPath -UseBasicParsing

    # Verify SHA-256 checksum against the release manifest.
    $expectedLine = Get-Content $sumsPath | Where-Object { $_ -match ([regex]::Escape($zipName) + "\s*$") } | Select-Object -First 1
    if (-not $expectedLine) {
        Die "Checksum entry for $zipName not found in $sumsName"
    }
    $expectedHash = ($expectedLine.Trim() -split "\s+")[0].ToLowerInvariant()
    $actualHash = (Get-FileHash -Algorithm SHA256 -Path $zipPath).Hash.ToLowerInvariant()
    if ($actualHash -ne $expectedHash) {
        Die "SHA-256 mismatch for $zipName (expected $expectedHash, got $actualHash)"
    }
    Say "SHA-256 verified ($actualHash)"

    $extractDir = Join-Path $tmpDir "extract"
    Expand-Archive -Path $zipPath -DestinationPath $extractDir -Force

    New-Item -ItemType Directory -Path $BinDir -Force | Out-Null

    # Stop any running daemon before replacing executables.
    foreach ($proc in @("rmdd", "rtci-accessd")) {
        Get-Process -Name $proc -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    }

    $foundBin = Get-ChildItem -Path $extractDir -Recurse -Filter "rtci-accessd.exe" | Select-Object -First 1
    if (-not $foundBin) {
        $foundBin = Get-ChildItem -Path $extractDir -Recurse -Filter "rmdd.exe" | Select-Object -First 1
    }
    if (-not $foundBin) {
        Die "Release archive did not contain rmdd.exe / rtci-accessd.exe"
    }

    $rmddDst = Join-Path $BinDir "rmdd.exe"
    $accessdDst = Join-Path $BinDir "rtci-accessd.exe"
    Copy-Item -Path $foundBin.FullName -Destination $rmddDst -Force
    Copy-Item -Path $foundBin.FullName -Destination $accessdDst -Force

    # Add BinDir to current user PATH (idempotent) + current session PATH.
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $parts = if ($userPath) { $userPath.Split(";") | Where-Object { $_ } } else { @() }
    if ($parts -notcontains $BinDir) {
        $newPath = ($parts + $BinDir) -join ";"
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        Say "Added $BinDir to your user PATH"
    }
    if (($env:Path.Split(";")) -notcontains $BinDir) {
        $env:Path = "$BinDir;$env:Path"
    }

    $verOut = & $rmddDst --version 2>&1
    Say "Installed $verOut -> $rmddDst"
    Write-Host ""
    Write-Host "Next steps:" -ForegroundColor Cyan
    Write-Host "  1. rmdd register https://reachmy.dev   # link this PC to your account"
    Write-Host "  2. rmdd enable                         # run automatically at Windows logon"
    Write-Host "  3. Open https://reachmy.dev/app/ in any browser to connect!"
} finally {
    Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
}

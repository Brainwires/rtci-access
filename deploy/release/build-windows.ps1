#Requires -Version 5.1
<#
.SYNOPSIS
Build, package, sign, and publish RTCI Access / ReachMyDevice Windows release artifacts.

.DESCRIPTION
Native PowerShell release script for Windows hosts (and GitHub Actions `windows-latest`).
Matches `deploy/release/install.ps1` artifact naming and `deploy/release/common.sh`
SHA256SUMS + minisign signature formats.

Produces in `./dist`:
  - Zip archive:   rmd-<version>-windows-<arch>.zip (contains bin/rtci-accessd.exe + bin/rmdd.exe)
  - Raw binaries:  rtci-accessd-windows-<arch>.exe, rmdd-windows-<arch>.exe
                   (plus rtci-access / rmd when -IncludeViewer or RMD_WIN_INCLUDE_VIEWER=1)
  - Installer:     install.ps1
  - Checksums:     SHA256SUMS-windows-<arch>
  - Signatures:    <artifact>.minisig + SHA256SUMS-windows-<arch>.minisig (when key + rsign/minisign available)

.EXAMPLE
  pwsh -File deploy/release/build-windows.ps1
  pwsh -File deploy/release/build-windows.ps1 -Version 0.13.0 -NoUpload
  $env:RMD_NO_UPLOAD = "1"; .\deploy\release\build-windows.ps1
#>

[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [string]$Version = "",

    [string]$Arch = "",

    [switch]$NoUpload,

    [switch]$IncludeViewer
)

$ErrorActionPreference = "Stop"

$RelDir   = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = (Resolve-Path (Join-Path $RelDir "..\..")).Path
$DistDir  = Join-Path $RepoRoot "dist"
$GhRepo   = if ($env:RMD_GH_REPO) { $env:RMD_GH_REPO } else { "rtci-dev/rtci-access" }
$MinisignKey = if ($env:RMD_MINISIGN_KEY) { $env:RMD_MINISIGN_KEY } else { Join-Path $HOME ".rmd\minisign.key" }

function Write-Log([string]$Msg)  { Write-Host "==> $Msg" -ForegroundColor Green }
function Write-Warn([string]$Msg) { Write-Host "!!  $Msg" -ForegroundColor Yellow }
function Stop-Fail([string]$Msg)  { Write-Host "xx  $Msg" -ForegroundColor Red; throw $Msg }

function Require-Command([string]$Name, [string]$Hint = "") {
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
        $suffix = if ($Hint) { " ($Hint)" } else { "" }
        Stop-Fail "Required command not found: $Name$suffix"
    }
}

function Resolve-ReleaseVersion([string]$ArgVersion) {
    $v = if ($ArgVersion) { $ArgVersion } elseif ($env:RMD_VERSION) { $env:RMD_VERSION } else { "" }
    if (-not $v) {
        $cargoToml = Join-Path $RepoRoot "Cargo.toml"
        $match = Select-String -Path $cargoToml -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
        if ($match) {
            $v = $match.Matches[0].Groups[1].Value
        }
    }
    $v = $v.Trim().TrimStart("v")
    if (-not $v) {
        Stop-Fail "Could not resolve release version from argument, RMD_VERSION, or Cargo.toml"
    }
    return $v
}

function Invoke-Minisign([string]$FilePath) {
    $name = Split-Path -Leaf $FilePath
    if (-not (Test-Path -LiteralPath $MinisignKey)) {
        Write-Warn "No signing key at $MinisignKey — skipping signature for $name"
        return
    }
    $sigPath = "$FilePath.minisig"
    # Match common.sh: prefer pure-Rust rsign2 (`rsign`), fall back to `minisign`.
    # Trusted comment names the exact file (M2 anti-substitution check).
    if (Get-Command rsign -ErrorAction SilentlyContinue) {
        & rsign sign -W -s $MinisignKey -x $sigPath -t $name -c "ReachMyDevice release" $FilePath
        if ($LASTEXITCODE -eq 0) { return }
    }
    if (Get-Command minisign -ErrorAction SilentlyContinue) {
        & minisign -S -s $MinisignKey -m $FilePath -x $sigPath -t $name -c "ReachMyDevice release"
        if ($LASTEXITCODE -eq 0) { return }
        Stop-Fail "minisign failed for $name (exit $LASTEXITCODE)"
    }
    Write-Warn "Neither rsign (rsign2) nor minisign available — skipping signature for $name"
}

function Write-Checksums([string]$SumsFileName) {
    $sumsPath = Join-Path $DistDir $SumsFileName
    $files = Get-ChildItem -LiteralPath $DistDir -File |
        Where-Object { $_.Name -notlike "SHA256SUMS*" } |
        Sort-Object Name

    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($f in $files) {
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $f.FullName).Hash.ToLowerInvariant()
        # Exact GNU sha256sum format: "<64-hex>  <filename>"
        $lines.Add("$hash  $($f.Name)")
    }
    # Write UTF-8 without BOM and LF line endings so Unix/PowerShell tools both parse identically.
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    $content = ($lines -join "`n") + "`n"
    [System.IO.File]::WriteAllText($sumsPath, $content, $utf8NoBom)

    Invoke-Minisign $sumsPath
}

# --- Resolve arch, target, version ------------------------------------------
$rawArch = if ($Arch) { $Arch } elseif ($env:RMD_WIN_ARCH) { $env:RMD_WIN_ARCH } else { "x86_64" }
switch ($rawArch.ToLowerInvariant()) {
    { $_ -in @("x86_64", "amd64") } {
        $NormArch = "x86_64"
        $Target   = if ($env:RMD_WIN_TARGET) { $env:RMD_WIN_TARGET } else { "x86_64-pc-windows-msvc" }
    }
    { $_ -in @("arm64", "aarch64") } {
        $NormArch = "arm64"
        $Target   = if ($env:RMD_WIN_TARGET) { $env:RMD_WIN_TARGET } else { "aarch64-pc-windows-msvc" }
    }
    default {
        Stop-Fail "Unsupported Windows arch '$rawArch' (use x86_64 or arm64)"
    }
}

$ReleaseVersion = Resolve-ReleaseVersion $Version
$BuildViewer = $IncludeViewer.IsPresent -or ($env:RMD_WIN_INCLUDE_VIEWER -eq "1")
$SkipUpload  = $NoUpload.IsPresent -or ($env:RMD_NO_UPLOAD -eq "1")

Write-Log "RTCI Access Windows release build — version $ReleaseVersion, target $Target"
Push-Location $RepoRoot
try {
    Require-Command cargo "install Rust via https://rustup.rs"

    # Fresh dist directory
    if (Test-Path -LiteralPath $DistDir) {
        Remove-Item -LiteralPath $DistDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path $DistDir -Force | Out-Null

    # --- 1. Compile ---------------------------------------------------------
    $packages = @("rmd-host")
    if ($BuildViewer) { $packages += "rmd-viewer" }

    Write-Log "Building release binaries ($($packages -join ', ')) for $Target"
    if (Get-Command rustup -ErrorAction SilentlyContinue) {
        & rustup target add $Target 2>$null | Out-Null
    }
    $cargoArgs = @("build", "--release", "--locked", "--target", $Target)
    foreach ($p in $packages) {
        $cargoArgs += @("-p", $p)
    }
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) {
        Stop-Fail "cargo build failed with exit code $LASTEXITCODE"
    }

    $binDir  = Join-Path $RepoRoot "target\$Target\release"
    $hostExe = Join-Path $binDir "rtci-accessd.exe"
    if (-not (Test-Path -LiteralPath $hostExe)) {
        Stop-Fail "Missing built binary: $hostExe"
    }
    $viewerExe = Join-Path $binDir "rtci-access.exe"
    if ($BuildViewer -and -not (Test-Path -LiteralPath $viewerExe)) {
        Stop-Fail "Missing built binary: $viewerExe"
    }

    # --- 2. Raw binaries + installer ----------------------------------------
    Copy-Item -LiteralPath $hostExe -Destination (Join-Path $DistDir "rtci-accessd-windows-$NormArch.exe") -Force
    Copy-Item -LiteralPath $hostExe -Destination (Join-Path $DistDir "rmdd-windows-$NormArch.exe") -Force
    if ($BuildViewer) {
        Copy-Item -LiteralPath $viewerExe -Destination (Join-Path $DistDir "rtci-access-windows-$NormArch.exe") -Force
        Copy-Item -LiteralPath $viewerExe -Destination (Join-Path $DistDir "rmd-windows-$NormArch.exe") -Force
    }
    Copy-Item -LiteralPath (Join-Path $RelDir "install.ps1") -Destination (Join-Path $DistDir "install.ps1") -Force

    # --- 3. Zip archive (expected by install.ps1) ---------------------------
    $pkgName  = "rmd-$ReleaseVersion-windows-$NormArch"
    $stageDir = Join-Path ([System.IO.Path]::GetTempPath()) ("rmd-stage-" + [System.Guid]::NewGuid().ToString("N"))
    $pkgRoot  = Join-Path $stageDir $pkgName
    $pkgBin   = Join-Path $pkgRoot "bin"
    New-Item -ItemType Directory -Path $pkgBin -Force | Out-Null

    try {
        Copy-Item -LiteralPath $hostExe -Destination (Join-Path $pkgBin "rtci-accessd.exe") -Force
        Copy-Item -LiteralPath $hostExe -Destination (Join-Path $pkgBin "rmdd.exe") -Force
        if ($BuildViewer) {
            Copy-Item -LiteralPath $viewerExe -Destination (Join-Path $pkgBin "rtci-access.exe") -Force
            Copy-Item -LiteralPath $viewerExe -Destination (Join-Path $pkgBin "rmd.exe") -Force
        }

        foreach ($doc in @("README.md", "LICENSE", "NOTICE", "CHANGELOG.md")) {
            $src = Join-Path $RepoRoot $doc
            if (-not (Test-Path -LiteralPath $src)) {
                Stop-Fail "Missing $doc (must ship in the archive)"
            }
            Copy-Item -LiteralPath $src -Destination $pkgRoot -Force
        }

        $zipOut = Join-Path $DistDir "$pkgName.zip"
        Compress-Archive -Path $pkgRoot -DestinationPath $zipOut -Force
        Write-Log "Zip archive: $pkgName.zip"
    } finally {
        Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
    }

    # --- 4. Sign + checksums ------------------------------------------------
    Get-ChildItem -LiteralPath $DistDir -File |
        Where-Object { $_.Name -notlike "*.minisig" -and $_.Name -notlike "SHA256SUMS*" } |
        Sort-Object Name |
        ForEach-Object { Invoke-Minisign $_.FullName }

    Write-Checksums "SHA256SUMS-windows-$NormArch"

    Write-Log "Artifacts in ${DistDir}:"
    Get-ChildItem -LiteralPath $DistDir | Format-Table Name, Length -AutoSize

    # --- 5. Publish GitHub Release ------------------------------------------
    if ($SkipUpload) {
        Write-Log "NoUpload / RMD_NO_UPLOAD=1 — artifacts staged in $DistDir, not uploaded"
    } else {
        Require-Command gh "install GitHub CLI and run: gh auth login"
        $tag = "v$ReleaseVersion"
        & gh release view $tag --repo $GhRepo 2>$null | Out-Null
        if ($LASTEXITCODE -ne 0) {
            Write-Log "Creating GitHub Release $tag"
            $createArgs = @("release", "create", $tag, "--repo", $GhRepo, "--title", "ReachMyDevice $tag", "--generate-notes")
            if ($env:RMD_PRERELEASE) { $createArgs += "--prerelease" }
            & gh @createArgs
            if ($LASTEXITCODE -ne 0) {
                Write-Log "release create returned $LASTEXITCODE (another host likely created it) — continuing"
            }
        } else {
            Write-Log "Release $tag already exists — uploading/replacing assets"
        }

        $assets = Get-ChildItem -LiteralPath $DistDir -File | ForEach-Object { $_.FullName }
        Write-Log "Uploading $($assets.Count) assets to $GhRepo $tag"
        & gh release upload $tag @assets --repo $GhRepo --clobber
        if ($LASTEXITCODE -ne 0) {
            Stop-Fail "gh release upload failed with exit code $LASTEXITCODE"
        }
    }

    Write-Log "Done: RTCI Access $ReleaseVersion (windows-$NormArch)"
} finally {
    Pop-Location
}

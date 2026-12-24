<#
.SYNOPSIS
    Build ZaloRust Windows release binaries, Portable ZIP, Inno Setup Installer (if ISCC installed), and SHA256SUMS.txt.
#>
[CmdletBinding()]
param(
    [string]$Version = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $RepoRoot

if ($env:USERPROFILE -and (Test-Path "$env:USERPROFILE\.cargo\bin")) {
    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargoToml = Get-Content (Join-Path $RepoRoot "Cargo.toml") -Raw
    if ($cargoToml -match 'version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        $Version = "0.1.0"
    }
}

Write-Host "=== Building ZaloRust v$Version (Release) ===" -ForegroundColor Cyan
cargo build --release -p zalo-desktop -p zalo-daemon
if ($LASTEXITCODE -ne 0) {
    throw "Cargo release build failed with exit code $LASTEXITCODE"
}

$DistDir = Join-Path $RepoRoot "dist"
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

$DesktopExe = Join-Path $RepoRoot "target\release\zalo-desktop.exe"
$DaemonExe = Join-Path $RepoRoot "target\release\zalorust-daemon.exe"
$IconFile = Join-Path $RepoRoot "assets\zalorust.ico"

# 1. Portable ZIP package
$StageDir = Join-Path $DistDir "portable-stage"
if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

Copy-Item $DesktopExe $StageDir
Copy-Item $DaemonExe $StageDir
if (Test-Path $IconFile) { Copy-Item $IconFile $StageDir }

$PortableZip = Join-Path $DistDir "ZaloRust-Portable-$Version-x86_64.zip"
if (Test-Path $PortableZip) { Remove-Item -Force $PortableZip }
Compress-Archive -Path (Join-Path $StageDir "*") -DestinationPath $PortableZip -CompressionLevel Optimal
Remove-Item -Recurse -Force $StageDir
Write-Host "Created Portable ZIP: $PortableZip" -ForegroundColor Green

# 2. Inno Setup Installer (if ISCC.exe is installed)
$IsccCandidates = @(
    "iscc",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
)
$IsccPath = $null
foreach ($cand in $IsccCandidates) {
    $cmd = Get-Command $cand -ErrorAction SilentlyContinue
    if ($cmd) { $IsccPath = $cmd.Source; break }
    if (Test-Path $cand) { $IsccPath = $cand; break }
}

if ($IsccPath) {
    Write-Host "Compiling Inno Setup installer with $IsccPath..." -ForegroundColor Cyan
    $isccOk = $false
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        & $IsccPath "/DMyAppVersion=$Version" (Join-Path $RepoRoot "packaging\windows\zalorust.iss")
        if ($LASTEXITCODE -eq 0) {
            $isccOk = $true
            break
        }
        Write-Warning "ISCC attempt $attempt failed (exit $LASTEXITCODE) - retrying after brief pause (Windows Defender lock)..."
        Start-Sleep -Seconds 2
    }
    if (-not $isccOk) {
        throw "ISCC failed after 3 attempts"
    }
} else {
    Write-Warning "Inno Setup (ISCC.exe) not found - skipped .exe installer compilation. Install Inno Setup 6 to generate Setup .exe."
}

# 3. Generate SHA256SUMS.txt
$Artifacts = Get-ChildItem -Path $DistDir -File | Where-Object { $_.Name -ne "SHA256SUMS.txt" }
$Lines = @()
foreach ($file in $Artifacts) {
    $hash = (Get-FileHash -Algorithm SHA256 -Path $file.FullName).Hash.ToLowerInvariant()
    $Lines += "$hash  $($file.Name)"
}
$SumFile = Join-Path $DistDir "SHA256SUMS.txt"
Set-Content -Path $SumFile -Value ($Lines -join "`n") -Encoding Ascii
Write-Host "Generated $SumFile" -ForegroundColor Green
Get-Content $SumFile

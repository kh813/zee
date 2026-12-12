<#
.SYNOPSIS
    Build and task automation script for zee on Windows (PowerShell alternative to make).
.DESCRIPTION
    Provides familiar make-like targets (all, gui, tui, test, check, package, clean)
    for building and testing zee on Windows without needing GNU make or bash.
.EXAMPLE
    .\make.ps1
    .\make.ps1 gui
    .\make.ps1 tui
    .\make.ps1 test
    .\make.ps1 check
    .\make.ps1 package
    .\make.ps1 clean
#>

[CmdletBinding()]
param (
    [Parameter(Position = 0)]
    [ValidateSet('all', 'default', 'local', 'gui', 'tui', 'cli', 'test', 'check', 'package', 'clean', 'help')]
    [string]$Target = 'all',

    [Parameter()]
    [bool]$Release = $true
)

$ErrorActionPreference = "Stop"

$ProjectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $ProjectRoot

$DistDir = Join-Path $ProjectRoot "dist"
$TargetFolder = if ($Release) { "release" } else { "debug" }

function Ensure-DistDir {
    if (-not (Test-Path $DistDir)) {
        New-Item -ItemType Directory -Path $DistDir | Out-Null
    }
}

switch ($Target) {
    'clean' {
        Write-Host "==> Cleaning build artifacts..." -ForegroundColor Yellow
        if (Test-Path $DistDir) { Remove-Item -Recurse -Force $DistDir }
        cargo clean
        Write-Host "Clean complete." -ForegroundColor Green
    }

    'check' {
        Write-Host "==> Checking workspace..." -ForegroundColor Cyan
        cargo check --workspace --all-targets
    }

    'test' {
        Write-Host "==> Running workspace tests..." -ForegroundColor Cyan
        cargo test --workspace
    }

    { $_ -in 'tui', 'cli' } {
        Ensure-DistDir
        $CliDistDir = Join-Path $DistDir "cli"
        if (-not (Test-Path $CliDistDir)) {
            New-Item -ItemType Directory -Path $CliDistDir | Out-Null
        }
        Write-Host "==> Building Windows CLI (zee.exe)..." -ForegroundColor Cyan
        if ($Release) {
            cargo build --release -p zee-tui --bin zee
        } else {
            cargo build -p zee-tui --bin zee
        }
        $SrcBin = Join-Path $ProjectRoot "target\$TargetFolder\zee.exe"
        $DstBin = Join-Path $CliDistDir "zee.exe"
        if (Test-Path $SrcBin) {
            Copy-Item $SrcBin $DstBin -Force
            Write-Host "Built: $DstBin" -ForegroundColor Green
        }
    }

    'gui' {
        Ensure-DistDir
        Write-Host "==> Building Windows GUI (Zee.exe)..." -ForegroundColor Cyan
        if ($Release) {
            cargo build --release -p zee-gui --bin zeeg
        } else {
            cargo build -p zee-gui --bin zeeg
        }
        $SrcBin = Join-Path $ProjectRoot "target\$TargetFolder\zeeg.exe"
        $DstBin = Join-Path $DistDir "Zee.exe"
        if (Test-Path $SrcBin) {
            Copy-Item $SrcBin $DstBin -Force
            Write-Host "Built: $DstBin" -ForegroundColor Green
        }
    }

    'package' {
        Ensure-DistDir
        Write-Host "==> Building binaries for package..." -ForegroundColor Cyan
        cargo build --release -p zee-gui --bin zeeg
        cargo build --release -p zee-tui --bin zee
        
        $GuiSrcBin = Join-Path $ProjectRoot "target\release\zeeg.exe"
        $TuiSrcBin = Join-Path $ProjectRoot "target\release\zee.exe"

        $GuiStageDir = Join-Path $DistDir "zee-windows-x64"
        if (Test-Path $GuiStageDir) { Remove-Item -Recurse -Force $GuiStageDir }
        New-Item -ItemType Directory -Path $GuiStageDir | Out-Null
        Copy-Item $GuiSrcBin (Join-Path $GuiStageDir "Zee.exe") -Force
        if (Test-Path "README.md") { Copy-Item "README.md" $GuiStageDir -Force }
        if (Test-Path "MANUAL.md") { Copy-Item "MANUAL.md" $GuiStageDir -Force }
        if (Test-Path "LICENSE") { Copy-Item "LICENSE" $GuiStageDir -Force }
        
        $GuiZipPath = Join-Path $DistDir "zee-windows-x64.zip"
        if (Test-Path $GuiZipPath) { Remove-Item -Force $GuiZipPath }
        Write-Host "==> Creating GUI zip archive: $GuiZipPath" -ForegroundColor Cyan
        Compress-Archive -Path $GuiStageDir -DestinationPath $GuiZipPath -Force
        Remove-Item -Recurse -Force $GuiStageDir
        Write-Host "Created: $GuiZipPath" -ForegroundColor Green

        $CliStageDir = Join-Path $DistDir "zee-cli-windows-x64"
        if (Test-Path $CliStageDir) { Remove-Item -Recurse -Force $CliStageDir }
        New-Item -ItemType Directory -Path $CliStageDir | Out-Null
        Copy-Item $TuiSrcBin (Join-Path $CliStageDir "zee.exe") -Force
        if (Test-Path "README.md") { Copy-Item "README.md" $CliStageDir -Force }
        if (Test-Path "MANUAL.md") { Copy-Item "MANUAL.md" $CliStageDir -Force }
        if (Test-Path "LICENSE") { Copy-Item "LICENSE" $CliStageDir -Force }

        $CliZipPath = Join-Path $DistDir "zee-cli-windows-x64.zip"
        if (Test-Path $CliZipPath) { Remove-Item -Force $CliZipPath }
        Write-Host "==> Creating CLI zip archive: $CliZipPath" -ForegroundColor Cyan
        Compress-Archive -Path $CliStageDir -DestinationPath $CliZipPath -Force
        Remove-Item -Recurse -Force $CliStageDir
        Write-Host "Created: $CliZipPath" -ForegroundColor Green
    }

    { $_ -in 'all', 'default', 'local' } {
        Ensure-DistDir
        Write-Host "==> Building Windows GUI (Zee.exe)..." -ForegroundColor Cyan
        if ($Release) {
            cargo build --release -p zee-gui --bin zeeg
        } else {
            cargo build -p zee-gui --bin zeeg
        }
        $SrcBin = Join-Path $ProjectRoot "target\$TargetFolder\zeeg.exe"
        $DstBin = Join-Path $DistDir "Zee.exe"
        if (Test-Path $SrcBin) {
            Copy-Item $SrcBin $DstBin -Force
            Write-Host "==> Build complete in $DistDir" -ForegroundColor Green
            Write-Host "Built: $DstBin" -ForegroundColor Green
        }
    }

    'help' {
        Write-Host "zee Windows Build Script (make.ps1)" -ForegroundColor Yellow
        Write-Host "Usage: .\make.ps1 [target] [-Release <`$true|`$false>]"
        Write-Host ""
        Write-Host "Available targets:"
        Write-Host "  .\make.ps1            - Build Windows GUI as dist/Zee.exe (default)"
        Write-Host "  .\make.ps1 gui        - Build Windows GUI (dist/Zee.exe)"
        Write-Host "  .\make.ps1 cli        - Build Windows CLI (dist/cli/zee.exe)"
        Write-Host "  .\make.ps1 test       - Run tests (cargo test --workspace)"
        Write-Host "  .\make.ps1 check      - Check workspace (cargo check --workspace)"
        Write-Host "  .\make.ps1 package    - Build and package dist/zee-windows-x64.zip and dist/zee-cli-windows-x64.zip"
        Write-Host "  .\make.ps1 clean      - Remove build artifacts and dist/ directory"
        Write-Host "  .\make.ps1 help       - Show this help message"
    }
}

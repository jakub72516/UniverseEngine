param(
    [string]$Output = "dist"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    Write-Host "Building release binaries..."
    & .\scripts\cargo.cmd build --release

    $binaries = @(
        "target\release\ue-cli.exe",
        "target\release\ue-api.exe",
        "target\release\ue-worker.exe"
    )
    foreach ($binary in $binaries) {
        if (-not (Test-Path $binary)) {
            throw "missing release binary $binary"
        }
    }

    $stage = Join-Path $Output "universe-engine"
    if (Test-Path $stage) {
        Remove-Item -Recurse -Force $stage
    }
    New-Item -ItemType Directory -Path (Join-Path $stage "bin") -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $stage "docs") -Force | Out-Null

    Copy-Item target\release\ue-cli.exe (Join-Path $stage "bin") -Force
    Copy-Item target\release\ue-api.exe (Join-Path $stage "bin") -Force
    Copy-Item target\release\ue-worker.exe (Join-Path $stage "bin") -Force
    Copy-Item docs\*.md (Join-Path $stage "docs") -Force
    Copy-Item README.md $stage -Force

    $archive = Join-Path $Output "universe-engine.zip"
    if (Test-Path $archive) {
        Remove-Item $archive -Force
    }
    Compress-Archive -Path $stage -DestinationPath $archive
    Write-Host "Packaged $archive"
} finally {
    Pop-Location
}

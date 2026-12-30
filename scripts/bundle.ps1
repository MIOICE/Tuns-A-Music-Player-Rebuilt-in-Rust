$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root

try {
    if ($env:USERPROFILE -and (Test-Path "$env:USERPROFILE\.cargo\bin")) {
        $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
    }

    Write-Host "==> Running tests..." -ForegroundColor Cyan
    cargo test
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "==> Building release binary..." -ForegroundColor Cyan
    cargo build --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $distDir = Join-Path $root "dist"
    if (-not (Test-Path $distDir)) {
        New-Item -ItemType Directory -Path $distDir | Out-Null
    }
    $src = Join-Path $root "target\release\tuns.exe"
    $dst = Join-Path $distDir "Tuns.exe"
    Copy-Item -Path $src -Destination $dst -Force

    $sizeMb = [math]::Round((Get-Item $dst).Length / 1MB, 2)
    Write-Host "==> Packaged $dst ($sizeMb MB)" -ForegroundColor Green
} finally {
    Pop-Location
}

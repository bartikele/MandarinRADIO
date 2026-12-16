<#
.SYNOPSIS
  Cross-builds MandarinSDR for Raspberry Pi 4B (ARM64 Cortex-A72 + NEON) using Docker
  and generates dist\mandarinsdr_<version>_arm64.deb.

.EXAMPLE
  .\deploy\build-pi4.ps1
  .\deploy\build-pi4.ps1 -DeployTo pi@raspberrypi.local
#>
param(
    [string]$DeployTo = ""
)

$ErrorActionPreference = "Stop"
$Root = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $Root

try {
    if (-not (Get-Command docker -ErrorAction SilentlyContinue)) {
        throw "Nie znaleziono 'docker'. Zainstaluj i uruchom Docker Desktop albo użyj GitHub Actions (.github/workflows/release-pi4.yml)."
    }

    docker info > $null 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "Docker Desktop nie jest uruchomiony. Włącz Docker Desktop i uruchom ten skrypt ponownie."
    }

    New-Item -ItemType Directory -Force -Path "dist" | Out-Null

    Write-Host "==> Budowanie pakietu Debian .deb dla Raspberry Pi 4B (ARM64 Cortex-A72 + NEON)..." -ForegroundColor Cyan
    $env:DOCKER_BUILDKIT = "1"
    docker build --file deploy/Dockerfile.pi4 --target export --output type=local,dest=dist .
    if ($LASTEXITCODE -ne 0) {
        throw "Budowanie Docker dla Raspberry Pi 4B nie powiodło się."
    }

    $deb = Get-ChildItem -Path "dist" -Filter "mandarinsdr_*_arm64.deb" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $deb) {
        throw "Nie znaleziono wygenerowanego pliku .deb w katalogu dist\."
    }

    Write-Host ""
    Write-Host "==> GOTOWE! Wygenerowano pakiet Raspberry Pi 4B:" -ForegroundColor Green
    Write-Host "    $($deb.FullName) ($([Math]::Round($deb.Length / 1MB, 2)) MB)" -ForegroundColor White

    if ($DeployTo) {
        Write-Host ""
        Write-Host "==> Kopiowanie i instalacja na $DeployTo (1 polecenie)..." -ForegroundColor Cyan
        $remoteDeb = "/tmp/$($deb.Name)"
        scp $deb.FullName "${DeployTo}:${remoteDeb}"
        if ($LASTEXITCODE -ne 0) { throw "scp nie powiodło się." }
        ssh -t $DeployTo "sudo apt-get update && sudo apt-get install -y ${remoteDeb} && rm -f ${remoteDeb} && mandarinsdr-ctl status"
        if ($LASTEXITCODE -ne 0) { throw "Zdalna instalacja apt nie powiodła się." }
    } else {
        Write-Host ""
        Write-Host "Instalacja / aktualizacja na Raspberry Pi 4B:" -ForegroundColor Yellow
        Write-Host "  scp $($deb.FullName) pi@raspberrypi.local:/tmp/"
        Write-Host "  ssh pi@raspberrypi.local 'sudo apt install -y /tmp/$($deb.Name)'"
        Write-Host "Lub automatycznie jednym poleceniem z Windows:"
        Write-Host "  .\deploy\build-pi4.ps1 -DeployTo pi@raspberrypi.local"
    }
} finally {
    Pop-Location
}

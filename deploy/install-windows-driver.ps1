<#
.SYNOPSIS
  Samodzielny skrypt instalacji sterownika WinUSB dla RTL-SDR Blog V3 i V4 na Windows.
  Mozna go rowniez uruchomic bezposrednio z interfejsu WWW RustSDR lub przez `rustsdr.exe --install-driver`.
#>
$ErrorActionPreference = 'Stop'

# Wymagaj uprawnien administratora (UAC)
if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host "Ponowne uruchamianie z uprawnieniami administratora (UAC)..."
    Start-Process powershell.exe -ArgumentList "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`"" -Verb RunAs -Wait
    exit 0
}

$dir = Join-Path $PSScriptRoot "..\drivers"
New-Item -ItemType Directory -Force -Path $dir | Out-Null

$wdiPath = Join-Path $dir "wdi-simple.exe"
if (-not (Test-Path $wdiPath)) {
    Write-Host "Pobieranie oficjalnego narzedzia libwdi (wdi-simple.exe)..."
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $rel = Invoke-RestMethod -Uri 'https://api.github.com/repos/pbatard/libwdi/releases/latest'
    $asset = $rel.assets | Where-Object { $_.name -match 'wdi-simple\.exe$' } | Select-Object -First 1
    if ($asset) {
        Invoke-WebRequest -UseBasicParsing -Uri $asset.browser_download_url -OutFile $wdiPath
    }
}

if (Test-Path $wdiPath) {
    Write-Host "Instalowanie sterownika WinUSB dla RTL-SDR Blog V3/V4 (VID 0x0BDA, PID 0x2838, Interface 0)..."
    & $wdiPath --name "RTL-SDR Blog V3/V4 (WinUSB)" --vid 0x0bda --pid 0x2838 --iid 0 --type 0 --dest (Join-Path $dir "wdi_out")
    Write-Host "Gotowe! Mozesz uruchomic rustsdr.exe"
} else {
    Write-Warning "Nie udalo sie pobrac wdi-simple.exe. Uruchom rustsdr.exe i uzyj przycisku w zakladce Ustawienia."
}

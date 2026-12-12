$ErrorActionPreference = "Stop"
if (-not (Test-Path assets\app.ico)) { throw "assets\app.ico missing" }
cargo build --release
Write-Host "Built: target\release\aqara-g4-for-windows.exe"

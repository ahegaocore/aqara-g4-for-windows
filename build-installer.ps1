# Build the release exe + Inno Setup installer (M-046).
# Result: dist\AqaraG4ForWindows-Setup-<version>.exe (per-user, no admin).
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "cargo not found. Install Rust: winget install --id Rustlang.Rustup -e"
}
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
$exe = "target\release\aqara-g4-for-windows.exe"
Write-Host ("Exe: {0} ({1:N1} MB)" -f $exe, ((Get-Item $exe).Length / 1MB))

$iscc = @(
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1

if (-not $iscc) {
    Write-Host "Inno Setup not found, installing via winget..."
    winget install --id JRSoftware.InnoSetup -e --accept-source-agreements --accept-package-agreements
    $iscc = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $iscc) { throw "ISCC.exe still not found. Install Inno Setup 6 from https://jrsoftware.org/isdl.php and rerun." }
}

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
& $iscc "/DMyAppVersion=$version" "installer\AqaraG4ForWindows.iss"
if ($LASTEXITCODE -ne 0) { throw "Inno Setup compile failed" }
$setup = Get-Item "dist\AqaraG4ForWindows-Setup-$version.exe"
Write-Host ("Installer: {0} ({1:N1} MB)" -f $setup.FullName, ($setup.Length / 1MB))

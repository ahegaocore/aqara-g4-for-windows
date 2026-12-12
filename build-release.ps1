# Build release assets for GitHub Releases (M-050). Does NOT publish.
# Result in dist\:
#   aqara-g4-for-windows.exe          (auto-update asset, exact name)
#   aqara-g4-for-windows.exe.sha256   ("<sha256>  aqara-g4-for-windows.exe")
# The app only accepts these exact asset names from
# github.com/ahegaocore/aqara-g4-for-windows/releases/download/...
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
Write-Host "Version: $version"

cargo test --lib
if ($LASTEXITCODE -ne 0) { throw "cargo test failed" }
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\aqara-g4-for-windows.exe dist\aqara-g4-for-windows.exe -Force
$hash = (Get-FileHash dist\aqara-g4-for-windows.exe -Algorithm SHA256).Hash.ToLower()
"$hash  aqara-g4-for-windows.exe" | Set-Content -Encoding ascii dist\aqara-g4-for-windows.exe.sha256
Write-Host ("Exe: dist\aqara-g4-for-windows.exe ({0:N1} MB)" -f ((Get-Item dist\aqara-g4-for-windows.exe).Length / 1MB))
Write-Host "SHA256: $hash"
Write-Host ""
Write-Host "Publish (only on Council word), e.g.:"
Write-Host "  git tag v$version; git push origin v$version   # CI builds and creates the release"
Write-Host "or manually:"
Write-Host "  gh release create v$version dist\aqara-g4-for-windows.exe dist\aqara-g4-for-windows.exe.sha256 --title `"Aqara G4 for Windows $version`" --generate-notes"

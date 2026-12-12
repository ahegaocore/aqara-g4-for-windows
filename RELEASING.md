# Releasing Aqara G4 for Windows

Repository: `ahegaocore/aqara-g4-for-windows`. The in-app
auto-updater (M-050) reads `releases/latest` from the GitHub API
and only accepts, from that repo's `releases/download/...` URLs:

- `aqara-g4-for-windows.exe` — exact name, no version suffix;
- its sha256: the API asset `digest` if present, otherwise the
  `aqara-g4-for-windows.exe.sha256` asset
  (`<sha256>  aqara-g4-for-windows.exe`).

A release without a verifiable sha256 is refused by the app.

## Checklist

1. Bump the version in **both** places, same value:
   `Cargo.toml` (`version`) and `installer/AqaraG4ForWindows.iss`
   (`MyAppVersion`).
2. Update README status notes if behaviour changed.
3. Pre-publication source check: no passwords, tokens, camera
   keys, hub LAN IP, camera frames/recordings in the tree
   (`.gitignore` covers `target/`, `dist/`, local state).
4. Local gate: `cargo test --lib` and `cargo check` clean;
   `.\build-release.ps1` produces `dist\` assets and prints the
   sha256 (it does not publish anything).
5. Commit, then tag and push — CI does the rest:
   ```powershell
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```
   `.github/workflows/release.yml` (windows-latest) verifies the
   tag matches `Cargo.toml`, runs tests, builds, and creates the
   GitHub Release with the exe + `.sha256` assets.
   Manual fallback without CI:
   ```powershell
   .\build-release.ps1
   gh release create vX.Y.Z dist\aqara-g4-for-windows.exe dist\aqara-g4-for-windows.exe.sha256 --title "Aqara G4 for Windows vX.Y.Z" --generate-notes
   ```
6. Verify the published release: both assets present, sha256 in
   the `.sha256` asset matches a fresh download.
7. Auto-update smoke test from the previous version: start it,
   wait for «Доступна версия X» (or «Информация» →
   «Проверить обновления»), press «Обновить и перезапустить»,
   confirm the new version opens, settings/login survive, and
   no `.old.exe` is left next to the exe after ~10 s.
8. Installer (first install only; installed copies update
   themselves): `.\build-installer.ps1` →
   `dist\AqaraG4ForWindows-Setup-X.Y.Z.exe`. Attach it to the
   release manually if wanted — the updater ignores it.

## How the updater behaves (for support questions)

- Silent check at startup, at most once an hour; manual check in
  «Информация». Offline/API errors never block login; the reason
  is shown in «Информация» → «Обновления».
- Download only from `github.com/ahegaocore/aqara-g4-for-windows`
  release URLs; redirects only to `*.githubusercontent.com`.
- sha256 + size + PE-magic verified before anything is replaced;
  mismatch deletes the download, current version untouched.
- Replacement is one explicit click, never mid-session silently,
  and is refused while recording.
- Swap keeps the old exe as `.old.exe`; a watchdog copy of the old
  exe relaunches the new one. The new version confirms after ~5 s
  of running (marker + `.old.exe` removed). Crash or no
  confirmation within 60 s → old exe restored and relaunched,
  failed file kept as `.failed.exe`, notice shown in the UI.
- Settings, remembered login (Credential Manager), history,
  snapshots/recordings and autostart are untouched by updates.

# Aqara G4 for Windows

A small native Windows client for viewing an Aqara Smart Video Doorbell G4
camera on your local network.

> **Unofficial client.** This project is not affiliated with, endorsed by, or
> supported by Aqara or Lumi United. It uses an unofficial, undocumented
> protocol path and may stop working if Aqara changes its cloud service,
> device firmware, or authentication flow. Use it at your own risk.

## Compatibility and limitations

- **Tested only with the Aqara Smart Video Doorbell G4**
  (`lumi.camera.agl002`) on an EU-region Aqara account.
- Other Aqara cameras are **not supported or tested**, even if they appear in
  the device list.
- **LAN only:** the Windows PC and the G4 chime/hub must be on the same local
  network. Video and audio are streamed locally; there is no remote viewing
  through the internet.
- An Aqara account sign-in is still required. The app uses Aqara's cloud to
  sign in, list devices, obtain the local-stream bootstrap data, read device
  information, and poll camera events.
- Device settings are shown **read-only**. The app does not change camera
  settings.
- Two-way talk is not included.
- Event history is accumulated locally from cloud polling. The unofficial API
  used by the app does not provide a complete cloud event-history or cloud
  recordings archive.

## Features

- Live G4 video at up to 1920×1080, with Auto, 1080p, and 720p quality choices
- Incoming camera audio with volume control; sound starts muted on every launch
- Automatic connection to the last used camera
- Automatic hub discovery on the LAN, with a manual hub-IP fallback
- Picture-in-picture and fullscreen modes
- Device information panel: model, room, firmware, Wi-Fi signal, battery state,
  camera settings (read-only), recent events, and stream diagnostics
- Windows notifications for camera events, including motion and recognized-face
  names; a doorbell/visitor toast has an «Открыть видео» button and clicking
  it brings the video window forward
- Optional automatic MP4 recording on motion (60 seconds, extended by new
  motion; toggle in the «Информация» panel)
  text when Aqara's cloud provides it
- PNG snapshots saved to `Pictures\Aqara G4`
- MP4 recordings with H.264 video and AAC audio saved to `Videos\Aqara G4`
- Local event history and a list of local snapshots/recordings
- Automatic reconnection after network loss, hub restart, or Windows sleep/wake
- System-tray menu with optional Windows autostart in window, fullscreen, or
  picture-in-picture mode
- Remembered sign-in and optional autologin
- Self-update from GitHub Releases with SHA-256 verification and rollback

## Installation

### Installer

Download the latest `AqaraG4ForWindows-Setup-X.Y.Z.exe` from
[GitHub Releases](https://github.com/ahegaocore/aqara-g4-for-windows/releases),
run it, and follow the setup wizard.

The installer is per-user and does not require administrator rights. It creates
a Start-menu shortcut, optionally creates a desktop shortcut, and registers a
normal Windows uninstall entry. Settings, remembered sign-in, and local history
are preserved when updating or uninstalling.

### Portable executable

If a release provides `aqara-g4-for-windows.exe`, you can also run that file
directly without installing. Keep it in a folder where your Windows user can
write, because self-update replaces the executable in place.

### Build from source

Requirements:

- Windows
- Rust stable toolchain (`rustup default stable`)
- For the installer only: Inno Setup 6

Build and run the application:

```powershell
git clone https://github.com/ahegaocore/aqara-g4-for-windows.git
cd .\aqara-g4-for-windows
.\build.ps1
.\target\release\aqara-g4-for-windows.exe
```

Build the installer:

```powershell
.\build-installer.ps1
.\dist\AqaraG4ForWindows-Setup-0.3.5.exe
```

## First use

1. Make sure the PC and the G4 chime/hub are connected to the same LAN.
2. Start the app and select the region of your Aqara account. The tested setup
   uses the EU region.
3. Enter the email address and password for your Aqara account.
4. Optionally enable **Remember** and **Autologin**.
5. Select the G4 camera. On later launches, the app reconnects to the last used
   camera automatically.

If automatic hub discovery fails, open **Information** and enter the chime/hub
LAN IP address manually.

## Auto-update

The app quietly checks the latest release in
[`ahegaocore/aqara-g4-for-windows`](https://github.com/ahegaocore/aqara-g4-for-windows/releases)
at every startup. You can also check manually from
**Information → Updates**. Network or GitHub errors do not block sign-in.

When a newer version is available, the app downloads it in the background and
verifies it before offering replacement:

- downloads are accepted only from this repository's GitHub Release URLs;
- redirects are accepted only to GitHub's download hosts;
- the SHA-256 checksum from the release must match the downloaded executable;
- the file size and Windows executable header are checked;
- a release without a verifiable SHA-256 checksum is rejected.

Replacement happens only after you click **Update and restart**, and it is
refused while recording. The previous executable is kept during the first start
of the new version. If the new version crashes or does not confirm a successful
start within 60 seconds, the app restores and relaunches the previous version.
Settings, remembered sign-in, history, snapshots, recordings, and autostart
settings are preserved.

## Password and privacy security

- Your password is entered locally in the app.
- It is sent only to the selected Aqara regional cloud service for sign-in,
  using the same general authentication approach as the official client. It is
  not sent to the developer or to any third-party service by this app.
- If **Remember** is disabled, the password is not saved.
- If **Remember** is enabled, the password is saved only after a successful
  sign-in and only in **Windows Credential Manager**, protected by Windows for
  your user account. It is not stored in a plaintext settings file.
- Disabling **Remember** removes the saved password from Credential Manager.
- Autologin requires a remembered password.
- Video and audio travel over your LAN between the G4 chime/hub and this PC.
- Snapshots, recordings, settings, and accumulated event history stay on your
  PC unless you move or share them yourself.
- Update checks contact GitHub Releases; no Aqara credentials or camera data are
  sent to GitHub by the updater.

As with any unofficial client, review the source code before entering account
credentials if you do not trust a downloaded binary. Download releases only from
the repository linked above.

## Troubleshooting

- **No video:** confirm that the PC and G4 chime/hub are on the same LAN and
  that Windows Firewall allows the app on private networks.
- **Wrong region or sign-in error:** select the region where the Aqara account
  was created. The tested configuration is EU.
- **Hub not found:** open **Information** and enter the chime/hub LAN IP address
  manually.
- **No sound:** sound is muted at every launch by design; unmute it in the
  bottom bar or picture-in-picture controls.
- **Update not offered:** open **Information → Updates** to see the last check
  result or run a manual check.

## Development

The application is written in Rust with egui/eframe for the interface,
OpenH264 for video decoding, Symphonia for AAC decoding, and cpal/WASAPI for
audio output.

Run the library tests and a compile check with:

```powershell
cargo test --lib
cargo check
```

Release maintainers should follow [RELEASING.md](RELEASING.md).

## License

Licensed under the [MIT License](LICENSE).

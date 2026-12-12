# Changelog

All notable changes to Aqara G4 for Windows are documented here.

## 0.3.5 — 2026-12-12

- Release version bump after live confirmation of the 0.3.4 fixes.
- Added this changelog covering 0.3.1–0.3.5.
- No functional changes from 0.3.4.

## 0.3.4 — 2026-12-12

- Fixed **Exit** in the system-tray menu while picture-in-picture is open:
  the tray commands are now handled even while the main window is hidden
  in the tray.
- Installer version is now taken from `Cargo.toml`, so the setup file name
  always matches the application version.

## 0.3.3 — 2026-12-12

- Fixed picture-in-picture freezing while the main window is hidden in
  the tray: the PiP window now repaints itself independently.
- Fixed a severe memory leak in the same situation (about 19 GB observed):
  decoded frames are no longer queued for the sleeping main window; only
  the latest frame is kept, and the UDP receiver queue is bounded.

## 0.3.2 — 2026-12-12

- Fixed switching from picture-in-picture to fullscreen while another
  application window is active.
- In picture-in-picture mode the main window now hides to the system tray
  and comes back when needed (closing PiP, going fullscreen, opening from
  the tray, or clicking a doorbell notification).
- Main-window and picture-in-picture position and size are remembered and
  restored on launch, including Windows autostart.

## 0.3.1 — 2026-12-12

- Update check now runs at every startup; the previous hourly throttle
  could skip the startup check and leave a stale status. The manual check
  in **Information → Updates** is unchanged.
- Faster startup: hub discovery runs in parallel with cloud sign-in, and
  the Windows autostart entry self-heals to the current executable and
  mode on each launch.
- Doorbell/visitor notifications have an **«Открыть видео»** button;
  clicking the notification brings the video window forward.
- Optional automatic MP4 recording on motion, face, visitor, or doorbell
  events: recording stops 60 seconds after the last motion and is
  extended by new motion. Toggle in the **Information** panel, on by
  default; manual recording takes priority.

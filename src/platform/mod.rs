//! Windows platform glue: autostart (HKCU Run), toast notifications,
//! credential storage (Windows Credential Manager via keyring).

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AutostartMode {
    Window,
    Fullscreen,
    Pip,
}

impl AutostartMode {
    pub fn arg(self) -> &'static str {
        match self {
            AutostartMode::Window => "window",
            AutostartMode::Fullscreen => "fullscreen",
            AutostartMode::Pip => "pip",
        }
    }
    pub fn parse_argv(argv: &[String]) -> Option<Self> {
        argv.iter().find_map(|a| match a.strip_prefix("--autostart-mode=")? {
            "fullscreen" => Some(AutostartMode::Fullscreen),
            "pip" => Some(AutostartMode::Pip),
            "window" => Some(AutostartMode::Window),
            _ => None,
        })
    }
}

/// Write (or delete) the HKCU Run entry and verify it by reading
/// it back: success is reported only when the registry actually
/// holds the exact command for the current exe and mode. Called
/// from the tray toggle, from the mode submenu, and on every
/// startup when autostart is enabled in settings (self-heal: the
/// entry is rewritten to the current exe path, so enabling it in
/// a dev build and later installing/moving the exe cannot leave
/// Windows launching a stale path — M-053).
#[cfg(windows)]
pub fn apply_autostart(enabled: bool, mode: AutostartMode) -> bool {
    use windows_sys::Win32::System::Registry::*;
    let Ok(exe) = std::env::current_exe() else { return false };
    let cmd = format!("\"{}\" --autostart-mode={}", exe.display(), mode.arg());
    unsafe {
        let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0".encode_utf16().collect();
        let name: Vec<u16> = "AqaraG4ForWindows\0".encode_utf16().collect();
        let mut hkey = std::ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            &mut hkey,
        ) != 0
        {
            return false;
        }
        let ok = if enabled {
            let data: Vec<u16> = cmd.encode_utf16().chain([0]).collect();
            RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                (data.len() * 2) as u32,
            ) == 0
                && read_run_value(hkey, &name).as_deref() == Some(cmd.as_str())
        } else {
            // Deleting an already-absent value is success too.
            RegDeleteValueW(hkey, name.as_ptr());
            read_run_value(hkey, &name).is_none()
        };
        RegCloseKey(hkey);
        ok
    }
}

/// Read the Run value back as a string (None when absent/unreadable).
#[cfg(windows)]
unsafe fn read_run_value(
    hkey: windows_sys::Win32::System::Registry::HKEY,
    name: &[u16],
) -> Option<String> {
    use windows_sys::Win32::System::Registry::RegQueryValueExW;
    let mut kind: u32 = 0;
    let mut bytes: u32 = 0;
    if RegQueryValueExW(
        hkey,
        name.as_ptr(),
        std::ptr::null(),
        &mut kind,
        std::ptr::null_mut(),
        &mut bytes,
    ) != 0
        || bytes == 0
    {
        return None;
    }
    let mut buf: Vec<u16> = vec![0; (bytes as usize).div_ceil(2)];
    if RegQueryValueExW(
        hkey,
        name.as_ptr(),
        std::ptr::null(),
        &mut kind,
        buf.as_mut_ptr() as *mut u8,
        &mut bytes,
    ) != 0
    {
        return None;
    }
    while buf.last() == Some(&0) {
        buf.pop();
    }
    String::from_utf16(&buf).ok()
}

#[cfg(not(windows))]
pub fn apply_autostart(_enabled: bool, _mode: AutostartMode) -> bool {
    false
}

/// Restore and foreground a window by HWND (M-054). egui's Focus
/// command has no effect on a minimized window, and closing PiP
/// while another application is active can hand foreground back to
/// that application before the root window is restored — a one-shot
/// Fullscreen(true) then does nothing visible. Called immediately
/// on the PiP fullscreen click, while this process still holds
/// foreground from that click, ShowWindow/BringWindowToTop/
/// SetForegroundWindow transfer it to the root window reliably.
#[cfg(windows)]
pub fn bring_window_to_front(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
    };
    if hwnd == 0 {
        return;
    }
    let hwnd = hwnd as windows_sys::Win32::Foundation::HWND;
    unsafe {
        ShowWindow(hwnd, if IsIconic(hwnd) != 0 { SW_RESTORE } else { SW_SHOW });
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
    }
}

#[cfg(not(windows))]
pub fn bring_window_to_front(_hwnd: isize) {}

/// Windows toast notification (cloud events are polled every 10 s;
/// no push for unofficial clients — established in M-031).
#[cfg(windows)]
pub fn notify(title: &str, text: &str) {
    let _ = notify_rust::Notification::new()
        .appname("Aqara G4 for Windows")
        .summary(title)
        .body(text)
        .timeout(notify_rust::Timeout::Milliseconds(8000))
        .show();
}

#[cfg(not(windows))]
pub fn notify(_title: &str, _text: &str) {}

/// Doorbell toast with an «Открыть видео» button; clicking the
/// toast body or the button sends () on `on_click` (M-053).
/// notify-rust actions do not compile on Windows, so this goes
/// through tauri-winrt-notification directly. The AUMID matches
/// the installer shortcuts; if the toast cannot be shown (dev exe
/// without a registered shortcut), fall back to a plain toast.
#[cfg(windows)]
pub fn notify_clickable(
    title: &str,
    text: &str,
    on_click: std::sync::mpsc::Sender<()>,
) {
    use tauri_winrt_notification::Toast;
    let result = Toast::new("AqaraG4ForWindows")
        .title(title)
        .text1(text)
        .add_button("Открыть видео", "open")
        .on_activated(move |_action| {
            let _ = on_click.send(());
            Ok(())
        })
        .show();
    if result.is_err() {
        notify(title, text);
    }
}

#[cfg(not(windows))]
pub fn notify_clickable(_title: &str, _text: &str, _on_click: std::sync::mpsc::Sender<()>) {}

// Current service name; the Python version used "AqaraHomeForWindows"
// (KEYRING_SERVICE in app.py). Reading only the new name lost the
// password remembered by Python and contributed to the code-810
// autologin failure (M-042): read legacy as fallback, write both.
const KEYRING_SERVICE: &str = "AqaraG4ForWindows";
const KEYRING_SERVICE_LEGACY: &str = "AqaraHomeForWindows";

/// All Credential Manager entries that may hold the password.
/// Rust keyring's default Windows target is "{user}.{service}",
/// Python keyring uses just "{service}" as the target — the two
/// conventions do not see each other, which broke autologin when
/// moving between the Python and Rust builds (and M-042 only
/// bridged the service *name*, not the target convention).
/// Read/write/delete every combination; save is verified by
/// reading back, failures are reported instead of swallowed.
fn password_entries(email: &str) -> Vec<keyring::Entry> {
    let email = email.trim();
    let mut entries = Vec::new();
    for service in [KEYRING_SERVICE, KEYRING_SERVICE_LEGACY] {
        if let Ok(entry) = keyring::Entry::new(service, email) {
            entries.push(entry);
        }
        if let Ok(entry) = keyring::Entry::new_with_target(service, service, email) {
            entries.push(entry);
        }
    }
    entries
}

/// Returns true only if the password was stored AND read back.
pub fn save_password(email: &str, password: &str) -> bool {
    let mut stored = false;
    for entry in password_entries(email) {
        if entry.set_password(password).is_ok() {
            stored = true;
        }
    }
    stored && load_password(email).as_deref() == Some(password)
}

pub fn load_password(email: &str) -> Option<String> {
    for entry in password_entries(email) {
        if let Ok(password) = entry.get_password() {
            if !password.is_empty() {
                return Some(password);
            }
        }
    }
    None
}

pub fn delete_password(email: &str) {
    for entry in password_entries(email) {
        let _ = entry.delete_credential();
    }
}

fn mdns_query(name: &str) -> Vec<u8> {
    let mut q = vec![0u8; 12];
    q[4] = 0;
    q[5] = 1; // QDCOUNT = 1
    for part in name.split('.').filter(|p| !p.is_empty()) {
        q.push(part.len() as u8);
        q.extend_from_slice(part.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&12u16.to_be_bytes()); // PTR
    q.extend_from_slice(&0x8001u16.to_be_bytes()); // QU + IN
    q
}

fn read_dns_name(data: &[u8], mut off: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut jumped = false;
    let mut end = off;
    loop {
        let length = *data.get(off)? as usize;
        if length == 0 {
            off += 1;
            break;
        }
        if length & 0xC0 == 0xC0 {
            let ptr = ((length & 0x3F) << 8) | *data.get(off + 1)? as usize;
            if !jumped {
                end = off + 2;
            }
            jumped = true;
            off = ptr;
            continue;
        }
        let label = data.get(off + 1..off + 1 + length)?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        off += 1 + length;
    }
    Some((labels.join("."), if jumped { end } else { off }))
}

/// Yield (owner_name, ipv4) from A records in an mDNS response.
fn parse_mdns_a_records(data: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if data.len() < 12 {
        return out;
    }
    let count = |i: usize| u16::from_be_bytes([data[i], data[i + 1]]) as usize;
    let (qd, total) = (count(4), count(6) + count(8) + count(10));
    let mut off = 12usize;
    for _ in 0..qd {
        match read_dns_name(data, off) {
            Some((_, next)) => off = next + 4,
            None => return out,
        }
    }
    for _ in 0..total {
        let Some((name, next)) = read_dns_name(data, off) else { break };
        off = next;
        if off + 10 > data.len() {
            break;
        }
        let rtype = u16::from_be_bytes([data[off], data[off + 1]]);
        let rdlen = u16::from_be_bytes([data[off + 8], data[off + 9]]) as usize;
        off += 10;
        if rtype == 1 && rdlen == 4 {
            if let Some(ip) = data.get(off..off + 4) {
                out.push((name, format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])));
            }
        }
        off += rdlen;
    }
    out
}

/// Find Doorbell Repeater / Aqara hub in LAN via mDNS _aqara/_hap.
/// Port of app.py discover_hub_ip_mdns.
pub fn discover_hub_ip_mdns(timeout: std::time::Duration) -> Option<String> {
    use std::net::UdpSocket;
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(std::time::Duration::from_millis(200))).ok()?;
    let mut candidates: Vec<(String, String)> = Vec::new();
    let send_queries = |sock: &UdpSocket| {
        for service in ["_aqara._tcp.local", "_hap._tcp.local", "_aqara-setup._tcp.local"] {
            let _ = sock.send_to(&mdns_query(service), "224.0.0.251:5353");
        }
    };
    send_queries(&sock);
    let deadline = std::time::Instant::now() + timeout;
    // Re-ask periodically: right after Windows boot the network may
    // not be ready for the first query (autostart case, M-053).
    let mut next_query = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut buf = vec![0u8; 65535];
    while std::time::Instant::now() < deadline {
        if std::time::Instant::now() >= next_query {
            send_queries(&sock);
            next_query = std::time::Instant::now() + std::time::Duration::from_millis(500);
        }
        match sock.recv_from(&mut buf) {
            Ok((n, addr)) => {
                let data = &buf[..n];
                candidates.extend(parse_mdns_a_records(data));
                let lower = String::from_utf8_lossy(data).to_lowercase();
                if lower.contains("doorbell repeater") || lower.contains("doorbell") {
                    candidates.push(("Doorbell Repeater".into(), addr.ip().to_string()));
                }
                // Early return (M-053): previously this waited out
                // the full timeout even when the hub answered at
                // once, adding a flat ~3 s to every start/reconnect.
                if let Some((_, ip)) = candidates.iter().find(|(name, _)| {
                    let lower = name.to_lowercase();
                    lower.contains("doorbell") || lower.contains("aqara")
                }) {
                    return Some(ip.clone());
                }
            }
            Err(_) => continue,
        }
    }
    for (name, ip) in &candidates {
        let lower = name.to_lowercase();
        if lower.contains("doorbell") || lower.contains("aqara") {
            return Some(ip.clone());
        }
    }
    candidates.into_iter().next().map(|(_, ip)| ip)
}

/// Pictures\Aqara G4 — snapshots land here (M-046).
pub fn snapshots_dir() -> std::path::PathBuf {
    user_dir("Pictures").join("Aqara G4")
}

/// Videos\Aqara G4 — MP4 recordings land here (M-046).
pub fn recordings_dir() -> std::path::PathBuf {
    user_dir("Videos").join("Aqara G4")
}

fn user_dir(name: &str) -> std::path::PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.is_empty() {
            return std::path::PathBuf::from(profile).join(name);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return std::path::PathBuf::from(home).join(name);
        }
    }
    std::path::PathBuf::from(name)
}

/// Open a folder in Explorer (recordings list in the panel).
#[cfg(windows)]
pub fn open_folder(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
}

#[cfg(not(windows))]
pub fn open_folder(_path: &std::path::Path) {}

/// Local UTC offset in seconds. Windows: GetTimeZoneInformation
/// (bias + DST bias). Elsewhere UTC — filenames/history only.
#[cfg(windows)]
fn local_offset_seconds() -> i64 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    // windows-sys 0.59 exports only TIME_ZONE_ID_INVALID from this
    // family; the Win32 value for daylight time is 2 (M-047).
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
    unsafe {
        let mut tz: TIME_ZONE_INFORMATION = std::mem::zeroed();
        let id = GetTimeZoneInformation(&mut tz);
        let mut bias_min = tz.Bias as i64;
        if id == TIME_ZONE_ID_DAYLIGHT {
            bias_min += tz.DaylightBias as i64;
        } else {
            bias_min += tz.StandardBias as i64;
        }
        // Bias is minutes to ADD to local time to get UTC.
        -bias_min * 60
    }
}

#[cfg(not(windows))]
fn local_offset_seconds() -> i64 {
    0
}

/// (year, month, day, hour, minute, second) in local time.
fn civil_local(ts_unix: i64) -> (i64, u32, u32, u32, u32, u32) {
    let t = ts_unix + local_offset_seconds();
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400);
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (
        year,
        m,
        d,
        (secs / 3600) as u32,
        ((secs % 3600) / 60) as u32,
        (secs % 60) as u32,
    )
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// "2026-12-12_19-40-01" local time, for snapshot/recording names.
pub fn timestamp_for_filename() -> String {
    let (y, mo, d, h, mi, s) = civil_local(now_unix());
    format!("{y:04}-{mo:02}-{d:02}_{h:02}-{mi:02}-{s:02}")
}

/// "12.12 19:38" local time, for history lines.
pub fn format_local_timestamp(ts_unix: i64) -> String {
    let (_y, mo, d, h, mi, _s) = civil_local(ts_unix);
    format!("{d:02}.{mo:02} {h:02}:{mi:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_mode_arg_roundtrip() {
        for mode in [AutostartMode::Window, AutostartMode::Fullscreen, AutostartMode::Pip] {
            let argv = vec![
                "aqara-g4-for-windows.exe".to_string(),
                format!("--autostart-mode={}", mode.arg()),
            ];
            assert_eq!(AutostartMode::parse_argv(&argv), Some(mode));
        }
        assert_eq!(AutostartMode::parse_argv(&[]), None);
        assert_eq!(
            AutostartMode::parse_argv(&["--autostart-mode=bogus".to_string()]),
            None
        );
    }
}

//! Auto-update from GitHub Releases (M-050).
//!
//! Repository: ahegaocore/aqara-g4-for-windows. On startup a
//! background thread quietly asks the GitHub API for the latest
//! release (at most once an hour; the «Проверить обновления» button
//! in «Информация» bypasses the throttle). If a newer version is
//! published, the exe asset is downloaded and verified BEFORE
//! anything is replaced:
//!   * the asset URL must be https://github.com/ahegaocore/
//!     aqara-g4-for-windows/releases/download/... — redirects are
//!     followed manually and only to github.com /
//!     *.githubusercontent.com (GitHub serves release assets from
//!     the latter), everything else is refused;
//!   * sha256 must match the release (asset `digest` from the API,
//!     or the `aqara-g4-for-windows.exe.sha256` asset) — a release
//!     without a sha256 is refused;
//!   * size must match the API and the file must look like a PE exe.
//! The verified file waits in %APPDATA%; the user presses
//! «Обновить и перезапустить» (no silent replacement mid-session).
//! Applying swaps the exe (current -> .old.exe, new -> current) and
//! starts a watchdog copy of the old exe: the new version confirms
//! itself after ~5 s of running (pending marker removed, .old
//! deleted). If the new exe crashes or does not confirm within
//! 60 s, the watchdog puts the old exe back and relaunches it,
//! leaving a notice the UI shows on the next start.

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};

pub const REPO: &str = "ahegaocore/aqara-g4-for-windows";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const EXE_ASSET: &str = "aqara-g4-for-windows.exe";
const SHA_ASSET: &str = "aqara-g4-for-windows.exe.sha256";
const AUTO_CHECK_INTERVAL_SECS: i64 = 3600;
const MAX_EXE_BYTES: u64 = 200 * 1024 * 1024;
const MIN_EXE_BYTES: u64 = 500 * 1024;

#[derive(Clone, Debug)]
pub struct PreparedUpdate {
    pub version: String,
    pub path: PathBuf,
    pub sha256: String,
}

pub enum UpdateEvent {
    /// Latest release is not newer than the running version.
    UpToDate { latest: String },
    /// Newer version downloaded and sha256-verified, ready to apply.
    Ready(PreparedUpdate),
    /// Check/download failed. `manual` distinguishes a button press
    /// (show the error) from the silent startup check (Info only).
    Failed { manual: bool, message: String },
}

#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    from: String,
    to: String,
    old_path: String,
}

fn app_data_dir() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("AqaraG4ForWindows")
}

fn pending_path() -> PathBuf {
    app_data_dir().join("update-pending.json")
}

fn notice_path() -> PathBuf {
    app_data_dir().join("update-notice.txt")
}

fn last_check_path() -> PathBuf {
    app_data_dir().join("update-last-check.txt")
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One-time notice left by the watchdog (rollback) or a previous
/// run; consumed by the UI at startup.
pub fn take_notice() -> Option<String> {
    let path = notice_path();
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let text = text.trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

/// Version this process was updated to, if a swap is awaiting
/// confirmation and we are the new version.
pub fn pending_confirmation() -> Option<String> {
    let pending: Pending =
        serde_json::from_str(&std::fs::read_to_string(pending_path()).ok()?).ok()?;
    if pending.to == CURRENT_VERSION {
        Some(pending.to)
    } else {
        None
    }
}

/// Called by the new version after it has run a few seconds:
/// the update is good, drop the pending marker and the old exe.
pub fn confirm_pending() {
    if let Ok(text) = std::fs::read_to_string(pending_path()) {
        if let Ok(pending) = serde_json::from_str::<Pending>(&text) {
            let _ = std::fs::remove_file(&pending.old_path);
        }
    }
    let _ = std::fs::remove_file(pending_path());
}

// ---------------------------------------------------------------------
// Version handling
// ---------------------------------------------------------------------

/// "v0.3.0" / "0.3.0" -> (0, 3, 0). Pre-release suffixes and
/// non-numeric tags are rejected (the /latest endpoint already
/// excludes drafts and pre-releases).
pub fn parse_version(tag: &str) -> Option<(u64, u64, u64)> {
    let tag = tag.trim().strip_prefix('v').unwrap_or(tag.trim());
    if tag.contains('-') || tag.contains('+') {
        return None;
    }
    let mut parts = tag.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let patch: u64 = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}

// ---------------------------------------------------------------------
// URL validation: downloads only from this repo's GitHub releases.
// ---------------------------------------------------------------------

fn url_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let host = rest.split('/').next()?;
    if host.is_empty() || host.contains('@') || host.contains(':') {
        return None;
    }
    Some(host)
}

/// Initial asset URL from the API: strictly this repo on github.com.
pub fn is_allowed_asset_url(url: &str) -> bool {
    let prefix = format!("https://github.com/{REPO}/releases/download/");
    url.starts_with(&prefix) && url.len() > prefix.len()
}

/// Redirect target while downloading: GitHub redirects release
/// assets to *.githubusercontent.com; nothing else is followed.
pub fn is_allowed_redirect_url(url: &str) -> bool {
    match url_host(url) {
        Some("github.com") => is_allowed_asset_url(url),
        Some(host) => host.ends_with(".githubusercontent.com"),
        None => false,
    }
}

// ---------------------------------------------------------------------
// SHA-256 (own implementation: no extra dependency for one hash)
// ---------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0]);
        }
        // Append length without counting it in total_len again:
        // feed the 8 length bytes through the block machinery.
        let len_bytes = bit_len.to_be_bytes();
        self.buf[56..64].copy_from_slice(&len_bytes);
        let block = self.buf;
        self.compress(&block);
        self.state.iter().map(|v| format!("{v:08x}")).collect()
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

/// First 64-hex token of a `.sha256` file ("<hex>  <filename>").
pub fn parse_sha256_file(text: &str) -> Option<String> {
    text.split_whitespace().find_map(|tok| {
        let tok = tok.trim().to_lowercase();
        if tok.len() == 64 && tok.chars().all(|c| c.is_ascii_hexdigit()) {
            Some(tok)
        } else {
            None
        }
    })
}

// ---------------------------------------------------------------------
// GitHub release parsing
// ---------------------------------------------------------------------

#[derive(Debug)]
pub struct ReleaseInfo {
    pub version: String,
    pub exe_url: String,
    pub exe_size: u64,
    pub digest_sha256: Option<String>,
    pub sha_url: Option<String>,
}

pub fn parse_release(json: &serde_json::Value) -> Result<ReleaseInfo, String> {
    let tag = json["tag_name"]
        .as_str()
        .ok_or("в ответе GitHub нет tag_name")?;
    let version = tag.trim().strip_prefix('v').unwrap_or(tag.trim()).to_string();
    if parse_version(&version).is_none() {
        return Err(format!("непонятный тег релиза: {tag}"));
    }
    let assets = json["assets"]
        .as_array()
        .ok_or("в релизе нет assets")?;
    let find = |name: &str| assets.iter().find(|a| a["name"].as_str() == Some(name));
    let exe = find(EXE_ASSET)
        .ok_or_else(|| format!("в релизе нет файла {EXE_ASSET}"))?;
    let exe_url = exe["browser_download_url"]
        .as_str()
        .ok_or("у exe нет browser_download_url")?
        .to_string();
    if !is_allowed_asset_url(&exe_url) {
        return Err("ссылка на exe ведёт не на github.com этого репозитория, обновление отклонено".into());
    }
    let digest_sha256 = exe["digest"].as_str().and_then(|d| {
        let hex = d.strip_prefix("sha256:")?.to_lowercase();
        if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            Some(hex)
        } else {
            None
        }
    });
    let sha_url = find(SHA_ASSET).and_then(|a| {
        let url = a["browser_download_url"].as_str()?.to_string();
        if is_allowed_asset_url(&url) { Some(url) } else { None }
    });
    Ok(ReleaseInfo {
        version,
        exe_url,
        exe_size: exe["size"].as_u64().unwrap_or(0),
        digest_sha256,
        sha_url,
    })
}

// ---------------------------------------------------------------------
// HTTP (ureq, manual redirects to GitHub hosts only)
// ---------------------------------------------------------------------

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(10))
        .timeout_read(std::time::Duration::from_secs(30))
        .timeout_write(std::time::Duration::from_secs(10))
        .redirects(0)
        .build()
}

fn get_following_github_redirects(url: &str) -> Result<ureq::Response, String> {
    let agent = agent();
    let mut current = url.to_string();
    for _ in 0..6 {
        let resp = agent
            .get(&current)
            .set("User-Agent", &format!("AqaraG4ForWindows/{CURRENT_VERSION}"))
            .set("Accept", "application/vnd.github+json")
            .call();
        let resp = match resp {
            Ok(r) => r,
            // ureq turns >=400 into Err; redirects (3xx) come back Ok
            // because redirects(0) is set.
            Err(ureq::Error::Status(code, _)) => {
                return Err(format!("GitHub ответил HTTP {code}"));
            }
            Err(e) => return Err(format!("сеть: {e}")),
        };
        let status = resp.status();
        if (300..400).contains(&status) {
            let location = resp
                .header("Location")
                .ok_or("GitHub: редирект без Location")?
                .to_string();
            if !is_allowed_redirect_url(&location) {
                return Err("редирект ведёт не на GitHub, скачивание отклонено".into());
            }
            current = location;
            continue;
        }
        if status != 200 {
            return Err(format!("GitHub ответил HTTP {status}"));
        }
        return Ok(resp);
    }
    Err("слишком много редиректов GitHub".into())
}

fn fetch_latest_release() -> Result<ReleaseInfo, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = get_following_github_redirects(&url)?;
    let json: serde_json::Value = resp
        .into_json()
        .map_err(|e| format!("ответ GitHub не читается: {e}"))?;
    parse_release(&json)
}

fn expected_sha256(release: &ReleaseInfo) -> Result<String, String> {
    if let Some(digest) = &release.digest_sha256 {
        return Ok(digest.clone());
    }
    let Some(sha_url) = &release.sha_url else {
        return Err(format!(
            "в релизе {} нет sha256 ({SHA_ASSET}), обновление отклонено",
            release.version
        ));
    };
    let resp = get_following_github_redirects(sha_url)?;
    let text = resp
        .into_string()
        .map_err(|e| format!("файл sha256 не читается: {e}"))?;
    parse_sha256_file(&text)
        .ok_or_else(|| "в файле sha256 нет хэша, обновление отклонено".to_string())
}

/// Download to `dest` (via a .part file), hashing as we go.
/// Returns (bytes, sha256_hex).
fn download_to(url: &str, dest: &Path) -> Result<(u64, String), String> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("папка обновления: {e}"))?;
    }
    let part = dest.with_extension("part");
    let resp = get_following_github_redirects(url)?;
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(&part).map_err(|e| format!("файл обновления: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("скачивание обновления: {e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_EXE_BYTES {
            let _ = std::fs::remove_file(&part);
            return Err("файл обновления подозрительно большой, отклонён".into());
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|e| format!("запись обновления: {e}"))?;
    }
    file.flush().ok();
    drop(file);
    std::fs::rename(&part, dest).map_err(|e| format!("файл обновления: {e}"))?;
    Ok((total, hasher.finalize_hex()))
}

fn check_and_prepare() -> Result<UpdateEvent, String> {
    let release = fetch_latest_release()?;
    if !is_newer(&release.version, CURRENT_VERSION) {
        return Ok(UpdateEvent::UpToDate { latest: release.version });
    }
    let expected = expected_sha256(&release)?;
    let dest = app_data_dir()
        .join("updates")
        .join(format!("aqara-g4-for-windows-{}.exe", release.version));
    // Reuse an already downloaded, verified copy.
    if dest.exists() {
        if let Ok(actual) = sha256_file(&dest) {
            if actual == expected {
                return Ok(UpdateEvent::Ready(PreparedUpdate {
                    version: release.version,
                    path: dest,
                    sha256: expected,
                }));
            }
        }
    }
    let (bytes, actual) = download_to(&release.exe_url, &dest)?;
    if actual != expected {
        let _ = std::fs::remove_file(&dest);
        return Err(format!(
            "sha256 обновления {} не совпал, файл удалён, текущая версия не тронута",
            release.version
        ));
    }
    if release.exe_size > 0 && bytes != release.exe_size {
        let _ = std::fs::remove_file(&dest);
        return Err("размер обновления не совпал с релизом, файл удалён".into());
    }
    if bytes < MIN_EXE_BYTES {
        let _ = std::fs::remove_file(&dest);
        return Err("файл обновления подозрительно маленький, отклонён".into());
    }
    let mut magic = [0u8; 2];
    let is_pe = std::fs::File::open(&dest)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map(|_| magic == *b"MZ")
        .unwrap_or(false);
    if !is_pe {
        let _ = std::fs::remove_file(&dest);
        return Err("файл обновления не похож на exe (нет MZ), отклонён".into());
    }
    Ok(UpdateEvent::Ready(PreparedUpdate {
        version: release.version,
        path: dest,
        sha256: expected,
    }))
}

fn cleanup_stale_helpers() {
    // Watchdog copies left in %TEMP% by previous updates. A running
    // watchdog's exe cannot be deleted on Windows; that is fine.
    let Ok(temp) = std::env::var("TEMP") else { return };
    let current = std::env::current_exe().unwrap_or_default();
    if let Ok(entries) = std::fs::read_dir(temp) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("aqara-g4-updater-") && name.ends_with(".exe")
                && entry.path() != current
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Background check. Auto checks are throttled to once an hour
/// (returns None when throttled); manual checks always run.
pub fn spawn_check(manual: bool) -> Option<Receiver<UpdateEvent>> {
    if !manual {
        if let Ok(text) = std::fs::read_to_string(last_check_path()) {
            if let Ok(last) = text.trim().parse::<i64>() {
                if now_unix() - last < AUTO_CHECK_INTERVAL_SECS {
                    return None;
                }
            }
        }
    }
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        cleanup_stale_helpers();
        let _ = std::fs::create_dir_all(app_data_dir());
        let _ = std::fs::write(last_check_path(), now_unix().to_string());
        let event = match check_and_prepare() {
            Ok(event) => event,
            Err(message) => UpdateEvent::Failed { manual, message },
        };
        let _ = tx.send(event);
    });
    Some(rx)
}

// ---------------------------------------------------------------------
// Applying the update + watchdog rollback
// ---------------------------------------------------------------------

fn sibling_with_suffix(exe: &Path, suffix: &str) -> PathBuf {
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "aqara-g4-for-windows".into());
    exe.with_file_name(format!("{stem}{suffix}"))
}

/// Swap current exe with the prepared one and start the watchdog.
/// On Ok the caller must exit promptly (the watchdog relaunches
/// the new exe and rolls back if it does not confirm).
pub fn apply_prepared(prepared: &PreparedUpdate) -> Result<(), String> {
    // Re-verify right before the swap: the file sat in %APPDATA%.
    let actual = sha256_file(&prepared.path)
        .map_err(|e| format!("файл обновления не читается: {e}"))?;
    if actual != prepared.sha256 {
        return Err("sha256 подготовленного обновления не совпал, замена отменена".into());
    }
    let exe = std::env::current_exe().map_err(|e| format!("текущий exe: {e}"))?;
    let old_path = sibling_with_suffix(&exe, ".old.exe");
    let staged = sibling_with_suffix(&exe, ".new.exe");
    std::fs::copy(&prepared.path, &staged).map_err(|e| {
        format!("не удалось положить обновление рядом с exe (папка не для записи?): {e}")
    })?;
    if sha256_file(&staged).map(|h| h != prepared.sha256).unwrap_or(true) {
        let _ = std::fs::remove_file(&staged);
        return Err("копия обновления рядом с exe повреждена, замена отменена".into());
    }
    // Watchdog: a copy of the CURRENT exe in %TEMP%, so it survives
    // the swap and knows the watchdog protocol.
    let helper = std::env::temp_dir()
        .join(format!("aqara-g4-updater-{}.exe", std::process::id()));
    std::fs::copy(&exe, &helper)
        .map_err(|e| format!("не удалось подготовить сторож обновления: {e}"))?;

    let pending = Pending {
        from: CURRENT_VERSION.to_string(),
        to: prepared.version.clone(),
        old_path: old_path.to_string_lossy().to_string(),
    };
    std::fs::create_dir_all(app_data_dir()).ok();
    std::fs::write(
        pending_path(),
        serde_json::to_string(&pending).unwrap_or_default(),
    )
    .map_err(|e| format!("метка обновления: {e}"))?;

    if old_path.exists() {
        std::fs::remove_file(&old_path)
            .map_err(|e| format!("старый .old.exe не удаляется: {e}"))?;
    }
    // A running exe can be renamed on Windows, just not overwritten.
    std::fs::rename(&exe, &old_path)
        .map_err(|e| format!("не удалось отодвинуть текущий exe: {e}"))?;
    if let Err(e) = std::fs::rename(&staged, &exe) {
        let _ = std::fs::rename(&old_path, &exe);
        let _ = std::fs::remove_file(pending_path());
        return Err(format!("не удалось поставить новый exe, старая версия возвращена: {e}"));
    }

    let mut cmd = std::process::Command::new(&helper);
    cmd.arg("--update-watchdog")
        .arg("--target").arg(&exe)
        .arg("--old").arg(&old_path)
        .arg("--pending").arg(pending_path())
        .arg("--notice").arg(notice_path())
        .arg("--from").arg(CURRENT_VERSION)
        .arg("--to").arg(&prepared.version);
    // Keep the autostart mode of this launch across the restart.
    for arg in std::env::args() {
        if arg.starts_with("--autostart-mode=") {
            cmd.arg(arg);
        }
    }
    match cmd.spawn() {
        Ok(_) => Ok(()),
        Err(e) => {
            // No watchdog: launch the new exe directly; it will
            // confirm and clean up itself, just without rollback.
            match std::process::Command::new(&exe).spawn() {
                Ok(_) => Ok(()),
                Err(_) => Err(format!("сторож обновления не запустился: {e}")),
            }
        }
    }
}

fn arg_value(argv: &[String], name: &str) -> Option<String> {
    argv.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].clone())
}

/// If this process was started as the update watchdog, run it and
/// return the exit code; otherwise None (normal GUI start).
pub fn run_watchdog_if_requested(argv: &[String]) -> Option<i32> {
    if !argv.iter().any(|a| a == "--update-watchdog") {
        return None;
    }
    let target = PathBuf::from(arg_value(argv, "--target")?);
    let old = PathBuf::from(arg_value(argv, "--old")?);
    let pending = PathBuf::from(arg_value(argv, "--pending")?);
    let notice = PathBuf::from(arg_value(argv, "--notice")?);
    let from = arg_value(argv, "--from").unwrap_or_default();
    let to = arg_value(argv, "--to").unwrap_or_default();
    let passthrough: Vec<String> = argv
        .iter()
        .filter(|a| a.starts_with("--autostart-mode="))
        .cloned()
        .collect();

    let mut child = match std::process::Command::new(&target)
        .args(&passthrough)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            rollback(&target, &old, &pending, &notice, &from, &to, &passthrough);
            return Some(1);
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if !pending.exists() {
            // New version confirmed itself.
            let _ = std::fs::remove_file(&old);
            return Some(0);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    // Clean exit before confirmation (user closed it
                    // right away) counts as a working new version.
                    let _ = std::fs::remove_file(&pending);
                    let _ = std::fs::remove_file(&old);
                    return Some(0);
                }
                rollback(&target, &old, &pending, &notice, &from, &to, &passthrough);
                return Some(1);
            }
            Ok(None) => {}
            Err(_) => break,
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            rollback(&target, &old, &pending, &notice, &from, &to, &passthrough);
            return Some(1);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Some(0)
}

fn rollback(
    target: &Path,
    old: &Path,
    pending: &Path,
    notice: &Path,
    from: &str,
    to: &str,
    passthrough: &[String],
) {
    let failed = sibling_with_suffix(target, ".failed.exe");
    let _ = std::fs::remove_file(&failed);
    let _ = std::fs::rename(target, &failed);
    if std::fs::rename(old, target).is_ok() {
        if let Some(dir) = notice.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(
            notice,
            format!(
                "Обновление до {to} не запустилось, возвращена версия {from}. \
                 Неудавшийся файл: {}",
                failed.display()
            ),
        );
        let _ = std::fs::remove_file(pending);
        let _ = std::process::Command::new(target).args(passthrough).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // 56-byte vector (padding boundary) and chunked updates.
        let msg = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(
            sha256_hex(msg),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let mut h = Sha256::new();
        for chunk in msg.chunks(7) {
            h.update(chunk);
        }
        assert_eq!(
            h.finalize_hex(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let million = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_hex(&million),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn version_compare() {
        assert!(is_newer("v0.3.0", "0.2.0"));
        assert!(is_newer("0.2.1", "0.2.0"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("v0.2.0", "0.2.0"));
        assert!(!is_newer("v0.1.9", "0.2.0"));
        assert!(!is_newer("v0.3.0-beta", "0.2.0"));
        assert!(!is_newer("garbage", "0.2.0"));
    }

    #[test]
    fn url_validation() {
        let good = "https://github.com/ahegaocore/aqara-g4-for-windows/releases/download/v0.3.0/aqara-g4-for-windows.exe";
        assert!(is_allowed_asset_url(good));
        assert!(!is_allowed_asset_url(
            "https://github.com/someone-else/aqara-g4-for-windows/releases/download/v0.3.0/aqara-g4-for-windows.exe"
        ));
        assert!(!is_allowed_asset_url(
            "http://github.com/ahegaocore/aqara-g4-for-windows/releases/download/v0.3.0/aqara-g4-for-windows.exe"
        ));
        assert!(!is_allowed_asset_url("https://evil.example/aqara-g4-for-windows.exe"));
        assert!(is_allowed_redirect_url(
            "https://release-assets.githubusercontent.com/github-production-release-asset/1/abc?sig=x"
        ));
        assert!(is_allowed_redirect_url(good));
        assert!(!is_allowed_redirect_url("https://githubusercontent.com.evil.example/x"));
        assert!(!is_allowed_redirect_url("https://evil.example/x"));
        assert!(!is_allowed_redirect_url(
            "https://github.com/other/repo/releases/download/v1/x.exe"
        ));
    }

    #[test]
    fn sha_file_parse() {
        let hex = "a".repeat(64);
        assert_eq!(
            parse_sha256_file(&format!("{hex}  aqara-g4-for-windows.exe\n")),
            Some(hex.clone())
        );
        assert_eq!(parse_sha256_file(&hex.to_uppercase()), Some(hex));
        assert_eq!(parse_sha256_file("no hash here"), None);
    }

    #[test]
    fn release_parse() {
        let json = serde_json::json!({
            "tag_name": "v0.3.0",
            "assets": [
                {"name": "aqara-g4-for-windows.exe", "size": 123,
                 "browser_download_url": "https://github.com/ahegaocore/aqara-g4-for-windows/releases/download/v0.3.0/aqara-g4-for-windows.exe",
                 "digest": format!("sha256:{}", "b".repeat(64))},
                {"name": "aqara-g4-for-windows.exe.sha256", "size": 90,
                 "browser_download_url": "https://github.com/ahegaocore/aqara-g4-for-windows/releases/download/v0.3.0/aqara-g4-for-windows.exe.sha256"}
            ]
        });
        let info = parse_release(&json).unwrap();
        assert_eq!(info.version, "0.3.0");
        assert_eq!(info.exe_size, 123);
        assert_eq!(info.digest_sha256, Some("b".repeat(64)));
        assert!(info.sha_url.is_some());

        // Asset hosted elsewhere is refused outright.
        let mut bad = json.clone();
        bad["assets"][0]["browser_download_url"] =
            serde_json::json!("https://evil.example/aqara-g4-for-windows.exe");
        assert!(parse_release(&bad).is_err());
    }

    #[test]
    fn swap_and_rollback_file_ops() {
        let dir = std::env::temp_dir().join(format!("aqara-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("aqara-g4-for-windows.exe");
        let old = sibling_with_suffix(&target, ".old.exe");
        std::fs::write(&target, b"new").unwrap();
        std::fs::write(&old, b"old").unwrap();
        let pending = dir.join("pending.json");
        std::fs::write(&pending, "{}").unwrap();
        let notice = dir.join("notice.txt");
        // Rollback relaunches target; /bin/true-like content is not
        // executable here, spawn just fails silently — file ops are
        // what this test pins down.
        rollback(&target, &old, &pending, &notice, "0.2.0", "0.3.0", &[]);
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(
            std::fs::read(dir.join("aqara-g4-for-windows.failed.exe")).unwrap(),
            b"new"
        );
        assert!(!pending.exists());
        assert!(std::fs::read_to_string(&notice).unwrap().contains("0.3.0"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

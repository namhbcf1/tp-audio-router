#![allow(non_snake_case)]
//! In-app auto-updater for TP Audio Router (Windows).
//!
//! - Checks the GitHub release manifest `latest.json` for [`GITHUB_REPO`] and falls back to
//!   the GitHub "latest release" API when the manifest is missing or incomplete.
//! - Downloads the portable `tp-audio-router.exe` with WinHTTP (no extra crates), verifies
//!   its size + SHA-256 + PE `MZ` header, then stages it at
//!   `%LOCALAPPDATA%\TPAudioRouter\update\pending.exe`.
//! - Spawns an independent, windowless PowerShell helper (UTF-16LE `-EncodedCommand`, so
//!   paths with spaces, Vietnamese characters or quotes are safe) that waits for this PID to
//!   exit, replaces the running exe in place, relaunches it and cleans up the pending file.
//!
//! The user's config lives in `%APPDATA%\TPAudioRouter\config.json`, so replacing the exe
//! never touches settings.

use std::cmp::Ordering as CmpOrdering;
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};

/// Version compiled into the binary (from `Cargo.toml`).
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Public GitHub repository that hosts releases.
#[allow(dead_code)]
pub const GITHUB_REPO: &str = "namhbcf1/tp-audio-router";
/// Release asset name of the portable executable.
pub const RELEASE_ASSET: &str = "tp-audio-router.exe";
/// Manifest published with every release (version, tag, url, sha256, size, notes).
pub const MANIFEST_URL: &str =
    "https://github.com/namhbcf1/tp-audio-router/releases/latest/download/latest.json";
/// Fallback: GitHub REST API for the latest published release (not a draft / prerelease).
pub const API_URL: &str =
    "https://api.github.com/repos/namhbcf1/tp-audio-router/releases/latest";

/// Refuse absurdly small "updates" (the real app is ~17 MB). Tests use a lower bound.
const MIN_UPDATE_BYTES: u64 = 1024 * 1024;
const CHECK_MANIFEST_TIMEOUT_MS: i32 = 3_500;
const CHECK_API_TIMEOUT_MS: i32 = 4_500;
const DOWNLOAD_TIMEOUT_MS: i32 = 30_000;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// How long the helper must stay alive after `spawn()` before we trust it (PowerShell
/// normally takes ~150-400 ms to start; a helper that already exited has failed to launch).
const HELPER_STARTUP_GRACE_MS: u64 = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub download_url: String,
    pub sha256: Option<String>,
    pub size_bytes: Option<u64>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate(String),
    Available(ReleaseInfo),
    Offline(String),
}

// ---------------------------------------------------------------------------
// SHA-256 (pure safe Rust, RFC 6234) — used for download integrity.
// ---------------------------------------------------------------------------

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
        0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
        0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
        0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7, 0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
        0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
        0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
        0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
        0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a,
                0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            let off = i * 4;
            w[i] = u32::from_be_bytes([block[off], block[off + 1], block[off + 2], block[off + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);

        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }

        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = (self.total_bytes as u128).wrapping_mul(8) as u64;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }

        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut hex = String::with_capacity(64);
        for word in self.state {
            for byte in word.to_be_bytes() {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{byte:02x}");
            }
        }
        hex
    }
}

#[allow(dead_code)]
pub fn sha256_bytes_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|e| format!("Không mở được tệp để kiểm tra SHA-256 ({}): {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Lỗi đọc tệp kiểm tra SHA-256: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

// ---------------------------------------------------------------------------
// Semver comparison (major.minor.patch with optional -prerelease / +build).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreId {
    Num(u64),
    Alpha(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Semver {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<Vec<PreId>>,
}

fn parse_semver(raw: &str) -> Option<Semver> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next()?.trim();
    if without_build.is_empty() {
        return None;
    }

    let (core_str, pre_str) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };

    let mut nums = core_str.split('.');
    let major: u64 = nums.next()?.parse().ok()?;
    let minor: u64 = nums.next().unwrap_or("0").parse().ok()?;
    let patch: u64 = nums.next().unwrap_or("0").parse().ok()?;
    if nums.next().is_some() {
        return None;
    }

    let pre = match pre_str {
        Some(p) => {
            if p.is_empty() {
                return None;
            }
            let mut ids = Vec::new();
            for part in p.split('.') {
                if part.is_empty() {
                    return None;
                }
                if part.chars().all(|c| c.is_ascii_digit()) {
                    ids.push(PreId::Num(part.parse().ok()?));
                } else {
                    ids.push(PreId::Alpha(part.to_ascii_lowercase()));
                }
            }
            Some(ids)
        }
        None => None,
    };

    Some(Semver {
        major,
        minor,
        patch,
        pre,
    })
}

fn compare_pre_ids(a: &[PreId], b: &[PreId]) -> CmpOrdering {
    for (x, y) in a.iter().zip(b.iter()) {
        let ord = match (x, y) {
            (PreId::Num(nx), PreId::Num(ny)) => nx.cmp(ny),
            (PreId::Num(_), PreId::Alpha(_)) => CmpOrdering::Less,
            (PreId::Alpha(_), PreId::Num(_)) => CmpOrdering::Greater,
            (PreId::Alpha(ax), PreId::Alpha(ay)) => ax.cmp(ay),
        };
        if ord != CmpOrdering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

/// Returns true only when `candidate` is a strictly newer semver than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    let core_ord = (cand.major, cand.minor, cand.patch).cmp(&(cur.major, cur.minor, cur.patch));
    if core_ord != CmpOrdering::Equal {
        return core_ord == CmpOrdering::Greater;
    }
    match (&cur.pre, &cand.pre) {
        (None, None) => false,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (Some(a), Some(b)) => compare_pre_ids(b, a) == CmpOrdering::Greater,
    }
}

// ---------------------------------------------------------------------------
// Release metadata parsing.
// ---------------------------------------------------------------------------

fn normalize_sha256_hex(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let stripped = if s.len() >= 7 && s[..7].eq_ignore_ascii_case("sha256:") {
        s[7..].trim()
    } else {
        s
    };
    if stripped.len() != 64 || !stripped.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Định dạng sha256 trong metadata phát hành không hợp lệ.".to_owned());
    }
    Ok(Some(stripped.to_ascii_lowercase()))
}

fn clean_notes(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(1000).collect())
}

/// Parse `latest.json`: `{version, tag, url, sha256, size, notes}`.
pub fn parse_latest_json(json: &str) -> Result<ReleaseInfo, String> {
    let val: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("latest.json không hợp lệ: {e}"))?;
    let raw_ver = val
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let version = raw_ver.trim_start_matches(['v', 'V']).to_owned();
    if version.is_empty() || parse_semver(&version).is_none() {
        return Err("latest.json thiếu trường version hợp lệ.".to_owned());
    }

    let tag = val
        .get("tag")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("v{version}"));

    let download_url = val
        .get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    if download_url.is_empty() {
        return Err("latest.json thiếu URL tải xuống.".to_owned());
    }
    parse_http_url(&download_url)?;

    let sha256 = normalize_sha256_hex(val.get("sha256").and_then(|v| v.as_str()))?;
    let size_bytes = val.get("size").and_then(|v| v.as_u64());
    let notes = clean_notes(val.get("notes").and_then(|v| v.as_str()));

    Ok(ReleaseInfo {
        version,
        tag,
        download_url,
        sha256,
        size_bytes,
        notes,
    })
}

/// Parse the GitHub REST API payload for `releases/latest`; picks the exe asset.
pub fn parse_github_release_api_json(json: &str) -> Result<ReleaseInfo, String> {
    let val: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("Phản hồi GitHub API không hợp lệ: {e}"))?;
    if val.get("draft").and_then(|v| v.as_bool()) == Some(true) {
        return Err("Bản phát hành đang ở trạng thái nháp.".to_owned());
    }
    if val.get("prerelease").and_then(|v| v.as_bool()) == Some(true) {
        return Err("Bản phát hành đang ở trạng thái thử nghiệm.".to_owned());
    }

    let raw_tag = val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let version = raw_tag.trim_start_matches(['v', 'V']).to_owned();
    if version.is_empty() || parse_semver(&version).is_none() {
        return Err("GitHub release thiếu tag_name hợp lệ.".to_owned());
    }
    let tag = if raw_tag.is_empty() {
        format!("v{version}")
    } else {
        raw_tag.to_owned()
    };

    let assets = val
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "GitHub release không có danh sách tệp tải.".to_owned())?;

    let mut chosen: Option<(i32, String, Option<u64>, Option<String>)> = None;
    for asset in assets {
        let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let url = asset
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if url.is_empty() {
            continue;
        }
        let low_name = name.to_ascii_lowercase();
        let is_exe = low_name.ends_with(".exe") || url.to_ascii_lowercase().ends_with(".exe");
        if !is_exe || parse_http_url(url).is_err() {
            continue;
        }

        let score = if low_name == RELEASE_ASSET {
            3
        } else if low_name.contains("tp-audio-router") {
            2
        } else {
            1
        };
        let size_bytes = asset.get("size").and_then(|v| v.as_u64());
        let sha256 = normalize_sha256_hex(asset.get("digest").and_then(|v| v.as_str()))
            .ok()
            .flatten();

        if chosen.as_ref().map(|c| score > c.0).unwrap_or(true) {
            chosen = Some((score, url.to_owned(), size_bytes, sha256));
        }
    }

    let (_, download_url, size_bytes, sha256) =
        chosen.ok_or_else(|| "GitHub release chưa có tệp .exe nào.".to_owned())?;
    let notes = clean_notes(val.get("body").and_then(|v| v.as_str()));

    Ok(ReleaseInfo {
        version,
        tag,
        download_url,
        sha256,
        size_bytes,
        notes,
    })
}

/// Pick the manifest when it is complete; otherwise try the API fallback and merge
/// missing integrity data (sha256 / size) back into the manifest entry.
fn select_release(
    primary_res: Result<ReleaseInfo, String>,
    fallback: impl FnOnce() -> Result<ReleaseInfo, String>,
) -> Result<ReleaseInfo, String> {
    let needs_fallback = match &primary_res {
        Ok(info) => info.sha256.is_none() || info.size_bytes.is_none(),
        Err(_) => true,
    };
    if !needs_fallback {
        return primary_res;
    }
    let api_res = fallback();
    match (primary_res, api_res) {
        (Ok(manifest), Ok(api)) => Ok(ReleaseInfo {
            version: manifest.version,
            tag: manifest.tag,
            download_url: manifest.download_url,
            sha256: api.sha256.or(manifest.sha256),
            size_bytes: api.size_bytes.or(manifest.size_bytes),
            notes: manifest.notes.or(api.notes),
        }),
        (Ok(manifest), Err(_)) => Ok(manifest),
        (Err(_), Ok(api)) => Ok(api),
        (Err(primary_err), Err(api_err)) => Err(format!("{primary_err}; {api_err}")),
    }
}

/// Check GitHub for a newer release. `latest.json` first, GitHub API as fallback.
pub fn check_github_update() -> UpdateCheckOutcome {
    let primary_res = match winhttp_https_get(MANIFEST_URL, CHECK_MANIFEST_TIMEOUT_MS) {
        Ok((200, body)) => parse_latest_json(&body),
        Ok((status, _)) => Err(format!("latest.json trả về HTTP {status}")),
        Err(e) => Err(e),
    };
    let info = match select_release(primary_res, || match winhttp_https_get(API_URL, CHECK_API_TIMEOUT_MS) {
        Ok((200, body)) => parse_github_release_api_json(&body),
        Ok((status, _)) => Err(format!("GitHub API trả về HTTP {status}")),
        Err(e) => Err(e),
    }) {
        Ok(info) => info,
        Err(e) => return UpdateCheckOutcome::Offline(e),
    };

    if is_newer_version(APP_VERSION, &info.version) {
        UpdateCheckOutcome::Available(info)
    } else {
        UpdateCheckOutcome::UpToDate(info.version)
    }
}

// ---------------------------------------------------------------------------
// Download + verification + staging.
// ---------------------------------------------------------------------------

/// `%LOCALAPPDATA%\TPAudioRouter\update` (falls back to `%TEMP%\TPAudioRouter\update`).
pub fn update_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("TPAudioRouter").join("update")
}

/// Staged payload that the helper will move over the running exe.
pub fn pending_exe_path() -> PathBuf {
    update_dir().join("pending.exe")
}

fn valid_sha256_or_none(sha: Option<&str>) -> Option<String> {
    let s = sha?.trim();
    if s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(s.to_ascii_lowercase())
    } else {
        None
    }
}

fn download_update_to(
    info: &ReleaseInfo,
    dest: &Path,
    min_size_bytes: u64,
    on_progress: &dyn Fn(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let Some(expected_sha) = valid_sha256_or_none(info.sha256.as_deref()) else {
        return Err("Thông tin bản cập nhật thiếu SHA-256 hợp lệ; không tải để đảm bảo an toàn.".to_owned());
    };

    // Download straight to `<dest>.part` (inside pending.exe's folder) and only rename
    // to `dest` after WinHTTP finishes, so a stale `pending.exe` is never half-written.
    let downloaded = winhttp_download_to_file(&info.download_url, dest, DOWNLOAD_TIMEOUT_MS, on_progress)?;

    let cleanup_err = |msg: String| {
        let _ = fs::remove_file(dest);
        msg
    };

    if downloaded < min_size_bytes {
        return Err(cleanup_err(format!(
            "Tệp cập nhật quá nhỏ ({downloaded} bytes < {min_size_bytes} bytes)."
        )));
    }
    if let Some(expected_sz) = info.size_bytes {
        if downloaded != expected_sz {
            return Err(cleanup_err(format!(
                "Kích thước tệp cập nhật không khớp ({downloaded} != {expected_sz} bytes). Đã xóa tệp tải về."
            )));
        }
    }

    let mut header = [0u8; 2];
    let hdr_ok = File::open(dest)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok()
        && &header == b"MZ";
    if !hdr_ok {
        return Err(cleanup_err(
            "Tệp tải về không phải chương trình Windows hợp lệ (thiếu MZ). Đã xóa tệp tải về.".to_owned(),
        ));
    }

    let actual = match sha256_file_hex(dest) {
        Ok(h) => h,
        Err(e) => return Err(cleanup_err(e)),
    };
    if actual != expected_sha {
        return Err(cleanup_err(format!(
            "Kiểm tra SHA-256 thất bại (kỳ vọng {expected_sha}, thực tế {actual}). Đã xóa tệp tải về."
        )));
    }

    Ok(dest.to_path_buf())
}

/// Download, verify (size + MZ + SHA-256) and stage the update at [`pending_exe_path`].
pub fn download_update(
    info: &ReleaseInfo,
    on_progress: &dyn Fn(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let dest = pending_exe_path();
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Không tạo được thư mục cập nhật ({}): {e}", parent.display()))?;
    }
    download_update_to(info, &dest, MIN_UPDATE_BYTES, on_progress)
}

// ---------------------------------------------------------------------------
// Self-replace helper (detached PowerShell, encoded UTF-16LE command).
// ---------------------------------------------------------------------------

fn ps_quote_path(path: &Path) -> Result<String, String> {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() || raw.contains(['\r', '\n', '\0']) {
        return Err("Đường dẫn cập nhật không hợp lệ.".to_owned());
    }
    // PowerShell single-quoted strings: only `'` needs doubling, everything else is literal.
    Ok(raw.replace('\'', "''"))
}

const APPLY_TEMPLATE: &str = r##"$ErrorActionPreference = 'Continue'
$pidToWait = __PID__
$pending = '__PENDING__'
$target = '__TARGET__'
$expectedSha = '__SHA__'
$log = '__LOG__'
$relaunch = __RELAUNCH__

# Best-effort cleanup of a stale backup from an earlier update where AV/indexer held the file.
try { Remove-Item -LiteralPath ($target + '.old') -Force -ErrorAction SilentlyContinue } catch { }

function Write-UpdateLog([string]$message) {
    try {
        $dir = Split-Path -Parent $log
        if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
        Add-Content -LiteralPath $log -Value ("{0:yyyy-MM-dd HH:mm:ss} {1}" -f (Get-Date), $message) -Encoding UTF8
    } catch { }
}

# Use .NET SHA-256 directly: Get-FileHash lives in a PowerShell module that may not autoload when the
# app is launched from a trimmed/pwsh-7 environment with an inherited PSModulePath.
function Get-Sha256Hex([string]$path) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $stream = [System.IO.File]::OpenRead($path)
    try {
        $bytes = $sha.ComputeHash($stream)
        return ([System.BitConverter]::ToString($bytes) -replace '-', '').ToLowerInvariant()
    } finally {
        $stream.Dispose()
        $sha.Dispose()
    }
}

function Start-Target {
    if ($relaunch -and (Test-Path -LiteralPath $target)) {
        try {
            Start-Process -FilePath $target -WorkingDirectory (Split-Path -Parent $target) | Out-Null
            Write-UpdateLog "relaunched $target"
        } catch {
            Write-UpdateLog ("relaunch failed: " + $_.Exception.Message)
        }
    }
}

Write-UpdateLog "helper started; waiting for PID $pidToWait to exit"
try {
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline) {
        if (-not (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue)) { break }
        Start-Sleep -Milliseconds 150
    }
    if (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue) {
        Write-UpdateLog "app is still running after 30s; aborting update (pending file kept)"
        exit 0
    }

    $replaced = $false
    # Overwrite in place; retry for ~20 s while Windows finishes releasing the old image.
    for ($i = 0; $i -lt 80 -and -not $replaced; $i++) {
        try {
            if (-not (Test-Path -LiteralPath $pending)) { throw "pending update file is missing" }
            Copy-Item -LiteralPath $pending -Destination $target -Force -ErrorAction Stop
            $actual = Get-Sha256Hex $target
            if ($actual -eq $expectedSha) { $replaced = $true } else { Start-Sleep -Milliseconds 250 }
        } catch {
            Start-Sleep -Milliseconds 250
        }
    }

    if (-not $replaced) {
        Write-UpdateLog "copy retries failed; trying rename fallback"
        $backup = $target + '.old'
        try {
            if (Test-Path -LiteralPath $backup) { Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue }
            if (Test-Path -LiteralPath $target) { Move-Item -LiteralPath $target -Destination $backup -Force -ErrorAction Stop }
            Move-Item -LiteralPath $pending -Destination $target -Force -ErrorAction Stop
            $actual = Get-Sha256Hex $target
            if ($actual -eq $expectedSha) {
                $replaced = $true
                Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
            } else {
                # New binary failed verification: put the previous one back.
                if (Test-Path -LiteralPath $backup) { Move-Item -LiteralPath $backup -Destination $target -Force -ErrorAction SilentlyContinue }
            }
        } catch {
            Write-UpdateLog ("rename fallback failed: " + $_.Exception.Message)
            if (-not (Test-Path -LiteralPath $target) -and (Test-Path -LiteralPath $backup)) {
                try { Move-Item -LiteralPath $backup -Destination $target -Force -ErrorAction Stop } catch { }
            }
        }
    }

    if ($replaced) {
        Write-UpdateLog "replaced $target successfully"
        try { Remove-Item -LiteralPath $pending -Force -ErrorAction SilentlyContinue } catch { }
        try { Remove-Item -LiteralPath ($pending + '.part') -Force -ErrorAction SilentlyContinue } catch { }
        # Antivirus/indexer can briefly hold the renamed old image; retry cleanup instead of leaving .old behind.
        for ($j = 0; $j -lt 30 -and (Test-Path -LiteralPath ($target + '.old')); $j++) {
            try { Remove-Item -LiteralPath ($target + '.old') -Force -ErrorAction Stop } catch { Start-Sleep -Milliseconds 150 }
        }
        Start-Target
    } else {
        Write-UpdateLog "FAILED: could not replace $target"
        Start-Target
    }
} catch {
    Write-UpdateLog ("helper error: " + $_.Exception.Message)
    Start-Target
}
"##;

/// Build the PowerShell helper script. `relaunch` is always `true` in production; tests
/// disable it so the helper can be exercised against a harmless temporary target file.
pub fn build_apply_update_ps1(
    pid: u32,
    pending_exe: &Path,
    target_exe: &Path,
    expected_sha256: &str,
    log_path: &Path,
    relaunch: bool,
) -> Result<String, String> {
    if pid == 0 {
        return Err("PID hiện tại không hợp lệ.".to_owned());
    }
    let pending = ps_quote_path(pending_exe)?;
    let target = ps_quote_path(target_exe)?;
    let log = ps_quote_path(log_path)?;
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Mã SHA-256 của bản cập nhật không hợp lệ.".to_owned());
    }

    let mut script = String::with_capacity(APPLY_TEMPLATE.len() + 512);
    script.push_str(APPLY_TEMPLATE);
    script = script.replace("__PID__", &pid.to_string());
    script = script.replace("__PENDING__", &pending);
    script = script.replace("__TARGET__", &target);
    script = script.replace("__SHA__", &expected);
    script = script.replace("__LOG__", &log);
    script = script.replace("__RELAUNCH__", if relaunch { "$true" } else { "$false" });
    Ok(script)
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// Encode a script as the UTF-16LE base64 payload expected by `powershell.exe -EncodedCommand`.
fn encode_powershell_utf16le(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64_encode(&bytes)
}

fn powershell_path() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let full = root
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    if full.is_file() {
        full
    } else {
        PathBuf::from("powershell.exe")
    }
}

/// Start Windows PowerShell with no window/console and no inherited stdio, running an
/// already UTF-16LE/base64-encoded script.
///
/// NOTE: do **not** add `DETACHED_PROCESS` here. With `DETACHED_PROCESS` (+ no console)
/// `powershell.exe` was observed to start and exit immediately with code 0 without running
/// the script, silently skipping the whole update. `CREATE_NO_WINDOW` alone keeps the helper
/// alive as an independent process that survives the parent exiting.
fn spawn_hidden_powershell(encoded_command: &str) -> std::io::Result<std::process::Child> {
    Command::new(powershell_path())
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
            encoded_command,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
}

/// Spawn the detached helper that will replace this exe once the process exits.
/// Returns `Ok` only after the helper has stayed alive past its startup grace period; the
/// caller should then exit promptly so the swap can run. If the helper died early, `Err` is
/// returned and the app keeps running (nothing has been replaced).
pub fn spawn_apply_update(info: &ReleaseInfo) -> Result<(), String> {
    let pending = pending_exe_path();
    if !pending.is_file() {
        return Err(format!(
            "Không tìm thấy tệp cập nhật đã tải: {}",
            pending.display()
        ));
    }
    let target = std::env::current_exe()
        .map_err(|e| format!("Không xác định được đường dẫn chương trình hiện tại: {e}"))?;
    let Some(expected) = valid_sha256_or_none(info.sha256.as_deref()) else {
        return Err("Thiếu SHA-256 của bản cập nhật.".to_owned());
    };

    // Re-verify right before handing off, in case pending.exe changed since the download.
    let actual = sha256_file_hex(&pending)?;
    if actual != expected {
        let _ = fs::remove_file(&pending);
        return Err("Tệp cập nhật không còn khớp SHA-256. Đã xóa tệp; hãy thử lại.".to_owned());
    }

    let log = update_dir().join("update.log");
    let script = build_apply_update_ps1(std::process::id(), &pending, &target, &expected, &log, true)?;
    let encoded = encode_powershell_utf16le(&script);

    let mut child = spawn_hidden_powershell(&encoded)
        .map_err(|e| format!("Không khởi chạy được trình cập nhật: {e}"))?;

    // The helper is supposed to be waiting for OUR pid to exit, so it must still be alive
    // after the startup grace period. If it already exited, it never ran the script: report
    // an error instead of quitting and leaving the user with a closed app.
    std::thread::sleep(std::time::Duration::from_millis(HELPER_STARTUP_GRACE_MS));
    match child.try_wait() {
        Ok(Some(status)) => Err(format!(
            "Trình cập nhật đã thoát sớm (mã {}). Ứng dụng chưa được thay; hãy thử lại.",
            status.code().unwrap_or(-1)
        )),
        Ok(None) => Ok(()),
        Err(e) => Err(format!("Không kiểm tra được trình cập nhật: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Minimal WinHTTP client (no external crates; HTTPS via Schannel, system proxy aware).
// ---------------------------------------------------------------------------

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(
        pszAgentW: *const u16,
        dwAccessType: u32,
        pszProxyW: *const u16,
        pszProxyBypassW: *const u16,
        dwFlags: u32,
    ) -> *mut c_void;
    fn WinHttpSetTimeouts(
        hInternet: *mut c_void,
        nResolveTimeout: i32,
        nConnectTimeout: i32,
        nSendTimeout: i32,
        nReceiveTimeout: i32,
    ) -> i32;
    fn WinHttpConnect(hSession: *mut c_void, pswzServerName: *const u16, nServerPort: u16, dwReserved: u32)
        -> *mut c_void;
    fn WinHttpOpenRequest(
        hConnect: *mut c_void,
        pwszVerb: *const u16,
        pwszObjectName: *const u16,
        pwszVersion: *const u16,
        pwszReferrer: *const u16,
        ppwszAcceptTypes: *const *const u16,
        dwFlags: u32,
    ) -> *mut c_void;
    fn WinHttpSetOption(
        hInternet: *mut c_void,
        dwOption: u32,
        lpBuffer: *const c_void,
        dwBufferLength: u32,
    ) -> i32;
    fn WinHttpSendRequest(
        hRequest: *mut c_void,
        lpszHeaders: *const u16,
        dwHeadersLength: u32,
        lpOptional: *const c_void,
        dwOptionalLength: u32,
        dwTotalLength: u32,
        dwContext: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(hRequest: *mut c_void, lpReserved: *mut c_void) -> i32;
    fn WinHttpQueryHeaders(
        hRequest: *mut c_void,
        dwInfoLevel: u32,
        pwszName: *const u16,
        lpBuffer: *mut c_void,
        lpdwBufferLength: *mut u32,
        lpdwIndex: *mut u32,
    ) -> i32;
    fn WinHttpQueryDataAvailable(hRequest: *mut c_void, lpdwNumberOfBytesAvailable: *mut u32) -> i32;
    fn WinHttpReadData(
        hRequest: *mut c_void,
        lpBuffer: *mut c_void,
        dwNumberOfBytesToRead: u32,
        lpdwNumberOfBytesRead: *mut u32,
    ) -> i32;
    fn WinHttpCloseHandle(hInternet: *mut c_void) -> i32;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide_fixed(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_owned()
}

/// Parse an update URL. HTTPS is required, plain HTTP is only allowed for loopback tests.
pub fn parse_http_url(url: &str) -> Result<(bool, String, u16, String), String> {
    let trimmed = url.trim();
    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("URL cập nhật phải bắt đầu bằng https://".to_owned());
    };

    if rest.is_empty() || rest.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL cập nhật không hợp lệ.".to_owned());
    }

    let no_frag = rest.split('#').next().unwrap_or(rest);
    let split_idx = match (no_frag.find('/'), no_frag.find('?')) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => no_frag.len(),
    };

    let authority = &no_frag[..split_idx];
    let raw_path = &no_frag[split_idx..];
    if authority.is_empty() || authority.contains('@') {
        return Err("Tên miền trong URL cập nhật không hợp lệ.".to_owned());
    }

    let (host, port) = if let Some((h, p_str)) = authority.rsplit_once(':') {
        if h.is_empty() || h.contains(':') {
            return Err("Máy chủ trong URL cập nhật không hợp lệ.".to_owned());
        }
        let port: u16 = p_str
            .parse()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| "Cổng trong URL cập nhật không hợp lệ.".to_owned())?;
        (h.to_owned(), port)
    } else {
        (authority.to_owned(), if is_https { 443 } else { 80 })
    };

    if !is_https && host != "127.0.0.1" {
        return Err("Từ chối kết nối HTTP không mã hóa tới máy chủ ngoài.".to_owned());
    }

    let path = if raw_path.is_empty() {
        "/".to_owned()
    } else if raw_path.starts_with('?') {
        format!("/{raw_path}")
    } else {
        raw_path.to_owned()
    };

    Ok((is_https, host, port, path))
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

struct WinHttpResponse {
    req: WinHttpHandle,
    _conn: WinHttpHandle,
    _session: WinHttpHandle,
    status: u16,
}

fn winhttp_open_get(url: &str, accept_json: bool, timeout_ms: i32) -> Result<WinHttpResponse, String> {
    let (is_https, host, port, path) = parse_http_url(url)?;

    unsafe {
        let agent = to_wide("TPAudioRouter-Updater/1.0");
        let mut h_session_raw = WinHttpOpen(agent.as_ptr(), 4, null(), null(), 0); // WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        if h_session_raw.is_null() {
            h_session_raw = WinHttpOpen(agent.as_ptr(), 0, null(), null(), 0); // WINHTTP_ACCESS_TYPE_DEFAULT_PROXY
        }
        if h_session_raw.is_null() {
            return Err(format!("WinHttpOpen thất bại ({})", GetLastError()));
        }
        let session = WinHttpHandle(h_session_raw);
        WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

        let host_w = to_wide(&host);
        let h_conn_raw = WinHttpConnect(session.0, host_w.as_ptr(), port, 0);
        if h_conn_raw.is_null() {
            return Err(format!("WinHttpConnect thất bại ({})", GetLastError()));
        }
        let conn = WinHttpHandle(h_conn_raw);

        let verb_w = to_wide("GET");
        let path_w = to_wide(&path);
        let flags = if is_https { 0x0080_0000 } else { 0 }; // WINHTTP_FLAG_SECURE
        let h_req_raw = WinHttpOpenRequest(
            conn.0,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            null(),
            null(),
            null(),
            flags,
        );
        if h_req_raw.is_null() {
            return Err(format!("WinHttpOpenRequest thất bại ({})", GetLastError()));
        }
        let req = WinHttpHandle(h_req_raw);

        if is_https {
            let policy: u32 = 2; // WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP
            WinHttpSetOption(
                req.0,
                88, // WINHTTP_OPTION_REDIRECT_POLICY
                &policy as *const u32 as *const c_void,
                size_of::<u32>() as u32,
            );
        }

        let hdrs_w = if accept_json {
            Some(to_wide("Accept: application/json\r\n"))
        } else {
            None
        };
        let sent = WinHttpSendRequest(
            req.0,
            hdrs_w.as_ref().map(|v| v.as_ptr()).unwrap_or(null()),
            hdrs_w.as_ref().map(|_| u32::MAX).unwrap_or(0),
            null(),
            0,
            0,
            0,
        );
        if sent == 0 || WinHttpReceiveResponse(req.0, null_mut()) == 0 {
            return Err(format!("Không kết nối được tới máy chủ ({})", GetLastError()));
        }

        let mut status: u32 = 0;
        let mut status_len = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            19 | 0x2000_0000, // WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER
            null(),
            &mut status as *mut u32 as *mut c_void,
            &mut status_len,
            null_mut(),
        );

        Ok(WinHttpResponse {
            req,
            _conn: conn,
            _session: session,
            status: status as u16,
        })
    }
}

fn winhttp_https_get(url: &str, timeout_ms: i32) -> Result<(u16, String), String> {
    const MAX_JSON_BYTES: usize = 256 * 1024;
    let resp = winhttp_open_get(url, true, timeout_ms)?;

    unsafe {
        let mut body_out = Vec::new();
        while body_out.len() < MAX_JSON_BYTES {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(resp.req.0, &mut avail) == 0 {
                return Err(format!("Lỗi đọc dữ liệu phản hồi ({})", GetLastError()));
            }
            if avail == 0 {
                break;
            }
            let remaining = MAX_JSON_BYTES - body_out.len();
            let to_read = (avail as usize).min(remaining).min(64 * 1024) as u32;
            let mut chunk = vec![0u8; to_read as usize];
            let mut read_n: u32 = 0;
            if WinHttpReadData(
                resp.req.0,
                chunk.as_mut_ptr() as *mut c_void,
                to_read,
                &mut read_n,
            ) == 0
            {
                return Err(format!("WinHttpReadData thất bại ({})", GetLastError()));
            }
            if read_n == 0 {
                break;
            }
            body_out.extend_from_slice(&chunk[..read_n as usize]);
        }

        Ok((resp.status, String::from_utf8_lossy(&body_out).into_owned()))
    }
}

fn winhttp_download_to_file(
    url: &str,
    dest: &Path,
    timeout_ms: i32,
    on_progress: &dyn Fn(u64, Option<u64>),
) -> Result<u64, String> {
    const CHUNK_BYTES: usize = 64 * 1024;
    let resp = winhttp_open_get(url, false, timeout_ms)?;
    if resp.status != 200 {
        return Err(format!("Máy chủ trả về HTTP {} khi tải bản cập nhật.", resp.status));
    }

    unsafe {
        let mut cl_buf = [0u16; 64];
        let mut cl_len = (cl_buf.len() * size_of::<u16>()) as u32;
        let total_bytes = if WinHttpQueryHeaders(
            resp.req.0,
            5, // WINHTTP_QUERY_CONTENT_LENGTH
            null(),
            cl_buf.as_mut_ptr() as *mut c_void,
            &mut cl_len,
            null_mut(),
        ) != 0
        {
            from_wide_fixed(&cl_buf).parse::<u64>().ok()
        } else {
            None
        };

        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| format!("Không tạo được thư mục tạm: {e}"))?;
            }
        }

        let part_path = dest.with_extension("part");
        let mut file = File::create(&part_path)
            .map_err(|e| format!("Không tạo được tệp tạm {}: {e}", part_path.display()))?;

        let mut downloaded: u64 = 0;
        let mut buf = vec![0u8; CHUNK_BYTES];
        on_progress(0, total_bytes);

        let stream_res: Result<(), String> = (|| {
            loop {
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(resp.req.0, &mut avail) == 0 {
                    return Err(format!("Mất kết nối khi tải xuống ({})", GetLastError()));
                }
                if avail == 0 {
                    break;
                }
                let mut remaining_avail = avail as usize;
                while remaining_avail > 0 {
                    let to_read = remaining_avail.min(CHUNK_BYTES) as u32;
                    let mut read_n: u32 = 0;
                    if WinHttpReadData(
                        resp.req.0,
                        buf.as_mut_ptr() as *mut c_void,
                        to_read,
                        &mut read_n,
                    ) == 0
                    {
                        return Err(format!("Lỗi đọc dữ liệu tải xuống ({})", GetLastError()));
                    }
                    if read_n == 0 {
                        break;
                    }
                    let n = read_n as usize;
                    file.write_all(&buf[..n])
                        .map_err(|e| format!("Lỗi ghi tệp tải xuống: {e}"))?;
                    downloaded += n as u64;
                    remaining_avail = remaining_avail.saturating_sub(n);
                    on_progress(downloaded, total_bytes);
                }
            }
            file.flush()
                .map_err(|e| format!("Lỗi lưu bộ đệm tệp tải xuống: {e}"))?;
            Ok(())
        })();

        drop(file);

        if let Err(err) = stream_res {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }

        if let Some(expected_len) = total_bytes {
            if downloaded != expected_len {
                let _ = fs::remove_file(&part_path);
                return Err(format!(
                    "Tải xuống bị thiếu dữ liệu ({downloaded}/{expected_len} bytes)."
                ));
            }
        }

        fs::rename(&part_path, dest).map_err(|e| {
            let _ = fs::remove_file(&part_path);
            format!("Không đổi tên được tệp cập nhật tạm: {e}")
        })?;

        Ok(downloaded)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::process::Stdio;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn sha256_matches_nist_vectors_and_streaming_file() {
        assert_eq!(
            sha256_bytes_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_bytes_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        // Multi-chunk (> 64 KB) streaming file check.
        let mut payload = vec![0x5Au8; 140_000];
        payload[0] = b'M';
        payload[1] = b'Z';
        let expected = sha256_bytes_hex(&payload);
        let tmp_file = std::env::temp_dir().join(format!("tp_audio_router_sha_test_{}.bin", std::process::id()));
        fs::write(&tmp_file, &payload).unwrap();
        let actual = sha256_file_hex(&tmp_file).unwrap();
        let _ = fs::remove_file(&tmp_file);
        assert_eq!(actual, expected);
    }

    #[test]
    fn semver_is_newer_version_matrix() {
        assert!(is_newer_version("1.0.0", "1.0.1"));
        assert!(is_newer_version("1.0.0", "1.1.0"));
        assert!(is_newer_version("1.0.0", "2.0.0"));
        assert!(!is_newer_version("1.0.0", "v1.0.0"));
        assert!(!is_newer_version("1.0.0", "V1.0.0"));
        assert!(!is_newer_version("1.0.0", "0.9.9"));
        assert!(!is_newer_version("1.0.0", "1.0.0-beta.1"));
        assert!(!is_newer_version("1.0.0", "1.0.0-rc.2"));
        assert!(is_newer_version("1.0.0-beta.1", "1.0.0"));
        assert!(is_newer_version("1.0.0-beta.1", "1.0.0-beta.2"));
        assert!(is_newer_version("1.0.0-beta.1", "1.0.0-rc.1"));
        assert!(!is_newer_version("1.0.0-rc.1", "1.0.0-beta.9"));
        assert!(is_newer_version("1.0.0", "1.0.1-rc.1"));
        assert!(is_newer_version("0.3.0", "1.0.0"));
        assert!(!is_newer_version("1.0.0", "1.0.0+build.5"));
        assert!(!is_newer_version("1.0.0", "not-a-version"));
        assert!(!is_newer_version("1.0.0", "1.0.0.1"));
        assert!(!is_newer_version("1.0.0", ""));
    }

    #[test]
    fn parses_latest_json_and_github_release_api_json() {
        let valid_sha = "a".repeat(64);
        let latest_json = format!(
            r#"{{"version":"1.2.3","tag":"v1.2.3","url":"https://github.com/namhbcf1/tp-audio-router/releases/download/v1.2.3/tp-audio-router.exe","sha256":"{}","size":17367040,"notes":"TP Audio Router v1.2.3"}}"#,
            valid_sha.to_uppercase()
        );
        let parsed = parse_latest_json(&latest_json).unwrap();
        assert_eq!(parsed.version, "1.2.3");
        assert_eq!(parsed.tag, "v1.2.3");
        assert!(parsed.download_url.ends_with("/v1.2.3/tp-audio-router.exe"));
        assert_eq!(parsed.sha256.as_deref(), Some(valid_sha.as_str()));
        assert_eq!(parsed.size_bytes, Some(17_367_040));
        assert_eq!(parsed.notes.as_deref(), Some("TP Audio Router v1.2.3"));

        let minimal_latest = r#"{"version":"v1.0.1","url":"https://github.com/namhbcf1/tp-audio-router/releases/download/v1.0.1/tp-audio-router.exe"}"#;
        let parsed_min = parse_latest_json(minimal_latest).unwrap();
        assert_eq!(parsed_min.version, "1.0.1");
        assert_eq!(parsed_min.tag, "v1.0.1");
        assert_eq!(parsed_min.sha256, None);
        assert_eq!(parsed_min.size_bytes, None);
        assert_eq!(parsed_min.notes, None);

        let gh_api_json = format!(
            r#"{{
                "tag_name": "v1.3.0",
                "draft": false,
                "prerelease": false,
                "body": "Fix mic gain",
                "assets": [
                    {{"name": "latest.json", "browser_download_url": "https://github.com/namhbcf1/tp-audio-router/releases/download/v1.3.0/latest.json", "size": 300}},
                    {{"name": "SHA256SUMS.txt", "browser_download_url": "https://github.com/namhbcf1/tp-audio-router/releases/download/v1.3.0/SHA256SUMS.txt", "size": 90}},
                    {{"name": "tp-audio-router.exe", "browser_download_url": "https://github.com/namhbcf1/tp-audio-router/releases/download/v1.3.0/tp-audio-router.exe", "size": 18000000, "digest": "sha256:{valid_sha}"}}
                ]
            }}"#
        );
        let gh_parsed = parse_github_release_api_json(&gh_api_json).unwrap();
        assert_eq!(gh_parsed.version, "1.3.0");
        assert_eq!(gh_parsed.tag, "v1.3.0");
        assert!(gh_parsed.download_url.ends_with("/v1.3.0/tp-audio-router.exe"));
        assert_eq!(gh_parsed.sha256.as_deref(), Some(valid_sha.as_str()));
        assert_eq!(gh_parsed.size_bytes, Some(18_000_000));
        assert_eq!(gh_parsed.notes.as_deref(), Some("Fix mic gain"));

        assert!(parse_latest_json(r#"{"version":"1.0.1","url":"http://example.com/tp-audio-router.exe"}"#).is_err());
        assert!(parse_latest_json(r#"{"version":"nope","url":"https://github.com/x/y/releases/download/v1/tp-audio-router.exe"}"#).is_err());
        assert!(parse_latest_json(r#"{"version":"1.0.1"}"#).is_err());
        assert!(parse_latest_json(r#"{"version":"1.0.1","url":"https://github.com/x/y/tp-audio-router.exe","sha256":"xyz"}"#).is_err());
        assert!(parse_github_release_api_json(r#"{"tag_name":"v1.0.1","assets":[]}"#).is_err());
        assert!(parse_github_release_api_json(r#"{"tag_name":"v1.0.1","draft":true,"assets":[{"name":"tp-audio-router.exe","browser_download_url":"https://github.com/namhbcf1/tp-audio-router/releases/download/v1.0.1/tp-audio-router.exe"}]}"#).is_err());
        assert!(parse_github_release_api_json(r#"{"tag_name":"v1.0.1","assets":[{"name":"latest.json","browser_download_url":"https://github.com/namhbcf1/tp-audio-router/releases/download/v1.0.1/latest.json"}]}"#).is_err());
    }

    #[test]
    fn select_release_prefers_complete_manifest_and_falls_back_when_needed() {
        let sha = "b".repeat(64);
        let manifest = ReleaseInfo {
            version: "1.2.0".to_owned(),
            tag: "v1.2.0".to_owned(),
            download_url: format!(
                "https://github.com/namhbcf1/tp-audio-router/releases/download/v1.2.0/{RELEASE_ASSET}"
            ),
            sha256: Some(sha.clone()),
            size_bytes: Some(1234),
            notes: Some("notes".to_owned()),
        };
        let api = ReleaseInfo {
            version: "1.2.0".to_owned(),
            tag: "v1.2.0".to_owned(),
            download_url: format!(
                "https://github.com/namhbcf1/tp-audio-router/releases/download/v1.2.0/{RELEASE_ASSET}"
            ),
            sha256: Some(sha.clone()),
            size_bytes: Some(1234),
            notes: None,
        };

        // Complete manifest: the API must not be called.
        let mut called = false;
        let picked = select_release(Ok(manifest.clone()), || {
            called = true;
            Err("should not be called".to_owned())
        })
        .unwrap();
        assert!(!called);
        assert_eq!(picked, manifest);

        // Manifest lacks sha256: API fills the missing fields, manifest stays authoritative.
        let mut incomplete = manifest.clone();
        incomplete.sha256 = None;
        let picked = select_release(Ok(incomplete.clone()), || Ok(api.clone())).unwrap();
        assert_eq!(picked.version, "1.2.0");
        assert_eq!(picked.download_url, incomplete.download_url);
        assert_eq!(picked.sha256.as_deref(), Some(sha.as_str()));
        assert_eq!(picked.size_bytes, Some(1234));

        // Manifest missing entirely: use the API result.
        let picked = select_release(Err("HTTP 404".to_owned()), || Ok(api.clone())).unwrap();
        assert_eq!(picked, api);

        // Manifest complete but API fallback fails: the manifest still works.
        let mut incomplete = manifest.clone();
        incomplete.size_bytes = None;
        let picked = select_release(Ok(incomplete), || Err("offline".to_owned())).unwrap();
        assert_eq!(picked.version, "1.2.0");

        // Both fail: offline with both reasons.
        let err = select_release(Err("HTTP 404".to_owned()), || Err("offline".to_owned())).unwrap_err();
        assert!(err.contains("HTTP 404") && err.contains("offline"));
    }

    #[test]
    fn base64_and_utf16le_encoding() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_powershell_utf16le("A"), "QQA=");
        assert_eq!(encode_powershell_utf16le("AB"), "QQBCAA==");
    }

    fn decode_base64(input: &str) -> Vec<u8> {
        const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = Vec::new();
        let mut acc: u32 = 0;
        let mut bits = 0u32;
        for b in input.bytes() {
            if b == b'=' {
                break;
            }
            let Some(v) = TABLE.iter().position(|&c| c == b) else {
                continue;
            };
            acc = (acc << 6) | v as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }

    fn decode_powershell_utf16le(encoded: &str) -> String {
        let bytes = decode_base64(encoded);
        assert_eq!(bytes.len() % 2, 0, "UTF-16LE payload must have an even length");
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn update_script_quotes_paths_with_spaces_vietnamese_and_quotes() {
        let pending = Path::new(r"C:\Users\Nguyễn Văn A\AppData\Local\TPAudioRouter\update\pending.exe");
        let target = Path::new(r"D:\Game's Folder\TP Audio Router\tp-audio-router.exe");
        let log = Path::new(r"C:\Users\Nguyễn Văn A\AppData\Local\TPAudioRouter\update\update.log");
        let sha = "AB".repeat(32);
        let script = build_apply_update_ps1(4242, pending, target, &sha, log, true).unwrap();

        assert!(script.contains("$pidToWait = 4242"));
        assert!(script.contains(r"$pending = 'C:\Users\Nguyễn Văn A\AppData\Local\TPAudioRouter\update\pending.exe'"));
        // Single quotes are doubled for PowerShell; spaces and Vietnamese stay literal.
        assert!(script.contains(r"$target = 'D:\Game''s Folder\TP Audio Router\tp-audio-router.exe'"));
        assert!(script.contains(r"$expectedSha = 'abababababababababababababababababababababababababababababababab'"));
        assert!(script.contains(r"$relaunch = $true"));
        assert!(!script.contains("__PID__"));
        assert!(!script.contains("__PENDING__"));
        assert!(!script.contains("__TARGET__"));
        assert!(!script.contains("__SHA__"));
        assert!(!script.contains("__LOG__"));
        assert!(!script.contains("__RELAUNCH__"));

        // `-EncodedCommand` payload round-trips to the exact script (no cmd/bat quoting layer).
        let encoded = encode_powershell_utf16le(&script);
        assert!(encoded.chars().all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c)));
        assert_eq!(decode_powershell_utf16le(&encoded), script);

        // relaunch toggle for tests
        let no_launch = build_apply_update_ps1(7, pending, target, &sha, log, false).unwrap();
        assert!(no_launch.contains("$relaunch = $false"));

        // Invalid input is rejected before anything is spawned.
        assert!(build_apply_update_ps1(0, pending, target, &sha, log, true).is_err());
        assert!(build_apply_update_ps1(1, pending, target, "not-a-sha", log, true).is_err());
        assert!(build_apply_update_ps1(1, pending, target, &"z".repeat(64), log, true).is_err());
        assert!(build_apply_update_ps1(1, Path::new(""), target, &sha, log, true).is_err());
        assert!(build_apply_update_ps1(1, pending, Path::new("bad\npath.exe"), &sha, log, true).is_err());
        assert!(build_apply_update_ps1(1, pending, target, &sha, Path::new("bad\rpath.log"), true).is_err());
    }

    #[test]
    fn loopback_download_verifies_mz_size_and_sha256_and_rejects_mismatch() {
        let mut pe_bytes = vec![0x90u8; 70_000];
        pe_bytes[0] = b'M';
        pe_bytes[1] = b'Z';
        let expected_sha = sha256_bytes_hex(&pe_bytes);
        let bad_body: &'static [u8] = b"NOT_AN_EXE_PAYLOAD";
        let bad_sha = sha256_bytes_hex(bad_body);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let payload_arc = Arc::new(pe_bytes);
        let srv_payload = Arc::clone(&payload_arc);

        let srv = thread::spawn(move || {
            // Requests: good, bad-sha, size-mismatch, bad-mz (4 connections).
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let req_txt = String::from_utf8_lossy(&req_buf);
                let body: &[u8] = if req_txt.contains("GET /not-exe") {
                    bad_body
                } else {
                    &srv_payload[..]
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });

        let root = std::env::temp_dir().join(format!("tp-router-dl-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dest = root.join("update").join("pending.exe");
        let part = dest.with_extension("part");
        let good_url = format!("http://127.0.0.1:{port}/tp-audio-router.exe");

        // 1. Valid multi-chunk (>64KB) MZ + uppercase SHA-256 download succeeds.
        let progress_calls = Arc::new(Mutex::new(Vec::<(u64, Option<u64>)>::new()));
        let pc_cb = Arc::clone(&progress_calls);
        let good_info = ReleaseInfo {
            version: "99.0.1-test".to_owned(),
            tag: "v99.0.1-test".to_owned(),
            download_url: good_url.clone(),
            sha256: Some(expected_sha.to_uppercase()),
            size_bytes: Some(payload_arc.len() as u64),
            notes: None,
        };
        let path = download_update_to(&good_info, &dest, 1, &move |dl, tot| {
            pc_cb.lock().unwrap().push((dl, tot));
        })
        .expect("Valid loopback download should pass size + MZ + SHA-256 verification");
        assert_eq!(path, dest);
        assert!(dest.exists());
        assert!(!part.exists());
        {
            let calls = progress_calls.lock().unwrap();
            assert!(!calls.is_empty());
            assert_eq!(
                calls.last().copied(),
                Some((payload_arc.len() as u64, Some(payload_arc.len() as u64)))
            );
        }
        assert_eq!(fs::read(&dest).unwrap(), *payload_arc);
        let _ = fs::remove_file(&dest);

        // 2. SHA-256 mismatch must fail and delete the downloaded file.
        let bad_sha_info = ReleaseInfo {
            sha256: Some("0".repeat(64)),
            ..good_info.clone()
        };
        let err = download_update_to(&bad_sha_info, &dest, 1, &|_, _| {})
            .expect_err("SHA-256 mismatch must be rejected");
        assert!(err.contains("SHA-256"), "unexpected error: {err}");
        assert!(!dest.exists());
        assert!(!part.exists());

        // 3. Declared size mismatch must fail even when SHA-256 matches.
        let bad_size_info = ReleaseInfo {
            size_bytes: Some(payload_arc.len() as u64 + 5),
            ..good_info.clone()
        };
        let err = download_update_to(&bad_size_info, &dest, 1, &|_, _| {})
            .expect_err("Size mismatch must be rejected");
        assert!(err.contains("Kích thước"), "unexpected error: {err}");
        assert!(!dest.exists());
        assert!(!part.exists());

        // 4. Non-MZ payload rejected even when its SHA-256 matches.
        let bad_mz_info = ReleaseInfo {
            version: "99.0.1-test".to_owned(),
            tag: "v99.0.1-test".to_owned(),
            download_url: format!("http://127.0.0.1:{port}/not-exe"),
            sha256: Some(bad_sha),
            size_bytes: Some(bad_body.len() as u64),
            notes: None,
        };
        let err = download_update_to(&bad_mz_info, &dest, 1, &|_, _| {})
            .expect_err("Missing MZ header must be rejected");
        assert!(err.contains("MZ"), "unexpected error: {err}");
        assert!(!dest.exists());
        assert!(!part.exists());

        // 5. Missing / malformed SHA-256 in metadata is refused before any network access.
        let no_sha_info = ReleaseInfo {
            sha256: None,
            ..good_info
        };
        let err = download_update_to(&no_sha_info, &dest, 1, &|_, _| {})
            .expect_err("Missing SHA-256 must be refused");
        assert!(err.contains("SHA-256"), "unexpected error: {err}");
        assert!(!dest.exists());

        let _ = srv.join();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_http_url_allows_https_and_loopback_http_only() {
        let (https, host, port, path) = parse_http_url(
            "https://github.com/namhbcf1/tp-audio-router/releases/download/v1.0.0/tp-audio-router.exe",
        )
        .unwrap();
        assert!(https);
        assert_eq!(host, "github.com");
        assert_eq!(port, 443);
        assert_eq!(path, "/namhbcf1/tp-audio-router/releases/download/v1.0.0/tp-audio-router.exe");

        let (https, host, port, path) = parse_http_url("http://127.0.0.1:8080/x.exe?y=1").unwrap();
        assert!(!https);
        assert_eq!(host, "127.0.0.1");
        assert_eq!(port, 8080);
        assert_eq!(path, "/x.exe?y=1");

        assert!(parse_http_url("http://github.com/x.exe").is_err());
        assert!(parse_http_url("ftp://github.com/x.exe").is_err());
        assert!(parse_http_url("https://user@github.com/x.exe").is_err());
        assert!(parse_http_url("https://github.com/bad path.exe").is_err());
    }

    #[test]
    fn spawn_hidden_powershell_actually_runs_and_stays_alive() {
        // Regression: with DETACHED_PROCESS, powershell.exe exited with code 0 immediately and
        // never ran the script (the app quit and the update was silently skipped). The helper
        // must execute (marker written) and still be alive while the spawning app is running,
        // because in production it waits for our PID to exit.
        let root = std::env::temp_dir().join(format!("tp helper spawn test {}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let marker = root.join("spawned.txt");
        let marker_ps = ps_quote_path(&marker).unwrap();
        let script = format!(
            "Set-Content -LiteralPath '{marker_ps}' -Value 'alive' -Encoding ASCII\r\nStart-Sleep -Milliseconds 2500\r\n"
        );
        let encoded = encode_powershell_utf16le(&script);
        let mut child = spawn_hidden_powershell(&encoded).expect("spawn windowless PowerShell");

        let deadline = Instant::now() + Duration::from_secs(8);
        let mut exited_early = None;
        while !marker.exists() && Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                exited_early = Some(status.code());
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(
            marker.exists(),
            "helper must actually run its script (exited early with: {exited_early:?})"
        );
        assert!(exited_early.is_none(), "helper must not exit before doing its work");
        assert!(
            child.try_wait().unwrap().is_none(),
            "helper should still be alive while the parent process runs"
        );

        let status = child.wait().expect("helper should finish after its sleep");
        assert!(status.success());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn helper_replaces_target_and_cleans_pending() {
        // End-to-end check of the real PowerShell helper (relaunch disabled so the fake
        // "binary" is never executed): wait for dead PID, replace target, verify SHA, clean up.
        let root = std::env::temp_dir().join(format!("tp updater test {} Cập nhật", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let target = root.join("tp-audio-router.exe");
        let pending = root.join("pending.exe");
        let log = root.join("update.log");
        let old_bytes = vec![0x41u8; 4096];
        let mut new_bytes = vec![0x5Au8; 70_000];
        new_bytes[0] = b'M';
        new_bytes[1] = b'Z';
        fs::write(&target, &old_bytes).unwrap();
        fs::write(&pending, &new_bytes).unwrap();
        let sha = sha256_bytes_hex(&new_bytes);

        // Obtain a PID that has just exited.
        let mut child = Command::new("cmd.exe")
            .args(["/C", "exit", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let dead_pid = child.id();
        let _ = child.wait();

        let script = build_apply_update_ps1(dead_pid, &pending, &target, &sha, &log, false).unwrap();
        let encoded = encode_powershell_utf16le(&script);
        let status = Command::new(powershell_path())
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-EncodedCommand",
                &encoded,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run PowerShell helper");
        assert!(status.success(), "helper exited with {status}");

        assert_eq!(fs::read(&target).unwrap(), new_bytes, "target must contain the new binary");
        assert!(!pending.exists(), "pending.exe must be removed after install");
        assert!(!root.join("pending.part").exists());
        // The rename fallback leaves `*.old` only if Windows/AV still holds it after the helper's
        // cleanup retries; that is harmless and best-effort cleanup is attempted again next run.
        let _ = fs::remove_file(root.join("tp-audio-router.exe.old"));
        let log_text = fs::read_to_string(&log).unwrap_or_default();
        assert!(log_text.contains("replaced"), "log should mention success: {log_text}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "cần mạng GitHub: kiểm tra release thật của namhbcf1/tp-audio-router"]
    fn live_check_github_release() {
        let outcome = check_github_update();
        println!("live check: {outcome:?}");
        assert!(!matches!(outcome, UpdateCheckOutcome::Offline(_)), "GitHub check failed: {outcome:?}");
    }
}

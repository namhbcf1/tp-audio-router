//! Báo lỗi cho TP Audio Router: chụp nhanh trạng thái chẩn đoán hiện tại và gửi lên
//! Cloudflare Worker (cùng endpoint `api/ingest` với LANStream) bằng WinHTTP, không thêm crate.
//!
//! - [`build_report_payload`] / [`build_report_body`]: hàm thuần dựng JSON đúng schema,
//!   cắt `message` ≤ 500 ký tự và giữ body luôn nhỏ hơn 256 KiB.
//! - [`winhttp_https_post_json`]: POST JSON đồng bộ qua WinHTTP (chỉ gọi từ luồng nền).
//! - [`submit_report`]: dựng body + POST + kiểm tra HTTP 2xx.
//!
//! Router không có token/bí mật nào, nên báo cáo chỉ gồm trạng thái lỗi, thông số mic và
//! tóm tắt cấu hình âm thanh cục bộ.

use crate::config::{RouterConfig, PROFILE_COUNT};
use crate::updater::parse_http_url;
use serde::Serialize;
use serde_json::{json, Value};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::time::{SystemTime, UNIX_EPOCH};

/// Endpoint ingest đã triển khai trên Cloudflare (không cần xác thực).
pub const CLOUD_INGEST_URL: &str = "https://lanstream-logs.bangachieu2.workers.dev/api/ingest";
/// `role` gửi kèm báo cáo để worker phân biệt ứng dụng.
pub const ROLE: &str = "tp-audio-router";
/// Phiên bản ứng dụng (từ `Cargo.toml`).
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const EVENT_SOURCE: &str = "router_app";
pub const EVENT_HOST_PROCESS: &str = "tp-audio-router.exe";
/// Giới hạn body của worker (256 KiB).
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// `message` của mỗi event tối đa 500 đơn vị UTF-16 (giống `String.length` phía JS/Worker).
pub const MAX_MESSAGE_UNITS: usize = 500;
/// Timeout mỗi pha (resolve/connect/send/receive) của WinHTTP.
pub const REPORT_TIMEOUT_MS: i32 = 8_000;
/// Nội dung event khi người dùng báo lỗi nhưng hiện không có lỗi nào.
pub const NO_ERROR_MESSAGE: &str = "Người dùng gửi báo cáo (không có lỗi hiện tại)";
/// Trần cho từng chuỗi trong `status` (lỗi/định danh thiết bị) để body luôn nhỏ gọn.
const MAX_STATUS_FIELD_UNITS: usize = 2_048;
/// Không đọc quá 64 KiB phản hồi của worker.
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

// ---------- Thông báo hiển thị trên UI ----------

/// Tin nhắn hiển thị ngay khi người dùng bấm nút (trong lúc luồng nền đang gửi).
pub const SENDING_MESSAGE: &str = "Đang gửi báo lỗi...";

/// Tin nhắn khi gửi thành công (HTTP 2xx).
pub fn success_message(http_status: u16) -> String {
    format!("Đã gửi báo lỗi lên Cloudflare (HTTP {http_status}).")
}

/// Tin nhắn khi gửi thất bại.
pub fn failure_message(reason: &str) -> String {
    format!("Gửi báo lỗi thất bại: {reason}")
}

// ---------- Dữ liệu đầu vào (chụp tại thời điểm bấm nút) ----------

/// Trạng thái mic đọc từ `MicEngine::status`.
#[derive(Debug, Clone, Default)]
pub struct MicSnapshot {
    pub running: bool,
    pub device_name: String,
    pub format_desc: String,
    pub error: Option<String>,
}

/// Mọi dữ liệu cần cho một báo cáo, do UI chụp lại tại thời điểm người dùng bấm "Báo lỗi".
#[derive(Debug, Clone)]
pub struct ReportInput {
    /// `mixer.is_some() && bind_error.is_none()` — đúng như đèn trạng thái ở header.
    pub running: bool,
    pub bind_error: Option<String>,
    /// `RouterMeters::error` (`snapshot.error`) như đang hiển thị trên UI.
    pub snapshot_error: Option<String>,
    pub mic: Option<MicSnapshot>,
    pub status_msg: String,
    pub bound_ports: [u16; 3],
    pub cfg: RouterConfig,
    pub os_version: String,
}

// ---------- Schema gửi lên worker ----------

/// Trạng thái tổng hợp suy ra từ các lỗi đang có.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StateSnapshot {
    pub has_error: bool,
    pub running: bool,
}

/// `snapshot.error` của bộ trộn.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ErrorSnapshot {
    pub error: Option<String>,
}

/// Trạng thái mic kèm thiết bị/định dạng đang dùng.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MicReport {
    pub running: bool,
    pub device_name: String,
    pub format_desc: String,
    pub error: Option<String>,
}

/// Tóm tắt cấu hình âm thanh (không có bí mật/token).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ConfigSummary {
    pub mic_device: String,
    pub port_base: u16,
    pub preset: u32,
    pub gate_level: u32,
    pub tone: u32,
    pub leveler: u32,
    pub mic_gain_db: f32,
    pub voice_only: bool,
    pub vad_threshold: f32,
    pub profile_gain: [f32; PROFILE_COUNT],
    pub profile_mic_gain: [f32; PROFILE_COUNT],
    pub mic_share: [bool; PROFILE_COUNT],
    pub lan_include: [bool; PROFILE_COUNT],
}

impl ConfigSummary {
    fn from_config(cfg: &RouterConfig, cap: usize) -> Self {
        Self {
            mic_device: truncate_utf16(&cfg.mic_device, cap),
            port_base: cfg.port_base,
            preset: cfg.preset,
            gate_level: cfg.gate_level,
            tone: cfg.tone,
            leveler: cfg.leveler,
            mic_gain_db: cfg.mic_gain_db,
            voice_only: cfg.voice_only,
            vad_threshold: cfg.vad_threshold,
            profile_gain: cfg.profile_gain,
            profile_mic_gain: cfg.profile_mic_gain,
            mic_share: cfg.mic_share,
            lan_include: cfg.lan_include,
        }
    }
}

/// Ảnh chụp trạng thái router gửi trong trường `status`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StatusSnapshot {
    pub state: StateSnapshot,
    pub bind_error: Option<String>,
    pub snapshot: ErrorSnapshot,
    pub mic: Option<MicReport>,
    pub status_msg: String,
    pub bound_ports: [u16; 3],
    pub config: ConfigSummary,
    pub os_version: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReportEvent {
    pub ts_ms: u64,
    pub level: String,
    pub source: String,
    pub host_process: String,
    pub event: String,
    pub message: String,
    pub details: Value,
}

/// Body JSON gửi tới `CLOUD_INGEST_URL`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReportPayload {
    pub host: String,
    pub role: String,
    pub app_version: String,
    pub captured_at_ms: u64,
    pub status: StatusSnapshot,
    pub events: Vec<ReportEvent>,
}

// ---------- Hàm thuần: host, thời gian, cắt chuỗi ----------

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Lấy tên máy từ giá trị biến `COMPUTERNAME`; rỗng/thiếu thì dùng "unknown-host".
pub fn host_from_env(computer_name: Option<&str>) -> String {
    match non_blank(computer_name) {
        Some(name) => truncate_utf16(name, 256),
        None => "unknown-host".to_owned(),
    }
}

/// Tên máy hiện tại (`COMPUTERNAME`), fallback "unknown-host".
pub fn host_name() -> String {
    let raw = std::env::var("COMPUTERNAME").ok();
    host_from_env(raw.as_deref())
}

/// Unix timestamp (mili giây).
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

/// Phiên bản Windows dạng `"Windows 10.0.26100"` (qua `ntdll!RtlGetVersion`, không cần crate).
pub fn os_version() -> String {
    #[repr(C)]
    struct OsVersionInfoW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform_id: u32,
        csd_version: [u16; 128],
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfoW) -> i32;
    }

    let mut info = OsVersionInfoW {
        size: size_of::<OsVersionInfoW>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform_id: 0,
        csd_version: [0u16; 128],
    };
    // SAFETY: `info` đúng kích thước `RTL_OSVERSIONINFOW` và còn sống trong suốt lời gọi.
    let status = unsafe { RtlGetVersion(&mut info) };
    if status == 0 && info.major > 0 {
        format!("Windows {}.{}.{}", info.major, info.minor, info.build)
    } else {
        std::env::var("OS").unwrap_or_else(|_| "Windows".to_owned())
    }
}

/// Cắt chuỗi còn tối đa `max_units` đơn vị UTF-16 (giống `String.length` của JS/Worker),
/// không cắt đôi cặp surrogate; chuỗi bị cắt sẽ có thêm dấu "…".
fn truncate_utf16(text: &str, max_units: usize) -> String {
    if text.encode_utf16().count() <= max_units {
        return text.to_owned();
    }
    if max_units == 0 {
        return String::new();
    }
    // Chừa 1 đơn vị cho dấu "…".
    let budget = max_units.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let units = ch.len_utf16();
        if used + units > budget {
            break;
        }
        out.push(ch);
        used += units;
    }
    out.push('…');
    out
}

/// Lỗi chính đang hiển thị, theo đúng thứ tự ưu tiên của header/footer:
/// `bind_error` → `snapshot.error` → lỗi mic. Trả về `(tên trường, nội dung)`.
// Chỉ dùng trong unit test của crate lib; binary gọi thẳng `build_report_body`.
#[allow(dead_code)]
pub fn primary_error(input: &ReportInput) -> Option<(&'static str, &str)> {
    if let Some(e) = non_blank(input.bind_error.as_deref()) {
        return Some(("bind_error", e));
    }
    if let Some(e) = non_blank(input.snapshot_error.as_deref()) {
        return Some(("snapshot.error", e));
    }
    input
        .mic
        .as_ref()
        .and_then(|m| non_blank(m.error.as_deref()))
        .map(|e| ("mic.error", e))
}

// ---------- Hàm thuần: dựng payload / body ----------

fn build_with_cap(input: &ReportInput, host: &str, now_ms: u64, cap: usize) -> ReportPayload {
    let bind = non_blank(input.bind_error.as_deref()).map(|s| truncate_utf16(s, cap));
    let receiver = non_blank(input.snapshot_error.as_deref()).map(|s| truncate_utf16(s, cap));
    let mic_error = input
        .mic
        .as_ref()
        .and_then(|m| non_blank(m.error.as_deref()))
        .map(|s| truncate_utf16(s, cap));
    let status_msg = truncate_utf16(input.status_msg.trim(), cap);

    let primary: Option<(&'static str, &str)> = if let Some(e) = bind.as_deref() {
        Some(("bind_error", e))
    } else if let Some(e) = receiver.as_deref() {
        Some(("snapshot.error", e))
    } else {
        mic_error.as_deref().map(|e| ("mic.error", e))
    };
    let has_error = primary.is_some();

    let mut error_fields: Vec<&'static str> = Vec::new();
    if bind.is_some() {
        error_fields.push("bind_error");
    }
    if receiver.is_some() {
        error_fields.push("snapshot.error");
    }
    if mic_error.is_some() {
        error_fields.push("mic.error");
    }

    let event = |level: &str, name: &str, message: &str, details: Value| ReportEvent {
        ts_ms: now_ms,
        level: level.to_owned(),
        source: EVENT_SOURCE.to_owned(),
        host_process: EVENT_HOST_PROCESS.to_owned(),
        event: name.to_owned(),
        message: truncate_utf16(message, MAX_MESSAGE_UNITS),
        details,
    };

    let mut events = Vec::with_capacity(5);
    match &primary {
        Some((field, message)) => {
            events.push(event(
                "ERROR",
                "ReportButton",
                message,
                json!({"primary_error_field": field, "error_fields": error_fields}),
            ));
        }
        None => {
            events.push(event(
                "INFO",
                "ReportButton",
                NO_ERROR_MESSAGE,
                json!({"primary_error_field": Value::Null, "error_fields": error_fields}),
            ));
        }
    }
    if let Some(e) = bind.as_deref() {
        events.push(event("ERROR", "BindError", e, json!({"field": "bind_error"})));
    }
    if let Some(e) = receiver.as_deref() {
        events.push(event("ERROR", "ReceiverError", e, json!({"field": "snapshot.error"})));
    }
    if let Some(e) = mic_error.as_deref() {
        events.push(event("ERROR", "MicError", e, json!({"field": "mic.error"})));
    }
    if !status_msg.is_empty() {
        events.push(event("WARN", "StatusMessage", &status_msg, json!({"field": "status_msg"})));
    }

    let mic = input.mic.as_ref().map(|m| MicReport {
        running: m.running,
        device_name: truncate_utf16(&m.device_name, cap),
        format_desc: truncate_utf16(&m.format_desc, cap),
        error: mic_error.clone(),
    });

    let status = StatusSnapshot {
        state: StateSnapshot {
            has_error,
            running: input.running,
        },
        bind_error: bind,
        snapshot: ErrorSnapshot { error: receiver },
        mic,
        status_msg,
        bound_ports: input.bound_ports,
        config: ConfigSummary::from_config(&input.cfg, cap),
        os_version: truncate_utf16(&input.os_version, cap),
    };

    ReportPayload {
        host: truncate_utf16(host, 256),
        role: ROLE.to_owned(),
        app_version: APP_VERSION.to_owned(),
        captured_at_ms: now_ms,
        status,
        events,
    }
}

/// Dựng payload báo cáo hoàn chỉnh (mọi chuỗi trạng thái đã được giới hạn độ dài,
/// `message` của event ≤ 500 đơn vị UTF-16).
// Chỉ dùng trong unit test của crate lib; binary gọi thẳng `build_report_body`.
#[allow(dead_code)]
pub fn build_report_payload(input: &ReportInput, host: &str, now_ms: u64) -> ReportPayload {
    build_with_cap(input, host, now_ms, MAX_STATUS_FIELD_UNITS)
}

/// Dựng body JSON và bảo đảm luôn nhỏ hơn 256 KiB. Nếu vì lý do nào đó vẫn quá lớn,
/// các chuỗi trạng thái được rút gọn dần trước khi bỏ cuộc.
pub fn build_report_body(input: &ReportInput, host: &str, now_ms: u64) -> Result<String, String> {
    for cap in [MAX_STATUS_FIELD_UNITS, 1_024, 256, 0] {
        let payload = build_with_cap(input, host, now_ms, cap);
        let body = serde_json::to_string(&payload)
            .map_err(|e| format!("Không tạo được JSON báo cáo: {e}"))?;
        if body.len() <= MAX_BODY_BYTES {
            return Ok(body);
        }
    }
    Err("Nội dung báo cáo vượt quá 256 KiB.".to_owned())
}

// ---------- Gửi báo cáo ----------

/// HTTP 2xx được coi là gửi thành công.
pub fn is_success_status(status: u16) -> bool {
    (200..300).contains(&status)
}

/// Dựng báo cáo từ trạng thái hiện tại rồi POST lên Cloudflare. Đồng bộ (chặn tối đa vài
/// giây) nên chỉ được gọi từ luồng nền, không gọi trên UI thread.
pub fn submit_report(input: &ReportInput) -> Result<u16, String> {
    let body = build_report_body(input, &host_name(), now_unix_ms())?;
    let (status, response) =
        winhttp_https_post_json(CLOUD_INGEST_URL, &body, REPORT_TIMEOUT_MS)?;
    if is_success_status(status) {
        Ok(status)
    } else {
        let snippet = truncate_utf16(response.trim(), 160);
        if snippet.is_empty() {
            Err(format!("HTTP {status}"))
        } else {
            Err(format!("HTTP {status}: {snippet}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal WinHTTP POST client (no external crates; HTTPS via Schannel, system proxy aware).
// Modeled on the GET client in `updater.rs`.
// ---------------------------------------------------------------------------

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(
        psz_agent_w: *const u16,
        dw_access_type: u32,
        psz_proxy_w: *const u16,
        psz_proxy_bypass_w: *const u16,
        dw_flags: u32,
    ) -> *mut c_void;
    fn WinHttpSetTimeouts(
        h_internet: *mut c_void,
        n_resolve_timeout: i32,
        n_connect_timeout: i32,
        n_send_timeout: i32,
        n_receive_timeout: i32,
    ) -> i32;
    fn WinHttpConnect(
        h_session: *mut c_void,
        psz_server_name: *const u16,
        n_server_port: u16,
        dw_reserved: u32,
    ) -> *mut c_void;
    fn WinHttpOpenRequest(
        h_connect: *mut c_void,
        pwsz_verb: *const u16,
        pwsz_object_name: *const u16,
        pwsz_version: *const u16,
        pwsz_referrer: *const u16,
        ppwsz_accept_types: *const *const u16,
        dw_flags: u32,
    ) -> *mut c_void;
    fn WinHttpSetOption(
        h_internet: *mut c_void,
        dw_option: u32,
        lp_buffer: *const c_void,
        dw_buffer_length: u32,
    ) -> i32;
    fn WinHttpSendRequest(
        h_request: *mut c_void,
        lpsz_headers: *const u16,
        dw_headers_length: u32,
        lp_optional: *const c_void,
        dw_optional_length: u32,
        dw_total_length: u32,
        dw_context: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(h_request: *mut c_void, lp_reserved: *mut c_void) -> i32;
    fn WinHttpQueryHeaders(
        h_request: *mut c_void,
        dw_info_level: u32,
        pwsz_name: *const u16,
        lp_buffer: *mut c_void,
        lpdw_buffer_length: *mut u32,
        lpdw_index: *mut u32,
    ) -> i32;
    fn WinHttpQueryDataAvailable(
        h_request: *mut c_void,
        lpdw_number_of_bytes_available: *mut u32,
    ) -> i32;
    fn WinHttpReadData(
        h_request: *mut c_void,
        lp_buffer: *mut c_void,
        dw_number_of_bytes_to_read: u32,
        lpdw_number_of_bytes_read: *mut u32,
    ) -> i32;
    fn WinHttpCloseHandle(h_internet: *mut c_void) -> i32;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle được WinHTTP cấp và chỉ đóng đúng một lần tại đây.
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// POST một body JSON (UTF-8) tới `url` và trả về `(HTTP status, response body)`.
///
/// - HTTPS bắt buộc (trừ loopback HTTP cho kiểm thử), theo đúng quy tắc của `parse_http_url`.
/// - `Content-Type: application/json; charset=utf-8`; độ dài body tính theo byte UTF-8.
/// - Timeout `timeout_ms` cho từng pha resolve/connect/send/receive.
/// - Tự đóng mọi handle khi trả về (kể cả khi lỗi).
pub fn winhttp_https_post_json(
    url: &str,
    body: &str,
    timeout_ms: i32,
) -> Result<(u16, String), String> {
    let (is_https, host, port, path) = parse_http_url(url)?;

    // SAFETY: mọi handle đều được bọc trong `WinHttpHandle` để đóng khi ra khỏi phạm vi;
    // con trỏ chuỗi UTF-16 và body chỉ được dùng trong lúc các biến tương ứng còn sống.
    unsafe {
        let agent = to_wide("TPAudioRouter-Report/1.0");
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

        let verb_w = to_wide("POST");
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

        let headers_w = to_wide(
            "Content-Type: application/json; charset=utf-8\r\nAccept: application/json\r\n",
        );
        let body_bytes = body.as_bytes();
        let body_ptr = if body_bytes.is_empty() {
            null()
        } else {
            body_bytes.as_ptr() as *const c_void
        };
        let body_len = body_bytes.len().min(u32::MAX as usize) as u32;
        let sent = WinHttpSendRequest(
            req.0,
            headers_w.as_ptr(),
            u32::MAX, // -1L: header kết thúc bằng NUL
            body_ptr,
            body_len,
            body_len,
            0,
        );
        if sent == 0 || WinHttpReceiveResponse(req.0, null_mut()) == 0 {
            return Err(format!(
                "Không gửi được dữ liệu lên máy chủ ({})",
                GetLastError()
            ));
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

        let mut body_out = Vec::new();
        while body_out.len() < MAX_RESPONSE_BYTES {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(req.0, &mut avail) == 0 {
                break;
            }
            if avail == 0 {
                break;
            }
            let remaining = MAX_RESPONSE_BYTES - body_out.len();
            let to_read = (avail as usize).min(remaining).min(16 * 1024) as u32;
            let mut chunk = vec![0u8; to_read as usize];
            let mut read_n: u32 = 0;
            if WinHttpReadData(
                req.0,
                chunk.as_mut_ptr() as *mut c_void,
                to_read,
                &mut read_n,
            ) == 0
                || read_n == 0
            {
                break;
            }
            body_out.extend_from_slice(&chunk[..read_n as usize]);
        }

        Ok((status as u16, String::from_utf8_lossy(&body_out).into_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input() -> ReportInput {
        ReportInput {
            running: true,
            bind_error: None,
            snapshot_error: None,
            mic: Some(MicSnapshot {
                running: true,
                device_name: "ME6S".to_owned(),
                format_desc: "48000 Hz · 1 kênh".to_owned(),
                error: None,
            }),
            status_msg: String::new(),
            bound_ports: [47611, 47612, 47613],
            cfg: RouterConfig::default(),
            os_version: "Windows 10.0.26100".to_owned(),
        }
    }

    fn utf16_len(s: &str) -> usize {
        s.encode_utf16().count()
    }

    #[test]
    fn host_uses_computer_name_or_fallback() {
        assert_eq!(host_from_env(Some("DESKTOP-ABC123")), "DESKTOP-ABC123");
        assert_eq!(host_from_env(Some("  DESKTOP-X  ")), "DESKTOP-X");
        assert_eq!(host_from_env(None), "unknown-host");
        assert_eq!(host_from_env(Some("")), "unknown-host");
        assert_eq!(host_from_env(Some("   ")), "unknown-host");
        // `host_name()` phải khớp với biến môi trường hiện tại (không sửa env trong test).
        let raw = std::env::var("COMPUTERNAME").ok();
        assert_eq!(host_name(), host_from_env(raw.as_deref()));
    }

    #[test]
    fn no_errors_reports_info_event_with_status_snapshot() {
        let input = base_input();
        let payload = build_report_payload(&input, "TEST-HOST", 1_700_000_000_123);

        assert_eq!(payload.host, "TEST-HOST");
        assert_eq!(payload.role, "tp-audio-router");
        assert_eq!(payload.app_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(payload.captured_at_ms, 1_700_000_000_123);
        assert!(!payload.status.state.has_error);
        assert!(payload.status.state.running);
        assert_eq!(payload.status.bind_error, None);
        assert_eq!(payload.status.snapshot.error, None);
        assert_eq!(payload.status.status_msg, "");

        let mic = payload.status.mic.as_ref().expect("mic snapshot");
        assert!(mic.running);
        assert_eq!(mic.device_name, "ME6S");
        assert_eq!(mic.format_desc, "48000 Hz · 1 kênh");
        assert_eq!(mic.error, None);

        assert_eq!(payload.events.len(), 1, "không có lỗi thì chỉ có event ReportButton");
        let ev = &payload.events[0];
        assert_eq!(ev.ts_ms, 1_700_000_000_123);
        assert_eq!(ev.level, "INFO");
        assert_eq!(ev.source, "router_app");
        assert_eq!(ev.host_process, "tp-audio-router.exe");
        assert_eq!(ev.event, "ReportButton");
        assert_eq!(ev.message, "Người dùng gửi báo cáo (không có lỗi hiện tại)");
        assert_eq!(ev.details["primary_error_field"], Value::Null);
    }

    #[test]
    fn config_summary_contains_all_requested_fields() {
        let mut input = base_input();
        input.cfg.mic_device = "USB Mic".to_owned();
        input.cfg.port_base = 48000;
        input.cfg.preset = 2;
        input.cfg.gate_level = 3;
        input.cfg.tone = 1;
        input.cfg.leveler = 2;
        input.cfg.mic_gain_db = 7.5;
        input.cfg.voice_only = false;
        input.cfg.vad_threshold = 0.42;
        input.cfg.profile_gain = [0.5, 1.0, 1.5];
        input.cfg.mic_share = [true, false, true];
        input.cfg.lan_include = [false, true, false];

        let cfg = build_report_payload(&input, "h", 1).status.config;
        assert_eq!(cfg.mic_device, "USB Mic");
        assert_eq!(cfg.port_base, 48000);
        assert_eq!(cfg.preset, 2);
        assert_eq!(cfg.gate_level, 3);
        assert_eq!(cfg.tone, 1);
        assert_eq!(cfg.leveler, 2);
        assert_eq!(cfg.mic_gain_db, 7.5);
        assert!(!cfg.voice_only);
        assert_eq!(cfg.vad_threshold, 0.42);
        assert_eq!(cfg.profile_gain, [0.5, 1.0, 1.5]);
        assert_eq!(cfg.mic_share, [true, false, true]);
        assert_eq!(cfg.lan_include, [false, true, false]);
    }

    #[test]
    fn primary_error_prefers_bind_then_snapshot_then_mic() {
        let mut input = base_input();
        input.bind_error = Some("LAN P1: port in use".to_owned());
        input.snapshot_error = Some("mixer stopped".to_owned());
        input.mic.as_mut().unwrap().error = Some("mic chưa cắm".to_owned());
        assert_eq!(
            primary_error(&input),
            Some(("bind_error", "LAN P1: port in use"))
        );

        input.bind_error = None;
        input.bind_error = Some("   ".to_owned());
        assert_eq!(primary_error(&input), Some(("snapshot.error", "mixer stopped")));

        input.snapshot_error = None;
        assert_eq!(primary_error(&input), Some(("mic.error", "mic chưa cắm")));

        input.mic.as_mut().unwrap().error = None;
        assert_eq!(primary_error(&input), None);
    }

    #[test]
    fn error_fields_become_descriptive_events() {
        let mut input = base_input();
        input.bind_error = Some("LAN P2: chỉ báo port đã bị chiếm".to_owned());
        input.snapshot_error = Some("Bộ trộn dừng bất ngờ".to_owned());
        input.mic.as_mut().unwrap().error = Some("Không mở được mic ME6S".to_owned());
        input.status_msg = "LAN P1: thiếu slot chia sẻ\n".to_owned();
        input.running = false;

        let payload = build_report_payload(&input, "TEST-HOST", 42);
        assert!(payload.status.state.has_error);
        assert!(!payload.status.state.running);
        assert_eq!(
            payload.status.bind_error.as_deref(),
            Some("LAN P2: chỉ báo port đã bị chiếm")
        );
        assert_eq!(
            payload.status.snapshot.error.as_deref(),
            Some("Bộ trộn dừng bất ngờ")
        );
        assert_eq!(
            payload.status.mic.as_ref().unwrap().error.as_deref(),
            Some("Không mở được mic ME6S")
        );
        assert_eq!(payload.status.status_msg, "LAN P1: thiếu slot chia sẻ");

        let summary: Vec<(&str, &str)> = payload
            .events
            .iter()
            .map(|e| (e.event.as_str(), e.level.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("ReportButton", "ERROR"),
                ("BindError", "ERROR"),
                ("ReceiverError", "ERROR"),
                ("MicError", "ERROR"),
                ("StatusMessage", "WARN"),
            ]
        );
        let messages: Vec<&str> = payload.events.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(messages[0], "LAN P2: chỉ báo port đã bị chiếm");
        assert_eq!(messages[1], "LAN P2: chỉ báo port đã bị chiếm");
        assert_eq!(messages[2], "Bộ trộn dừng bất ngờ");
        assert_eq!(messages[3], "Không mở được mic ME6S");
        assert_eq!(messages[4], "LAN P1: thiếu slot chia sẻ");
        assert!(payload.events.iter().all(|e| e.ts_ms == 42));
        assert!(payload
            .events
            .iter()
            .all(|e| e.source == "router_app" && e.host_process == "tp-audio-router.exe"));
        assert_eq!(payload.events[0].details["primary_error_field"], "bind_error");
        assert_eq!(payload.events[0].details["error_fields"], json!(["bind_error", "snapshot.error", "mic.error"]));
        assert_eq!(payload.events[1].details["field"], "bind_error");
        assert_eq!(payload.events[2].details["field"], "snapshot.error");
        assert_eq!(payload.events[3].details["field"], "mic.error");
        assert_eq!(payload.events[4].details["field"], "status_msg");
    }

    #[test]
    fn mic_only_and_snapshot_only_errors_pick_the_right_primary() {
        let mut input = base_input();
        input.mic.as_mut().unwrap().error = Some("Thiết bị mic bị ngắt".to_owned());
        input.mic.as_mut().unwrap().running = false;
        input.status_msg = "Đã khởi động lại".to_owned();
        let payload = build_report_payload(&input, "h", 7);
        assert_eq!(payload.events[0].level, "ERROR");
        assert_eq!(payload.events[0].message, "Thiết bị mic bị ngắt");
        let names: Vec<&str> = payload.events.iter().map(|e| e.event.as_str()).collect();
        assert_eq!(names, vec!["ReportButton", "MicError", "StatusMessage"]);
        assert!(payload.status.state.has_error);
        assert!(!payload.status.mic.as_ref().unwrap().running);

        let mut input = base_input();
        input.snapshot_error = Some("Lỗi bộ trộn".to_owned());
        let payload = build_report_payload(&input, "h", 7);
        assert_eq!(payload.events[0].message, "Lỗi bộ trộn");
        let names: Vec<&str> = payload.events.iter().map(|e| e.event.as_str()).collect();
        assert_eq!(names, vec!["ReportButton", "ReceiverError"]);
    }

    #[test]
    fn blank_strings_are_not_reported_as_errors() {
        let mut input = base_input();
        input.bind_error = Some("   ".to_owned());
        input.snapshot_error = Some(String::new());
        input.mic.as_mut().unwrap().error = Some("\n".to_owned());
        input.status_msg = "  \t ".to_owned();

        let payload = build_report_payload(&input, "h", 9);
        assert!(!payload.status.state.has_error);
        assert_eq!(payload.status.bind_error, None);
        assert_eq!(payload.status.snapshot.error, None);
        assert_eq!(payload.status.mic.as_ref().unwrap().error, None);
        assert_eq!(payload.status.status_msg, "");
        assert_eq!(payload.events.len(), 1);
        assert_eq!(payload.events[0].level, "INFO");
        assert_eq!(payload.events[0].message, NO_ERROR_MESSAGE);
    }

    #[test]
    fn body_json_matches_worker_schema() {
        let mut input = base_input();
        input.bind_error = Some("port 47611 đang bị chiếm".to_owned());
        let body = build_report_body(&input, "PC-TEST", 1_700_000_000_000).unwrap();
        let v: Value = serde_json::from_str(&body).expect("body phải là JSON hợp lệ");

        let top: Vec<&str> = v.as_object().unwrap().keys().map(|k| k.as_str()).collect();
        for key in ["host", "role", "app_version", "captured_at_ms", "status", "events"] {
            assert!(top.contains(&key), "thiếu khóa top-level {key}: {top:?}");
        }
        assert_eq!(v["host"], "PC-TEST");
        assert_eq!(v["role"], "tp-audio-router");
        assert_eq!(v["app_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(v["captured_at_ms"], 1_700_000_000_000u64);
        assert!(v["status"].is_object());
        assert!(v["events"].is_array());

        let st = &v["status"];
        assert_eq!(st["state"]["has_error"], true);
        assert_eq!(st["state"]["running"], true);
        assert_eq!(st["bind_error"], "port 47611 đang bị chiếm");
        assert!(st["snapshot"].is_object());
        assert!(st["snapshot"]["error"].is_null());
        assert_eq!(st["mic"]["running"], true);
        assert_eq!(st["mic"]["device_name"], "ME6S");
        assert_eq!(st["mic"]["format_desc"], "48000 Hz · 1 kênh");
        assert_eq!(st["status_msg"], "");
        assert_eq!(st["config"]["port_base"], RouterConfig::default().port_base);
        assert_eq!(st["config"]["profile_gain"].as_array().unwrap().len(), 3);
        assert_eq!(st["os_version"], "Windows 10.0.26100");

        for ev in v["events"].as_array().unwrap() {
            assert!(ev["ts_ms"].is_u64());
            let level = ev["level"].as_str().unwrap();
            assert!(["ERROR", "WARN", "INFO", "CRITICAL"].contains(&level));
            assert_eq!(ev["source"], "router_app");
            assert_eq!(ev["host_process"], "tp-audio-router.exe");
            assert!(ev["event"].is_string());
            let msg = ev["message"].as_str().unwrap();
            assert!(utf16_len(msg) <= 500);
            assert!(ev["details"].is_object());
        }
        // Không có trường bí mật nào bị gửi kèm.
        for secret in ["token", "password", "secret", "authorization"] {
            assert!(!body.to_ascii_lowercase().contains(secret), "body chứa '{secret}'");
        }
    }

    #[test]
    fn long_messages_are_truncated_to_500_utf16_units() {
        let long_ascii = "A".repeat(2_000);
        let long_emoji = "😀".repeat(600); // mỗi emoji = 2 đơn vị UTF-16
        let mut input = base_input();
        input.bind_error = Some(long_ascii.clone());
        input.snapshot_error = Some(long_emoji.clone());
        input.mic.as_mut().unwrap().error = Some("ộ".repeat(3_000)); // ký tự 3 byte UTF-8
        input.status_msg = "é".repeat(9_000);
        input.mic.as_mut().unwrap().device_name = "D".repeat(9_000);

        let payload = build_report_payload(&input, "h", 1);
        for ev in &payload.events {
            assert!(utf16_len(&ev.message) <= 500, "event {} quá dài", ev.event);
            assert!(ev.message.ends_with('…'));
        }
        assert_eq!(utf16_len(&payload.events[0].message), 500);
        // Không cắt đôi cặp surrogate: chuỗi emoji sau khi cắt vẫn là UTF-16 hợp lệ.
        let receiver_ev = payload.events.iter().find(|e| e.event == "ReceiverError").unwrap();
        assert_eq!(receiver_ev.message, format!("{}…", "😀".repeat(249)));
        assert_eq!(utf16_len(&receiver_ev.message), 499); // 249 emoji (498) + "…" (1)
        // Các chuỗi trạng thái cũng được giới hạn.
        assert!(utf16_len(payload.status.bind_error.as_deref().unwrap()) <= MAX_STATUS_FIELD_UNITS);
        assert!(utf16_len(&payload.status.status_msg) <= MAX_STATUS_FIELD_UNITS);
        assert!(utf16_len(&payload.status.mic.as_ref().unwrap().device_name) <= MAX_STATUS_FIELD_UNITS);
        assert!(utf16_len(payload.status.snapshot.error.as_deref().unwrap()) <= MAX_STATUS_FIELD_UNITS);
    }

    #[test]
    fn truncate_utf16_keeps_valid_pairs_and_never_exceeds_budget() {
        assert_eq!(truncate_utf16("abc", 5), "abc");
        assert_eq!(truncate_utf16("abc", 3), "abc");
        assert_eq!(truncate_utf16("abcdef", 0), "");
        assert_eq!(truncate_utf16("abcdef", 1), "…");
        assert_eq!(truncate_utf16("abcdef", 4), "abc…");
        // "a😀b" = 4 đơn vị UTF-16; ngân sách 2→"a…", 3→"a…", 4→giữ nguyên.
        assert_eq!(truncate_utf16("a😀b", 2), "a…");
        assert_eq!(truncate_utf16("a😀b", 3), "a…");
        assert_eq!(truncate_utf16("a😀b", 4), "a😀b");
        assert_eq!(utf16_len(&truncate_utf16("a😀b", 2)), 2);
        for max in 0..12usize {
            let out = truncate_utf16("a😀bệ🙂xyz", max);
            assert!(utf16_len(&out) <= max);
        }
    }

    #[test]
    fn body_stays_comfortably_under_256_kib_with_huge_inputs() {
        let huge = "Lỗi rất dài 😀 ".repeat(80_000); // > 1 MB
        let mut input = base_input();
        input.bind_error = Some(huge.clone());
        input.snapshot_error = Some(huge.clone());
        input.mic.as_mut().unwrap().error = Some(huge.clone());
        input.mic.as_mut().unwrap().device_name = huge.clone();
        input.mic.as_mut().unwrap().format_desc = huge.clone();
        input.status_msg = huge.clone();
        input.cfg.mic_device = huge.clone();
        input.os_version = huge.clone();
        input.status_msg = huge;

        let body = build_report_body(&input, &"H".repeat(10_000), 1_700_000_000_000).unwrap();
        assert!(
            body.len() <= MAX_BODY_BYTES,
            "body {} byte vượt quá 256 KiB",
            body.len()
        );
        assert!(
            body.len() < 96 * 1024,
            "body {} byte chưa 'thoải mái' dưới 256 KiB",
            body.len()
        );
        let v: Value = serde_json::from_str(&body).expect("body lớn vẫn phải là JSON hợp lệ");
        let events = v["events"].as_array().unwrap();
        assert_eq!(events.len(), 5);
        for ev in events {
            assert!(utf16_len(ev["message"].as_str().unwrap()) <= 500);
        }
        assert!(v["host"].as_str().unwrap().encode_utf16().count() <= 256);
    }

    #[test]
    fn success_is_http_2xx_only() {
        assert!(is_success_status(200));
        assert!(is_success_status(201));
        assert!(is_success_status(204));
        assert!(is_success_status(299));
        assert!(!is_success_status(0));
        assert!(!is_success_status(199));
        assert!(!is_success_status(300));
        assert!(!is_success_status(400));
        assert!(!is_success_status(429));
        assert!(!is_success_status(500));
    }

    #[test]
    fn feedback_messages_are_vietnamese_with_code_or_reason() {
        assert_eq!(SENDING_MESSAGE, "Đang gửi báo lỗi...");
        assert_eq!(
            success_message(200),
            "Đã gửi báo lỗi lên Cloudflare (HTTP 200)."
        );
        assert_eq!(success_message(204), "Đã gửi báo lỗi lên Cloudflare (HTTP 204).");
        assert_eq!(
            failure_message("Không gửi được dữ liệu lên máy chủ (12029)"),
            "Gửi báo lỗi thất bại: Không gửi được dữ liệu lên máy chủ (12029)"
        );
    }

    #[test]
    fn winhttp_post_rejects_invalid_urls_without_network() {
        let err = winhttp_https_post_json("ftp://example.com/api/ingest", "{}", 200).unwrap_err();
        assert!(!err.is_empty());
        let err = winhttp_https_post_json("https://user@example.com/api/ingest", "{}", 200).unwrap_err();
        assert!(!err.is_empty());
        let err = winhttp_https_post_json("http://example.com/api/ingest", "{}", 200).unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(ROLE, "tp-audio-router");
        assert!(CLOUD_INGEST_URL.starts_with("https://"));
    }

    /// Kiểm tra thật với Cloudflare Worker (cần mạng). Chỉ chạy thủ công:
    /// `cargo test --lib live_post_report -- --ignored --nocapture`
    #[test]
    #[ignore = "cần mạng: gửi báo cáo thật lên Cloudflare Worker"]
    fn live_post_report_to_cloudflare() {
        let input = base_input();
        let body = build_report_body(&input, &host_name(), now_unix_ms()).unwrap();
        println!("POST {CLOUD_INGEST_URL} ({} byte)", body.len());
        let (status, response) =
            winhttp_https_post_json(CLOUD_INGEST_URL, &body, REPORT_TIMEOUT_MS)
                .expect("POST tới Cloudflare Worker thất bại");
        println!("HTTP {status}: {response}");
        assert!(is_success_status(status), "worker trả về HTTP {status}: {response}");
        let v: Value = serde_json::from_str(&response).expect("worker phải trả JSON");
        assert_eq!(v["ok"], true, "worker không xác nhận ok: {response}");
    }
}

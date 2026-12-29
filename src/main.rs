//! TP Audio Router — giao diện GPUI Kit (gpui-kit 1.1.0).
//!
//! Engine giữ nguyên: mic CPAL + voice chain + trộn PCM cho 3 phiên tiktokTP.
//! Giao diện chỉ hiển thị những gì cần dùng: Mic, Giọng nói, 3 phiên.

#![allow(non_snake_case)]
mod config;
mod dsp;
mod error_report;
mod mic;
mod mixer;
mod native;
mod shm;
mod updater;

use config::{RouterConfig, SharedDsp};
use dsp::{MicPreset, NoiseGate, VoiceLeveler, VoiceTone};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::component::scroll::ScrollableElement;
use mic::{list_input_devices, MicEngine};
use mixer::MixerHandle;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

// ---------- Bảng màu tối, tương phản cao ----------
fn c_bg() -> Rgba { rgb(0x0b0e13) }
fn c_panel() -> Rgba { rgb(0x121821) }
fn c_panel2() -> Rgba { rgb(0x1a2230) }
fn c_panel3() -> Rgba { rgb(0x232e40) }
fn c_border() -> Rgba { rgb(0x243043) }
fn c_fg() -> Rgba { rgb(0xf1f5fb) }
fn c_dim() -> Rgba { rgb(0x8c9ab0) }
fn c_accent() -> Rgba { rgb(0x4d9fff) }
fn c_accent_soft() -> Rgba { rgb(0x173154) }
fn c_ok() -> Rgba { rgb(0x45d483) }
fn c_warn() -> Rgba { rgb(0xf3c35b) }
fn c_bad() -> Rgba { rgb(0xf27373) }

fn short(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn meter_color(db: f32) -> Rgba {
    if db > -6.0 {
        c_bad()
    } else if db > -18.0 {
        c_warn()
    } else {
        c_ok()
    }
}

fn db_frac(db: f32) -> f32 {
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

fn dot(color: Rgba) -> Div {
    div().w(px(8.0)).h(px(8.0)).rounded_full().bg(color)
}

fn meter_bar(frac: f32, width: f32, color: Rgba) -> Div {
    let filled = (width * frac.clamp(0.0, 1.0)).max(0.0);
    div()
        .w(px(width))
        .h(px(6.0))
        .bg(c_panel3())
        .rounded_full()
        .overflow_hidden()
        .child(div().h_full().w(px(filled)).bg(color).rounded_full())
}

fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .bg(c_panel())
        .rounded_lg()
        .border_1()
        .border_color(c_border())
        .p_4()
}

fn section_label(title: &'static str) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(c_dim())
        .child(title)
}

/// Trạng thái cập nhật hiển thị ở footer.
#[derive(Clone)]
enum UpdateUi {
    Idle,
    Checking { manual: bool },
    UpToDate,
    Available(updater::ReleaseInfo),
    Downloading { downloaded: u64, total: Option<u64> },
    Verifying,
    Installing,
    Error { message: String },
}

/// Tin nhắn từ luồng nền (kiểm tra / tải / cài) gửi về UI qua channel.
enum UpdateMsg {
    Checked { manual: bool, outcome: updater::UpdateCheckOutcome },
    Progress { downloaded: u64, total: Option<u64> },
    Verifying,
    Installing,
    Failed(String),
}

/// Trạng thái nút "Báo lỗi" hiển thị ở footer.
#[derive(Clone, Debug, PartialEq)]
enum ReportUi {
    Idle,
    Sending,
    Sent { http_status: u16 },
    Failed { message: String },
}

/// Tin nhắn từ luồng nền gửi báo lỗi về UI.
enum ReportMsg {
    Done(Result<u16, String>),
}

/// Thời gian giữ dòng kết quả gửi báo lỗi ở footer trước khi trả về trạng thái thường.
const REPORT_RESULT_VISIBLE: Duration = Duration::from_secs(20);

struct RouterView {
    cfg: RouterConfig,
    shared_dsp: Arc<SharedDsp>,
    inputs: Vec<String>,
    mic: Option<MicEngine>,
    mixer: Option<MixerHandle>,
    meters: Option<Arc<mixer::SharedMeters>>,
    bound_ports: [u16; 3],
    bind_error: Option<String>,
    status_msg: String,
    cfg_dirty: bool,
    snapshot: mixer::RouterMeters,
    active_mic_name: String,
    update_tx: mpsc::Sender<UpdateMsg>,
    update_rx: mpsc::Receiver<UpdateMsg>,
    update_ui: UpdateUi,
    update_notice_until: Option<Instant>,
    update_install_exit: Option<Instant>,
    report_tx: mpsc::Sender<ReportMsg>,
    report_rx: mpsc::Receiver<ReportMsg>,
    report_ui: ReportUi,
    report_result_until: Option<Instant>,
}

impl RouterView {
    fn new(cfg: RouterConfig, cx: &mut Context<Self>) -> Self {
        let inputs = list_input_devices();
        let shared_dsp = Arc::new(SharedDsp::from_config(&cfg));
        let (update_tx, update_rx) = mpsc::channel();
        let (report_tx, report_rx) = mpsc::channel();
        let mut this = Self {
            cfg,
            shared_dsp,
            inputs,
            mic: None,
            mixer: None,
            meters: None,
            bound_ports: [0; 3],
            bind_error: None,
            status_msg: String::new(),
            cfg_dirty: false,
            snapshot: Default::default(),
            active_mic_name: String::new(),
            update_tx,
            update_rx,
            update_ui: UpdateUi::Idle,
            update_notice_until: None,
            update_install_exit: None,
            report_tx,
            report_rx,
            report_ui: ReportUi::Idle,
            report_result_until: None,
        };
        this.start_engine();

        // Kiểm tra bản mới trên GitHub ở nền, không chặn cửa sổ/engine khởi động.
        this.request_update_check(false, cx);

        // Cập nhật đồng hồ đo ~10 lần/giây, không cần người dùng tương tác.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            let alive = this.update(cx, |this, cx| {
                this.refresh();
                cx.notify();
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();

        this
    }

    fn start_engine(&mut self) {
        self.stop_engine();
        self.bind_error = None;
        self.status_msg.clear();
        self.shared_dsp.apply_config(&self.cfg);
        self.mic = Some(MicEngine::start(self.cfg.mic_device.clone()));
        let mic_ring = self.mic.as_ref().unwrap().ring.clone();
        let mut slots: [Option<shm::LanAudioSlot>; 3] = [None, None, None];
        for i in 0..3 {
            match shm::LanAudioSlot::open((i + 1) as u8) {
                Ok(s) => slots[i] = Some(s),
                Err(e) => self.status_msg.push_str(&format!("LAN P{}: {e}\n", i + 1)),
            }
        }
        let mixer = MixerHandle::start(&self.cfg, Arc::clone(&self.shared_dsp), mic_ring, slots);
        if let Ok(ports) = mixer.bound_ports.lock() {
            self.bound_ports = *ports;
        }
        if let Ok(err) = mixer.bind_error.lock() {
            self.bind_error = err.clone();
        }
        self.meters = Some(Arc::clone(&mixer.meters));
        self.mixer = Some(mixer);
    }

    fn stop_engine(&mut self) {
        if let Some(mut m) = self.mixer.take() {
            m.stop();
        }
        if let Some(mut m) = self.mic.take() {
            m.stop();
        }
        self.meters = None;
    }

    fn refresh(&mut self) {
        if let Some(Ok(st)) = self.mic.as_ref().map(|m| m.status.lock()) {
            if !st.available.is_empty() {
                self.inputs = st.available.clone();
            }
            self.active_mic_name = st.device_name.clone();
        }
        if let Some(mixer) = self.mixer.as_ref() {
            if let Ok(ports)=mixer.bound_ports.lock(){ self.bound_ports=*ports; }
            if let Ok(err)=mixer.bind_error.lock(){ self.bind_error=err.clone(); }
        }
        if let Some(m) = self.meters.as_ref() {
            self.snapshot = m.snapshot();
        }
        if let Some(m) = self.mic.as_ref() {
            let st = m.status.lock().ok();
            if let Some(st) = st {
                self.snapshot.error = st.error.clone();
            }
        }
        self.poll_update();
        self.poll_report();
    }

    fn apply_dsp(&mut self) {
        self.shared_dsp.apply_config(&self.cfg);
        self.cfg_dirty = true;
    }

    fn select_mic(&mut self, name: String) {
        self.cfg.mic_device = name;
        self.cfg.save();
        self.cfg_dirty = false;
        self.start_engine();
        self.status_msg = "Đã đổi mic".to_owned();
    }

    fn save_cfg(&mut self) {
        self.cfg.save();
        self.cfg_dirty = false;
        self.status_msg = "Đã lưu cấu hình".to_owned();
    }

    // ---------- Cập nhật (auto-update qua GitHub Releases) ----------
    fn request_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if matches!(
            self.update_ui,
            UpdateUi::Checking { .. }
                | UpdateUi::Downloading { .. }
                | UpdateUi::Verifying
                | UpdateUi::Installing
        ) {
            return;
        }
        self.update_ui = UpdateUi::Checking { manual };
        self.update_notice_until = None;
        let tx = self.update_tx.clone();
        std::thread::spawn(move || {
            if !manual {
                // Nhường thời gian cho cửa sổ và engine khởi động xong.
                std::thread::sleep(Duration::from_millis(1500));
            }
            let outcome = updater::check_github_update();
            let _ = tx.send(UpdateMsg::Checked { manual, outcome });
        });
        cx.notify();
    }

    fn start_update_download(&mut self, info: updater::ReleaseInfo, cx: &mut Context<Self>) {
        if !matches!(self.update_ui, UpdateUi::Available(_)) {
            return;
        }
        self.update_ui = UpdateUi::Downloading {
            downloaded: 0,
            total: info.size_bytes,
        };
        self.update_notice_until = None;
        let tx = self.update_tx.clone();
        std::thread::spawn(move || {
            // Chỉ gửi tiến độ khi phần trăm đổi hoặc tối đa 4 lần/giây để UI không bị dội.
            let last_pct = std::cell::Cell::new(-2i32);
            let last_emit = std::cell::Cell::new(Instant::now() - Duration::from_secs(1));
            let tx_progress = tx.clone();
            let res = updater::download_update(&info, &|downloaded, total| {
                let pct = total
                    .filter(|t| *t > 0)
                    .map(|t| ((downloaded.saturating_mul(100) / t) as i32).min(100))
                    .unwrap_or(-1);
                let now = Instant::now();
                if pct != last_pct.get()
                    || now.duration_since(last_emit.get()) >= Duration::from_millis(250)
                    || pct == 100
                {
                    last_pct.set(pct);
                    last_emit.set(now);
                    let _ = tx_progress.send(UpdateMsg::Progress { downloaded, total });
                }
            });
            match res {
                Ok(_pending) => {
                    let _ = tx.send(UpdateMsg::Verifying);
                    match updater::spawn_apply_update(&info) {
                        Ok(()) => {
                            let _ = tx.send(UpdateMsg::Installing);
                        }
                        Err(e) => {
                            let _ = tx.send(UpdateMsg::Failed(e));
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(UpdateMsg::Failed(e));
                }
            }
        });
        cx.notify();
    }

    /// Đọc tin nhắn của updater; được gọi từ vòng refresh 100 ms có sẵn.
    fn poll_update(&mut self) {
        while let Ok(msg) = self.update_rx.try_recv() {
            match msg {
                UpdateMsg::Checked { manual, outcome } => match outcome {
                    updater::UpdateCheckOutcome::Available(info) => {
                        self.update_ui = UpdateUi::Available(info);
                        self.update_notice_until = None;
                    }
                    updater::UpdateCheckOutcome::UpToDate(_) => {
                        if manual {
                            self.update_ui = UpdateUi::UpToDate;
                            self.update_notice_until = Some(Instant::now() + Duration::from_secs(5));
                        } else {
                            self.update_ui = UpdateUi::Idle;
                        }
                    }
                    updater::UpdateCheckOutcome::Offline(_) => {
                        if manual {
                            self.update_ui = UpdateUi::Error {
                                message: "Không kiểm tra được cập nhật".to_owned(),
                            };
                            self.update_notice_until = Some(Instant::now() + Duration::from_secs(5));
                        } else {
                            self.update_ui = UpdateUi::Idle;
                        }
                    }
                },
                UpdateMsg::Progress { downloaded, total } => {
                    if matches!(self.update_ui, UpdateUi::Downloading { .. }) {
                        self.update_ui = UpdateUi::Downloading { downloaded, total };
                    }
                }
                UpdateMsg::Verifying => {
                    if matches!(self.update_ui, UpdateUi::Downloading { .. }) {
                        self.update_ui = UpdateUi::Verifying;
                    }
                }
                UpdateMsg::Installing => {
                    self.update_ui = UpdateUi::Installing;
                    self.update_notice_until = None;
                    // Cho giao diện kịp vẽ dòng trạng thái rồi thoát để helper thay file exe.
                    self.update_install_exit = Some(Instant::now() + Duration::from_millis(900));
                }
                UpdateMsg::Failed(message) => {
                    self.update_ui = UpdateUi::Error { message };
                    self.update_notice_until = Some(Instant::now() + Duration::from_secs(10));
                }
            }
        }

        if let Some(deadline) = self.update_install_exit {
            if Instant::now() >= deadline {
                // Thoát hẳn tiến trình để helper (đã spawn) thay exe rồi tự khởi chạy lại.
                std::process::exit(0);
            }
        }
        if let Some(until) = self.update_notice_until {
            if Instant::now() >= until {
                if matches!(self.update_ui, UpdateUi::UpToDate | UpdateUi::Error { .. }) {
                    self.update_ui = UpdateUi::Idle;
                }
                self.update_notice_until = None;
            }
        }
    }

    // ---------- Báo lỗi (gửi snapshot chẩn đoán lên Cloudflare ở luồng nền) ----------
    /// Chụp trạng thái hiện tại của router cho một báo cáo. Đọc `bind_error` trực tiếp từ
    /// mixer (phòng khi luồng mixer vừa bind lỗi mà UI chưa kịp refresh) và đọc trạng thái
    /// mic mới nhất.
    fn report_input(&self) -> error_report::ReportInput {
        let live_bind_error = self
            .mixer
            .as_ref()
            .and_then(|m| m.bind_error.lock().ok().and_then(|guard| guard.clone()));
        let bind_error = live_bind_error.or_else(|| self.bind_error.clone());
        let mic = self.mic.as_ref().and_then(|m| {
            m.status.lock().ok().map(|st| error_report::MicSnapshot {
                running: st.running,
                device_name: st.device_name.clone(),
                format_desc: st.format_desc.clone(),
                error: st.error.clone(),
            })
        });
        error_report::ReportInput {
            running: self.mixer.is_some() && bind_error.is_none(),
            bind_error,
            snapshot_error: self.snapshot.error.clone(),
            mic,
            status_msg: self.status_msg.clone(),
            bound_ports: self.bound_ports,
            cfg: self.cfg.clone(),
            os_version: error_report::os_version(),
        }
    }

    fn report_error(&mut self, cx: &mut Context<Self>) {
        // Đang gửi thì bỏ qua cú bấm lặp để không tạo yêu cầu trùng.
        if matches!(self.report_ui, ReportUi::Sending) {
            return;
        }
        let input = self.report_input();
        let tx = self.report_tx.clone();
        self.report_ui = ReportUi::Sending;
        self.report_result_until = None;
        let spawned = std::thread::Builder::new()
            .name("error-report".into())
            .spawn(move || {
                let result = error_report::submit_report(&input);
                let _ = tx.send(ReportMsg::Done(result));
            });
        if let Err(e) = spawned {
            self.report_ui = ReportUi::Failed {
                message: error_report::failure_message(&format!("không tạo được luồng gửi ({e})")),
            };
            self.report_result_until = Some(Instant::now() + REPORT_RESULT_VISIBLE);
        }
        cx.notify();
    }

    /// Đọc kết quả gửi báo lỗi; được gọi từ vòng refresh 100 ms có sẵn nên kết quả hiện
    /// ra ngay khi luồng nền gửi xong (không cần gọi `cx.notify` từ luồng khác).
    fn poll_report(&mut self) {
        while let Ok(msg) = self.report_rx.try_recv() {
            match msg {
                ReportMsg::Done(Ok(http_status)) => {
                    self.report_ui = ReportUi::Sent { http_status };
                    self.report_result_until = Some(Instant::now() + REPORT_RESULT_VISIBLE);
                }
                ReportMsg::Done(Err(reason)) => {
                    self.report_ui = ReportUi::Failed {
                        message: error_report::failure_message(&reason),
                    };
                    self.report_result_until = Some(Instant::now() + REPORT_RESULT_VISIBLE);
                }
            }
        }
        if let Some(until) = self.report_result_until {
            if Instant::now() >= until {
                if matches!(self.report_ui, ReportUi::Sent { .. } | ReportUi::Failed { .. }) {
                    self.report_ui = ReportUi::Idle;
                }
                self.report_result_until = None;
            }
        }
    }

    // ---------- Header ----------
    fn render_header(&mut self, cx: &mut Context<Self>) -> Div {
        let has_error = self.bind_error.is_some()
            || self.snapshot.error.is_some()
            || self.mic.as_ref().map(|m| m.status.lock().map(|s| s.error.is_some()).unwrap_or(false)).unwrap_or(false);
        let running = self.mixer.is_some() && self.bind_error.is_none();
        let report_sending = matches!(self.report_ui, ReportUi::Sending);
        let (state_color, state_text) = if has_error {
            (c_bad(), "Có lỗi")
        } else if running {
            (c_ok(), "Đang chạy")
        } else {
            (c_warn(), "Đang dừng")
        };

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_6()
            .py_4()
            .border_b_1()
            .border_color(c_border())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(34.0))
                            .h(px(34.0))
                            .rounded_lg()
                            .bg(c_accent_soft())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(div().text_lg().font_weight(FontWeight::BOLD).text_color(c_accent()).child("TP")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(div().text_xl().font_weight(FontWeight::BOLD).text_color(c_fg()).child("TP Audio Router"))
                            .child(div().text_xs().text_color(c_dim()).child("Mic · Lọc ồn · 3 phiên")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .ml_2()
                            .px_3()
                            .py_1()
                            .rounded_full()
                            .bg(c_panel2())
                            .child(dot(state_color))
                            .child(div().text_xs().text_color(c_fg()).child(state_text)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .when(self.cfg_dirty, |el| {
                        el.child(dot(c_warn())).child(div().text_xs().text_color(c_warn()).child("Chưa lưu"))
                    })
                    .child(
                        div()
                            .id("btn-report-error")
                            .px_4()
                            .py_2()
                            .rounded_lg()
                            .bg(c_panel2())
                            .border_1()
                            .border_color(c_border())
                            .cursor_pointer()
                            .hover(|s| s.bg(c_panel3()))
                            .when(report_sending, |el| el.opacity(0.55))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.report_error(cx);
                            }))
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(c_fg()).child("Báo lỗi")),
                    )
                    .child(
                        div()
                            .id("btn-restart")
                            .px_4()
                            .py_2()
                            .rounded_lg()
                            .bg(c_panel2())
                            .border_1()
                            .border_color(c_border())
                            .cursor_pointer()
                            .hover(|s| s.bg(c_panel3()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_engine();
                                this.status_msg = "Đã khởi động lại".to_owned();
                                cx.notify();
                            }))
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(c_fg()).child("Khởi động lại")),
                    )
                    .child(
                        div()
                            .id("btn-save")
                            .px_5()
                            .py_2()
                            .rounded_lg()
                            .bg(c_accent())
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0x6bb0ff)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_cfg();
                                cx.notify();
                            }))
                            .child(div().text_sm().font_weight(FontWeight::BOLD).text_color(rgb(0x07111f)).child("Lưu")),
                    ),
            )
    }

    // ---------- Mic ----------
    fn render_mic(&mut self, cx: &mut Context<Self>) -> Div {
        let inputs = self.inputs.clone();
        let status = self
            .mic
            .as_ref()
            .and_then(|m| m.status.lock().ok().map(|st| (st.running, st.device_name.clone(), st.format_desc.clone(), st.error.clone())));

        let (st_color, st_title) = match &status {
            Some((true, _, _, _)) => (c_ok(), "Đang thu"),
            Some((false, _, _, Some(_))) => (c_bad(), "Lỗi mic"),
            _ => (c_warn(), "Đang dò mic"),
        };
        let st_detail = match &status {
            Some((true, name, fmt, _)) => {
                if fmt.is_empty() { name.clone() } else { format!("{name} · {fmt}") }
            }
            Some((false, _, _, Some(err))) => err.clone(),
            _ => String::new(),
        };

        let mut chips = div().flex().flex_row().flex_wrap().gap_2();
        let default_selected = self.cfg.mic_device.trim().is_empty();
        chips = chips.child(
            div()
                .id("mic-default")
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .bg(if default_selected { c_accent() } else { c_panel2() })
                .text_color(if default_selected { rgb(0x07111f) } else { c_dim() })
                .hover(|s| s.bg(if default_selected { c_accent() } else { c_panel3() }))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.select_mic(String::new());
                    cx.notify();
                }))
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("Mặc định")),
        );
        for (idx, name) in inputs.iter().enumerate() {
            let selected = self.cfg.mic_device.eq_ignore_ascii_case(name);
            let picked = name.clone();
            chips = chips.child(
                div()
                    .id(format!("mic-{idx}"))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if selected { c_accent() } else { c_panel2() })
                    .text_color(if selected { rgb(0x07111f) } else { c_dim() })
                    .hover(|s| s.bg(if selected { c_accent() } else { c_panel3() }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_mic(picked.clone());
                        cx.notify();
                    }))
                    .child(div().text_sm().font_weight(if selected { FontWeight::BOLD } else { FontWeight::MEDIUM }).child(short(name, 26))),
            );
        }

        let db = self.snapshot.mic_db;
        let gate_open = self.snapshot.mic_gate_open;
        let gr = self.snapshot.mic_gain_reduction_db.max(0.0);

        card()
            .w(px(350.0))
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(section_label("MIC"))
                    .child(
                        div()
                            .id("btn-rescan")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(|s| s.bg(c_panel2()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.inputs = list_input_devices();
                                cx.notify();
                            }))
                            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(c_dim()).child("Quét lại")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(dot(st_color))
                    .child(div().text_lg().font_weight(FontWeight::BOLD).text_color(c_fg()).child(st_title))
                    .when(!st_detail.is_empty(), |el| {
                        el.child(div().text_xs().text_color(if matches!(status, Some((true, _, _, _))) { c_dim() } else { c_bad() }).child(short(&st_detail, 36)))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .mt_1()
                    .child(div().text_xs().text_color(c_dim()).child("Thiết bị thu"))
                    .child(chips),
            )
            .child(div().h(px(1.0)).w_full().bg(c_border()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(c_dim()).child("Mức sau xử lý"))
                            .child(div().text_sm().font_weight(FontWeight::BOLD).text_color(meter_color(db)).child(format!("{db:.1} dB"))),
                    )
                    .child(meter_bar(db_frac(db), 302.0, meter_color(db)))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(dot(if gate_open { c_ok() } else { c_dim() }))
                                    .child(div().text_xs().text_color(if gate_open { c_ok() } else { c_dim() }).child(if gate_open { "Gate mở" } else { "Gate đóng" })),
                            )
                            .child(div().text_xs().text_color(c_dim()).child(format!("Nén −{gr:.1} dB"))),
                    ),
            )
    }

    // ---------- Giọng nói ----------
    fn render_voice(&mut self, cx: &mut Context<Self>) -> Div {
        let preset = self.cfg.preset;
        let gate = self.cfg.gate_level;
        let tone = self.cfg.tone;
        let leveler = self.cfg.leveler;
        let voice_only = self.cfg.voice_only;
        let gain = self.cfg.mic_gain_db;
        let vad = self.cfg.vad_threshold;
        let vad_prob = self.snapshot.mic_vad;

        // Lọc ồn
        let mut preset_row = div().flex().flex_row().items_center().gap_2();
        for (v, name) in [
            (MicPreset::Balanced, "Cân bằng"),
            (MicPreset::Keyboard, "Bàn phím"),
            (MicPreset::Quiet, "Phòng yên"),
            (MicPreset::Noisy, "Ồn nền"),
        ] {
            let val = v.as_u32();
            let sel = preset == val;
            preset_row = preset_row.child(
                div()
                    .id(format!("preset-{val}"))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if sel { c_accent() } else { c_panel2() })
                    .text_color(if sel { rgb(0x07111f) } else { c_dim() })
                    .hover(|s| s.bg(if sel { c_accent() } else { c_panel3() }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cfg.preset = val;
                        this.apply_dsp();
                        cx.notify();
                    }))
                    .child(div().text_sm().font_weight(if sel { FontWeight::BOLD } else { FontWeight::MEDIUM }).child(name)),
            );
        }

        // Noise gate
        let mut gate_row = div().flex().flex_row().items_center().gap_2();
        for (v, name) in [
            (NoiseGate::Off, "Tắt"),
            (NoiseGate::Light, "Nhẹ"),
            (NoiseGate::Medium, "Vừa"),
            (NoiseGate::Strong, "Mạnh"),
        ] {
            let val = v.as_u32();
            let sel = gate == val;
            gate_row = gate_row.child(
                div()
                    .id(format!("gate-{val}"))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if sel { c_accent() } else { c_panel2() })
                    .text_color(if sel { rgb(0x07111f) } else { c_dim() })
                    .hover(|s| s.bg(if sel { c_accent() } else { c_panel3() }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cfg.gate_level = val;
                        this.apply_dsp();
                        cx.notify();
                    }))
                    .child(div().text_sm().font_weight(if sel { FontWeight::BOLD } else { FontWeight::MEDIUM }).child(name)),
            );
        }

        // Tông giọng
        let mut tone_row = div().flex().flex_row().items_center().gap_2();
        for (v, name) in [
            (VoiceTone::Natural, "Tự nhiên"),
            (VoiceTone::Warm, "Ấm"),
            (VoiceTone::Bright, "Sáng"),
        ] {
            let val = v.as_u32();
            let sel = tone == val;
            tone_row = tone_row.child(
                div()
                    .id(format!("tone-{val}"))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if sel { c_accent() } else { c_panel2() })
                    .text_color(if sel { rgb(0x07111f) } else { c_dim() })
                    .hover(|s| s.bg(if sel { c_accent() } else { c_panel3() }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cfg.tone = val;
                        this.apply_dsp();
                        cx.notify();
                    }))
                    .child(div().text_sm().font_weight(if sel { FontWeight::BOLD } else { FontWeight::MEDIUM }).child(name)),
            );
        }

        // Leveler / nén
        let mut leveler_row = div().flex().flex_row().items_center().gap_2();
        for (v, name) in [
            (VoiceLeveler::Off, "Tắt"),
            (VoiceLeveler::Gentle, "Nhẹ"),
            (VoiceLeveler::Broadcast, "Mạnh"),
        ] {
            let val = v.as_u32();
            let sel = leveler == val;
            leveler_row = leveler_row.child(
                div()
                    .id(format!("leveler-{val}"))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if sel { c_accent() } else { c_panel2() })
                    .text_color(if sel { rgb(0x07111f) } else { c_dim() })
                    .hover(|s| s.bg(if sel { c_accent() } else { c_panel3() }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cfg.leveler = val;
                        this.apply_dsp();
                        cx.notify();
                    }))
                    .child(div().text_sm().font_weight(if sel { FontWeight::BOLD } else { FontWeight::MEDIUM }).child(name)),
            );
        }

        let step_btn = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .w(px(28.0))
                .h(px(28.0))
                .rounded_md()
                .bg(c_panel2())
                .border_1()
                .border_color(c_border())
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(c_panel3()))
                .child(div().text_lg().font_weight(FontWeight::BOLD).text_color(c_fg()).child(label))
        };

        card()
            .flex_1()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(section_label("GIỌNG NÓI"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(div().text_xs().text_color(c_dim()).child("Giọng"))
                                    .child(meter_bar(vad_prob.clamp(0.0, 1.0), 58.0, c_accent()))
                                    .child(div().text_xs().font_weight(FontWeight::BOLD).text_color(c_fg()).child(format!("{:.0}%", vad_prob * 100.0))),
                            )
                            .child(
                                gpui_kit::component::switch::Switch::new("voice-only")
                                    .checked(voice_only)
                                    .label("Chỉ giọng nói")
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.cfg.voice_only = *checked;
                                        this.apply_dsp();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_6()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .flex_1()
                            .child(div().flex().flex_col().gap_2().child(div().text_xs().text_color(c_dim()).child("Lọc ồn")).child(preset_row))
                            .child(div().flex().flex_col().gap_2().child(div().text_xs().text_color(c_dim()).child("Tông giọng")).child(tone_row)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .flex_1()
                            .child(div().flex().flex_col().gap_2().child(div().text_xs().text_color(c_dim()).child("Noise gate")).child(gate_row))
                            .child(div().flex().flex_col().gap_2().child(div().text_xs().text_color(c_dim()).child("Nén giọng")).child(leveler_row)),
                    ),
            )
            .child(div().h(px(1.0)).w_full().bg(c_border()))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_6()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .child(div().text_xs().text_color(c_dim()).child("Gain mic"))
                            .child(
                                step_btn("gain-minus", "−").on_click(cx.listener(|this, _, _, cx| {
                                    this.cfg.mic_gain_db = (this.cfg.mic_gain_db - 0.5).clamp(-12.0, 20.0);
                                    this.apply_dsp();
                                    cx.notify();
                                })),
                            )
                            .child(div().w(px(74.0)).flex().justify_center().child(div().text_sm().font_weight(FontWeight::BOLD).text_color(c_fg()).child(format!("{gain:+.1} dB"))))
                            .child(
                                step_btn("gain-plus", "+").on_click(cx.listener(|this, _, _, cx| {
                                    this.cfg.mic_gain_db = (this.cfg.mic_gain_db + 0.5).clamp(-12.0, 20.0);
                                    this.apply_dsp();
                                    cx.notify();
                                })),
                            )
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .child(div().text_xs().text_color(c_dim()).child("Độ nhạy"))
                            .child(
                                step_btn("vad-minus", "−").on_click(cx.listener(|this, _, _, cx| {
                                    this.cfg.vad_threshold = (this.cfg.vad_threshold - 0.05).clamp(0.10, 0.80);
                                    this.apply_dsp();
                                    cx.notify();
                                })),
                            )
                            .child(div().w(px(54.0)).flex().justify_center().child(div().text_sm().font_weight(FontWeight::BOLD).text_color(c_fg()).child(format!("{:.0}%", vad * 100.0))))
                            .child(
                                step_btn("vad-plus", "+").on_click(cx.listener(|this, _, _, cx| {
                                    this.cfg.vad_threshold = (this.cfg.vad_threshold + 0.05).clamp(0.10, 0.80);
                                    this.apply_dsp();
                                    cx.notify();
                                })),
                            ),
                    ),
            )
    }

    // ---------- 3 phiên ----------
    fn render_profiles(&mut self, cx: &mut Context<Self>) -> Div {
        let mut row = div().flex().flex_row().gap_3().w_full();
        for i in 0..3 {
            let p = self.snapshot.profiles[i].clone();
            let port = if self.bound_ports[i] != 0 { self.bound_ports[i] } else { self.cfg.port_base.saturating_add((i + 1) as u16) };
            let mic_on = self.cfg.mic_share[i];
            let lan_on = self.cfg.lan_include[i];
            let mic_vol = self.cfg.profile_mic_gain[i];
            let lan_vol = self.cfg.profile_gain[i];

            let mic_chip = div()
                .id(format!("pmic-{i}"))
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .bg(if mic_on { c_accent_soft() } else { c_panel2() })
                .border_1()
                .border_color(if mic_on { c_accent() } else { c_border() })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.cfg.mic_share[i] = !this.cfg.mic_share[i];
                    this.apply_dsp();
                    cx.notify();
                }))
                .child(div().text_xs().font_weight(FontWeight::BOLD).text_color(if mic_on { c_accent() } else { c_dim() }).child("Mic"));

            let lan_chip = div()
                .id(format!("plan-{i}"))
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .bg(if lan_on { c_accent_soft() } else { c_panel2() })
                .border_1()
                .border_color(if lan_on { c_accent() } else { c_border() })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.cfg.lan_include[i] = !this.cfg.lan_include[i];
                    this.apply_dsp();
                    cx.notify();
                }))
                .child(div().text_xs().font_weight(FontWeight::BOLD).text_color(if lan_on { c_accent() } else { c_dim() }).child("LAN"));

            let gain_step = |id: String, label: &'static str| {
                div()
                    .id(id)
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded_md()
                    .bg(c_panel2())
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(c_panel3()))
                    .child(div().text_sm().font_weight(FontWeight::BOLD).text_color(c_fg()).child(label))
            };

            let (conn_color, conn_text) = if p.client_connected { (c_ok(), "Đã kết nối") } else { (c_dim(), "Chờ kết nối") };
            let (lan_color, lan_text) = if p.lan_active { (c_accent(), "LAN LIVE") } else { (c_dim(), "LAN chờ") };

            row = row.child(
                card()
                    .flex_1()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_baseline()
                                    .gap_2()
                                    .child(div().text_xl().font_weight(FontWeight::BOLD).text_color(c_fg()).child(format!("P{}", i + 1)))
                                    .child(div().text_xs().text_color(c_dim()).child(format!(":{port}"))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(dot(conn_color))
                                    .child(div().text_xs().text_color(if p.client_connected { c_ok() } else { c_dim() }).child(conn_text)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(dot(lan_color))
                            .child(div().text_xs().font_weight(FontWeight::BOLD).text_color(lan_color).child(lan_text)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(div().w(px(30.0)).text_xs().text_color(c_dim()).child("Mic"))
                                    .child(meter_bar(db_frac(p.mic_db), 112.0, meter_color(p.mic_db)))
                                    .child(div().text_xs().text_color(c_dim()).child(format!("{:.0}", p.mic_db.max(-99.0)))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(div().w(px(30.0)).text_xs().text_color(c_dim()).child("LAN"))
                                    .child(meter_bar(db_frac(p.lan_db), 112.0, meter_color(p.lan_db)))
                                    .child(div().text_xs().text_color(c_dim()).child(format!("{:.0}", p.lan_db.max(-99.0)))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(div().w(px(30.0)).text_xs().text_color(c_dim()).child("Out"))
                                    .child(meter_bar(db_frac(p.out_db), 112.0, meter_color(p.out_db)))
                                    .child(div().text_xs().text_color(c_dim()).child(format!("{:.0}", p.out_db.max(-99.0)))),
                            ),
                    )
                    .child(div().h(px(1.0)).w_full().bg(c_border()))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(mic_chip)
                            .child(div().flex_1())
                            .child(
                                gain_step(format!("pmicvol-minus-{i}"), "−").on_click(cx.listener(move |this, _, _, cx| {
                                    this.cfg.profile_mic_gain[i] =
                                        (this.cfg.profile_mic_gain[i] - 0.05).clamp(0.0, 2.0);
                                    this.apply_dsp();
                                    cx.notify();
                                })),
                            )
                            .child(div().w(px(46.0)).flex().justify_center().child(div().text_xs().font_weight(FontWeight::BOLD).text_color(c_fg()).child(format!("{:.0}%", mic_vol * 100.0))))
                            .child(
                                gain_step(format!("pmicvol-plus-{i}"), "+").on_click(cx.listener(move |this, _, _, cx| {
                                    this.cfg.profile_mic_gain[i] =
                                        (this.cfg.profile_mic_gain[i] + 0.05).clamp(0.0, 2.0);
                                    this.apply_dsp();
                                    cx.notify();
                                })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(lan_chip)
                            .child(div().flex_1())
                            .child(
                                gain_step(format!("planvol-minus-{i}"), "−").on_click(cx.listener(move |this, _, _, cx| {
                                    this.cfg.profile_gain[i] =
                                        (this.cfg.profile_gain[i] - 0.05).clamp(0.0, 2.0);
                                    this.apply_dsp();
                                    cx.notify();
                                })),
                            )
                            .child(div().w(px(46.0)).flex().justify_center().child(div().text_xs().font_weight(FontWeight::BOLD).text_color(c_fg()).child(format!("{:.0}%", lan_vol * 100.0))))
                            .child(
                                gain_step(format!("planvol-plus-{i}"), "+").on_click(cx.listener(move |this, _, _, cx| {
                                    this.cfg.profile_gain[i] =
                                        (this.cfg.profile_gain[i] + 0.05).clamp(0.0, 2.0);
                                    this.apply_dsp();
                                    cx.notify();
                                })),
                            ),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(section_label("3 PHIÊN"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .when(self.snapshot.profiles.iter().all(|p| p.client_connected), |el| el.child(div().text_xs().font_weight(FontWeight::BOLD).text_color(c_ok()).child("3/3 đã kết nối")))
                            .when(self.snapshot.profiles.iter().any(|p| p.dropped_frames > 0), |el| el.child(div().text_xs().text_color(c_warn()).child("Có frame bị bỏ"))),
                    ),
            )
            .child(row)
    }

    // ---------- Footer ----------
    fn render_footer(&mut self, cx: &mut Context<Self>) -> Div {
        let err = self
            .bind_error
            .clone()
            .or_else(|| self.snapshot.error.clone());
        let slot_err = if self.status_msg.contains("LAN P") || self.status_msg.contains("slot") {
            Some(self.status_msg.clone())
        } else {
            None
        };
        // Kết quả gửi báo lỗi (đang gửi / thành công / thất bại) được ưu tiên hiển thị
        // ở dòng trạng thái bên trái footer.
        let report_line: Option<(Rgba, String)> = match &self.report_ui {
            ReportUi::Idle => None,
            ReportUi::Sending => Some((c_dim(), error_report::SENDING_MESSAGE.to_owned())),
            ReportUi::Sent { http_status } => {
                Some((c_ok(), error_report::success_message(*http_status)))
            }
            ReportUi::Failed { message } => Some((c_bad(), message.clone())),
        };
        let (color, text) = if let Some((report_color, report_text)) = report_line {
            (report_color, report_text)
        } else if let Some(e) = err {
            (c_bad(), e)
        } else if let Some(e) = slot_err {
            (c_warn(), e.replace('\n', " · "))
        } else {
            (c_dim(), self.status_msg.clone())
        };

        let busy = matches!(
            self.update_ui,
            UpdateUi::Checking { .. }
                | UpdateUi::Downloading { .. }
                | UpdateUi::Verifying
                | UpdateUi::Installing
        );
        let mut update_area = div().flex().flex_row().items_center().gap_2();
        match self.update_ui.clone() {
            UpdateUi::Idle | UpdateUi::Checking { manual: false } => {}
            UpdateUi::Checking { manual: true } => {
                update_area = update_area.child(div().text_xs().text_color(c_dim()).child("Đang kiểm tra cập nhật…"));
            }
            UpdateUi::UpToDate => {
                update_area = update_area
                    .child(dot(c_ok()))
                    .child(div().text_xs().text_color(c_dim()).child("Đã là bản mới nhất"));
            }
            UpdateUi::Error { message } => {
                update_area = update_area
                    .child(dot(c_warn()))
                    .child(div().text_xs().text_color(c_warn()).child(short(&message, 64)));
            }
            UpdateUi::Available(info) => {
                let label = format!("Cập nhật lên v{}", info.version);
                let picked = info.clone();
                update_area = update_area.child(
                    div()
                        .id("btn-update")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(c_accent())
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(0x6bb0ff)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start_update_download(picked.clone(), cx);
                        }))
                        .child(div().text_xs().font_weight(FontWeight::BOLD).text_color(rgb(0x07111f)).child(label)),
                );
            }
            UpdateUi::Downloading { downloaded, total } => {
                let fraction = total
                    .filter(|t| *t > 0)
                    .map(|t| downloaded as f32 / t as f32)
                    .unwrap_or(0.0);
                let label = match total.filter(|t| *t > 0) {
                    Some(t) => format!("Đang tải {}%", downloaded.min(t).saturating_mul(100) / t),
                    None => format!("Đang tải {:.1} MB", downloaded as f64 / (1024.0 * 1024.0)),
                };
                update_area = update_area
                    .child(meter_bar(fraction, 72.0, c_accent()))
                    .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(c_fg()).child(label));
            }
            UpdateUi::Verifying => {
                update_area = update_area.child(div().text_xs().text_color(c_dim()).child("Đang xác minh…"));
            }
            UpdateUi::Installing => {
                update_area = update_area
                    .child(dot(c_ok()))
                    .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(c_ok()).child("Đang cài đặt & khởi động lại…"));
            }
        }

        let version_chip = div()
            .id("btn-check-update")
            .px_2()
            .py_1()
            .rounded_md()
            .when(!busy, |el| {
                el.cursor_pointer()
                    .hover(|s| s.bg(c_panel2()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.request_update_check(true, cx);
                    }))
            })
            .child(
                div()
                    .text_xs()
                    .text_color(c_dim())
                    .child(format!("v{} · Kiểm tra cập nhật", updater::APP_VERSION)),
            );

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_6()
            .py_2()
            .border_t_1()
            .border_color(c_border())
            .bg(c_bg())
            .child(div().text_xs().text_color(color).child(if text.is_empty() { "Sẵn sàng".to_owned() } else { short(&text, 120) }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .flex_shrink_0()
                    .child(update_area)
                    .child(version_chip),
            )
    }
}

impl Render for RouterView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(cx);
        let mic = self.render_mic(cx);
        let voice = self.render_voice(cx);
        let profiles = self.render_profiles(cx);
        let footer = self.render_footer(cx);

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(c_bg())
            .text_color(c_fg())
            .font_family("Segoe UI")
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap_4()
                    .p_5()
                    .overflow_y_scrollbar()
                    .child(div().flex().flex_row().gap_4().items_stretch().child(mic).child(voice))
                    .child(profiles),
            )
            .child(footer)
    }
}

impl Drop for RouterView {
    fn drop(&mut self) {
        self.stop_engine();
    }
}

fn open_instance_lock() -> Option<std::fs::File> {
    let root = std::env::var_os("LOCALAPPDATA")?;
    let dir = std::path::PathBuf::from(root).join("TPHealth");
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join("router.lock"))
        .ok()
}

fn version_tuple(raw: &str) -> (u32, u32, u32) {
    let mut parts = raw.trim().split('.');
    let mut next = || parts.next().and_then(|p| p.parse::<u32>().ok()).unwrap_or(0);
    (next(), next(), next())
}

fn published_router_version() -> Option<String> {
    let root = std::env::var_os("LOCALAPPDATA")?;
    let raw = std::fs::read_to_string(
        std::path::PathBuf::from(root).join("TPHealth").join("router.json"),
    )
    .ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    val.get("version")?.as_str().map(str::to_owned)
}

fn main() {
    native::hide_console();
    // Only one mixer can own the PCM ports and publish the per-user port map.
    // A newer Router replaces older instances (even pre-lock versions); a second
    // launch of the same/newer version exits immediately.
    let current_version = version_tuple(env!("CARGO_PKG_VERSION"));
    let mut instance = open_instance_lock();
    let mut have_lock = false;
    if let Some(file) = &instance {
        match file.try_lock() {
            Ok(()) => have_lock = true,
            Err(std::fs::TryLockError::WouldBlock) => {
                let replace = published_router_version()
                    .map(|v| version_tuple(&v) < current_version)
                    .unwrap_or(true);
                if replace {
                    native::stop_other_instances();
                    instance = None;
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    loop {
                        if let Some(candidate) = open_instance_lock() {
                            match candidate.try_lock() {
                                Ok(()) => {
                                    instance = Some(candidate);
                                    have_lock = true;
                                    break;
                                }
                                Err(std::fs::TryLockError::WouldBlock) => drop(candidate),
                                Err(_) => {
                                    instance = Some(candidate);
                                    have_lock = true;
                                    break;
                                }
                            }
                        }
                        if std::time::Instant::now() >= deadline {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
            Err(_) => have_lock = true,
        }
    }
    if !have_lock {
        return;
    }
    // Old 1.3.2 instances do not take router.lock, so remove any that are still
    // alive before binding the mixer ports and writing router.json.
    let _replaced = native::stop_other_instances();
    if _replaced > 0 {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let _instance = instance;
    let cfg = RouterConfig::load();
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Dark, None, cx);
        let bounds = Bounds::centered(None, size(px(1100.0), px(780.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("TP Audio Router".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let cfg = cfg.clone();
        gpui_kit::open_window(options, cx, move |_, cx| {
            let cfg = cfg.clone();
            cx.new(|cx| RouterView::new(cfg, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

//! Generic microphone capture.
//!
//! Supports ANY Windows capture device exposed by CPAL's WASAPI host (ME6S USB,
//! Realtek front/rear, Bluetooth headset, another USB mic, virtual capture
//! devices, ...). The selected device is matched by (case-insensitive) name
//! substring against `config.mic_device`; when the configured mic is not present
//! the engine falls back to the system default input and periodically retries
//! the preferred device (so swapping microphones needs no restart).
//!
//! Each device may expose a different native format: we try its default input
//! config first, then any supported config, handle f32 / i16 / u16 samples,
//! down-mix any channel count to stereo, and resample any rate to 48 kHz with a
//! streaming linear resampler. Processed audio is written into a shared
//! `MicRing` that the mixer thread reads.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, StreamConfig};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const MIC_SR: u32 = 48_000;

/// Fixed-capacity single-producer / single-consumer interleaved stereo ring.
pub struct MicRing {
    buf: Mutex<RingInner>,
    /// last RMS peak (0..1) for metering
    pub peak: std::sync::atomic::AtomicU32,
    /// frames pushed since start
    pub pushed: AtomicU64,
    pub active: AtomicBool,
}

struct RingInner {
    data: Vec<f32>, // stereo interleaved
    cap_frames: usize,
    write: usize,
    read: usize,
    frames: usize,
}

impl MicRing {
    pub fn new(cap_frames: usize) -> Arc<Self> {
        Arc::new(Self {
            buf: Mutex::new(RingInner {
                data: vec![0.0; cap_frames * 2],
                cap_frames,
                write: 0,
                read: 0,
                frames: 0,
            }),
            peak: std::sync::atomic::AtomicU32::new(0),
            pushed: AtomicU64::new(0),
            active: AtomicBool::new(false),
        })
    }

    pub fn push(&self, stereo: &[f32]) {
        let frames = stereo.len() / 2;
        if frames == 0 {
            return;
        }
        let mut peak = 0.0f32;
        if let Ok(mut g) = self.buf.lock() {
            let cap = g.cap_frames;
            let mut to_write = frames;
            let src = &stereo[..frames * 2];
            // If writing more than capacity, keep the newest frames.
            let mut src_off = 0usize;
            if to_write > cap {
                src_off = (to_write - cap) * 2;
                to_write = cap;
                g.read = 0;
                g.frames = 0;
                g.write = 0;
            }
            for i in 0..to_write {
                let idx = (g.write + i) % cap;
                let l = src[src_off + i * 2];
                let r = src[src_off + i * 2 + 1];
                g.data[idx * 2] = l;
                g.data[idx * 2 + 1] = r;
                let a = l.abs().max(r.abs());
                if a > peak {
                    peak = a;
                }
            }
            g.write = (g.write + to_write) % cap;
            g.frames = (g.frames + to_write).min(cap);
            if g.frames == cap {
                g.read = g.write;
            }
        }
        let peak_bits = (peak.clamp(0.0, 2.0) * 100_000.0) as u32;
        self.peak.store(peak_bits, Ordering::Relaxed);
        self.pushed.fetch_add(frames as u64, Ordering::Relaxed);
        self.active.store(true, Ordering::Relaxed);
    }

    /// Read exactly `out.len()/2` stereo frames; zero-fill on underrun.
    pub fn read(&self, out: &mut [f32]) -> bool {
        let want = out.len() / 2;
        let mut got_any = false;
        if let Ok(mut g) = self.buf.lock() {
            let cap = g.cap_frames;
            let have = g.frames;
            let n = want.min(have);
            for i in 0..n {
                let idx = (g.read + i) % cap;
                out[i * 2] = g.data[idx * 2];
                out[i * 2 + 1] = g.data[idx * 2 + 1];
            }
            g.read = (g.read + n) % cap;
            g.frames -= n;
            if n > 0 {
                got_any = true;
            }
            // If the producer fell far behind, zero the rest.
            for i in n..want {
                out[i * 2] = 0.0;
                out[i * 2 + 1] = 0.0;
            }
        } else {
            out.fill(0.0);
        }
        got_any
    }

    pub fn peak_linear(&self) -> f32 {
        self.peak.load(Ordering::Relaxed) as f32 / 100_000.0
    }
}

/// List all capture device names from the default host (WASAPI on Windows).
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let mut names: Vec<String> = Vec::new();
    if let Ok(devs) = host.input_devices() {
        for d in devs {
            if let Ok(name) = d.name() {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

fn pick_device(preferred: &str) -> (Device, String) {
    let host = cpal::default_host();
    let pref = preferred.trim().to_lowercase();
    let mut default_name = String::new();
    let default_dev = host.default_input_device();
    if let Some(d) = default_dev.as_ref() {
        if let Ok(n) = d.name() {
            default_name = n;
        }
    }
    if !pref.is_empty() {
        if let Ok(devs) = host.input_devices() {
            // 1) exact match, 2) substring match.
            let mut exact: Option<(Device, String)> = None;
            let mut partial: Option<(Device, String)> = None;
            for d in devs {
                if let Ok(name) = d.name() {
                    let low = name.to_lowercase();
                    if low == pref && exact.is_none() {
                        exact = Some((d, name));
                        break;
                    }
                    if low.contains(&pref) && partial.is_none() {
                        partial = Some((d, name));
                    }
                }
            }
            if let Some((d, n)) = exact.or(partial) {
                return (d, n);
            }
        }
    }
    if let Some(d) = default_dev {
        let n = if default_name.is_empty() {
            d.name().unwrap_or_else(|_| "Default input".to_owned())
        } else {
            default_name
        };
        return (d, n);
    }
    // Last resort: first input device available.
    if let Ok(mut devs) = host.input_devices() {
        if let Some(d) = devs.next() {
            let n = d.name().unwrap_or_else(|_| "Input".to_owned());
            return (d, n);
        }
    }
    // No device: return a dummy attempt via default (will fail later).
    (host.default_input_device().expect("no input device"), String::new())
}

fn build_stream(device: &Device, ring: Arc<MicRing>, err_flag: Arc<Mutex<Option<String>>>) -> Result<(Stream, String), String> {
    // Try the device default config first, then every supported config.
    let mut candidates: Vec<StreamConfig> = Vec::new();
    let mut formats: Vec<SampleFormat> = Vec::new();
    if let Ok(default_cfg) = device.default_input_config() {
        formats.push(default_cfg.sample_format());
        candidates.push(default_cfg.config());
    }
    if let Ok(cfgs) = device.supported_input_configs() {
        for c in cfgs {
            formats.push(c.sample_format());
            let sc = StreamConfig {
                channels: c.channels(),
                sample_rate: c.max_sample_rate(),
                buffer_size: cpal::BufferSize::Default,
            };
            if !candidates.iter().any(|x| x.channels == sc.channels && x.sample_rate == sc.sample_rate) {
                candidates.push(sc);
            }
        }
    }
    if candidates.is_empty() {
        return Err("Thiết bị không cung cấp cấu hình thu hợp lệ".to_owned());
    }
    let mut last_err = String::new();
    for (ci, cfg) in candidates.iter().enumerate() {
        // Prefer a config whose sample format we know; default index 0 has its format first.
        let fmt = if ci < formats.len() { formats[ci] } else { formats[0] };
        let desc = format!("{:?} {}Hz {}ch", fmt, cfg.sample_rate.0, cfg.channels);
        let in_rate = cfg.sample_rate.0 as f64;
        let in_ch = cfg.channels as usize;
        let resampler = Arc::new(Mutex::new(LinearResampler::new(in_rate, MIC_SR as f64)));
        let ring2 = Arc::clone(&ring);
        let err2 = Arc::clone(&err_flag);
        let mut scratch: Vec<f32> = Vec::new();
        let on_err = move |e: cpal::StreamError| {
            if let Ok(mut g) = err2.lock() {
                *g = Some(e.to_string());
            }
        };
        let build_res = match fmt {
            SampleFormat::F32 => {
                device.build_input_stream(
                    cfg,
                    move |data: &[f32], _| {
                        process_callback(data, in_ch, &ring2, &resampler, &mut scratch, |s| s);
                    },
                    on_err,
                    None,
                )
            }
            SampleFormat::I16 => {
                device.build_input_stream(
                    cfg,
                    move |data: &[i16], _| {
                        process_callback(data, in_ch, &ring2, &resampler, &mut scratch, |s| s as f32 / 32768.0);
                    },
                    on_err,
                    None,
                )
            }
            SampleFormat::U16 => {
                device.build_input_stream(
                    cfg,
                    move |data: &[u16], _| {
                        process_callback(data, in_ch, &ring2, &resampler, &mut scratch, |s| (s as f32 - 32768.0) / 32768.0);
                    },
                    on_err,
                    None,
                )
            }
            other => {
                last_err = format!("Định dạng mẫu chưa hỗ trợ: {other:?}");
                continue;
            }
        };
        match build_res {
            Ok(stream) => match stream.play() {
                Ok(()) => return Ok((stream, desc)),
                Err(e) => last_err = format!("play lỗi ({desc}): {e}"),
            },
            Err(e) => last_err = format!("mở stream lỗi ({desc}): {e}"),
        }
    }
    Err(last_err)
}

/// Common stream callback: downmix to stereo, resample to 48k, push to ring.
fn process_callback<T: Copy>(
    data: &[T],
    in_ch: usize,
    ring: &Arc<MicRing>,
    resampler: &Arc<Mutex<LinearResampler>>,
    scratch: &mut Vec<f32>,
    conv: impl Fn(T) -> f32,
) {
    if in_ch == 0 {
        return;
    }
    let frames = data.len() / in_ch;
    if frames == 0 {
        return;
    }
    if scratch.len() < frames * 2 {
        scratch.resize(frames * 2, 0.0);
    }
    for f in 0..frames {
        let base = f * in_ch;
        let (l, r) = match in_ch {
            1 => {
                let s = conv(data[base]);
                (s, s)
            }
            2 => (conv(data[base]), conv(data[base + 1])),
            _ => {
                // Downmix: first two channels give L/R; remaining are averaged into both.
                let mut l = conv(data[base]);
                let mut r = conv(data[base + 1]);
                let mut extra = 0.0f32;
                for c in 2..in_ch {
                    extra += conv(data[base + c]);
                }
                let e = extra / (in_ch - 2) as f32 * 0.5;
                l = (l + e) * 0.8;
                r = (r + e) * 0.8;
                (l, r)
            }
        };
        scratch[f * 2] = l;
        scratch[f * 2 + 1] = r;
    }
    let mut rs = match resampler.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if rs.in_rate == MIC_SR as f64 {
        drop(rs);
        ring.push(&scratch[..frames * 2]);
    } else {
        rs.resample(&scratch[..frames * 2], ring);
    }
}

/// Simple streaming linear resampler for stereo interleaved audio.
struct LinearResampler {
    in_rate: f64,
    out_rate: f64,
    t: f64, // position within next input frame
    have_prev: bool,
    prev_l: f32,
    prev_r: f32,
}

impl LinearResampler {
    fn new(in_rate: f64, out_rate: f64) -> Self {
        Self { in_rate, out_rate, t: 0.0, have_prev: false, prev_l: 0.0, prev_r: 0.0 }
    }

    fn resample(&mut self, inp: &[f32], ring: &MicRing) {
        let in_frames = inp.len() / 2;
        if in_frames == 0 {
            return;
        }
        let step = self.in_rate / self.out_rate;
        let mut out: Vec<f32> = Vec::with_capacity((in_frames as f64 / step) as usize * 2 + 8);
        if !self.have_prev {
            self.prev_l = inp[0];
            self.prev_r = inp[1];
            self.have_prev = true;
        }
        // t counts fractional input frames from prev frame toward current frame 0.
        let mut t = self.t;
        // Frames available: index -1 (prev) .. in_frames-1. We interpolate between floor and ceil.
        loop {
            let fidx = t.floor();
            let frac = (t - fidx) as f32;
            let i0 = fidx as i64;
            if i0 + 1 >= in_frames as i64 {
                break;
            }
            let (s0l, s0r) = if i0 < 0 { (self.prev_l, self.prev_r) } else { (inp[i0 as usize * 2], inp[i0 as usize * 2 + 1]) };
            let j = (i0 + 1) as usize;
            let (s1l, s1r) = (inp[j * 2], inp[j * 2 + 1]);
            out.push(s0l + (s1l - s0l) * frac);
            out.push(s0r + (s1r - s0r) * frac);
            t += step;
        }
        // Advance t and keep the last input frame as next "prev".
        // t currently points to a position where floor+1 >= in_frames. Shift coordinates:
        self.t = t - (in_frames as i64 - 1) as f64;
        if self.t < 0.0 {
            self.t = 0.0;
        }
        self.prev_l = inp[(in_frames - 1) * 2];
        self.prev_r = inp[(in_frames - 1) * 2 + 1];
        if !out.is_empty() {
            ring.push(&out);
        }
    }
}

/// Running microphone engine: owns the CPAL stream and keeps it alive/rebound.
pub struct MicEngine {
    pub ring: Arc<MicRing>,
    pub status: Arc<Mutex<MicStatus>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[derive(Debug, Clone, Default)]
pub struct MicStatus {
    pub device_name: String,
    pub format_desc: String,
    pub available: Vec<String>,
    pub error: Option<String>,
    pub running: bool,
}

impl MicEngine {
    pub fn start(preferred_device: String) -> Self {
        let ring = MicRing::new(MIC_SR as usize * 2); // 2 seconds
        let status = Arc::new(Mutex::new(MicStatus::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let ring2 = Arc::clone(&ring);
        let status2 = Arc::clone(&status);
        let stop2 = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("mic-engine".into())
            .spawn(move || mic_engine_loop(preferred_device, ring2, status2, stop2))
            .ok();
        Self { ring, status, stop, thread }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for MicEngine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn mic_engine_loop(preferred: String, ring: Arc<MicRing>, status: Arc<Mutex<MicStatus>>, stop: Arc<AtomicBool>) {
    // Keep the CPAL stream in the loop scope; rebuild when it errors or the preferred device appears.
    let mut current_stream: Option<Stream> = None;
    let mut stream_err_flag: Option<Arc<Mutex<Option<String>>>> = None;
    let mut current_dev_name = String::new();
    let mut last_error: Option<String> = None;
    let mut last_retry = Instant::now() - Duration::from_secs(10);
    let mut last_list = Instant::now() - Duration::from_secs(10);
    let mut avail: Vec<String> = Vec::new();
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        if last_list.elapsed() >= Duration::from_secs(2) {
            avail = list_input_devices();
            last_list = Instant::now();
            let mut st = status.lock().unwrap();
            st.available = avail.clone();
        }
        // Check whether the currently used device still exists and whether preferred is now available.
        let pref_low = preferred.trim().to_lowercase();
        let pref_present = pref_low.is_empty() || avail.iter().any(|n| n.to_lowercase().contains(&pref_low));
        let current_present = avail.iter().any(|n| *n == current_dev_name);
        let stream_failed = stream_err_flag.as_ref().and_then(|f| f.lock().ok().and_then(|g| g.clone()));
        let need_rebind = current_stream.is_none() || !current_present || stream_failed.is_some() || (pref_present && current_dev_name.to_lowercase() != pref_low && !current_dev_name.to_lowercase().contains(&pref_low));
        if need_rebind && last_retry.elapsed() >= Duration::from_millis(1500) {
            last_retry = Instant::now();
            current_stream = None;
            let (device, name) = match std::panic::catch_unwind(|| pick_device(&preferred)) {
                Ok(v) => v,
                Err(_) => {
                    last_error = Some("Không tìm thấy thiết bị thu nào".to_owned());
                    let mut st = status.lock().unwrap();
                    st.running = false;
                    st.error = last_error.clone();
                    drop(st);
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
            };
            let err_flag = Arc::new(Mutex::new(None));
            match build_stream(&device, Arc::clone(&ring), Arc::clone(&err_flag)) {
                Ok((stream, desc)) => {
                    current_dev_name = name.clone();
                    current_stream = Some(stream);
                    stream_err_flag = Some(err_flag);
                    last_error = None;
                    let mut st = status.lock().unwrap();
                    st.device_name = name;
                    st.format_desc = desc;
                    st.error = None;
                    st.running = true;
                }
                Err(e) => {
                    last_error = Some(e);
                    let mut st = status.lock().unwrap();
                    st.running = false;
                    st.error = last_error.clone();
                }
            }
        }
        // Detect stream error flag set by cpal callback.
        if let Some(stream) = current_stream.as_ref() {
            let _ = stream;
        }
        let mut st = status.lock().unwrap();
        if let Some(err) = last_error.clone() {
            st.error = Some(err);
        }
        st.running = current_stream.is_some();
        drop(st);
        std::thread::sleep(Duration::from_millis(250));
    }
    ring.active.store(false, Ordering::Relaxed);
    drop(current_stream);
}

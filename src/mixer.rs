//! Mixes the shared processed microphone and the 3 LANStream profile audio slots
//! into per-profile stereo 48 kHz float streams and serves them over localhost TCP.
//!
//! Wire protocol per profile slot (port = config.port_base + slot), simple binary:
//!   client -> router: one byte `b'R'` subscribe (we only support pull-style server push)
//!   server -> client: 4-byte little-endian frame count (u32), then that many stereo
//!                     f32 LE frames (frame_count * 2 * 4 bytes), ~10 ms per packet.
//! Multiple localhost clients may subscribe to the same slot at once:
//! tiktokTP's bridge and the Discord voice sender (inside tiktokTP) both read
//! the same PCM. A client that stalls is dropped on its own; the others keep
//! receiving every packet. When no client is connected the mixer still drains
//! the mic ring and LANStream rings so metering and gate timing remain live.
//!
//! The mixer runs on its own thread at a fixed pace (10 ms tick) driven by a
//! monotonic clock, keeping each profile's stream latency bounded by its TCP socket.

use crate::config::{RouterConfig, SharedDsp};
use crate::dsp::{peak_to_db, VoiceChain};
use crate::mic::MicRing;
use crate::shm::LanAudioSlot;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const TICK_MS: u64 = 10;
pub const FRAMES_PER_TICK: usize = 480; // 10 ms @ 48 kHz

#[derive(Debug, Clone, Default)]
pub struct ProfileMeters {
    pub mic_db: f32,
    pub lan_db: f32,
    pub out_db: f32,
    pub lan_active: bool,
    pub client_connected: bool,
    pub frames_sent: u64,
    pub underruns: u64,
    /// Frames dropped because the tiktokTP socket stalled (never queues unboundedly).
    pub dropped_frames: u64,
}

#[derive(Debug, Clone, Default)]
pub struct RouterMeters {
    pub mic_db: f32,
    pub mic_gate_open: bool,
    pub mic_gain_reduction_db: f32,
    /// RNNoise voice probability 0..1 (khi bật "Chỉ lấy giọng nói").
    pub mic_vad: f32,
    pub profiles: [ProfileMeters; 3],
    pub tick_ms: f32,
    pub error: Option<String>,
}

pub struct SharedMeters {
    pub mic_db_bits: AtomicU32,
    pub mic_gate_open: AtomicBool,
    pub mic_gain_reduction_bits: AtomicU32,
    pub mic_limiter_bits: AtomicU32,
    pub mic_vad_bits: AtomicU32,
    pub profiles: [ProfileMeterAtom; 3],
}

#[path = "delay.rs"]
mod delay;

pub struct ProfileMeterAtom {
    video_reserve: AtomicU32,
    pub mic_db_bits: AtomicU32,
    pub lan_db_bits: AtomicU32,
    pub out_db_bits: AtomicU32,
    pub lan_active: AtomicBool,
    pub connected: AtomicBool,
    pub frames: std::sync::atomic::AtomicU64,
    pub underruns: std::sync::atomic::AtomicU64,
    pub dropped: std::sync::atomic::AtomicU64,
}

impl Default for ProfileMeterAtom {
    fn default() -> Self {
        Self {
            video_reserve: AtomicU32::new(0),
            mic_db_bits: AtomicU32::new((-90.0f32).to_bits()),
            lan_db_bits: AtomicU32::new((-90.0f32).to_bits()),
            out_db_bits: AtomicU32::new((-90.0f32).to_bits()),
            lan_active: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            frames: std::sync::atomic::AtomicU64::new(0),
            underruns: std::sync::atomic::AtomicU64::new(0),
            dropped: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

impl SharedMeters {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            mic_db_bits: AtomicU32::new((-90.0f32).to_bits()),
            mic_gate_open: AtomicBool::new(false),
            mic_gain_reduction_bits: AtomicU32::new(0.0f32.to_bits()),
            mic_limiter_bits: AtomicU32::new(0.0f32.to_bits()),
            mic_vad_bits: AtomicU32::new(0.0f32.to_bits()),
            profiles: [ProfileMeterAtom::default(), ProfileMeterAtom::default(), ProfileMeterAtom::default()],
        })
    }
    pub fn snapshot(&self) -> RouterMeters {
        let f = |a: &AtomicU32| f32::from_bits(a.load(Ordering::Relaxed));
        RouterMeters {
            mic_db: f(&self.mic_db_bits),
            profiles: [0, 1, 2].map(|i| {
                let p = &self.profiles[i];
                ProfileMeters {
                    mic_db: f(&p.mic_db_bits),
                    lan_db: f(&p.lan_db_bits),
                    out_db: f(&p.out_db_bits),
                    lan_active: p.lan_active.load(Ordering::Relaxed),
                    client_connected: p.connected.load(Ordering::Relaxed),
                    frames_sent: p.frames.load(Ordering::Relaxed),
                    underruns: p.underruns.load(Ordering::Relaxed),
                    dropped_frames: p.dropped.load(Ordering::Relaxed),
                }
            }),
            mic_gate_open: self.mic_gate_open.load(Ordering::Relaxed),
            mic_gain_reduction_db: f32::from_bits(self.mic_gain_reduction_bits.load(Ordering::Relaxed)),
            mic_vad: f32::from_bits(self.mic_vad_bits.load(Ordering::Relaxed)),
            tick_ms: 0.0,
            error: None,
        }
    }
    fn set_db(a: &AtomicU32, v: f32) {
        a.store(v.to_bits(), Ordering::Relaxed);
    }
}

/// Per-slot TCP sink: broadcasts packets to every connected localhost client
/// (tiktokTP bridge, Discord voice sender, diagnostic taps...).
struct SlotSink {
    listener: TcpListener,
    clients: Vec<TcpStream>,
    bound_port: u16,
}

const MAX_CLIENTS_PER_SLOT: usize = 8;

impl SlotSink {
    fn bind(port: u16) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .or_else(|err| match err.kind() {
                std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied if port != 0 =>
                    TcpListener::bind(("127.0.0.1", 0)),
                _ => Err(err),
            })
            .map_err(|e| format!("Không bind được cổng PCM {port}: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
        Ok(Self { listener, clients: Vec::new(), bound_port })
    }

    fn poll_accept(&mut self) {
        loop {
            match self.listener.accept() {
                Ok((stream, peer)) => {
                    if !peer.ip().is_loopback() {
                        continue;
                    }
                    let _ = stream.set_nodelay(true);
                    // Never let one stalled tiktokTP profile block the shared mixer thread:
                    // a write that cannot drain within 50 ms drops the packet and the client
                    // reconnects automatically (bounded memory, other profiles unaffected).
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
                    // Keep every subscriber, but bound the fan-out so a runaway local
                    // process cannot grow the list without limit.
                    if self.clients.len() >= MAX_CLIENTS_PER_SLOT {
                        self.clients.remove(0);
                    }
                    self.clients.push(stream);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }

    fn has_clients(&self) -> bool {
        !self.clients.is_empty()
    }

    /// Sends the packet to every subscriber. Returns `(sent_any, failed_clients)`.
    /// A client whose socket stalls or fails is removed; the remaining clients
    /// still get the packet, and the caller counts the loss for the dropped ones.
    fn send(&mut self, samples: &[f32]) -> (bool, usize) {
        if self.clients.is_empty() {
            return (false, 0);
        }
        let frames = (samples.len() / 2) as u32;
        let mut packet = Vec::with_capacity(4 + samples.len() * 4);
        packet.extend_from_slice(&frames.to_le_bytes());
        for s in samples {
            packet.extend_from_slice(&s.to_le_bytes());
        }
        let mut kept = Vec::with_capacity(self.clients.len());
        let mut sent_any = false;
        let mut failed = 0usize;
        for mut stream in self.clients.drain(..) {
            match stream.write_all(&packet) {
                Ok(()) => {
                    sent_any = true;
                    kept.push(stream);
                }
                Err(_) => failed += 1,
            }
        }
        self.clients = kept;
        (sent_any, failed)
    }
}

pub struct MixerHandle {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub meters: Arc<SharedMeters>,
    pub bound_ports: Arc<Mutex<[u16; 3]>>,
    pub bind_error: Arc<Mutex<Option<String>>>,
}

impl MixerHandle {
    pub fn start(
        config: &RouterConfig,
        shared_dsp: Arc<SharedDsp>,
        mic_ring: Arc<MicRing>,
        slots: [Option<LanAudioSlot>; 3],
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let meters = SharedMeters::new();
        let bound_ports = Arc::new(Mutex::new([0u16; 3]));
        let bind_error = Arc::new(Mutex::new(None));
        let cfg = config.clone();
        let meters2 = Arc::clone(&meters);
        publish_health(meters.clone(), stop.clone(), shared_dsp.clone(), bound_ports.clone(), cfg.port_base);
        let stop2 = Arc::clone(&stop);
        let ports2 = Arc::clone(&bound_ports);
        let berr2 = Arc::clone(&bind_error);
        let thread = std::thread::Builder::new()
            .name("audio-mixer".into())
            .spawn(move || mixer_loop(cfg, shared_dsp, mic_ring, slots, meters2, stop2, ports2, berr2))
            .ok();
        Self { stop, thread, meters, bound_ports, bind_error }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for MixerHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)]
fn mixer_loop(
    cfg: RouterConfig,
    shared_dsp: Arc<SharedDsp>,
    mic_ring: Arc<MicRing>,
    mut slots: [Option<LanAudioSlot>; 3],
    meters: Arc<SharedMeters>,
    stop: Arc<AtomicBool>,
    bound_ports: Arc<Mutex<[u16; 3]>>,
    bind_error: Arc<Mutex<Option<String>>>,
) {
    let mut sinks: Vec<Option<SlotSink>> = Vec::new();
    for i in 0..3 {
        let port = cfg.port_base.saturating_add((i + 1) as u16);
        match SlotSink::bind(port) {
            Ok(s) => {
                if let Ok(mut g) = bound_ports.lock() {
                    g[i] = s.bound_port;
                }
                sinks.push(Some(s));
            }
            Err(e) => {
                sinks.push(None);
                if let Ok(mut g) = bind_error.lock() {
                    *g = Some(e);
                }
            }
        }
    }

    let mut chain = VoiceChain::new(shared_dsp.params());

    let mut mic_buf = vec![0.0f32; FRAMES_PER_TICK * 2];
    let mut delays = [delay::GameDelay::default(),delay::GameDelay::default(),delay::GameDelay::default()];
    let mut lan_buf = vec![0.0f32; FRAMES_PER_TICK * 2];
    let mut out_buf = vec![0.0f32; FRAMES_PER_TICK * 2];
    let mut next_tick = Instant::now();
    let mut tick_count: u64 = 0;

    while !stop.load(Ordering::Acquire) {
        // Read mic ring into mic_buf (raw, pre-DSP snapshot for separate metering).
        let _mic_ok = mic_ring.read(&mut mic_buf);
        // Apply the broadcast voice chain (HPF -> keyboard guard -> gate -> Warm/Bright
        // EQ -> gain -> compressor -> limiter) in place.
        let tel = chain.process_stereo(&mut mic_buf, shared_dsp.params());
        meters.mic_gate_open.store(tel.gate_open, Ordering::Relaxed);
        meters
            .mic_gain_reduction_bits
            .store(tel.gain_reduction_db.to_bits(), Ordering::Relaxed);
        meters.mic_limiter_bits.store(tel.limiter_db.to_bits(), Ordering::Relaxed);
        meters.mic_vad_bits.store(tel.vad.to_bits(), Ordering::Relaxed);
        let mic_peak = buf_peak(&mic_buf);
        let mic_db = peak_to_db(mic_peak);
        SharedMeters::set_db(&meters.mic_db_bits, mic_db);

        for i in 0..3 {
            // Retry missing shared memory and ports without restarting the healthy slots.
            if tick_count % 250 == 0 {
                if slots[i].is_none() { slots[i]=LanAudioSlot::open((i+1) as u8).ok(); }
                if sinks[i].is_none() {
                    if let Ok(s)=SlotSink::bind(cfg.port_base.saturating_add(i as u16+1)) {
                        if let Ok(mut b)=bound_ports.lock(){ b[i]=s.bound_port; }
                        sinks[i]=Some(s);
                        if sinks.iter().all(Option::is_some) {
                            if let Ok(mut err)=bind_error.lock(){ *err=None; }
                        }
                    }
                }
            }
            let lan_peak;
            let lan_active;
            if let Some(ref mut slot) = slots[i] {
                if tick_count % 25 == 0 {
                    slot.pin_mute();
                }
                lan_active = slot.read(&mut lan_buf);
                meters.profiles[i].underruns.store(slot.underruns,Ordering::Relaxed);
                lan_peak = buf_peak(&lan_buf);
            } else {
                lan_buf.fill(0.0);
                lan_active = false;
                lan_peak = 0.0;
            }

            let pl = &meters.profiles[i];
            delays[i].process(&mut lan_buf,lan_active,pl.video_reserve.load(Ordering::Relaxed));
            if let Some(ref mut sink) = sinks[i] {
                sink.poll_accept();
            }
            let connected = sinks[i].as_ref().map(|s| s.has_clients()).unwrap_or(false);
            let mic_on = shared_dsp.mic_share(i);
            let lan_on = shared_dsp.lan_include(i);
            let profile_gain = shared_dsp.profile_gain(i);
            let profile_mic_gain = shared_dsp.profile_mic_gain(i);
            SharedMeters::set_db(&pl.mic_db_bits, if mic_on { mic_db } else { -90.0 });
            SharedMeters::set_db(&pl.lan_db_bits, peak_to_db(lan_peak));
            pl.lan_active.store(lan_active, Ordering::Relaxed);
            pl.connected.store(connected, Ordering::Relaxed);

            // If nobody subscribed, still advance the slot counters/meters and skip encoding.
            if !connected {
                let mic_gain = if mic_on { profile_mic_gain } else { 0.0 };
                let lan_gain = if lan_on { profile_gain } else { 0.0 };
                for k in 0..out_buf.len() {
                    let v = mic_buf[k] * mic_gain + lan_buf[k] * lan_gain;
                    out_buf[k] = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
                }
                let out_peak = buf_peak(&out_buf);
                SharedMeters::set_db(&pl.out_db_bits, peak_to_db(out_peak));
                continue;
            }

            // Build the mixed buffer for this profile.
            let mic_gain = if mic_on { profile_mic_gain } else { 0.0 };
            let lan_gain = if lan_on { profile_gain } else { 0.0 };
            for k in 0..out_buf.len() {
                let v = mic_buf[k] * mic_gain + lan_buf[k] * lan_gain;
                out_buf[k] = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
            }
            let out_peak = buf_peak(&out_buf);
            SharedMeters::set_db(&pl.out_db_bits, peak_to_db(out_peak));
            if let Some(ref mut sink) = sinks[i] {
                let (sent_any, failed) = sink.send(&out_buf);
                if sent_any {
                    pl.frames.fetch_add(FRAMES_PER_TICK as u64, Ordering::Relaxed);
                }
                if failed > 0 {
                    // Socket stalled past the 50 ms deadline: that client's packet is dropped
                    // and the socket discarded; the bridge reconnects automatically. Fixed-size
                    // buffers mean nothing accumulates.
                    pl.dropped
                        .fetch_add((FRAMES_PER_TICK * failed) as u64, Ordering::Relaxed);
                }
            }
        }

        tick_count += 1;
        // Pace to fixed 10 ms ticks.
        next_tick += Duration::from_millis(TICK_MS);
        let now = Instant::now();
        if next_tick > now {
            std::thread::sleep(next_tick - now);
        } else if now.duration_since(next_tick) > Duration::from_millis(200) {
            // Fell far behind (e.g. debugger pause): resync schedule.
            next_tick = now;
        }
    }
    // Leave vcam pins unmuted on exit so LANStream capture audio resumes if the router stops.
    for slot in slots.iter_mut().flatten() {
        slot.pin_unmute();
    }
    let _ = tick_count;
}

#[inline]
fn buf_peak(buf: &[f32]) -> f32 {
    let mut p = 0.0f32;
    for &s in buf {
        let a = s.abs();
        if a > p {
            p = a;
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpStream;
    use std::time::Duration;

    fn read_packet(stream: &mut TcpStream) -> Vec<f32> {
        let mut len = [0u8; 4];
        stream.read_exact(&mut len).unwrap();
        let frames = u32::from_le_bytes(len) as usize;
        let mut raw = vec![0u8; frames * 8];
        stream.read_exact(&mut raw).unwrap();
        raw.chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    fn accept_until(sink: &mut SlotSink, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while sink.clients.len() < expected && Instant::now() < deadline {
            sink.poll_accept();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(sink.clients.len(), expected, "expected {expected} subscribers");
    }

    #[test]
    fn every_subscriber_receives_the_same_pcm_packet() {
        let mut sink = SlotSink::bind(0).expect("bind ephemeral port");
        let addr = ("127.0.0.1", sink.bound_port);
        let mut a = TcpStream::connect(addr).unwrap();
        let mut b = TcpStream::connect(addr).unwrap();
        a.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        accept_until(&mut sink, 2);
        assert!(sink.has_clients());

        let samples: Vec<f32> = (0..960).map(|i| (i as f32 / 960.0) * 0.5 - 0.25).collect();
        let (sent, failed) = sink.send(&samples);
        assert!(sent);
        assert_eq!(failed, 0);
        assert_eq!(read_packet(&mut a), samples);
        assert_eq!(read_packet(&mut b), samples);

        // A third subscriber can join while the first two stay connected.
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        accept_until(&mut sink, 3);
        let (sent, failed) = sink.send(&samples);
        assert!(sent && failed == 0);
        assert_eq!(read_packet(&mut a), samples);
        assert_eq!(read_packet(&mut b), samples);
        assert_eq!(read_packet(&mut c), samples);
    }

    #[test]
    fn with_no_subscribers_send_is_a_noop() {
        let mut sink = SlotSink::bind(0).expect("bind ephemeral port");
        let (sent, failed) = sink.send(&[0.0f32; 960]);
        assert!(!sent);
        assert_eq!(failed, 0);
        assert!(!sink.has_clients());
    }
}

// Read atomics off the realtime thread. Publish only levels, never samples.
fn publish_health(meters: Arc<SharedMeters>, stop: Arc<AtomicBool>, dsp: Arc<SharedDsp>, ports: Arc<Mutex<[u16; 3]>>, base: u16) {
    let Some(root)=std::env::var_os("LOCALAPPDATA") else {return};
    let root=std::path::PathBuf::from(root).join("TPHealth");
    let _=std::fs::create_dir_all(&root);
    let _=std::thread::Builder::new().name("router-health".into()).spawn(move || {
        let mut last=[0u64;3];
        let mut peaks=[-90f32;3];
        let mut mix=[-90f32;3];
        let mut mic=-90f32;
        let mut tick=0;
        while !stop.load(Ordering::Acquire) {
            let m=meters.snapshot();
            let now=crate::shm::now_tick_ms();
            mic=mic.max(m.mic_db);
            for (i,p) in m.profiles.iter().enumerate(){
                peaks[i]=peaks[i].max(p.lan_db);
                mix[i]=mix[i].max(p.out_db);
                if p.lan_db > -68.0 {last[i]=now;}
            }
            tick+=1;
            if tick>=20 {
                let actual=ports.lock().map(|p| *p).unwrap_or_default();
                let slots=[0usize,1,2].map(|i|{
                    let p=&m.profiles[i];
                    let reserve=delay::reserve(&root.join(format!("lan{}.json",i+1)));
                    meters.profiles[i].video_reserve.store(reserve,Ordering::Relaxed);
                    serde_json::json!({"videoReserveFrames":reserve,"preferredPort":base.saturating_add(i as u16+1),"port":actual[i],"game":peaks[i],"out":mix[i],"mic":mic,"active":p.lan_active,
                      "micOn":dsp.mic_share(i)&&dsp.profile_mic_gain(i)>0.0,
                      "enabled":dsp.lan_include(i)&&dsp.profile_gain(i)>0.0,"connected":p.client_connected,
                      "signal":last[i]!=0 && now.saturating_sub(last[i])<5000,
                      "underruns":p.underruns,"drops":p.dropped_frames,"frames":p.frames_sent})
                });
                let tmp=root.join(format!("router-{}.tmp",std::process::id()));
                if std::fs::write(&tmp,serde_json::json!({"version":env!("CARGO_PKG_VERSION"),"pid":std::process::id(),"slots":slots}).to_string()).is_ok() {
                    let _=std::fs::rename(tmp,root.join("router.json"));
                }
                tick=0;peaks=[-90.0;3];mix=[-90.0;3];mic=-90.0;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    });
}

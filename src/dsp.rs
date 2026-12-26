//! Broadcast voice chain for the mic: the same DSP design that shipped inside
//! TRUONGPHATDPI (now folded into TP Audio Router so there is one less app):
//!
//!   HPF -> [keyboard transient guard] -> NoiseGate -> Warm/Bright EQ -> gain ->
//!   soft-knee compressor/leveler with gate-aware makeup -> final limiter
//!
//! Presets:
//!   * MicPreset    : Balanced / Keyboard (mechanical keyboard guard) / Quiet / Noisy
//!   * VoiceTone    : Natural / Warm (giọng trầm ấm) / Bright (sáng & rõ chữ)
//!   * VoiceLeveler : Off / Gentle / Broadcast (livestream)
//!   * NoiseGate    : Off / Light / Medium / Strong
//!
//! Runs on mono 48 kHz frames of 480 samples (10 ms). All pure scalar Rust.

pub const SR: u32 = 48_000;
pub const FRAME: usize = 480;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicPreset {
    Balanced,
    Keyboard,
    Quiet,
    Noisy,
}

impl MicPreset {
    pub fn name(self) -> &'static str {
        match self {
            Self::Balanced => "Cân bằng",
            Self::Keyboard => "Bàn phím cơ (lọc tiếng phím)",
            Self::Quiet => "Phòng yên",
            Self::Noisy => "Phòng ồn / nhiều tạp âm",
        }
    }
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Keyboard,
            2 => Self::Quiet,
            3 => Self::Noisy,
            _ => Self::Balanced,
        }
    }
    pub fn as_u32(self) -> u32 {
        match self {
            Self::Balanced => 0,
            Self::Keyboard => 1,
            Self::Quiet => 2,
            Self::Noisy => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoiseGate {
    Off,
    Light,
    Medium,
    Strong,
}

impl NoiseGate {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "Tắt",
            Self::Light => "Nhẹ (giữ giọng tự nhiên)",
            Self::Medium => "Vừa (khuyên dùng)",
            Self::Strong => "Mạnh (lọc nền ồn to)",
        }
    }
    pub fn from_u32(v: u32) -> Self {
        match v {
            0 => Self::Off,
            1 => Self::Light,
            3 => Self::Strong,
            _ => Self::Medium,
        }
    }
    pub fn as_u32(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Light => 1,
            Self::Medium => 2,
            Self::Strong => 3,
        }
    }
    pub fn threshold(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Light => 0.0020,
            Self::Medium => 0.0042,
            Self::Strong => 0.0085,
        }
    }
    pub fn hold_frames(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Light => 22,
            Self::Medium => 20,
            Self::Strong => 16,
        }
    }
    pub fn floor_gain(self) -> f32 {
        match self {
            Self::Off => 1.0,
            Self::Light => 0.063, // -24 dB
            Self::Medium => 0.016, // -36 dB
            Self::Strong => 0.004, // -48 dB
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceTone {
    Natural,
    Warm,
    Bright,
}

impl VoiceTone {
    pub fn name(self) -> &'static str {
        match self {
            Self::Natural => "Tự nhiên",
            Self::Warm => "Ấm & Đầy (Warm — trầm ấm, không mất giọng)",
            Self::Bright => "Sáng & Rõ chữ (Bright)",
        }
    }
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Warm,
            2 => Self::Bright,
            _ => Self::Natural,
        }
    }
    pub fn as_u32(self) -> u32 {
        match self {
            Self::Natural => 0,
            Self::Warm => 1,
            Self::Bright => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceLeveler {
    Off,
    Gentle,
    Broadcast,
}

impl VoiceLeveler {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "Tắt",
            Self::Gentle => "Nhẹ (tự nhiên)",
            Self::Broadcast => "Mạnh (livestream — giữ giọng đều)",
        }
    }
    pub fn from_u32(v: u32) -> Self {
        match v {
            0 => Self::Off,
            2 => Self::Broadcast,
            _ => Self::Gentle,
        }
    }
    pub fn as_u32(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Gentle => 1,
            Self::Broadcast => 2,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VoiceDspParams {
    pub preset: MicPreset,
    pub noise_gate: NoiseGate,
    pub tone: VoiceTone,
    pub leveler: VoiceLeveler,
    pub gain_db: f32,
    /// "Chỉ lấy giọng nói": bật RNNoise + VAD gate + lọc tiếng vỗ tay / kéo ghế.
    pub voice_only: bool,
    /// Ngưỡng xác suất giọng nói của RNNoise (0..1). VAD dưới ngưỡng -> đóng gate.
    pub vad_threshold: f32,
}

impl Default for VoiceDspParams {
    fn default() -> Self {
        Self {
            preset: MicPreset::Noisy,
            noise_gate: NoiseGate::Light,
            tone: VoiceTone::Warm,
            leveler: VoiceLeveler::Broadcast,
            gain_db: 12.0,
            voice_only: false,
            vad_threshold: 0.35,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTelemetry {
    pub gate_open: bool,
    pub gain_reduction_db: f32,
    pub limiter_db: f32,
    /// Xác suất giọng nói RNNoise 0..1 (khi bật "Chỉ lấy giọng nói").
    pub vad: f32,
    /// Đang trong khoảng có giọng nói (VAD mở).
    pub voice_open: bool,
}

pub fn sanitize_sample(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn flush_denormal_f64(x: f64) -> f64 {
    if !x.is_finite() || x.abs() < 1e-20 {
        0.0
    } else {
        x
    }
}

#[derive(Clone, Copy, Debug)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn bypass() -> Self {
        Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0, z1: 0.0, z2: 0.0 }
    }
    fn highpass(fs: f64, freq: f64, q: f64) -> Self {
        let w0 = std::f64::consts::TAU * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos_w0) * 0.5) / a0,
            b1: -(1.0 + cos_w0) / a0,
            b2: ((1.0 + cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }
    fn peaking(fs: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = std::f64::consts::TAU * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }
    fn highshelf(fs: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = std::f64::consts::TAU * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let beta = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) - (a - 1.0) * cos_w0 + beta;
        Self {
            b0: (a * ((a + 1.0) + (a - 1.0) * cos_w0 + beta)) / a0,
            b1: (-2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0)) / a0,
            b2: (a * ((a + 1.0) + (a - 1.0) * cos_w0 - beta)) / a0,
            a1: (2.0 * ((a - 1.0) - (a + 1.0) * cos_w0)) / a0,
            a2: ((a + 1.0) - (a - 1.0) * cos_w0 - beta) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }
    fn set_coeffs(&mut self, next: Self) {
        self.b0 = next.b0;
        self.b1 = next.b1;
        self.b2 = next.b2;
        self.a1 = next.a1;
        self.a2 = next.a2;
        self.z1 = flush_denormal_f64(self.z1);
        self.z2 = flush_denormal_f64(self.z2);
    }
    #[inline]
    fn step(&mut self, input: f32) -> f32 {
        let x = if input.is_finite() { f64::from(input.clamp(-1.0, 1.0)) } else { 0.0 };
        let z1 = flush_denormal_f64(self.z1);
        let z2 = flush_denormal_f64(self.z2);
        let y = flush_denormal_f64(self.b0 * x + z1);
        self.z1 = flush_denormal_f64(self.b1 * x - self.a1 * y + z2);
        self.z2 = flush_denormal_f64(self.b2 * x - self.a2 * y);
        y as f32
    }
}

pub struct VoiceChain {
    hpf: Biquad,
    eq1: Biquad,
    eq2: Biquad,
    eq3: Biquad,
    last_tone: VoiceTone,
    gate_gain: f32,
    gate_hold: usize,
    gate_open: bool,
    transient_gain: f32,
    transient_hf_base: f32,
    gain_lin_cur: f32,
    comp_env_db: f32,
    lim_gain: f32,
    last_gain_reduction_db: f32,
    last_limiter_db: f32,
    /// RNNoise denoiser (pure Rust, 48 kHz 480-sample frames). Created lazily once.
    rnnoise: Option<Box<nnnoiseless::DenoiseState<'static>>>,
    /// Smoothed RNNoise voice-activity probability.
    vad: f32,
    /// Consecutive frames where raw VAD was above the threshold (debounce).
    vad_hits: u32,
    /// VAD gate state: hold frames remaining while voice is open.
    voice_hold: usize,
    voice_open: bool,
    /// Impulse (clap / chair scrape) suppressor state.
    impulse_gain: f32,
    impulse_hold: usize,
    /// 1-frame delay buffer so RNNoise's first faded frame is skipped.
    rnnoise_started: bool,
}

impl VoiceChain {
    pub fn new(params: VoiceDspParams) -> Self {
        let mut chain = Self {
            hpf: Biquad::bypass(),
            eq1: Biquad::bypass(),
            eq2: Biquad::bypass(),
            eq3: Biquad::bypass(),
            last_tone: params.tone,
            gate_gain: params.noise_gate.floor_gain(),
            gate_hold: 0,
            gate_open: params.noise_gate == NoiseGate::Off,
            transient_gain: 1.0,
            transient_hf_base: 1e-4,
            gain_lin_cur: 10f32.powf(params.gain_db.clamp(-12.0, 20.0) / 20.0),
            comp_env_db: -60.0,
            lim_gain: 1.0,
            last_gain_reduction_db: 0.0,
            last_limiter_db: 0.0,
            rnnoise: None,
            vad: 0.0,
            vad_hits: 0,
            voice_hold: 0,
            voice_open: false,
            impulse_gain: 1.0,
            impulse_hold: 0,
            rnnoise_started: false,
        };
        chain.configure_tone(params.tone);
        chain
    }

    fn configure_tone(&mut self, tone: VoiceTone) {
        let fs = f64::from(SR);
        let q_bw = std::f64::consts::FRAC_1_SQRT_2;
        match tone {
            VoiceTone::Natural => {
                self.hpf.set_coeffs(Biquad::highpass(fs, 85.0, q_bw));
                self.eq1.set_coeffs(Biquad::bypass());
                self.eq2.set_coeffs(Biquad::bypass());
                self.eq3.set_coeffs(Biquad::bypass());
            }
            // Warm: ấm ở dải giọng (165 Hz) + giảm hơi "mud" 330 Hz + nhấc nhẹ không khí
            // (high-shelf 5.2 kHz +1.8 dB) để giọng không bị tối / mất chữ.
            VoiceTone::Warm => {
                self.hpf.set_coeffs(Biquad::highpass(fs, 75.0, q_bw));
                self.eq1.set_coeffs(Biquad::peaking(fs, 165.0, 0.9, 2.8));
                self.eq2.set_coeffs(Biquad::peaking(fs, 330.0, 1.4, -2.5));
                self.eq3.set_coeffs(Biquad::highshelf(fs, 5200.0, q_bw, 1.8));
            }
            VoiceTone::Bright => {
                self.hpf.set_coeffs(Biquad::highpass(fs, 95.0, q_bw));
                self.eq1.set_coeffs(Biquad::peaking(fs, 310.0, 1.3, -2.2));
                self.eq2.set_coeffs(Biquad::peaking(fs, 3400.0, 1.0, 3.2));
                self.eq3.set_coeffs(Biquad::highshelf(fs, 6500.0, q_bw, 2.0));
            }
        }
        self.last_tone = tone;
    }

    fn sync_tone(&mut self, tone: VoiceTone) {
        if tone != self.last_tone {
            self.configure_tone(tone);
        }
    }

    fn apply_hpf(&mut self, frame: &[f32; FRAME]) -> [f32; FRAME] {
        let mut out = *frame;
        for s in &mut out {
            *s = sanitize_sample(self.hpf.step(*s));
        }
        out
    }

    /// Keyboard preset: detects short high-frequency transients (mechanical key
    /// clicks) distinct from voiced speech and smoothly ducks them (~15% gain).
    fn apply_keyboard_transient_guard(&mut self, frame: &mut [f32; FRAME], preset: MicPreset) {
        if preset != MicPreset::Keyboard {
            self.transient_gain = 1.0;
            return;
        }
        if !self.transient_gain.is_finite() {
            self.transient_gain = 1.0;
        }
        if !self.transient_hf_base.is_finite() || self.transient_hf_base <= 0.0 {
            self.transient_hf_base = 1e-4;
        }
        let mut sq = 0.0_f32;
        let mut peak = 0.0_f32;
        let mut hf_sq = 0.0_f32;
        let mut prev = 0.0_f32;
        for (i, &s) in frame.iter().enumerate() {
            let c = sanitize_sample(s);
            sq += c * c;
            peak = peak.max(c.abs());
            if i > 0 {
                let d = c - prev;
                hf_sq += d * d;
            }
            prev = c;
        }
        let rms = (sq / FRAME as f32).sqrt();
        let hf_rms = (hf_sq / (FRAME - 1).max(1) as f32).sqrt();
        let is_transient = peak > 3.0 * rms.max(1e-4) && hf_rms > 1.8 * self.transient_hf_base.max(1e-4);
        let target = if is_transient {
            0.15
        } else {
            self.transient_hf_base = self.transient_hf_base * 0.92 + hf_rms.max(1e-5) * 0.08;
            1.0
        };
        let alpha = if is_transient { 0.85 } else { 0.06 };
        let prev_gain = self.transient_gain;
        self.transient_gain += (target - prev_gain) * alpha;
        if (prev_gain - 1.0).abs() > 1e-4 || (self.transient_gain - 1.0).abs() > 1e-4 {
            let ramp_len = if is_transient { 8.0 } else { FRAME as f32 };
            for (i, s) in frame.iter_mut().enumerate() {
                let frac = ((i + 1) as f32 / ramp_len).min(1.0);
                let g = prev_gain + (self.transient_gain - prev_gain) * frac;
                *s = sanitize_sample(*s * g);
            }
        }
    }

    fn apply_gate(&mut self, frame: &mut [f32; FRAME], gate: NoiseGate) {
        if gate == NoiseGate::Off {
            self.gate_gain = 1.0;
            self.gate_hold = 0;
            self.gate_open = true;
            return;
        }
        let floor = gate.floor_gain();
        if !self.gate_gain.is_finite() {
            self.gate_gain = floor;
        }
        let mut sq = 0.0_f32;
        for &s in frame.iter() {
            let c = sanitize_sample(s);
            sq += c * c;
        }
        let rms = (sq / FRAME as f32).sqrt();
        let rms_open = rms.is_finite() && rms > gate.threshold();
        let target = if rms_open {
            self.gate_hold = gate.hold_frames();
            self.gate_open = true;
            1.0
        } else if self.gate_hold > 0 {
            self.gate_hold -= 1;
            self.gate_open = true;
            1.0
        } else {
            self.gate_open = false;
            floor
        };
        // 3 ms attack, 85 ms release
        const ALPHA_ATT: f32 = 0.00692;
        const ALPHA_REL: f32 = 0.000245;
        let alpha = if target > self.gate_gain { ALPHA_ATT } else { ALPHA_REL };
        for s in frame.iter_mut() {
            self.gate_gain += (target - self.gate_gain) * alpha;
            *s = sanitize_sample(*s * self.gate_gain);
        }
    }

    fn apply_tone_gain_comp_limit(&mut self, frame: &mut [f32; FRAME], params: VoiceDspParams) {
        let target_gain_lin = if params.gain_db.is_finite() {
            10f32.powf(params.gain_db.clamp(-12.0, 20.0) / 20.0)
        } else {
            1.0
        };
        if !self.gain_lin_cur.is_finite() || self.gain_lin_cur <= 0.0 {
            self.gain_lin_cur = target_gain_lin;
        }
        if !self.comp_env_db.is_finite() {
            self.comp_env_db = -60.0;
        }
        if !self.lim_gain.is_finite() || self.lim_gain <= 0.0 {
            self.lim_gain = 1.0;
        }
        let use_eq = params.tone != VoiceTone::Natural;
        let (comp_on, thresh_db, ratio, comp_att, comp_rel, makeup_db) = match params.leveler {
            VoiceLeveler::Off => (false, 0.0_f32, 1.0_f32, 0.0_f32, 0.0_f32, 0.0_f32),
            VoiceLeveler::Gentle => (true, -18.0, 2.5, 0.00416, 0.000189, 2.5),
            VoiceLeveler::Broadcast => (true, -22.0, 4.0, 0.00692, 0.000231, 5.5),
        };
        const KNEE_DB: f32 = 6.0;
        const HALF_KNEE: f32 = KNEE_DB * 0.5;
        const LIM_THRESH: f32 = 0.944; // -0.5 dBFS
        const LIM_ATT: f32 = 0.0408;
        const LIM_REL: f32 = 0.00052;
        let gate_activity = if params.noise_gate == NoiseGate::Off {
            if self.comp_env_db > -52.0 { 1.0 } else { 0.0 }
        } else {
            ((self.gate_gain - 0.08) / 0.92).clamp(0.0, 1.0)
        };
        let mut gr_last = 0.0_f32;
        let mut lim_last_db = 0.0_f32;
        for s in frame.iter_mut() {
            let mut v = if s.is_finite() { *s } else { 0.0 };
            if use_eq {
                v = self.eq1.step(v);
                v = self.eq2.step(v);
                v = self.eq3.step(v);
            }
            self.gain_lin_cur += (target_gain_lin - self.gain_lin_cur) * 0.01;
            v *= self.gain_lin_cur;
            if comp_on {
                let in_db = 20.0 * v.abs().max(1e-7).log10();
                let alpha = if in_db > self.comp_env_db { comp_att } else { comp_rel };
                self.comp_env_db += (in_db - self.comp_env_db) * alpha;
                let over = self.comp_env_db - thresh_db;
                let gr_db = if over <= -HALF_KNEE {
                    0.0
                } else if over >= HALF_KNEE {
                    over * (1.0 - 1.0 / ratio)
                } else {
                    let t = over + HALF_KNEE;
                    (t * t) / (2.0 * KNEE_DB) * (1.0 - 1.0 / ratio)
                };
                gr_last = gr_db;
                let eff_makeup = makeup_db * gate_activity;
                v *= 10f32.powf((eff_makeup - gr_db) / 20.0);
            }
            let abs_v = v.abs();
            let desired_lim = if abs_v > LIM_THRESH { LIM_THRESH / abs_v } else { 1.0 };
            let lim_alpha = if desired_lim < self.lim_gain { LIM_ATT } else { LIM_REL };
            self.lim_gain += (desired_lim - self.lim_gain) * lim_alpha;
            lim_last_db = 20.0 * self.lim_gain.max(1e-6).log10();
            v *= self.lim_gain;
            if v.abs() > 0.95 {
                v = v.signum() * (0.95 + 0.04 * ((v.abs() - 0.95) * 25.0).tanh());
            }
            *s = sanitize_sample(v);
        }
        self.last_gain_reduction_db = gr_last;
        self.last_limiter_db = lim_last_db.min(0.0);
    }

    /// RNNoise denoise (neural, pure Rust) on a 480-sample mono frame.
    /// Input/output values are scaled to i16 range as nnnoiseless requires.
    /// Returns the RNNoise VAD probability (0..1).
    fn apply_rnnoise(&mut self, frame: &mut [f32; FRAME]) -> f32 {
        if self.rnnoise.is_none() {
            self.rnnoise = Some(nnnoiseless::DenoiseState::new());
            self.rnnoise_started = false;
        }
        let st = self.rnnoise.as_mut().unwrap();
        let mut inp = [0.0f32; FRAME];
        let mut out = [0.0f32; FRAME];
        let mut in_sq = 0.0f32;
        for i in 0..FRAME {
            in_sq += frame[i] * frame[i];
            inp[i] = frame[i] * 32767.0;
        }
        let in_rms = (in_sq / FRAME as f32).sqrt();
        let vad = st.process_frame(&mut out[..], &inp[..]);
        // First output frame is a fade-in artefact: keep dry input for it.
        let first = !self.rnnoise_started;
        self.rnnoise_started = true;
        if !first {
            // NN denoising can overshoot on non-stationary transients (claps, chair scrapes).
            // Never allow the enhanced frame to be louder than the dry frame (bounded gain).
            let mut out_sq = 0.0f32;
            for i in 0..FRAME {
                let v = out[i] / 32767.0;
                out_sq += v * v;
            }
            let out_rms = (out_sq / FRAME as f32).sqrt();
            let ceiling = (in_rms * 1.6).max(0.0005);
            let scale = if out_rms > ceiling && out_rms > 1e-9 {
                ceiling / out_rms
            } else {
                1.0
            };
            for i in 0..FRAME {
                frame[i] = sanitize_sample((out[i] / 32767.0) * scale);
            }
        }
        let _ = in_rms;
        vad.clamp(0.0, 1.0)
    }

    /// Suppress short broadband impulses like hand claps or chair scrapes: a step in
    /// total energy with little harmonic continuity. Speech is harmonic/voiced and
    /// has slower attack; an impulse is a fast attack (high crest factor in 10 ms)
    /// with broadband high-frequency energy. We duck by up to -24 dB with fast attack.
    fn apply_impulse_guard(&mut self, frame: &mut [f32; FRAME], voice_open: bool) {
        let mut sq = 0.0f32;
        let mut peak = 0.0f32;
        let mut diff_sq = 0.0f32;
        let mut prev = 0.0f32;
        for (i, &s) in frame.iter().enumerate() {
            let c = sanitize_sample(s);
            sq += c * c;
            peak = peak.max(c.abs());
            if i > 0 {
                let d = c - prev;
                diff_sq += d * d;
            }
            prev = c;
        }
        let rms = (sq / FRAME as f32).sqrt();
        let hf_rms = (diff_sq / (FRAME - 1).max(1) as f32).sqrt();
        // Clap / chair scrape: very high peak-to-RMS ratio with broadband high-frequency content.
        let crest = peak / rms.max(1e-5);
        // If the VAD says someone is clearly talking, a loud harmonic voice can also have
        // a high crest factor; only duck hard when voice is NOT confirmed, or when the
        // frame is extremely impulsive (clap).
        let impulse = (crest > 7.0 && hf_rms > 0.12 && peak > 0.05)
            || (!voice_open && crest > 4.0 && hf_rms > 0.06 && peak > 0.03);
        let target = if impulse { 0.063 } else { 1.0 }; // -24 dB
        let alpha = if impulse { 0.85 } else { 0.02 };
        self.impulse_gain += (target - self.impulse_gain) * alpha;
        if (self.impulse_gain - 1.0).abs() > 1e-3 {
            for s in frame.iter_mut() {
                *s = sanitize_sample(*s * self.impulse_gain);
            }
        }
        self.impulse_hold = if impulse { 3 } else { self.impulse_hold.saturating_sub(1) };
    }

    /// Process one 480-sample mono frame. Returns the cleaned frame + telemetry.
    pub fn process_frame(&mut self, frame: &mut [f32; FRAME], params: VoiceDspParams) -> FrameTelemetry {
        self.sync_tone(params.tone);
        *frame = self.apply_hpf(frame);
        if params.voice_only {
            // 1) Neural denoise + VAD.
            let vad = self.apply_rnnoise(frame);
            // Smooth VAD with fast attack / slower release.
            let a = if vad > self.vad { 0.55 } else { 0.18 };
            self.vad += (vad - self.vad) * a;
            // 2) VAD gate: only open when RNNoise believes there is speech for 2
            // consecutive frames (single-frame blips from claps/chair scrapes are ignored).
            let rms_now = {
                let mut sq = 0.0f32;
                for &s in frame.iter() {
                    sq += s * s;
                }
                (sq / FRAME as f32).sqrt()
            };
            let raw_above = vad >= params.vad_threshold && rms_now > 0.006;
            if raw_above {
                self.vad_hits = self.vad_hits.saturating_add(1);
            } else {
                self.vad_hits = 0;
            }
            let prob_open = self.vad >= params.vad_threshold && self.vad_hits >= 2;
            if prob_open {
                self.voice_hold = 18; // ~180 ms hangover keeps word tails
                self.voice_open = true;
            } else if self.voice_hold > 0 {
                self.voice_hold -= 1;
                self.voice_open = true;
            } else {
                self.voice_open = false;
            }
            // 3) Impulse guard for claps / chair scrapes.
            self.apply_impulse_guard(frame, self.voice_open);
            // 4) Voice-gate gain: fast attack ~4 ms, slower release ~90 ms, floor -42 dB.
            let vg_target = if self.voice_open { 1.0 } else { 0.008 };
            const VG_ATT: f32 = 0.0052;
            const VG_REL: f32 = 0.00023;
            let mut gain = self.gate_gain;
            if !self.voice_open {
                // Gate closed: do not let isolated transients punch through while closing.
                for s in frame.iter_mut() {
                    gain += (vg_target - gain) * VG_REL;
                    *s = sanitize_sample(*s * gain * self.impulse_gain);
                }
            } else {
                for s in frame.iter_mut() {
                    let a = if vg_target > gain { VG_ATT } else { VG_REL };
                    gain += (vg_target - gain) * a;
                    *s = sanitize_sample(*s * gain);
                }
            }
            self.gate_gain = gain;
            self.gate_open = self.voice_open;
            // 5) Tone/gain/compressor with broadcast makeup gated by VAD.
            self.apply_tone_gain_comp_limit(frame, params);
            return FrameTelemetry {
                gate_open: self.voice_open,
                gain_reduction_db: self.last_gain_reduction_db,
                limiter_db: self.last_limiter_db,
                vad: self.vad,
                voice_open: self.voice_open,
            };
        }
        self.apply_keyboard_transient_guard(frame, params.preset);
        if params.preset == MicPreset::Keyboard {
            // The keyboard preset also runs RNNoise lightly to clean broadband hiss.
            let _ = self.apply_rnnoise(frame);
        }
        self.apply_gate(frame, params.noise_gate);
        self.apply_tone_gain_comp_limit(frame, params);
        FrameTelemetry {
            gate_open: self.gate_open,
            gain_reduction_db: self.last_gain_reduction_db,
            limiter_db: self.last_limiter_db,
            vad: self.vad,
            voice_open: self.voice_open,
        }
    }

    /// Process interleaved stereo float PCM (any frame count) by folding to mono,
    /// running the chain in 480-frame blocks (zero-padding the final partial block)
    /// and writing the cleaned signal back to both L and R.
    pub fn process_stereo(&mut self, buf: &mut [f32], params: VoiceDspParams) -> FrameTelemetry {
        let mut tel = FrameTelemetry::default();
        let total_frames = buf.len() / 2;
        let mut f = 0usize;
        while f < total_frames {
            let n = (total_frames - f).min(FRAME);
            let mut mono = [0.0f32; FRAME];
            for i in 0..n {
                let l = buf[(f + i) * 2];
                let r = buf[(f + i) * 2 + 1];
                mono[i] = 0.5 * (l + r);
            }
            tel = self.process_frame(&mut mono, params);
            for i in 0..n {
                let v = mono[i];
                buf[(f + i) * 2] = v;
                buf[(f + i) * 2 + 1] = v;
            }
            f += n;
        }
        tel
    }
}

/// Convert a linear peak to dBFS (returns -90 for silence).
pub fn peak_to_db(peak: f32) -> f32 {
    if peak <= 1e-5 {
        -90.0
    } else {
        (20.0 * peak.log10()).clamp(-90.0, 0.0)
    }
}

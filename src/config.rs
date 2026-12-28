//! Router configuration (`%APPDATA%\TPAudioRouter\config.json`).
use crate::dsp::{MicPreset, NoiseGate, VoiceDspParams, VoiceLeveler, VoiceTone};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const PROFILE_COUNT: usize = 3;
/// Internal localhost TCP base port for the 3 tiktokTP profiles (`base + slot`).
pub const DEFAULT_PORT_BASE: u16 = 47610;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RouterConfig {
    /// Friendly substring of the physical microphone capture endpoint (e.g. "ME6S").
    pub mic_device: String,
    /// Optional physical monitoring output. Empty = no monitor.
    pub monitor_device: String,
    /// Voice chain: denoise preset (Balanced/Keyboard/Quiet/Noisy).
    pub preset: u32,
    /// Noise gate strength (0=Off, 1=Light, 2=Medium, 3=Strong).
    pub gate_level: u32,
    /// Voice tone (0=Natural, 1=Warm, 2=Bright).
    pub tone: u32,
    /// Voice leveler (0=Off, 1=Gentle, 2=Broadcast).
    pub leveler: u32,
    /// Mic gain in dB (-12..+20).
    pub mic_gain_db: f32,
    /// "Chỉ lấy giọng nói": RNNoise + VAD gate + lọc tiếng vỗ tay / kéo ghế.
    pub voice_only: bool,
    /// Ngưỡng xác suất giọng nói RNNoise (0.05..0.9).
    pub vad_threshold: f32,
    /// Per-profile LANStream audio volume (linear 0..2); index = slot-1.
    pub profile_gain: [f32; PROFILE_COUNT],
    /// Per-profile microphone volume (linear 0..2) mixed into that profile; index = slot-1.
    pub profile_mic_gain: [f32; PROFILE_COUNT],
    /// If true, mic is included in every profile (shared mic).
    pub mic_share: [bool; PROFILE_COUNT],
    /// If true, LANStream audio of the matching slot is included in that profile.
    pub lan_include: [bool; PROFILE_COUNT],
    /// Base TCP port for tiktokTP PCM sinks; profile slot N uses port_base + N.
    pub port_base: u16,
    /// Stream format sent to tiktokTP: 48000 Hz stereo f32le.
    pub sample_rate: u32,
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            mic_device: "ME6S".to_owned(),
            monitor_device: String::new(),
            preset: MicPreset::Noisy.as_u32(),
            gate_level: NoiseGate::Light.as_u32(),
            tone: VoiceTone::Warm.as_u32(),
            leveler: VoiceLeveler::Broadcast.as_u32(),
            mic_gain_db: 12.0,
            voice_only: true,
            vad_threshold: 0.35,
            profile_gain: [1.0, 1.0, 1.0],
            profile_mic_gain: [1.0, 1.0, 1.0],
            mic_share: [true, true, true],
            lan_include: [true, true, true],
            port_base: DEFAULT_PORT_BASE,
            sample_rate: 48_000,
        }
    }
}

impl RouterConfig {
    pub fn dsp_params(&self) -> VoiceDspParams {
        VoiceDspParams {
            preset: MicPreset::from_u32(self.preset),
            noise_gate: NoiseGate::from_u32(self.gate_level),
            tone: VoiceTone::from_u32(self.tone),
            leveler: VoiceLeveler::from_u32(self.leveler),
            gain_db: self.mic_gain_db,
            voice_only: self.voice_only,
            vad_threshold: self.vad_threshold,
        }
    }

    pub fn config_dir() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("TPAudioRouter")
    }

    pub fn path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    pub fn load() -> Self {
        match std::fs::read_to_string(Self::path()) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) {
        let _ = std::fs::create_dir_all(Self::config_dir());
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(Self::path(), json);
        }
    }

    pub fn port_for_slot(&self, slot: u8) -> u16 {
        self.port_base.saturating_add(slot as u16)
    }
}

/// Live-updatable DSP parameters shared between the GUI thread and the audio
/// mixer thread, so moving a slider takes effect immediately without restarting
/// the engine (and without saving to disk until the user clicks "Lưu cấu hình").
pub struct SharedDsp {
    pub preset: std::sync::atomic::AtomicU32,
    pub gate: std::sync::atomic::AtomicU32,
    pub tone: std::sync::atomic::AtomicU32,
    pub leveler: std::sync::atomic::AtomicU32,
    pub gain_db_bits: std::sync::atomic::AtomicU32,
    pub voice_only: std::sync::atomic::AtomicBool,
    pub vad_threshold_bits: std::sync::atomic::AtomicU32,
    /// Per-profile mixer settings, updated live from the GPUI without restarting audio.
    pub profile_gain_bits: [std::sync::atomic::AtomicU32; PROFILE_COUNT],
    pub profile_mic_gain_bits: [std::sync::atomic::AtomicU32; PROFILE_COUNT],
    pub mic_share: [std::sync::atomic::AtomicBool; PROFILE_COUNT],
    pub lan_include: [std::sync::atomic::AtomicBool; PROFILE_COUNT],
}

impl SharedDsp {
    pub fn from_config(cfg: &RouterConfig) -> Self {
        use std::sync::atomic::{AtomicBool, AtomicU32};
        Self {
            preset: AtomicU32::new(cfg.preset),
            gate: AtomicU32::new(cfg.gate_level),
            tone: AtomicU32::new(cfg.tone),
            leveler: AtomicU32::new(cfg.leveler),
            gain_db_bits: AtomicU32::new(cfg.mic_gain_db.to_bits()),
            voice_only: AtomicBool::new(cfg.voice_only),
            vad_threshold_bits: AtomicU32::new(cfg.vad_threshold.to_bits()),
            profile_gain_bits: [
                AtomicU32::new(cfg.profile_gain[0].to_bits()),
                AtomicU32::new(cfg.profile_gain[1].to_bits()),
                AtomicU32::new(cfg.profile_gain[2].to_bits()),
            ],
            profile_mic_gain_bits: [
                AtomicU32::new(cfg.profile_mic_gain[0].to_bits()),
                AtomicU32::new(cfg.profile_mic_gain[1].to_bits()),
                AtomicU32::new(cfg.profile_mic_gain[2].to_bits()),
            ],
            mic_share: [
                AtomicBool::new(cfg.mic_share[0]),
                AtomicBool::new(cfg.mic_share[1]),
                AtomicBool::new(cfg.mic_share[2]),
            ],
            lan_include: [
                AtomicBool::new(cfg.lan_include[0]),
                AtomicBool::new(cfg.lan_include[1]),
                AtomicBool::new(cfg.lan_include[2]),
            ],
        }
    }

    pub fn apply_config(&self, cfg: &RouterConfig) {
        use std::sync::atomic::Ordering;
        self.preset.store(cfg.preset, Ordering::Relaxed);
        self.gate.store(cfg.gate_level, Ordering::Relaxed);
        self.tone.store(cfg.tone, Ordering::Relaxed);
        self.leveler.store(cfg.leveler, Ordering::Relaxed);
        self.gain_db_bits.store(cfg.mic_gain_db.to_bits(), Ordering::Relaxed);
        self.voice_only.store(cfg.voice_only, Ordering::Relaxed);
        self.vad_threshold_bits.store(cfg.vad_threshold.to_bits(), Ordering::Relaxed);
        for i in 0..PROFILE_COUNT {
            self.profile_gain_bits[i].store(cfg.profile_gain[i].to_bits(), Ordering::Relaxed);
            self.profile_mic_gain_bits[i].store(cfg.profile_mic_gain[i].to_bits(), Ordering::Relaxed);
            self.mic_share[i].store(cfg.mic_share[i], Ordering::Relaxed);
            self.lan_include[i].store(cfg.lan_include[i], Ordering::Relaxed);
        }
    }

    pub fn profile_gain(&self, slot: usize) -> f32 {
        use std::sync::atomic::Ordering;
        f32::from_bits(self.profile_gain_bits[slot].load(Ordering::Relaxed)).clamp(0.0, 2.0)
    }

    pub fn profile_mic_gain(&self, slot: usize) -> f32 {
        use std::sync::atomic::Ordering;
        f32::from_bits(self.profile_mic_gain_bits[slot].load(Ordering::Relaxed)).clamp(0.0, 2.0)
    }

    pub fn mic_share(&self, slot: usize) -> bool {
        use std::sync::atomic::Ordering;
        self.mic_share[slot].load(Ordering::Relaxed)
    }

    pub fn lan_include(&self, slot: usize) -> bool {
        use std::sync::atomic::Ordering;
        self.lan_include[slot].load(Ordering::Relaxed)
    }

    pub fn params(&self) -> VoiceDspParams {
        use std::sync::atomic::Ordering;
        VoiceDspParams {
            preset: MicPreset::from_u32(self.preset.load(Ordering::Relaxed)),
            noise_gate: NoiseGate::from_u32(self.gate.load(Ordering::Relaxed)),
            tone: VoiceTone::from_u32(self.tone.load(Ordering::Relaxed)),
            leveler: VoiceLeveler::from_u32(self.leveler.load(Ordering::Relaxed)),
            gain_db: f32::from_bits(self.gain_db_bits.load(Ordering::Relaxed)),
            voice_only: self.voice_only.load(Ordering::Relaxed),
            vad_threshold: f32::from_bits(self.vad_threshold_bits.load(Ordering::Relaxed)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_profile_settings_follow_config() {
        let mut cfg = RouterConfig::default();
        cfg.profile_gain = [0.75, 1.25, 2.0];
        cfg.profile_mic_gain = [1.2, 0.8, 1.5];
        cfg.mic_share = [false, true, false];
        cfg.lan_include = [true, false, true];

        let shared = SharedDsp::from_config(&cfg);
        assert_eq!(shared.profile_gain(0), 0.75);
        assert_eq!(shared.profile_mic_gain(0), 1.2);
        assert!(!shared.mic_share(0));
        assert!(shared.lan_include(0));
        assert!(!shared.lan_include(1));

        // Live change from the UI applies immediately without restarting audio.
        cfg.profile_gain[1] = 0.5;
        cfg.profile_mic_gain[1] = 0.6;
        cfg.mic_share[2] = true;
        cfg.lan_include[1] = true;
        shared.apply_config(&cfg);

        assert_eq!(shared.profile_gain(1), 0.5);
        assert_eq!(shared.profile_mic_gain(1), 0.6);
        assert!(shared.mic_share(2));
        assert!(shared.lan_include(1));
    }
}

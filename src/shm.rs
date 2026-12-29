//! Direct reader for LANStream's PCM ring shared memory (`Local\LANStream_VCam_Audio_v1[ _p2|_p3]`).
//!
//! Layout is fixed by `lanstream/crates/shm/src/lib.rs`:
//!   AudioShmHeader (64 bytes): magic u32, state u32, write_frame_pos u64, heartbeat_ms u64,
//!                              sample_rate u32, channels u32, vcam_mute_hb_ms u64, reserved [u64;3]
//!   Ring: 65_536 stereo i16 frames (48 kHz).
//! When a slot is live, the ring receives the LANStream capture audio (tap DLL). When idle the
//! header heartbeat is stale and the reader outputs silence.

#![allow(non_snake_case, dead_code)]
use std::ffi::c_void;
use std::ptr::null;

pub const AUDIO_SHM_BASE: &str = "Local\\LANStream_VCam_Audio_v1";
pub const AUDIO_MAGIC: u32 = 0x4C53_4131; // "LSA1"
pub const STATE_STREAMING: u32 = 1;
pub const HEADER_BYTES: usize = 64;
pub const AUDIO_RING_FRAMES: usize = 65_536;
pub const AUDIO_SHM_TOTAL_BYTES: usize = HEADER_BYTES + AUDIO_RING_FRAMES * 4;
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
const HEARTBEAT_TIMEOUT_MS: u64 = 1_800;
const VCAM_MUTE_TIMEOUT_MS: u64 = 2_500;

const FILE_MAP_ALL_ACCESS: u32 = 0x000F_001F;
const PAGE_READWRITE: u32 = 0x04;
const INVALID_HANDLE_VALUE: isize = -1;

#[link(name = "kernel32")]
extern "system" {
    fn OpenFileMappingW(dwDesiredAccess: u32, bInheritHandle: i32, lpName: *const u16) -> *mut c_void;
    fn CreateFileMappingW(
        hFile: *mut c_void,
        lpFileMappingAttributes: *const c_void,
        flProtect: u32,
        dwMaximumSizeHigh: u32,
        dwMaximumSizeLow: u32,
        lpName: *const u16,
    ) -> *mut c_void;
    fn MapViewOfFile(
        hFileMappingObject: *mut c_void,
        dwDesiredAccess: u32,
        dwFileOffsetHigh: u32,
        dwFileOffsetLow: u32,
        dwNumberOfBytesToMap: usize,
    ) -> *mut c_void;
    fn UnmapViewOfFile(lpBaseAddress: *const c_void) -> i32;
    fn CloseHandle(hObject: *mut c_void) -> i32;
    fn GetTickCount64() -> u64;
    fn GetLastError() -> u32;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn now_tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// One LANStream profile audio slot.
pub struct LanAudioSlot {
    name: String,
    map: *mut c_void,
    base: *mut u8,
    cursor: u64,
    primed: bool,
    extra_blocks: u64,
    steady: u32,
    last_lr: [f32; 2],
    /// last output frames (stereo) for metering
    pub last_peak: f32,
    pub last_active: bool,
    pub underruns: u64,
    pub resyncs: u64,
}

unsafe impl Send for LanAudioSlot {}

impl LanAudioSlot {
    /// slot 1 -> legacy name, slot 2 -> `_p2`, slot 3 -> `_p3`.
    pub fn open(slot: u8) -> Result<Self, String> {
        let suffix = match slot {
            1 => String::new(),
            2 => "_p2".to_owned(),
            3 => "_p3".to_owned(),
            _ => return Err(format!("slot không hợp lệ: {slot}")),
        };
        let name = format!("{AUDIO_SHM_BASE}{suffix}");
        let wide = to_wide(&name);
        let mut handle = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, wide.as_ptr()) };
        let mut existed = true;
        if handle.is_null() {
            existed = false;
            handle = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE as *mut c_void,
                    null(),
                    PAGE_READWRITE,
                    0,
                    AUDIO_SHM_TOTAL_BYTES as u32,
                    wide.as_ptr(),
                )
            };
        }
        if handle.is_null() {
            return Err(format!(
                "Không mở được shared memory {name} (err={})",
                unsafe { GetLastError() }
            ));
        }
        let base = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, AUDIO_SHM_TOTAL_BYTES) } as *mut u8;
        if base.is_null() {
            unsafe { CloseHandle(handle) };
            return Err(format!("MapViewOfFile thất bại cho {name}"));
        }
        if !existed {
            // Newly created zero page: initialize the header magic so it is recognisable.
            unsafe {
                *(base as *const u32).cast_mut() = AUDIO_MAGIC;
            }
        }
        Ok(Self {
            name,
            map: handle,
            base,
            cursor: 0,
            primed: false,
            extra_blocks: 0, steady: 0,
            last_lr: [0.0, 0.0],
            last_peak: 0.0,
            last_active: false,
            underruns: 0,
            resyncs: 0,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    #[inline]
    fn r_u32(&self, off: usize) -> u32 {
        unsafe { *(self.base.add(off) as *const u32) }
    }
    #[inline]
    fn r_u64(&self, off: usize) -> u64 {
        unsafe { *(self.base.add(off) as *const u64) }
    }
    #[inline]
    fn w_u64(&self, off: usize, v: u64) {
        unsafe { *(self.base.add(off) as *mut u64) = v }
    }

    /// Keep the DirectShow Capture Card audio pin muted while this router consumes the audio.
    pub fn pin_mute(&mut self) {
        let tick = now_tick_ms().max(1);
        self.w_u64(32, tick);
    }

    pub fn pin_unmute(&mut self) {
        self.w_u64(32, 0);
    }

    fn reset_smooth(&mut self) {
        self.primed = false;
        self.cursor = 0;
        self.underruns = 0;
        self.resyncs = 0;
        self.extra_blocks = 0; self.steady = 0;
    }

    /// Read exactly `out_stereo.len() / 2` frames (stereo, 48 kHz) with cushion priming and fade
    /// concealment. Returns whether live capture audio was present.
    pub fn read(&mut self, out_stereo: &mut [f32]) -> bool {
        let frames = out_stereo.len() / 2;
        if frames == 0 {
            return false;
        }
        let magic = self.r_u32(0);
        let state = self.r_u32(4);
        let write_pos = self.r_u64(8);
        let hb = self.r_u64(16);
        let now = now_tick_ms();
        let live = magic == AUDIO_MAGIC
            && state == STATE_STREAMING
            && write_pos > 0
            && hb != 0
            && now.saturating_sub(hb) <= HEARTBEAT_TIMEOUT_MS;
        if !live {
            // Fade out whatever residue remained, then silence.
            self.fade_fill(out_stereo);
            self.reset_smooth();
            self.last_active = false;
            self.last_peak = 0.0;
            return false;
        }
        // Add 10 ms per underrun (at most 40 ms extra); unwind after stable playback.
        let extra = self.extra_blocks * 480;
        let target_cushion = (frames as u64 + 960 + extra).min(AUDIO_RING_FRAMES as u64 / 2);
        let prime_threshold = (frames as u64 + 720 + extra).min(AUDIO_RING_FRAMES as u64 / 2);
        let max_lag = (frames as u64 * 3 + 2_400 + extra).clamp(target_cushion + 480, AUDIO_RING_FRAMES as u64 - 960);
        if self.cursor == 0 || self.cursor > write_pos || write_pos.saturating_sub(self.cursor) > max_lag {
            if self.cursor != 0 && write_pos.saturating_sub(self.cursor) > max_lag {
                self.resyncs += 1;
            }
            self.cursor = write_pos.saturating_sub(target_cushion);
            self.primed = write_pos.saturating_sub(self.cursor) >= prime_threshold;
        }
        let avail = (write_pos - self.cursor) as usize;
        if !self.primed {
            if avail < prime_threshold as usize {
                self.fade_fill(out_stereo);
                self.last_active = true;
                self.last_peak = self.last_lr[0].abs().max(self.last_lr[1].abs());
                return true;
            }
            self.primed = true;
        }
        self.last_active = true;
        if avail >= frames {
            self.copy_ring(self.cursor, &mut out_stereo[..frames * 2], frames);
            self.cursor += frames as u64;
            self.steady = self.steady.saturating_add(1);
            if self.extra_blocks>0 && self.steady>=1500 {
                self.extra_blocks-=1;
                self.steady=0;
            }
            let li = (frames - 1) * 2;
            self.last_lr = [out_stereo[li], out_stereo[li + 1]];
            self.compute_peak(out_stereo, frames);
            true
        } else {
            if avail > 0 {
                self.copy_ring(self.cursor, &mut out_stereo[..avail * 2], avail);
                let li = (avail - 1) * 2;
                self.last_lr = [out_stereo[li], out_stereo[li + 1]];
            }
            self.fade_fill_tail(out_stereo, avail * 2);
            self.cursor += avail as u64;
            self.underruns += 1;
            self.extra_blocks = (self.extra_blocks + 1).min(4);
            self.steady=0;
            self.primed = false;
            self.compute_peak(out_stereo, frames);
            true
        }
    }

    fn compute_peak(&mut self, samples: &[f32], _frames: usize) {
        let mut pk = 0.0f32;
        for &s in samples {
            let a = s.abs();
            if a > pk {
                pk = a;
            }
        }
        self.last_peak = pk.min(1.0);
    }

    fn copy_ring(&self, start_cursor: u64, out: &mut [f32], frames: usize) {
        let ring_base = unsafe { self.base.add(HEADER_BYTES) as *const i16 };
        let mut dst_frame = 0usize;
        let mut rem = frames;
        let mut cur = start_cursor;
        while rem > 0 {
            let ring_idx = (cur as usize) % AUDIO_RING_FRAMES;
            let chunk = rem.min(AUDIO_RING_FRAMES - ring_idx);
            let src = unsafe { ring_base.add(ring_idx * 2) };
            for i in 0..chunk {
                let l = unsafe { *src.add(i * 2) } as f32 / 32768.0;
                let r = unsafe { *src.add(i * 2 + 1) } as f32 / 32768.0;
                out[(dst_frame + i) * 2] = l;
                out[(dst_frame + i) * 2 + 1] = r;
            }
            dst_frame += chunk;
            cur += chunk as u64;
            rem -= chunk;
        }
    }

    /// Fade from last sample pair to zero across the whole buffer.
    fn fade_fill(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        let start = self.last_lr;
        let gain_start = 0.0f32;
        // If there was signal, start at its decaying level; else all zero.
        let amp = start[0].abs().max(start[1].abs());
        if amp < 1e-5 || frames == 0 {
            out.fill(0.0);
            self.last_lr = [0.0, 0.0];
            return;
        }
        let _ = gain_start;
        for i in 0..frames {
            let k = 1.0 - (i as f32 + 1.0) / (frames as f32);
            out[i * 2] = start[0] * k;
            out[i * 2 + 1] = start[1] * k;
        }
        self.last_lr = [0.0, 0.0];
    }

    /// Fade from `valid_samples` onwards in `out` down to zero.
    fn fade_fill_tail(&mut self, out: &mut [f32], valid_samples: usize) {
        let total = out.len();
        if valid_samples >= total {
            return;
        }
        let lr = self.last_lr;
        let rem_frames = (total - valid_samples) / 2;
        for i in 0..rem_frames {
            let k = 1.0 - (i as f32 + 1.0) / (rem_frames as f32);
            let idx = valid_samples + i * 2;
            out[idx] = lr[0] * k;
            out[idx + 1] = lr[1] * k;
        }
        self.last_lr = [0.0, 0.0];
    }
}

impl Drop for LanAudioSlot {
    fn drop(&mut self) {
        // Leave the vcam pin muted heartbeat to expire naturally; clear it immediately.
        if !self.base.is_null() {
            self.w_u64(32, 0);
        }
        if !self.base.is_null() {
            unsafe { UnmapViewOfFile(self.base as *const c_void) };
        }
        if !self.map.is_null() {
            unsafe { CloseHandle(self.map) };
        }
    }
}

/// Convenience helper for tests: returns true if a slot mapping currently has a fresh heartbeat.
pub fn probe_slot_live(slot: u8) -> bool {
    match LanAudioSlot::open(slot) {
        Ok(s) => {
            let magic = s.r_u32(0);
            let state = s.r_u32(4);
            let wp = s.r_u64(8);
            let hb = s.r_u64(16);
            let now = now_tick_ms();
            magic == AUDIO_MAGIC && state == STATE_STREAMING && wp > 0 && hb != 0 && now.saturating_sub(hb) <= HEARTBEAT_TIMEOUT_MS
        }
        Err(_) => false,
    }
}

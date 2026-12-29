// Compensate only the receiver video queue. Never delay the microphone.
const CAP: usize = 2401;
pub(super) struct GameDelay {
    history: Vec<[f32; 2]>,
    cursor: usize,
    delay: usize,
    active: bool,
}

impl Default for GameDelay {
    fn default() -> Self {
        Self {
            history: vec![[0.; 2]; CAP],
            cursor: 0,
            delay: 0,
            active: false,
        }
    }
}

pub(super) fn reserve(file: &std::path::Path) -> u32 {
    let read = || -> Option<u32> {
        if file
            .metadata()
            .ok()?
            .modified()
            .ok()?
            .elapsed()
            .ok()?
            .as_secs()
            >= 4
        {
            return None;
        }
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        if v["video"] != true {
            return None;
        }
        Some(v["reserveFrames"].as_u64()?.min(3) as u32)
    };
    read().unwrap_or(0)
}

impl GameDelay {
    pub(super) fn process(&mut self, stereo: &mut [f32], active: bool, frames: u32) {
        if !active {
            if self.active {
                self.history.fill([0.; 2]);
            }
            self.active = false;
            return;
        }
        let target = frames.min(3) as usize * 800; // 48 kHz / 60 fps
        if !self.active {
            self.delay = target;
        }
        self.active = true;
        // Slew by <= 8 samples per 10 ms. Interpolate instead of dropping an audio block.
        let next = target.clamp(self.delay.saturating_sub(8), self.delay + 8);
        let count = (stereo.len() / 2).max(1) as f32;
        for (i, pair) in stereo.chunks_exact_mut(2).enumerate() {
            self.history[self.cursor] = [pair[0], pair[1]];
            let lag =
                self.delay as f32 + (next as f32 - self.delay as f32) * ((i + 1) as f32 / count);
            let idx = (self.cursor + CAP - lag as usize) % CAP;
            let a = self.history[idx];
            let b = self.history[(idx + CAP - 1) % CAP];
            for c in 0..2 {
                pair[c] = a[c] + (b[c] - a[c]) * lag.fract();
            }
            self.cursor = (self.cursor + 1) % CAP;
        }
        self.delay = next;
    }
}

#[test]
fn exact_stereo_delay_reset_and_slew() {
    let mut delay = GameDelay::default();
    let mut data = vec![0.; 5000];
    data[..2].copy_from_slice(&[0.5, -0.25]);
    delay.process(&mut data, true, 99);
    assert_eq!(&data[4800..4802], &[0.5, -0.25]);
    assert!(data[..4800].iter().all(|&v| v == 0.));
    delay.process(&mut data, true, 0);
    assert_eq!(delay.delay, 2392);
    delay.process(&mut data, false, 0);
    data.fill(0.);
    delay.process(&mut data, true, 1);
    assert!(data.iter().all(|&v| v == 0.));
}

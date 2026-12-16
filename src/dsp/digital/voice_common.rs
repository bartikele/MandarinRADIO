//! Shared DSP primitives for Native Pure-Rust Digital Voice Decoders
//! (DMR, P25 Phase 1, NXDN48/96, YSF C4FM, M17, D-STAR).

use std::collections::VecDeque;
use std::f32::consts::PI;

pub const VOICE_SAMPLE_RATE: f32 = 48_000.0;

/// Maps a 2-bit C4FM/4FSK dibit to ideal symbol deviation level
/// (standard for DMR, P25, NXDN, YSF, M17):
/// `01 -> +3`, `00 -> +1`, `10 -> -1`, `11 -> -3`
#[inline]
pub fn dibit_to_symbol(d: u8) -> f32 {
    match d & 3 {
        1 => 3.0,
        0 => 1.0,
        2 => -1.0,
        _ => -3.0,
    }
}

/// Hard-slices a normalized 4FSK symbol (`-3, -1, +1, +3`) back to its 2-bit dibit.
#[inline]
pub fn symbol_to_dibit(x: f32) -> u8 {
    if x >= 2.0 {
        1 // 01 (+3)
    } else if x >= 0.0 {
        0 // 00 (+1)
    } else if x >= -2.0 {
        2 // 10 (-1)
    } else {
        3 // 11 (-3)
    }
}

/// Converts a slice of normalized 4FSK symbols into soft LLRs (`i8`)
/// matching `blip25-vocoder` convention (`s > 0 => bit 1`, `s <= 0 => bit 0`).
#[inline]
pub fn symbol_to_soft_pair(x: f32) -> (i8, i8) {
    // Bit 1 (MSB): 0 for {+3, +1}, 1 for {-1, -3} -> LLR = -x
    let b1 = (-x * 40.0).round().clamp(-127.0, 127.0) as i8;
    // Bit 0 (LSB): 1 for {+3, -3}, 0 for {+1, -1} -> LLR = |x| - 2.0
    let b0 = ((x.abs() - 2.0) * 60.0).round().clamp(-127.0, 127.0) as i8;
    (if b1 == 0 { -1 } else { b1 }, if b0 == 0 { -1 } else { b0 })
}

/// Configurable Root Raised Cosine matched filter for 4FSK / C4FM at 48 kSPS.
pub struct RrcFilter {
    taps: Vec<f32>,
    buf: Vec<f32>,
    pos: usize,
}

impl RrcFilter {
    pub fn new(sps: usize, beta: f32, span_syms: usize) -> Self {
        let n = span_syms * sps + 1;
        let half = (n / 2) as isize;
        let sps_f = sps as f32;
        let mut taps = vec![0.0f32; n];
        let mut sum = 0.0f32;
        for i in 0..n {
            let t = (i as isize - half) as f32 / sps_f;
            let val = if t.abs() < 1e-6 {
                1.0 - beta + 4.0 * beta / PI
            } else if ((4.0 * beta * t).abs() - 1.0).abs() < 1e-5 {
                (beta / 2.0f32.sqrt())
                    * ((1.0 + 2.0 / PI) * (PI / (4.0 * beta)).sin()
                        + (1.0 - 2.0 / PI) * (PI / (4.0 * beta)).cos())
            } else {
                let num = (PI * t * (1.0 - beta)).sin()
                    + 4.0 * beta * t * (PI * t * (1.0 + beta)).cos();
                let den = PI * t * (1.0 - (4.0 * beta * t).powi(2));
                num / den
            };
            taps[i] = val;
            sum += val;
        }
        if sum.abs() > 1e-6 {
            for v in &mut taps {
                *v /= sum;
            }
        }
        Self {
            taps,
            buf: vec![0.0; n],
            pos: 0,
        }
    }

    pub fn reset(&mut self) {
        self.buf.fill(0.0);
        self.pos = 0;
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let len = self.taps.len();
        self.buf[self.pos] = x;
        let mut acc = 0.0f32;
        let mut idx = self.pos;
        for &tap in &self.taps {
            acc += self.buf[idx] * tap;
            if idx == 0 {
                idx = len - 1;
            } else {
                idx -= 1;
            }
        }
        self.pos += 1;
        if self.pos == len {
            self.pos = 0;
        }
        acc
    }
}

/// 2-pole Butterworth 3.4 kHz audio low-pass at 48 kHz for crisp 8 -> 48 kHz voice upsampling.
pub struct AudioLpf48k {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl AudioLpf48k {
    pub fn new(cutoff_hz: f32) -> Self {
        let w0 = 2.0 * PI * cutoff_hz / VOICE_SAMPLE_RATE;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * 0.70710678);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - c) * 0.5) / a0,
            b1: (1.0 - c) / a0,
            b2: ((1.0 - c) * 0.5) / a0,
            a1: (-2.0 * c) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Jitter-buffered 8 kHz -> 48 kHz voice audio output stage.
/// Eliminates block-boundary silence chops across 20/40/60/80/100/180 ms digital voice bursts.
pub struct VoiceAudioOut {
    prev_8k: f32,
    lpf: AudioLpf48k,
    queue: VecDeque<f32>,
    primed: bool,
    prime_samples: usize,
}

impl VoiceAudioOut {
    pub fn new(prime_ms: usize) -> Self {
        Self {
            prev_8k: 0.0,
            lpf: AudioLpf48k::new(3400.0),
            queue: VecDeque::with_capacity(16384),
            primed: false,
            prime_samples: (prime_ms * 48).clamp(960, 4800),
        }
    }

    pub fn reset(&mut self) {
        self.prev_8k = 0.0;
        self.lpf.reset();
        self.queue.clear();
        self.primed = false;
    }

    /// Push a slice of 8 kHz `i16` vocoder speech samples (e.g. 160 samples = 20 ms)
    /// and upsample 6x to 48 kHz with linear interpolation + 3.4 kHz Butterworth LPF.
    pub fn push_8k(&mut self, pcm_8k: &[i16]) {
        let mut prev = self.prev_8k;
        for &s16 in pcm_8k {
            let cur = s16 as f32;
            let step = (cur - prev) / 6.0;
            for k in 1..=6 {
                let interp = prev + step * (k as f32);
                let filtered = self.lpf.process(interp);
                self.queue.push_back(filtered);
            }
            prev = cur;
        }
        self.prev_8k = prev;
    }

    /// Drain exactly `out_len` 48 kHz PCM samples (scaled by `volume`),
    /// outputting clean silence when no decoded voice is queued.
    pub fn drain_48k(&mut self, out_len: usize, volume: f32) -> Vec<i16> {
        if !self.primed && self.queue.len() >= self.prime_samples {
            self.primed = true;
        }
        let gain = (volume * 1.55).clamp(0.0, 3.2);
        let mut pcm_out = Vec::with_capacity(out_len);
        for _ in 0..out_len {
            if self.primed {
                if let Some(v) = self.queue.pop_front() {
                    pcm_out.push((v * gain).clamp(-32768.0, 32767.0) as i16);
                } else {
                    self.primed = false;
                    pcm_out.push(0);
                }
            } else {
                pcm_out.push(0);
            }
        }
        // Keep maximum latency tight (~280 ms)
        if self.queue.len() > 13_440 {
            let drop_n = self.queue.len() - 4_800;
            self.queue.drain(0..drop_n);
        }
        pcm_out
    }
}

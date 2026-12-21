//! Shared DSP primitives for Native Pure-Rust Digital Voice Decoders
//! (DMR, P25 Phase 1, NXDN48/96, YSF C4FM, M17, D-STAR).
//!
//! Includes a toggleable **Digital Voice De-Robotizer & Naturalizer** (Catmull-Rom cubic 8 -> 48 kHz
//! upsampling, 4th-order 3.15 kHz reconstruction LPF, warm 210 Hz chest shelf, -4.5 dB @ 2.85 kHz
//! anti-metallic notch, +2.0 dB @ 1.35 kHz vocal clarity, smooth RMS voice compressor, soft limiter,
//! and 0..+24 dB digital gain boost).

use blip25_vocoder::enhancement::{Biquad as VocoderBiquad, ClassicalConfig, EnhancementMode};
use std::collections::VecDeque;
use std::f32::consts::PI;

use crate::dsp::Biquad;

pub const VOICE_SAMPLE_RATE: f32 = 48_000.0;

/// Live user-toggleable audio processing parameters passed into all digital voice decoders.
#[derive(Debug, Clone, Copy)]
pub struct VoiceAudioParams {
    pub volume: f32,
    pub audio_gain_db: f32, // 0.0 .. +24.0 dB digital boost
    pub voice_enhance: bool, // De-Robotizer / Warm Vocal Naturalizer EQ
    pub audio_comp: bool,    // Broadcast RMS Voice Compressor & Soft Limiter
}

impl Default for VoiceAudioParams {
    fn default() -> Self {
        Self {
            volume: 1.0,
            audio_gain_db: 0.0,
            voice_enhance: true,
            audio_comp: true,
        }
    }
}

/// Returns a crystal-clear, natural `blip25-vocoder` post-decode configuration:
/// gentle 105 Hz sub-rumble cut, smooth 8 ms fade after concealed frames (zero clicks/chops).
pub fn warm_vocoder_enhancement() -> EnhancementMode {
    EnhancementMode::Classical(ClassicalConfig {
        biquads: [
            Some(VocoderBiquad::high_pass(8_000.0, 105.0, 0.707)),
            None,
        ],
        compressor: None,
        // 8 ms raised-cosine fade-in after concealed frames removes clicks & chop artifacts
        boundary_fade_samples: 64,
        output_gain_db: 0.0,
    })
}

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

/// Converts a normalized 4FSK symbol into a pair of soft LLRs (`i8`)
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

/// Jitter-buffered 8 kHz -> 48 kHz digital voice output stage with Catmull-Rom cubic upsampling,
/// 4th-order anti-alias reconstruction LPF, and toggleable De-Robotizer EQ + Voice Compressor.
pub struct VoiceAudioOut {
    // 4-point history for smooth Catmull-Rom cubic interpolation (eliminates linear-interp buzz!)
    h0: f32,
    h1: f32,
    h2: f32,
    // 4th-order Butterworth reconstruction LPF (2 cascaded biquads @ 3.4 kHz)
    recon_lpf1: Biquad,
    recon_lpf2: Biquad,
    // Studio Digital Voice De-Robotizer & Crystal Speech EQ chain (at 48 kHz)
    hpf_105_a: Biquad,
    hpf_105_b: Biquad,
    warm_shelf: Biquad,    // +2.4 dB @ 190 Hz (natural human chest fullness without boom)
    boxy_dip: Biquad,      // -1.8 dB @ 520 Hz (removes muffled telephone boxiness)
    presence_eq: Biquad,   // +2.6 dB @ 1650 Hz (crisp consonant & vocal intelligibility)
    derobot_cut: Biquad,   // -4.2 dB @ 3050 Hz (eliminates metallic AMBE/MBE tin-can buzz)
    smooth_lpf: Biquad,    // 3.30 kHz silky top-end roll-off
    // Click-free start/stop fade & smooth RMS Compressor / Leveler state
    fade_gain: f32,
    comp_env: f32,
    queue: VecDeque<f32>,
    primed: bool,
    prime_samples: usize,
}

impl VoiceAudioOut {
    pub fn new(prime_ms: usize) -> Self {
        Self {
            h0: 0.0,
            h1: 0.0,
            h2: 0.0,
            recon_lpf1: Biquad::lowpass(VOICE_SAMPLE_RATE, 3_450.0, 0.5412),
            recon_lpf2: Biquad::lowpass(VOICE_SAMPLE_RATE, 3_450.0, 1.3066),
            hpf_105_a: Biquad::highpass(VOICE_SAMPLE_RATE, 105.0, 0.5412),
            hpf_105_b: Biquad::highpass(VOICE_SAMPLE_RATE, 105.0, 1.3066),
            warm_shelf: Biquad::low_shelf(VOICE_SAMPLE_RATE, 190.0, 2.4),
            boxy_dip: Biquad::peaking_eq(VOICE_SAMPLE_RATE, 520.0, 1.2, -1.8),
            presence_eq: Biquad::peaking_eq(VOICE_SAMPLE_RATE, 1_650.0, 1.0, 2.6),
            derobot_cut: Biquad::peaking_eq(VOICE_SAMPLE_RATE, 3_050.0, 1.4, -4.2),
            smooth_lpf: Biquad::lowpass(VOICE_SAMPLE_RATE, 3_300.0, 0.707),
            fade_gain: 0.0,
            comp_env: 0.10,
            queue: VecDeque::with_capacity(16384),
            primed: false,
            prime_samples: (prime_ms * 48).clamp(960, 4800),
        }
    }

    pub fn reset(&mut self) {
        self.h0 = 0.0;
        self.h1 = 0.0;
        self.h2 = 0.0;
        self.recon_lpf1 = Biquad::lowpass(VOICE_SAMPLE_RATE, 3_450.0, 0.5412);
        self.recon_lpf2 = Biquad::lowpass(VOICE_SAMPLE_RATE, 3_450.0, 1.3066);
        self.hpf_105_a = Biquad::highpass(VOICE_SAMPLE_RATE, 105.0, 0.5412);
        self.hpf_105_b = Biquad::highpass(VOICE_SAMPLE_RATE, 105.0, 1.3066);
        self.warm_shelf = Biquad::low_shelf(VOICE_SAMPLE_RATE, 190.0, 2.4);
        self.boxy_dip = Biquad::peaking_eq(VOICE_SAMPLE_RATE, 520.0, 1.2, -1.8);
        self.presence_eq = Biquad::peaking_eq(VOICE_SAMPLE_RATE, 1_650.0, 1.0, 2.6);
        self.derobot_cut = Biquad::peaking_eq(VOICE_SAMPLE_RATE, 3_050.0, 1.4, -4.2);
        self.smooth_lpf = Biquad::lowpass(VOICE_SAMPLE_RATE, 3_300.0, 0.707);
        self.fade_gain = 0.0;
        self.comp_env = 0.10;
        self.queue.clear();
        self.primed = false;
    }

    /// Push a slice of 8 kHz `i16` vocoder speech samples (e.g. 160 samples = 20 ms)
    /// and upsample 6x to 48 kHz using Catmull-Rom cubic interpolation + 4th-order Butterworth LPF.
    pub fn push_8k(&mut self, pcm_8k: &[i16]) {
        for &s16 in pcm_8k {
            let p3 = s16 as f32 / 32768.0;
            let p0 = self.h0;
            let p1 = self.h1;
            let p2 = self.h2;

            // 6 cubic-interpolated steps between p1 and p2 (t = 1/6 .. 6/6)
            for k in 1..=6 {
                let t = k as f32 / 6.0;
                let t2 = t * t;
                let t3 = t2 * t;
                let cubic = 0.5
                    * ((2.0 * p1)
                        + (-p0 + p2) * t
                        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
                        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3);
                let lp = self.recon_lpf2.process(self.recon_lpf1.process(cubic));
                self.queue.push_back(lp);
            }

            self.h0 = p1;
            self.h1 = p2;
            self.h2 = p3;
        }
    }

    /// Drain exactly `out_len` 48 kHz PCM samples with toggleable De-Robotizer EQ,
    /// Broadcast Voice Compressor/Limiter, and 0..+24 dB digital gain boost.
    pub fn drain_48k(&mut self, out_len: usize, audio: VoiceAudioParams) -> Vec<i16> {
        if !self.primed && self.queue.len() >= self.prime_samples {
            self.primed = true;
        }
        let vol = audio.volume.clamp(0.0, 2.0);
        let boost_lin = 10.0f32.powf(audio.audio_gain_db.clamp(0.0, 24.0) / 20.0);
        let mut pcm_out = Vec::with_capacity(out_len);

        for _ in 0..out_len {
            if self.primed {
                if let Some(mut s) = self.queue.pop_front() {
                    // Click-free 4 ms smooth fade-in on voice start
                    self.fade_gain = (self.fade_gain + 0.005).min(1.0);

                    // 1. Toggleable Studio Crystal Voice & De-Robotizer EQ
                    if audio.voice_enhance {
                        s = self.hpf_105_b.process(self.hpf_105_a.process(s));
                        s = self.warm_shelf.process(s);
                        s = self.boxy_dip.process(s);
                        s = self.presence_eq.process(s);
                        s = self.derobot_cut.process(s);
                        s = self.smooth_lpf.process(s);
                    }

                    // 2. Apply user digital gain boost
                    s *= boost_lin;

                    // 3. Toggleable Broadcast Voice Compressor / Soft Limiter
                    if audio.audio_comp {
                        let mag = s.abs();
                        // Fast attack (~8 ms), smooth speech release (~180 ms)
                        let rate = if mag > self.comp_env { 0.0024 } else { 0.00011 };
                        self.comp_env += rate * (mag - self.comp_env);
                        let target_gain = (0.35 / (self.comp_env + 0.060)).clamp(0.5, 3.6);
                        s = (s * target_gain).tanh() * 0.93;
                    } else {
                        s = (s * 1.45).clamp(-0.98, 0.98);
                    }

                    let scaled = (s * self.fade_gain * vol * 32767.0).clamp(-32768.0, 32767.0) as i16;
                    pcm_out.push(scaled);
                } else {
                    self.primed = false;
                    self.fade_gain = 0.0;
                    pcm_out.push(0);
                }
            } else {
                self.fade_gain = 0.0;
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

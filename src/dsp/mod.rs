pub mod ddc;
pub mod demod;
pub mod digital;
pub mod scanner_bank;
pub mod tone;
pub mod waterfall;

use std::sync::LazyLock;

/// Precomputed 256-entry lookup table converting raw RTL-SDR u8 samples (0..=255)
/// to normalized floating point [-1.0, +1.0] without per-sample float division.
pub static IQ_LUT: LazyLock<[f32; 256]> = LazyLock::new(|| {
    let mut lut = [0.0f32; 256];
    for i in 0..256 {
        lut[i] = (i as f32 - 127.5) * (1.0 / 127.5);
    }
    lut
});

/// Fast branchless polynomial atan2 approximation (max error < 0.004 rad, ~5x faster than libm atan2).
/// Ideal for 192 kSPS WFM polar discriminator on Raspberry Pi 4 & multi-client setups.
#[inline(always)]
pub fn fast_atan2(y: f32, x: f32) -> f32 {
    let abs_y = y.abs() + 1e-10;
    let angle = if x >= 0.0 {
        let r = (x - abs_y) / (x + abs_y);
        (0.1963 * r * r - 0.9817) * r + std::f32::consts::FRAC_PI_4
    } else {
        let r = (x + abs_y) / (abs_y - x);
        (0.1963 * r * r - 0.9817) * r + 3.0 * std::f32::consts::FRAC_PI_4
    };
    if y < 0.0 { -angle } else { angle }
}

/// Second-order IIR Biquad filter (used for FM audio EQ, warmth, de-hiss, and 19 kHz pilot notch)
#[derive(Debug, Clone)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    pub fn lowpass(sample_rate: f32, freq_hz: f32, q: f32) -> Self {
        let w0 = std::f32::consts::TAU * freq_hz.clamp(20.0, sample_rate * 0.45) / sample_rate;
        let (sin_w, cos_w) = w0.sin_cos();
        let alpha = sin_w / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w) * 0.5) / a0,
            b1: (1.0 - cos_w) / a0,
            b2: ((1.0 - cos_w) * 0.5) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub fn highpass(sample_rate: f32, freq_hz: f32, q: f32) -> Self {
        let w0 = std::f32::consts::TAU * freq_hz.clamp(10.0, sample_rate * 0.45) / sample_rate;
        let (sin_w, cos_w) = w0.sin_cos();
        let alpha = sin_w / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos_w) * 0.5) / a0,
            b1: (-(1.0 + cos_w)) / a0,
            b2: ((1.0 + cos_w) * 0.5) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub fn notch(sample_rate: f32, freq_hz: f32, q: f32) -> Self {
        let w0 = std::f32::consts::TAU * freq_hz.clamp(20.0, sample_rate * 0.48) / sample_rate;
        let (sin_w, cos_w) = w0.sin_cos();
        let alpha = sin_w / (2.0 * q.max(0.5));
        let a0 = 1.0 + alpha;
        Self {
            b0: 1.0 / a0,
            b1: (-2.0 * cos_w) / a0,
            b2: 1.0 / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub fn bandpass(sample_rate: f32, freq_hz: f32, q: f32) -> Self {
        let w0 = std::f32::consts::TAU * freq_hz.clamp(20.0, sample_rate * 0.48) / sample_rate;
        let (sin_w, cos_w) = w0.sin_cos();
        let alpha = sin_w / (2.0 * q.max(0.5));
        let a0 = 1.0 + alpha;
        Self {
            b0: alpha / a0,
            b1: 0.0,
            b2: -alpha / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub fn low_shelf(sample_rate: f32, freq_hz: f32, gain_db: f32) -> Self {
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = std::f32::consts::TAU * freq_hz.clamp(20.0, sample_rate * 0.4) / sample_rate;
        let (sin_w, cos_w) = w0.sin_cos();
        let beta = (2.0 * a.sqrt()) * (sin_w * 0.7071);
        let a0 = (a + 1.0) + (a - 1.0) * cos_w + beta;
        Self {
            b0: (a * ((a + 1.0) - (a - 1.0) * cos_w + beta)) / a0,
            b1: (2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w)) / a0,
            b2: (a * ((a + 1.0) - (a - 1.0) * cos_w - beta)) / a0,
            a1: (-2.0 * ((a - 1.0) + (a + 1.0) * cos_w)) / a0,
            a2: ((a + 1.0) + (a - 1.0) * cos_w - beta) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub fn peaking_eq(sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) -> Self {
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = std::f32::consts::TAU * freq_hz.clamp(20.0, sample_rate * 0.45) / sample_rate;
        let (sin_w, cos_w) = w0.sin_cos();
        let alpha = sin_w / (2.0 * q.max(0.2));
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos_w) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline(always)]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Fast first-order IIR DC blocker for audio / AM envelope
#[derive(Debug, Clone)]
pub struct DcBlocker {
    prev_in: f32,
    prev_out: f32,
    alpha: f32,
}

impl DcBlocker {
    pub fn new(alpha: f32) -> Self {
        Self {
            prev_in: 0.0,
            prev_out: 0.0,
            alpha,
        }
    }

    #[inline(always)]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = x - self.prev_in + self.alpha * self.prev_out;
        self.prev_in = x;
        self.prev_out = y;
        y
    }
}

/// First-order IIR Low-Pass / De-emphasis filter
#[derive(Debug, Clone)]
pub struct OnePoleLpf {
    y: f32,
    alpha: f32,
}

impl OnePoleLpf {
    pub fn from_tau(sample_rate: f32, tau_sec: f32) -> Self {
        let dt = 1.0 / sample_rate.max(1.0);
        let alpha = dt / (tau_sec + dt);
        Self { y: 0.0, alpha }
    }

    pub fn from_cutoff(sample_rate: f32, cutoff_hz: f32) -> Self {
        let rc = 1.0 / (std::f32::consts::TAU * cutoff_hz.max(1.0));
        Self::from_tau(sample_rate, rc)
    }

    #[inline(always)]
    pub fn process(&mut self, x: f32) -> f32 {
        self.y += self.alpha * (x - self.y);
        self.y
    }
}

/// Fast Automatic Gain Control (fast attack, smooth release)
#[derive(Debug, Clone)]
pub struct Agc {
    gain: f32,
    target: f32,
    attack: f32,
    release: f32,
    max_gain: f32,
}

impl Agc {
    pub fn new(sample_rate: f32, target: f32, attack_ms: f32, release_ms: f32, max_gain: f32) -> Self {
        let attack = 1.0 - (-1.0 / (sample_rate * (attack_ms * 0.001).max(0.0005))).exp();
        let release = 1.0 - (-1.0 / (sample_rate * (release_ms * 0.001).max(0.005))).exp();
        Self {
            gain: 1.0,
            target,
            attack,
            release,
            max_gain,
        }
    }

    #[inline(always)]
    pub fn process(&mut self, x: f32) -> f32 {
        let out = x * self.gain;
        let mag = out.abs();
        let err = self.target - mag;
        let rate = if err < 0.0 { self.attack } else { self.release };
        self.gain = (self.gain + rate * err * self.gain.max(0.1)).clamp(0.05, self.max_gain);
        (x * self.gain).clamp(-0.98, 0.98)
    }
}

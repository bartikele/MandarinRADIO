//! Turbo-optimized Multi-Stage Digital Down Converter (DDC).
//!
//! Converts raw wideband `u8` RTL-SDR I/Q (e.g. 2.048 MSPS) down to a clean,
//! sharply filtered baseband complex channel (e.g. 48 kSPS for NFM/AM/SSB/CW/Digital
//! or 192 kSPS for WFM/RDS) with minimal CPU overhead.

use rustfft::num_complex::Complex32;
use std::f32::consts::{PI, TAU};

use crate::dsp::IQ_LUT;

/// SIMD-friendly complex windowed-sinc asymmetric bandpass FIR filter.
/// Uses a doubled-buffer (mirror ring) layout and separate real/imag tap arrays
/// so LLVM auto-vectorizes the inner dot product with AVX2/FMA (x86_64) or NEON (Raspberry Pi 4)
/// with ZERO branches inside the hot loop!
pub struct ComplexBandpassFir {
    taps_re: Vec<f32>,
    taps_im: Vec<f32>,
    hist_re: Vec<f32>,
    hist_im: Vec<f32>,
    len: usize,
    pos: usize,
    sample_rate: f32,
    low_cut: f32,
    high_cut: f32,
}

impl ComplexBandpassFir {
    pub fn new(sample_rate: f32, low_cut: f32, high_cut: f32, num_taps: usize) -> Self {
        let len = num_taps | 1; // Ensure odd length
        let mut f = Self {
            taps_re: vec![0.0; len],
            taps_im: vec![0.0; len],
            hist_re: vec![0.0; len * 2],
            hist_im: vec![0.0; len * 2],
            len,
            pos: 0,
            sample_rate,
            low_cut,
            high_cut,
        };
        f.design(sample_rate, low_cut, high_cut);
        f
    }

    pub fn design(&mut self, sample_rate: f32, low_cut: f32, high_cut: f32) {
        self.sample_rate = sample_rate.max(1000.0);
        let nyq = self.sample_rate * 0.48;
        let lo = low_cut.clamp(-nyq, nyq);
        let hi = high_cut.clamp(-nyq, nyq);
        let (lo, hi) = if lo < hi { (lo, hi) } else { (hi - 100.0, hi) };
        self.low_cut = lo;
        self.high_cut = hi;

        let half_bw = ((hi - lo) * 0.5).max(50.0);
        let center_shift = (hi + lo) * 0.5;
        let fc = half_bw / self.sample_rate;
        let n = self.len;
        let mid = (n / 2) as f32;
        let shift_omega = TAU * center_shift / self.sample_rate;

        let mut gain_sum = 0.0f32;
        // Store taps reversed so contiguous forward slice dot product performs convolution!
        for i in 0..n {
            let k = i as f32 - mid;
            let sinc = if k.abs() < 1e-6 {
                2.0 * fc
            } else {
                (TAU * fc * k).sin() / (PI * k)
            };
            let win = 0.54 - 0.46 * (TAU * i as f32 / (n - 1) as f32).cos();
            let h = sinc * win;
            gain_sum += h;
            let (s, c) = (shift_omega * k).sin_cos();
            let rev = n - 1 - i;
            self.taps_re[rev] = h * c;
            self.taps_im[rev] = h * s;
        }

        if gain_sum.abs() > 1e-6 {
            let inv = 1.0 / gain_sum;
            for i in 0..n {
                self.taps_re[i] *= inv;
                self.taps_im[i] *= inv;
            }
        }
    }

    pub fn update_if_changed(&mut self, sample_rate: f32, low_cut: f32, high_cut: f32) {
        if (self.sample_rate - sample_rate).abs() > 1.0
            || (self.low_cut - low_cut).abs() > 1.0
            || (self.high_cut - high_cut).abs() > 1.0
        {
            self.design(sample_rate, low_cut, high_cut);
        }
    }

    #[inline(always)]
    pub fn process(&mut self, x: Complex32) -> Complex32 {
        let len = self.len;
        let p = self.pos;
        self.hist_re[p] = x.re;
        self.hist_re[p + len] = x.re;
        self.hist_im[p] = x.im;
        self.hist_im[p + len] = x.im;

        let start = p + 1;
        let h_re = &self.hist_re[start..start + len];
        let h_im = &self.hist_im[start..start + len];
        let t_re = &self.taps_re[..len];
        let t_im = &self.taps_im[..len];

        let mut acc_re = 0.0f32;
        let mut acc_im = 0.0f32;
        for i in 0..len {
            let hr = h_re[i];
            let hi = h_im[i];
            let tr = t_re[i];
            let ti = t_im[i];
            acc_re += hr * tr - hi * ti;
            acc_im += hr * ti + hi * tr;
        }

        self.pos = if p + 1 == len { 0 } else { p + 1 };
        Complex32::new(acc_re, acc_im)
    }
}

/// Fast multi-stage DDC:
/// 1. NCO frequency shift directly on `u8` LUT samples
/// 2. 2-stage CIC / boxcar integer decimation to intermediate rate (4x..32x)
/// 3. Fractional linear resampler to exact target rate (48 kHz or 192 kHz)
/// 4. Sharp complex asymmetric bandpass FIR filter
pub struct DigitalDownConverter {
    // NCO oscillator state (complex phasor rotation — no per-sample sin/cos!)
    osc: Complex32,
    osc_step: Complex32,
    last_offset_hz: f64,
    last_input_rate: u32,
    renorm_counter: u32,

    // Stage 1 fast boxcar / CIC accumulator
    acc_re: f32,
    acc_im: f32,
    acc_count: u32,

    // Fractional resampler state
    resamp_phase: f64,
    prev_sample: Complex32,

    // Final channel selectivity filter
    pub filter: ComplexBandpassFir,
    target_rate: u32,
}

impl DigitalDownConverter {
    pub fn new(target_rate: u32, low_cut: f32, high_cut: f32) -> Self {
        let taps = if target_rate >= 150_000 { 47 } else { 63 };
        Self {
            osc: Complex32::new(1.0, 0.0),
            osc_step: Complex32::new(1.0, 0.0),
            last_offset_hz: f64::NAN,
            last_input_rate: 0,
            renorm_counter: 0,
            acc_re: 0.0,
            acc_im: 0.0,
            acc_count: 0,
            resamp_phase: 0.0,
            prev_sample: Complex32::new(0.0, 0.0),
            filter: ComplexBandpassFir::new(target_rate as f32, low_cut, high_cut, taps),
            target_rate,
        }
    }

    pub fn set_target_rate(&mut self, target_rate: u32, low_cut: f32, high_cut: f32) {
        if self.target_rate != target_rate {
            self.target_rate = target_rate;
            let taps = if target_rate >= 150_000 { 47 } else { 63 };
            self.filter = ComplexBandpassFir::new(target_rate as f32, low_cut, high_cut, taps);
            self.acc_re = 0.0;
            self.acc_im = 0.0;
            self.acc_count = 0;
            self.resamp_phase = 0.0;
        } else {
            self.filter
                .update_if_changed(target_rate as f32, low_cut, high_cut);
        }
    }

    /// Processes raw interleaved RTL-SDR `u8` IQ bytes and appends filtered baseband complex
    /// samples at `self.target_rate` into `out`.
    pub fn process_block(
        &mut self,
        raw_iq: &[u8],
        input_rate: u32,
        offset_hz: f64,
        out: &mut Vec<Complex32>,
    ) {
        if input_rate == 0 || raw_iq.len() < 2 {
            return;
        }

        // Update NCO step phasor if frequency offset or sample rate changed
        if (offset_hz - self.last_offset_hz).abs() > 0.01 || input_rate != self.last_input_rate {
            let omega = -std::f64::consts::TAU * offset_hz / input_rate as f64;
            self.osc_step = Complex32::new(omega.cos() as f32, omega.sin() as f32);
            self.last_offset_hz = offset_hz;
            self.last_input_rate = input_rate;
        }

        // Compute integer pre-decimation factor so intermediate rate >= 1.5 * target_rate
        let ratio = (input_rate as f64) / (self.target_rate as f64);
        let decim = (ratio * 0.5).floor().max(1.0) as u32;
        let inv_decim = 1.0 / decim as f32;
        let inter_rate = input_rate as f64 / decim as f64;
        let resamp_step = inter_rate / self.target_rate as f64;

        let lut = &*IQ_LUT;
        let num_pairs = raw_iq.len() / 2;
        let mut osc = self.osc;
        let step = self.osc_step;

        for i in 0..num_pairs {
            let re = lut[raw_iq[i * 2] as usize];
            let im = lut[raw_iq[i * 2 + 1] as usize];

            // Fast complex frequency translation via unit-circle phasor rotation
            let mix_re = re * osc.re - im * osc.im;
            let mix_im = re * osc.im + im * osc.re;

            let next_re = osc.re * step.re - osc.im * step.im;
            let next_im = osc.re * step.im + osc.im * step.re;
            osc.re = next_re;
            osc.im = next_im;

            self.acc_re += mix_re;
            self.acc_im += mix_im;
            self.acc_count += 1;

            if self.acc_count >= decim {
                let cur = Complex32::new(self.acc_re * inv_decim, self.acc_im * inv_decim);
                self.acc_re = 0.0;
                self.acc_im = 0.0;
                self.acc_count = 0;

                // Fractional linear resampling from intermediate rate to exact target_rate
                while self.resamp_phase < 1.0 {
                    let frac = self.resamp_phase as f32;
                    let interp = Complex32::new(
                        self.prev_sample.re + (cur.re - self.prev_sample.re) * frac,
                        self.prev_sample.im + (cur.im - self.prev_sample.im) * frac,
                    );
                    let filtered = self.filter.process(interp);
                    out.push(filtered);
                    self.resamp_phase += resamp_step;
                }
                self.resamp_phase -= 1.0;
                self.prev_sample = cur;
            }
        }

        // Periodic NCO renormalization to prevent floating-point drift
        self.renorm_counter += 1;
        if self.renorm_counter >= 32 {
            self.renorm_counter = 0;
            let norm = (osc.re * osc.re + osc.im * osc.im).sqrt();
            if norm > 1e-6 {
                osc.re /= norm;
                osc.im /= norm;
            } else {
                osc = Complex32::new(1.0, 0.0);
            }
        }
        self.osc = osc;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ddc_frequency_shift_and_selectivity() {
        let input_rate = 2_048_000u32;
        let num_samples = 65_536usize;
        let tone_offset_hz = 125_000.0f64;

        // Synthesize strong carrier at +125 kHz offset in 8-bit RTL-SDR IQ
        let mut raw = Vec::with_capacity(num_samples * 2);
        for n in 0..num_samples {
            let ph = std::f64::consts::TAU * (tone_offset_hz + 1000.0) * (n as f64) / (input_rate as f64);
            let i = ((ph.cos() * 0.7 * 127.0) + 127.5).clamp(0.0, 255.0) as u8;
            let q = ((ph.sin() * 0.7 * 127.0) + 127.5).clamp(0.0, 255.0) as u8;
            raw.push(i);
            raw.push(q);
        }

        // Tune USB passband [200..2800 Hz] onto +125 kHz -> +1 kHz tone should pass strongly
        let mut ddc_usb = DigitalDownConverter::new(48_000, 200.0, 2800.0);
        let mut out_usb = Vec::new();
        ddc_usb.process_block(&raw, input_rate, tone_offset_hz, &mut out_usb);
        assert!(out_usb.len() > 1400);
        let pwr_usb: f32 = out_usb[200..].iter().map(|c| c.norm_sqr()).sum::<f32>() / (out_usb.len() - 200) as f32;

        // Tune LSB passband [-2800..-200 Hz] onto +125 kHz -> +1 kHz tone should be strongly rejected
        let mut ddc_lsb = DigitalDownConverter::new(48_000, -2800.0, -200.0);
        let mut out_lsb = Vec::new();
        ddc_lsb.process_block(&raw, input_rate, tone_offset_hz, &mut out_lsb);
        let pwr_lsb: f32 = out_lsb[200..].iter().map(|c| c.norm_sqr()).sum::<f32>() / (out_lsb.len() - 200) as f32;

        assert!(pwr_usb > 0.1, "Expected USB passband power > 0.1, got {}", pwr_usb);
        assert!(pwr_usb > pwr_lsb * 100.0, "Expected >20 dB opposite-sideband rejection (usb={}, lsb={})", pwr_usb, pwr_lsb);
    }
}
